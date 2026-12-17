//! Plugin config emission (the settings.lua plugin blocks and the
//! live-eval config push) and the `plugins` verb dispatcher. Mirrors
//! `ryoku/wm/hyprland/config_plugins.go`.

use std::collections::BTreeMap;
use std::io::Write;

use serde_json::Value;

use crate::config_plugins_build::{run_plugin_add, run_plugin_rebuild, run_plugin_remove};
use crate::config_plugins_tier::{
    bundled_by_id, headers_abi, live_compositor, load_enabled_plugins, loaded_plugins, pick_copy,
    plugin_copies, plugin_enabled, plugin_roster_now, read_receipt, sorted_extra_ids,
    unload_plugin_copies, HyprAbi, PluginDef,
};
use crate::config_store::{desktop_store_path, load_store, lua_str, Overrides};
use crate::session::Compositor;

pub fn run_plugins(c: &dyn Compositor, args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(verb) = args.first() else {
        return Err("plugins needs list|inspect|rebuild|sync|add|remove".to_string());
    };
    match verb.as_str() {
        "list" => print_json(&plugin_roster_now(c, true), out),
        // Inspect never loads a plugin: a check must not disturb the
        // running compositor (and must not rewrite receipts).
        "inspect" => print_json(&plugin_roster_now(c, false), out),
        "rebuild" => run_plugin_rebuild(c, &args[1..], out),
        "sync" => run_plugin_sync(c, out),
        "add" => run_plugin_add(c, &args[1..], out),
        "remove" => run_plugin_remove(c, &args[1..], out),
        other => Err(format!("unknown plugins subcommand: {other}")),
    }
}

/// Reconciles the live plugin set to the store after an apply + reload.
fn run_plugin_sync(c: &dyn Compositor, out: &mut dyn Write) -> Result<(), String> {
    let overrides = load_store(&desktop_store_path());
    if c.alive() {
        let loaded = loaded_plugins(c);
        for def in &crate::config_plugins_tier::bundled_plugins() {
            if plugin_enabled(&overrides, &def.id) {
                continue;
            }
            if loaded.contains_key(&def.loaded) {
                unload_plugin_copies(c, &def.id);
            }
        }
        for id in sorted_extra_ids(&overrides) {
            let enabled = overrides
                .plugins
                .extra
                .as_ref()
                .and_then(|extra| extra.get(&id))
                .map(|plugin| plugin.enabled)
                .unwrap_or(false);
            if enabled {
                continue;
            }
            let name = read_receipt(&id)
                .map(|receipt| {
                    if receipt.loaded.is_empty() {
                        id.clone()
                    } else {
                        receipt.loaded.clone()
                    }
                })
                .unwrap_or_else(|| id.clone());
            if loaded.contains_key(&name) {
                unload_plugin_copies(c, &id);
            }
        }
        load_enabled_plugins(c, &overrides);
        push_eval(c, &gen_plugin_config(c, &overrides));
    }
    print_json(&serde_json::json!({"synced": true}), out)
}

/// Writes `value` compact, one JSON object per line.
pub fn print_json<T: serde::Serialize>(value: &T, out: &mut dyn Write) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

/// Applies Lua flash-free via hyprctl eval; empty input is a no-op.
pub fn push_eval(c: &dyn Compositor, lua: &str) {
    if lua.trim().is_empty() {
        return;
    }
    let _ = c.ctl(&["eval".to_string(), lua.to_string()]);
}

/// Resolves the copy settings.lua should load for this compositor. ""
/// when nothing loadable is installed.
pub fn plugin_so_path(c: &dyn Compositor, id: &str) -> String {
    let live = live_compositor(c);
    let target: HyprAbi = if live.abi.ok() {
        live.abi.clone()
    } else {
        headers_abi().0
    };
    let copies = built_for_this_hyprland(&plugin_copies(id), &target.commit);
    let (picked, ok, stale) = pick_copy(&copies, &target);
    match picked.filter(|_| ok && !stale) {
        Some(copy) => copy.path.to_string_lossy().into_owned(),
        None => String::new(),
    }
}

/// Drops copies compiled for another Hyprland, whatever their receipt
/// says: such a plugin pauses itself and registers no keys.
fn built_for_this_hyprland(
    copies: &[crate::config_plugins_tier::SoCopy],
    commit: &str,
) -> Vec<crate::config_plugins_tier::SoCopy> {
    copies
        .iter()
        .filter(|copy| crate::config_plugins_build::foreign_hyprland(&copy.path, commit).is_empty())
        .cloned()
        .collect()
}

/// One enabled plugin resolved for emission.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginBlock {
    pub id: String,
    pub name: String,
    /// "" when no copy built for this Hyprland is installed.
    pub so: String,
    /// The `plugin = { ... }` table, "" when nothing to set.
    pub config: String,
    pub extra: String,
}

impl PluginBlock {
    /// One plugin's failure stays local (pcall) but visible in the log.
    pub fn load_lua(&self) -> String {
        let mut b = String::new();
        b.push_str("do\n");
        b.push_str("  local ok, err = pcall(function()\n");
        b.push_str(&format!("    hl.plugin.load({})\n", lua_str(&self.so)));
        b.push_str(&self.config_lua("    "));
        b.push_str("  end)\n");
        b.push_str("  if not ok then\n");
        b.push_str(&format!(
            "    print({} .. tostring(err))\n",
            lua_str(&format!("Redku plugin {}: ", self.id))
        ));
        b.push_str("  end\n");
        b.push_str("end\n\n");
        b
    }

    /// The guarded config of one block, indented for its context.
    pub fn config_lua(&self, indent: &str) -> String {
        if self.config.is_empty() && self.extra.is_empty() {
            return String::new();
        }
        let mut b = String::new();
        b.push_str(&format!(
            "{indent}if redku_plugin_loaded({}) then\n",
            lua_str(&self.name)
        ));
        if !self.config.is_empty() {
            b.push_str(&format!(
                "{indent}  hl.config({{ plugin = {} }})\n",
                self.config
            ));
        }
        b.push_str(&self.extra);
        b.push_str(&format!("{indent}end\n"));
        b
    }
}

/// The guard every plugin block runs its config behind.
pub const LUA_PLUGIN_LOADED: &str = "local function redku_plugin_loaded(name)\n  for _, p in ipairs(hl.get_loaded_plugins()) do\n    if p.name == name then\n      return not tostring(p.description or \"\"):find(\"^Paused\")\n    end\n  end\n  return false\nend\n\n";

pub const LUA_PLUGIN_STARTUP_SYNC: &str = "hl.on(\"hyprland.start\", function()\n  hl.exec_cmd(\"redku-wm-hyprland plugins sync >/dev/null 2>&1\")\nend)\n\n";

/// Renders the enabled plugins for settings.lua.
pub fn gen_plugins(c: &dyn Compositor, overrides: &Overrides) -> String {
    let mut b = String::new();
    let blocks = plugin_blocks(c, overrides);
    if !blocks.is_empty() {
        b.push_str(LUA_PLUGIN_LOADED);
    }
    for block in &blocks {
        if block.so.is_empty() {
            b.push_str(&format!(
                "-- {}: no copy built for this Hyprland; rebuild it from Settings > Plugins\n\n",
                block.id
            ));
            continue;
        }
        b.push_str(&block.load_lua());
    }
    if !blocks.is_empty() {
        b.push_str(LUA_PLUGIN_STARTUP_SYNC);
    }
    b.push_str(&gen_scrolling(overrides));
    b
}

/// Only the config of enabled plugins, for the live eval.
pub fn gen_plugin_config(c: &dyn Compositor, overrides: &Overrides) -> String {
    let mut b = String::new();
    for block in plugin_blocks(c, overrides) {
        if block.so.is_empty() || block.config.is_empty() {
            continue;
        }
        if b.is_empty() {
            b.push_str(LUA_PLUGIN_LOADED);
        }
        b.push_str(&block.config_lua(""));
    }
    b
}

fn typed_block(c: &dyn Compositor, id: &str, opts: &[String], extra: &str) -> PluginBlock {
    let def: PluginDef = bundled_by_id(id).unwrap_or_default();
    PluginBlock {
        id: id.to_string(),
        name: def.loaded.clone(),
        so: plugin_so_path(c, id),
        config: format!("{{ {} = {{ {} }} }}", def.config_section, opts.join(", ")),
        extra: extra.to_string(),
    }
}

fn bool_str(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// Resolves every enabled plugin, bundled ones first, then added.
pub fn plugin_blocks(c: &dyn Compositor, overrides: &Overrides) -> Vec<PluginBlock> {
    let mut out: Vec<PluginBlock> = Vec::new();
    let p = &overrides.plugins;

    if p.dynamic_cursors.enabled {
        let dc = &p.dynamic_cursors;
        let opts = vec![
            "enabled = true".to_string(),
            format!("mode = {}", lua_str(&dc.mode)),
            format!(
                "shake = {{ enabled = {}, base = {} }}",
                bool_str(dc.shake),
                crate::config_store::lua_num(dc.magnify)
            ),
        ];
        out.push(typed_block(c, "dynamic-cursors", &opts, ""));
    }
    if p.hyprbars.enabled {
        let hb = &p.hyprbars;
        let opts = vec![
            "enabled = true".to_string(),
            format!("bar_height = {}", hb.height),
            format!("bar_text_size = {}", hb.text_size),
            format!("bar_blur = {}", bool_str(hb.blur)),
        ];
        let extra = if hb.buttons {
            "    hl.plugin.hyprbars.add_button({ bg_color = \"rgb(ff5f57)\", fg_color = \"rgb(ffffff)\", size = 12, icon = \"\u{d7}\", action = \"hyprctl dispatch killactive\" })\n    hl.plugin.hyprbars.add_button({ bg_color = \"rgb(28c840)\", fg_color = \"rgb(ffffff)\", size = 12, icon = \"+\", action = \"hyprctl dispatch fullscreen 1\" })\n"
        } else {
            ""
        };
        out.push(typed_block(c, "hyprbars", &opts, extra));
    }
    if p.imgborders.enabled {
        let ib = &p.imgborders;
        let opts = vec![
            "enabled = true".to_string(),
            format!("image = {}", lua_str(&ib.image)),
            format!("sizes = {}", lua_str(&ib.sizes)),
            format!("insets = {}", lua_str(&ib.insets)),
            format!("scale = {}", crate::config_store::lua_num(ib.scale)),
            format!("smooth = {}", bool_str(ib.smooth)),
            format!("blur = {}", bool_str(ib.blur)),
        ];
        out.push(typed_block(c, "imgborders", &opts, ""));
    }
    if p.hyprglass.enabled {
        let hg = &p.hyprglass;
        let opts = vec![
            "enabled = 1".to_string(),
            format!("default_preset = {}", lua_str(&hg.preset)),
            format!(
                "blur_strength = {}",
                crate::config_store::lua_num(hg.blur_strength)
            ),
            format!(
                "glass_opacity = {}",
                crate::config_store::lua_num(hg.opacity)
            ),
            format!("tint_color = 0x{}", lua_hex8(&hg.tint)),
            format!(
                "brightness = {}",
                crate::config_store::lua_num(hg.brightness)
            ),
            format!("default_theme = {}", lua_str(&hg.theme)),
        ];
        out.push(typed_block(c, "hyprglass", &opts, ""));
    }
    if p.hyprfocus.enabled {
        let hf = &p.hyprfocus;
        let anim = if hf.mode == "bounce" {
            "shrink"
        } else {
            hf.mode.as_str()
        };
        let opts = vec![
            "enable = true".to_string(),
            format!("keyboard_focus_animation = {}", lua_str(anim)),
            "mouse_focus_animation = \"none\"".to_string(),
            format!(
                "fade_opacity = {}",
                crate::config_store::lua_num(hf.opacity)
            ),
            format!(
                "shrink_percentage = {}",
                crate::config_store::lua_num(hf.bounce)
            ),
            format!("slide_height = {}", crate::config_store::lua_num(hf.slide)),
        ];
        out.push(typed_block(c, "hyprfocus", &opts, ""));
    }
    if p.keysounds.enabled {
        let ks = &p.keysounds;
        let opts = vec![
            "enabled = true".to_string(),
            format!("profile = {}", lua_str(&ks.profile)),
            format!("volume = {}", crate::config_store::lua_num(ks.volume)),
            format!("release = {}", bool_str(ks.release)),
        ];
        out.push(typed_block(c, "keysounds", &opts, ""));
    }
    if p.borders_plus_plus.enabled {
        let bp = &p.borders_plus_plus;
        let opts = vec![
            format!("add_borders = {}", bp.count),
            format!("natural_rounding = {}", bool_str(bp.natural_rounding)),
            format!(
                "col = {{ border_1 = {} }}",
                lua_str(&crate::config_store::lua_rgb(&bp.color))
            ),
            format!("border_size_1 = {}", bp.size),
        ];
        out.push(typed_block(c, "borders-plus-plus", &opts, ""));
    }
    if p.hyprgrass.enabled {
        let gr = &p.hyprgrass;
        let opts = vec![
            format!(
                "sensitivity = {}",
                crate::config_store::lua_num(gr.sensitivity)
            ),
            format!("long_press_delay = {}", gr.long_press_delay),
            format!("edge_margin = {}", gr.edge_margin),
            format!(
                "resize_on_border_long_press = {}",
                bool_str(gr.resize_on_border_long_press)
            ),
        ];
        let extra = if gr.three_finger_tap {
            "    hl.plugin.hyprgrass.bind({\n        pattern = {kind = \"tap\", fingers = 3},\n        action = hl.dsp.window.float({ action = \"toggle\" }),\n    })\n"
        } else {
            ""
        };
        out.push(typed_block(c, "hyprgrass", &opts, extra));
    }
    for id in sorted_extra_ids(overrides) {
        if let Some(extra) = overrides
            .plugins
            .extra
            .as_ref()
            .and_then(|extra| extra.get(&id))
        {
            if extra.enabled {
                out.push(extra_block(c, &id, extra.config.as_ref()));
            }
        }
    }
    out
}

/// The scrolling layout is Hyprland core, configured under `scrolling`;
/// emitted only when that layout is selected.
pub fn gen_scrolling(overrides: &Overrides) -> String {
    if overrides.appearance.layout != "scrolling" {
        return String::new();
    }
    let mut b = String::new();
    let hs = &overrides.plugins.hyprscrolling;
    let dhs = &crate::config_store::default_overrides()
        .plugins
        .hyprscrolling;
    let mut sc: Vec<String> = Vec::new();
    if hs.column_width != dhs.column_width {
        sc.push(format!(
            "column_width = {}",
            crate::config_store::lua_num(hs.column_width)
        ));
    }
    if hs.follow_focus != dhs.follow_focus {
        sc.push(format!("follow_focus = {}", bool_str(hs.follow_focus)));
    }
    if !sc.is_empty() {
        b.push_str(&format!(
            "hl.config({{ scrolling = {{ {} }} }})\n\n",
            sc.join(", ")
        ));
    }
    if hs.follow_focus
        && overrides.input.follow_mouse
            == crate::config_store::default_overrides().input.follow_mouse
    {
        b.push_str("hl.config({ input = { follow_mouse = 1 } })\n\n");
    }
    b
}

fn extra_block(
    c: &dyn Compositor,
    id: &str,
    config: Option<&BTreeMap<String, Value>>,
) -> PluginBlock {
    let name = read_receipt(id)
        .filter(|receipt| !receipt.loaded.is_empty())
        .map(|receipt| receipt.loaded)
        .unwrap_or_else(|| id.to_string());
    let mut block = PluginBlock {
        id: id.to_string(),
        name,
        so: plugin_so_path(c, id),
        config: String::new(),
        extra: String::new(),
    };
    if let Some(config) = config {
        let tree = lua_config_tree(config);
        if !tree.as_object().is_some_and(|map| map.is_empty()) {
            block.config = render_lua_table(&tree);
        }
    }
    block
}

/// Nests colon-path keys into tables: "a:b:c" -> { a = { b = { c } } }.
pub fn lua_config_tree(config: &BTreeMap<String, Value>) -> Value {
    let mut tree: BTreeMap<String, Value> = BTreeMap::new();
    for (key, value) in config {
        let parts: Vec<String> = key.split(':').map(|part| part.replace('-', "_")).collect();
        if parts.len() < 2 {
            continue;
        }
        insert_path(&mut tree, &parts, value.clone());
    }
    Value::Object(tree.into_iter().collect())
}

fn insert_path(tree: &mut BTreeMap<String, Value>, parts: &[String], value: Value) {
    if parts.len() == 1 {
        tree.insert(parts[0].clone(), value);
        return;
    }
    let entry = tree
        .entry(parts[0].clone())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !matches!(entry, Value::Object(_)) {
        *entry = Value::Object(serde_json::Map::new());
    }
    if let Value::Object(map) = entry {
        let mut nested: BTreeMap<String, Value> =
            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        insert_path(&mut nested, &parts[1..], value);
        *map = nested.into_iter().collect();
    }
}

fn is_lua_ident(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {
            chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        }
        _ => false,
    }
}

/// Renders a nested map as a Lua table constructor with stable key order.
pub fn render_lua_table(tree: &Value) -> String {
    let Some(map) = tree.as_object() else {
        return lua_value(tree);
    };
    let mut parts: Vec<String> = Vec::new();
    for (key, value) in map {
        let rendered_key = if is_lua_ident(key) {
            key.clone()
        } else {
            format!("[{}]", lua_str(key))
        };
        parts.push(format!("{rendered_key} = {}", lua_value(value)));
    }
    format!("{{ {} }}", parts.join(", "))
}

/// Renders a store value by its JSON type.
pub fn lua_value(value: &Value) -> String {
    match value {
        Value::Bool(flag) => bool_str(*flag).to_string(),
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 1e15 => {
                format!("{}", float as i64)
            }
            Some(float) => format!("{float}"),
            None => number.to_string(),
        },
        Value::String(text) => lua_str(text),
        Value::Object(_) => render_lua_table(value),
        other => lua_str(&other.to_string()),
    }
}

/// Sanitises an RRGGBBAA hex string to bare 8-digit lowercase hex for a
/// Lua 0x literal; malformed falls back to the hyprglass default tint.
pub fn lua_hex8(s: &str) -> String {
    let lowered = s.trim().to_lowercase();
    let without_prefix = lowered.strip_prefix("0x").unwrap_or(&lowered);
    let stripped = without_prefix.strip_prefix('#').unwrap_or(without_prefix);
    if stripped.len() == 8 && stripped.chars().all(|ch| ch.is_ascii_hexdigit()) {
        stripped.to_string()
    } else {
        "8899aa22".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCompositor;

    #[test]
    fn bundled_plugin_lua_namespaces() {
        let fake = FakeCompositor::new(false);
        for (id, section) in [
            ("dynamic-cursors", "dynamic_cursors"),
            ("hyprbars", "hyprbars"),
            ("imgborders", "imgborders"),
            ("hyprglass", "hyprglass"),
            ("hyprfocus", "hyprfocus"),
            ("keysounds", "keysounds"),
            ("borders-plus-plus", "borders_plus_plus"),
            ("hyprgrass", "hyprgrass"),
        ] {
            let block = typed_block(&fake, id, &["enabled = true".into()], "");
            assert!(
                block.config.starts_with(&format!("{{ {section} = {{")),
                "{id}: {}",
                block.config
            );
            assert_eq!(block.name, bundled_by_id(id).unwrap().loaded);
        }
    }

    #[test]
    fn plugin_block_config_lua_golden() {
        let mut cfg: BTreeMap<String, Value> = BTreeMap::new();
        cfg.insert("my-plug:width".into(), serde_json::json!(3.0));
        cfg.insert("my-plug:nested:enabled".into(), serde_json::json!(true));
        cfg.insert("my-plug:label".into(), serde_json::json!("hi"));
        let tree = lua_config_tree(&cfg);
        let table = render_lua_table(&tree);
        assert!(table.contains("my_plug"), "{table}");
        assert!(table.contains("width = 3"), "3.0 must render as 3: {table}");
        assert!(table.contains("nested = { enabled = true }"), "{table}");
        let block = PluginBlock {
            id: "my-plug".into(),
            name: "my-plug".into(),
            so: "/tmp/my-plug.so".into(),
            config: table,
            extra: String::new(),
        };
        let lua = block.config_lua("    ");
        assert!(
            lua.contains("if redku_plugin_loaded(\"my-plug\") then"),
            "{lua}"
        );
        assert!(lua.contains("hl.config({ plugin = "), "{lua}");
        // Nothing set -> empty.
        let empty = PluginBlock {
            id: "x".into(),
            name: "x".into(),
            so: String::new(),
            config: String::new(),
            extra: String::new(),
        };
        assert_eq!(empty.config_lua(""), "");
    }

    #[test]
    fn plugin_load_lua_reports_errors() {
        let block = PluginBlock {
            id: "dynamic-cursors".into(),
            name: "dynamic-cursors".into(),
            so: "/usr/lib/hyprland/plugins/dynamic-cursors.so".into(),
            config: "{ dynamic_cursors = { enabled = true } }".into(),
            extra: String::new(),
        };
        let lua = block.load_lua();
        assert!(
            lua.contains("hl.plugin.load(\"/usr/lib/hyprland/plugins/dynamic-cursors.so\")"),
            "{lua}"
        );
        assert!(
            lua.contains("print(\"Redku plugin dynamic-cursors: \" .. tostring(err))"),
            "{lua}"
        );
        assert!(lua.contains("pcall(function()"), "{lua}");
    }

    #[test]
    fn gen_plugins_syncs_saved_values_at_startup() {
        let fake = FakeCompositor::new(false);
        // No installed copies on the fake: blocks render the missing-copy
        // comment, but the startup sync hook still ships exactly once
        // when a block exists.
        let mut overrides = Overrides::default();
        overrides.plugins.hyprbars.enabled = true;
        let lua = gen_plugins(&fake, &overrides);
        assert_eq!(
            lua.matches("redku-wm-hyprland plugins sync").count(),
            1,
            "{lua}"
        );
        assert!(lua.contains("redku_plugin_loaded"), "{lua}");
    }

    #[test]
    fn lua_hex8_sanitises() {
        assert_eq!(lua_hex8("#AABBCCDD"), "aabbccdd");
        assert_eq!(lua_hex8("0xAABBCCDD"), "aabbccdd");
        assert_eq!(lua_hex8("junk"), "8899aa22");
        assert_eq!(lua_hex8("abc"), "8899aa22");
    }
}
