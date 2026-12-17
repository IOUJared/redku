//! One neutral action id in, one Hyprland dispatcher out. The only file
//! allowed to spell a dispatcher name. Everything speaks the Lua config
//! API (`hyprctl dispatch <expr>` evaluates as `hl.dispatch(<expr>)`);
//! arity is checked rather than trusted. Mirrors
//! `ryoku/wm/hyprland/act.go`.

use std::io::Write;
use std::path::{Path, PathBuf};

use redku_wm_protocol as proto;

use crate::config_store::{self, desktop_store_path, hypr_config_dir, load_store, lua_str};
use crate::outputs::run_monitor;
use crate::session::{dispatch, eval_lua, Compositor};
use crate::watch::read_monitors;

const SCRATCH_NAME: &str = "scratch";

pub fn hypr_modules_dir() -> PathBuf {
    hypr_config_dir().join("modules")
}

/// Side effects outside the compositor that tests substitute.
pub trait ActHooks: Send + Sync {
    fn touchpad_notify(&self, title: &str, body: &str);
    fn run_workspace_helper(&self, args: &[String]) -> Result<(), String>;
}

pub struct RealHooks;

impl ActHooks for RealHooks {
    fn touchpad_notify(&self, title: &str, body: &str) {
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "Redku", title, body])
            .status();
    }

    fn run_workspace_helper(&self, args: &[String]) -> Result<(), String> {
        let program = hypr_config_dir().join("scripts").join("redku-workspace");
        let output = std::process::Command::new(&program)
            .args(args)
            .output()
            .map_err(|err| err.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(output.status.to_string())
        }
    }
}

pub fn run_act(
    c: &dyn Compositor,
    hooks: &dyn ActHooks,
    args: &[String],
    out: &mut dyn Write,
) -> Result<(), String> {
    let Some(action) = args.first() else {
        return Err("act: missing action id".to_string());
    };
    let rest = &args[1..];
    if !c.alive() {
        return Err(format!("act {action}: no live Hyprland session"));
    }
    match action.as_str() {
        proto::ACTION_WINDOW_FOCUS => {
            let id = arg(rest, 0, "window id")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.focus({{ window = {} }})",
                    lua_str(&format!("address:{id}"))
                ),
            )
        }
        proto::ACTION_WINDOW_CLOSE => {
            let id = arg(rest, 0, "window id")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.window.close({{ window = {} }})",
                    lua_str(&format!("address:{id}"))
                ),
            )
        }
        proto::ACTION_WINDOW_FULLSCREEN => {
            let id = arg(rest, 0, "window id")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.window.fullscreen({{ window = {} }})",
                    lua_str(&format!("address:{id}"))
                ),
            )
        }
        proto::ACTION_WINDOW_FLOAT => {
            let id = arg(rest, 0, "window id")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.window.float({{ action = \"toggle\", window = {} }})",
                    lua_str(&format!("address:{id}"))
                ),
            )
        }
        proto::ACTION_WINDOW_PLACE => place_window(c, rest),
        proto::ACTION_WINDOW_MOVE_TO_WORKSPACE => {
            let id = arg(rest, 0, "window id")?;
            let ws = arg(rest, 1, "workspace id")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.window.move({{ workspace = {}, window = {} }})",
                    lua_str(ws),
                    lua_str(&format!("address:{id}"))
                ),
            )
        }
        proto::ACTION_WINDOW_SUMMON => {
            let title = arg(rest, 0, "window title")?;
            summon(c, title)
        }
        proto::ACTION_APP_FOCUS => {
            let class = arg(rest, 0, "app id")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.focus({{ window = {} }})",
                    lua_str(&format!("class:{class}"))
                ),
            )
        }
        proto::ACTION_WORKSPACE_FOCUS => {
            let ws = arg(rest, 0, "workspace id")?;
            dispatch(
                c,
                &format!("hl.dsp.focus({{ workspace = {} }})", lua_str(ws)),
            )
        }
        proto::ACTION_WORKSPACE_CYCLE => {
            let delta = arg(rest, 0, "delta")?;
            let n: i64 = delta
                .parse()
                .map_err(|_| format!("act {action}: delta must be an integer, got {delta:?}"))?;
            let sel = if n < 0 {
                format!("r-{}", -n)
            } else {
                format!("r+{n}")
            };
            dispatch(
                c,
                &format!("hl.dsp.focus({{ workspace = {} }})", lua_str(&sel)),
            )
        }
        proto::ACTION_WORKSPACE_MOVE_TO_OUTPUT => {
            let ws = arg(rest, 0, "workspace id")?;
            let output = arg(rest, 1, "output name")?;
            dispatch(
                c,
                &format!(
                    "hl.dsp.workspace.move({{ workspace = {}, monitor = {} }})",
                    lua_str(ws),
                    lua_str(output)
                ),
            )
        }
        proto::ACTION_WORKSPACE_TOGGLE_SPECIAL => {
            let name = arg(rest, 0, "special workspace name")?;
            dispatch(
                c,
                &format!("hl.dsp.workspace.toggle_special({})", lua_str(name)),
            )
        }
        proto::ACTION_WINDOW_HIDE => {
            let id = arg(rest, 0, "window id or focused")?;
            if id == "focused" {
                return hooks.run_workspace_helper(&["hide".to_string()]);
            }
            dispatch(c, &format!("hl.dsp.window.move({{ workspace = \"special:{SCRATCH_NAME}\", window = {}, follow = false }})", lua_str(&format!("address:{id}"))))
        }
        proto::ACTION_SESSION_EXIT => dispatch(c, "hl.dsp.exit()"),
        proto::ACTION_OUTPUT_POWER => {
            let state = arg(rest, 0, "on|off")?;
            if state != "on" && state != "off" {
                return Err(format!(
                    "act {action}: state must be on or off, got {state:?}"
                ));
            }
            let mut expr = format!("hl.dsp.dpms({{ action = {}", lua_str(state));
            if rest.len() > 1 && !rest[1].is_empty() {
                expr.push_str(&format!(", monitor = {}", lua_str(&rest[1])));
            }
            expr.push_str(" })");
            dispatch(c, &expr)
        }
        proto::ACTION_KEYBOARD_CYCLE_LAYOUT => {
            c.ctl(&[
                "switchxkblayout".to_string(),
                "all".to_string(),
                "next".to_string(),
            ])?;
            Ok(())
        }
        proto::ACTION_SUBMAP_ENTER => {
            let name = arg(rest, 0, "submap name")?;
            dispatch(c, &format!("hl.dsp.submap({})", lua_str(name)))
        }
        proto::ACTION_SUBMAP_RESET => dispatch(c, "hl.dsp.submap(\"reset\")"),
        proto::ACTION_CONFIG_RELOAD => {
            if rest.first().map(String::as_str) == Some("config-only") {
                c.ctl(&["reload".to_string(), "config-only".to_string()])?;
            } else {
                c.ctl(&["reload".to_string()])?;
            }
            Ok(())
        }
        proto::ACTION_CONFIG_AUTORELOAD => {
            let state = arg(rest, 0, "on|off")?;
            let disable = if state == "on" { "false" } else { "true" };
            eval_lua(
                c,
                &format!("hl.config({{ misc = {{ disable_autoreload = {disable} }} }})"),
            )
        }
        proto::ACTION_CURSOR_SET => {
            let theme = arg(rest, 0, "cursor theme")?;
            let size = arg(rest, 1, "cursor size")?;
            c.ctl(&["setcursor".to_string(), theme.to_string(), size.to_string()])?;
            Ok(())
        }
        proto::ACTION_CURSOR_REASSERT => {
            let store = load_store(&desktop_store_path());
            c.ctl(&[
                "setcursor".to_string(),
                store.cursor.theme.clone(),
                store.cursor.size.to_string(),
            ])?;
            Ok(())
        }
        proto::ACTION_CURSOR_VISIBILITY => {
            let state = arg(rest, 0, "hidden|visible")?;
            if state != "hidden" && state != "visible" {
                return Err(format!(
                    "act {action}: state must be hidden or visible, got {state:?}"
                ));
            }
            let previous = cursor_visibility(c)?;
            writeln!(out, "{previous}").map_err(|err| err.to_string())?;
            let invisible = state == "hidden";
            eval_lua(
                c,
                &format!("hl.config({{ cursor = {{ invisible = {invisible} }} }})"),
            )
        }
        proto::ACTION_SCREEN_SHADER => {
            let name = rest
                .first()
                .map(|value| value.trim().to_string())
                .unwrap_or_default();
            eval_lua(
                c,
                &format!(
                    "hl.config({{ decoration = {{ screen_shader = {} }} }})",
                    lua_str(&shader_path(&name))
                ),
            )
        }
        proto::ACTION_FOCUS_FOLLOWS_MOUSE => {
            let mode = arg(rest, 0, "follow mode")?;
            let n: i64 = mode
                .parse()
                .map_err(|_| format!("act {action}: mode must be 0..3, got {mode:?}"))?;
            let previous = follow_mouse_mode();
            if !previous.is_empty() {
                writeln!(out, "{previous}").map_err(|err| err.to_string())?;
            }
            eval_lua(
                c,
                &format!("hl.config({{ input = {{ follow_mouse = {n} }} }})"),
            )
        }
        proto::ACTION_WORKSPACE_LAYOUT => {
            let ws = arg(rest, 0, "workspace id")?;
            let layout = arg(rest, 1, "layout name")?;
            eval_lua(
                c,
                &format!(
                    "hl.workspace_rule({{ workspace = {}, layout = {} }})",
                    lua_str(ws),
                    lua_str(layout)
                ),
            )
        }
        proto::ACTION_BORDER_COLORS => {
            let active = arg(rest, 0, "active colour")?;
            let inactive = arg(rest, 1, "inactive colour")?;
            if !load_store(&desktop_store_path())
                .appearance
                .border_follows_palette
            {
                return Ok(());
            }
            set_border_colors(c, active, inactive)
        }
        proto::ACTION_GAME_MODE => {
            let state = arg(rest, 0, "on|off")?;
            match state {
                "on" => {
                    let path = hypr_modules_dir().join("game_mode.lua");
                    eval_lua(c, &format!("dofile({})", lua_str(&path.to_string_lossy())))
                }
                "off" => {
                    c.ctl(&["reload".to_string()])?;
                    Ok(())
                }
                _ => Err(format!(
                    "act {action}: state must be on or off, got {state:?}"
                )),
            }
        }
        proto::ACTION_NIGHT_LIGHT_ON => {
            let temp = nightlight_temp(rest);
            nightlight_start(&["hyprsunset", "-t", &temp.to_string()])
        }
        proto::ACTION_NIGHT_LIGHT_OFF => {
            nightlight_stop("hyprsunset");
            Ok(())
        }
        proto::ACTION_INPUT_TOUCHPAD => touchpad(c, hooks, rest, out),
        proto::ACTION_OUTPUT_CYCLE => run_monitor(&["toggle"]),
        proto::ACTION_OUTPUT_ENABLE => {
            let conn = arg(rest, 0, "connector")?;
            let state = arg(rest, 1, "on|off")?;
            match state {
                "on" => eval_lua(
                    c,
                    &format!(
                        "hl.monitor({{ output = {}, disabled = false }})",
                        lua_str(conn)
                    ),
                ),
                "off" => eval_lua(
                    c,
                    &format!(
                        "hl.monitor({{ output = {}, disabled = true }})",
                        lua_str(conn)
                    ),
                ),
                _ => Err(format!(
                    "act {action}: state must be on or off, got {state:?}"
                )),
            }
        }
        _ => Err(format!("act: unknown action {action:?}")),
    }
}

fn arg<'a>(args: &'a [String], index: usize, name: &str) -> Result<&'a str, String> {
    match args.get(index) {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(format!("act: missing {name}")),
    }
}

/// Raises an already-open window to the current workspace and focuses it,
/// matched by exact title (live title first, initial title second). No
/// match errors so the keybind falls through to launching the app.
fn summon(c: &dyn Compositor, title: &str) -> Result<(), String> {
    let raw = c.query(&["clients".to_string()])?;
    #[derive(serde::Deserialize, Default)]
    struct Client {
        #[serde(default)]
        address: String,
        #[serde(default)]
        title: String,
        #[serde(default, rename = "initialTitle")]
        initial_title: String,
    }
    let clients: Vec<Client> = serde_json::from_slice(&raw).map_err(|err| err.to_string())?;
    let mut addr = String::new();
    for client in &clients {
        if client.title == title {
            addr = client.address.clone();
            break;
        }
    }
    if addr.is_empty() {
        for client in &clients {
            if client.initial_title == title {
                addr = client.address.clone();
                break;
            }
        }
    }
    if addr.is_empty() {
        return Err(format!(
            "act {}: no window titled {title:?}",
            proto::ACTION_WINDOW_SUMMON
        ));
    }
    let sel = lua_str(&format!("address:{addr}"));
    if let Ok(raw) = c.query(&["activeworkspace".to_string()]) {
        #[derive(serde::Deserialize, Default)]
        struct WorkspaceId {
            #[serde(default)]
            id: i64,
        }
        if let Ok(ws) = serde_json::from_slice::<WorkspaceId>(&raw) {
            let _ = dispatch(
                c,
                &format!(
                    "hl.dsp.window.move({{ workspace = {}, window = {sel} }})",
                    ws.id
                ),
            );
        }
    }
    let _ = dispatch(c, &format!("hl.dsp.focus({{ window = {sel} }})"));
    Ok(())
}

fn touchpad(
    c: &dyn Compositor,
    hooks: &dyn ActHooks,
    args: &[String],
    out: &mut dyn Write,
) -> Result<(), String> {
    let mode = args
        .first()
        .filter(|value| !value.is_empty())
        .map(String::as_str)
        .unwrap_or("toggle");
    match mode {
        "status" => {
            writeln!(out, "{}", if touchpad_off() { "off" } else { "on" })
                .map_err(|err| err.to_string())?;
            Ok(())
        }
        "on" | "enable" => touchpad_set(c, hooks, true),
        "off" | "disable" => touchpad_set(c, hooks, false),
        "toggle" => {
            if redku_wm::touchpad::touchpad_toggle_is_echo(std::time::SystemTime::now()) {
                return Ok(());
            }
            touchpad_set(c, hooks, touchpad_off())
        }
        "restore" => {
            // The touchpad's own speed is a per-device override the
            // compositor drops on reload: re-push it on every restore,
            // locked or not (the Lua module calls this at start and on
            // every reload).
            if let Ok(names) = touchpad_names(c) {
                let input = load_store(&desktop_store_path()).input;
                let lua = pad_speed_lua(&input, &names);
                if !lua.is_empty() {
                    let _ = eval_lua(c, &lua);
                }
            }
            if !touchpad_off() {
                return Ok(());
            }
            if let Ok(found) = set_pads(c, false) {
                if found && args.len() > 1 && args[1] == "login" {
                    hooks.touchpad_notify(
                        "Touchpad is locked off",
                        "Press the touchpad key (Fn+F10 on most laptops) to turn it back on",
                    );
                }
            }
            Ok(())
        }
        _ => Err(format!(
            "act input.touchpad: mode must be on|off|toggle|status|restore, got {mode:?}"
        )),
    }
}

fn touchpad_set(c: &dyn Compositor, hooks: &dyn ActHooks, enable: bool) -> Result<(), String> {
    let found = set_pads(c, enable)?;
    if !found {
        hooks.touchpad_notify("Touchpad", "No touchpad found");
        return Ok(());
    }
    if enable {
        let _ = std::fs::remove_file(touchpad_state_path());
        hooks.touchpad_notify("Touchpad", "On");
        return Ok(());
    }
    if let Some(parent) = touchpad_state_path().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(touchpad_state_path(), b"");
    hooks.touchpad_notify("Touchpad", "Off");
    Ok(())
}

fn set_pads(c: &dyn Compositor, enable: bool) -> Result<bool, String> {
    let names = touchpad_names(c)?;
    let value = if enable { "true" } else { "false" };
    let mut found = false;
    for name in &names {
        let _ = eval_lua(
            c,
            &format!(
                "hl.device({{ name = {}, enabled = {value} }})",
                lua_str(name)
            ),
        );
        found = true;
    }
    Ok(found)
}

/// Per-touchpad speed lines for `hl.device` eval, empty when the
/// store sets no touchpad speed (the global sensitivity stands).
pub fn pad_speed_lua(input: &crate::config_store::Input, pads: &[String]) -> String {
    let Some(speed) = input.touch_sensitivity else {
        return String::new();
    };
    let mut lua = String::new();
    for name in pads {
        lua.push_str(&format!(
            "hl.device({{ name = {}, sensitivity = {} }})\n",
            lua_str(name),
            crate::config_store::lua_num(speed)
        ));
    }
    lua
}

pub(crate) fn touchpad_names(c: &dyn Compositor) -> Result<Vec<String>, String> {
    let raw = c.query(&["devices".to_string()])?;
    #[derive(serde::Deserialize, Default)]
    struct Devices {
        #[serde(default)]
        mice: Vec<Mouse>,
    }
    #[derive(serde::Deserialize, Default)]
    struct Mouse {
        #[serde(default)]
        name: String,
    }
    let devices: Devices = serde_json::from_slice(&raw).map_err(|err| err.to_string())?;
    Ok(devices
        .mice
        .into_iter()
        .map(|mouse| mouse.name)
        .filter(|name| name.to_lowercase().contains("touchpad"))
        .collect())
}

fn touchpad_off() -> bool {
    touchpad_state_path().exists()
}

fn touchpad_state_path() -> PathBuf {
    let dir = std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(&std::env::var("HOME").unwrap_or_default())
                .join(".local")
                .join("state")
        });
    dir.join("redku").join("touchpad.disabled")
}

/// Eval, not keyword: a reload re-runs decoration.lua and would revert.
fn set_border_colors(c: &dyn Compositor, active: &str, inactive: &str) -> Result<(), String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(rgb) = hypr_rgb(active) {
        parts.push(format!("[\"col.active_border\"]={}", lua_str(&rgb)));
    }
    if let Some(rgb) = hypr_rgb(inactive) {
        parts.push(format!("[\"col.inactive_border\"]={}", lua_str(&rgb)));
    }
    if parts.is_empty() {
        return Err(format!(
            "act {}: no usable colour in {active:?}/{inactive:?}",
            proto::ACTION_BORDER_COLORS
        ));
    }
    eval_lua(
        c,
        &format!("hl.config({{general={{{}}}}})", parts.join(",")),
    )
}

fn hypr_rgb(hex: &str) -> Option<String> {
    let h = hex.trim().strip_prefix('#').unwrap_or_else(|| hex.trim());
    if h.len() != 6 {
        return None;
    }
    Some(format!("rgb({h})"))
}

/// A shader NAME, not a path; empty clears.
fn shader_path(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() {
        return String::new();
    }
    Path::new(&home)
        .join(".config")
        .join("hypr")
        .join("shaders")
        .join(format!("{name}.glsl"))
        .to_string_lossy()
        .into_owned()
}

/// The store-configured follow_mouse mode, which is what the launcher
/// hands back on close (the durable truth, not a stuck live value).
fn follow_mouse_mode() -> String {
    load_store(&desktop_store_path())
        .input
        .follow_mouse
        .to_string()
}

fn cursor_visibility(c: &dyn Compositor) -> Result<String, String> {
    let out = c.ctl(&[
        "getoption".to_string(),
        "cursor:invisible".to_string(),
        "-j".to_string(),
    ])?;
    #[derive(serde::Deserialize, Default)]
    struct OptionValue {
        #[serde(default, rename = "bool")]
        bool_value: bool,
        #[serde(default)]
        int: i64,
    }
    let option: OptionValue =
        serde_json::from_slice(&out).map_err(|err| format!("read cursor visibility: {err}"))?;
    if option.bool_value || option.int != 0 {
        Ok("hidden".to_string())
    } else {
        Ok("visible".to_string())
    }
}

/// Output-local rectangle → global logical: the target output's origin
/// is the only conversion (never re-apply its scale).
fn place_window(c: &dyn Compositor, args: &[String]) -> Result<(), String> {
    let (id, x, y, width, height, output) = window_placement_args(args)?;
    let monitors = read_monitors(c)
        .map_err(|err| format!("act {}: read outputs: {err}", proto::ACTION_WINDOW_PLACE))?;
    let Some(target) = monitors.iter().find(|m| m.name == output) else {
        return Err(format!(
            "act {}: output {output:?} does not exist",
            proto::ACTION_WINDOW_PLACE
        ));
    };
    if target.scale <= 0.0 {
        return Err(format!(
            "act {}: output {output:?} reported invalid scale {}",
            proto::ACTION_WINDOW_PLACE,
            config_store::lua_num(target.scale)
        ));
    }
    let target_x = target.x;
    let target_y = target.y;
    let raw = c
        .query(&["clients".to_string()])
        .map_err(|err| format!("act {}: read windows: {err}", proto::ACTION_WINDOW_PLACE))?;
    #[derive(serde::Deserialize, Default)]
    struct Client {
        #[serde(default)]
        address: String,
        #[serde(default)]
        floating: bool,
    }
    let clients: Vec<Client> = serde_json::from_slice(&raw)
        .map_err(|err| format!("act {}: decode windows: {err}", proto::ACTION_WINDOW_PLACE))?;
    let Some(client) = clients.iter().find(|client| client.address == id) else {
        return Err(format!(
            "act {}: window id {id:?} does not exist",
            proto::ACTION_WINDOW_PLACE
        ));
    };
    let sel = lua_str(&format!("address:{id}"));
    if !client.floating {
        dispatch(
            c,
            &format!("hl.dsp.window.float({{ action = \"toggle\", window = {sel} }})"),
        )
        .map_err(|err| {
            format!(
                "act {}: make window {id:?} floating: {err}",
                proto::ACTION_WINDOW_PLACE
            )
        })?;
    }
    dispatch(
        c,
        &format!(
            "hl.dsp.window.move({{ monitor = {}, window = {sel} }})",
            lua_str(&output)
        ),
    )
    .map_err(|err| {
        format!(
            "act {}: move window {id:?} to output {output:?}: {err}",
            proto::ACTION_WINDOW_PLACE
        )
    })?;
    dispatch(
        c,
        &format!(
            "hl.dsp.window.resize({{ x = {width}, y = {height}, exact = true, window = {sel} }})"
        ),
    )
    .map_err(|err| {
        format!(
            "act {}: resize window {id:?}: {err}",
            proto::ACTION_WINDOW_PLACE
        )
    })?;
    dispatch(
        c,
        &format!(
            "hl.dsp.window.move({{ x = {}, y = {}, window = {sel} }})",
            target_x + x,
            target_y + y
        ),
    )
    .map_err(|err| {
        format!(
            "act {}: position window {id:?}: {err}",
            proto::ACTION_WINDOW_PLACE
        )
    })?;
    Ok(())
}

fn window_placement_args(args: &[String]) -> Result<(String, i64, i64, i64, i64, String), String> {
    let id = arg(args, 0, "window id")?.to_string();
    let mut values = [0i64; 4];
    for (index, name) in ["x", "y", "width", "height"].iter().enumerate() {
        let raw = arg(args, index + 1, name)?;
        values[index] = raw.parse().map_err(|_| {
            format!(
                "act {}: {name} must be an integer, got {raw:?}",
                proto::ACTION_WINDOW_PLACE
            )
        })?;
    }
    let [x, y, width, height] = values;
    if width <= 0 || height <= 0 {
        return Err(format!(
            "act {}: width and height must be positive, got {width}x{height}",
            proto::ACTION_WINDOW_PLACE
        ));
    }
    let output = arg(args, 5, "output name")?.to_string();
    Ok((id, x, y, width, height, output))
}

/// Colour temperature, defaulting to 4000 K and clamping to the range
/// the gamma client accepts.
fn nightlight_temp(args: &[String]) -> i64 {
    let mut temp: i64 = 4000;
    if let Some(raw) = args.first() {
        if let Ok(value) = raw.trim().parse::<i64>() {
            temp = value;
        }
    }
    temp.clamp(1000, 25000)
}

fn nightlight_start(argv: &[&str]) -> Result<(), String> {
    nightlight_stop(argv[0]);
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .map_err(|err| err.to_string())?;
    let mut command = std::process::Command::new(argv[0]);
    command
        .args(&argv[1..])
        .stdin(std::process::Stdio::from(
            std::fs::File::open("/dev/null").map_err(|err| err.to_string())?,
        ))
        .stdout(std::process::Stdio::from(
            null.try_clone().map_err(|err| err.to_string())?,
        ))
        .stderr(std::process::Stdio::from(null));
    // SAFETY: setsid in the forked child before exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            extern "C" {
                fn setsid() -> i32;
            }
            setsid();
            Ok(())
        });
    }
    let child = command.spawn().map_err(|err| err.to_string())?;
    // Detach: the backend outlives this short-lived invocation and holds
    // the gamma until killed; init reaps it (Go's Process.Release).
    std::mem::forget(child);
    Ok(())
}

/// Signals every process of this uid whose comm is `name`.
fn nightlight_stop(name: &str) {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if comm.trim() == name {
            // SAFETY: pid from /proc, SIGTERM to a same-uid process.
            unsafe {
                extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                kill(pid, 15);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{env_lock, FakeCompositor, TempDir};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeHooks {
        notifications: Mutex<Vec<(String, String)>>,
        helper_calls: Mutex<Vec<Vec<String>>>,
    }

    impl ActHooks for FakeHooks {
        fn touchpad_notify(&self, title: &str, body: &str) {
            self.notifications
                .lock()
                .unwrap()
                .push((title.to_string(), body.to_string()));
        }
        fn run_workspace_helper(&self, args: &[String]) -> Result<(), String> {
            self.helper_calls.lock().unwrap().push(args.to_vec());
            Ok(())
        }
    }

    fn act(fake: &FakeCompositor, hooks: &FakeHooks, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = Vec::new();
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_act(fake, hooks, &owned, &mut out)?;
        Ok(out)
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    // Mirrors TestActEmitsLuaDialect's golden table (subset by risk).
    #[test]
    fn act_emits_lua_dialect() {
        let fake = FakeCompositor::new(true);
        fake.on_ctl(
            &[
                "dispatch",
                "hl.dsp.focus({ window = \"address:0xdeadbeef\" })",
            ],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        act(&fake, &hooks, &["window.focus", "0xdeadbeef"]).unwrap();
        assert_eq!(
            fake.ctl_calls(),
            vec![strings(&[
                "dispatch",
                "hl.dsp.focus({ window = \"address:0xdeadbeef\" })"
            ])]
        );
    }

    #[test]
    fn act_golden_argv_table() {
        let cases: Vec<(Vec<&str>, Vec<&str>)> = vec![
            (
                vec!["window.close", "0x1"],
                vec![
                    "dispatch",
                    "hl.dsp.window.close({ window = \"address:0x1\" })",
                ],
            ),
            (
                vec!["window.float", "0x1"],
                vec![
                    "dispatch",
                    "hl.dsp.window.float({ action = \"toggle\", window = \"address:0x1\" })",
                ],
            ),
            (
                vec!["app.focus", "org.quickshell"],
                vec![
                    "dispatch",
                    "hl.dsp.focus({ window = \"class:org.quickshell\" })",
                ],
            ),
            (
                vec!["workspace.cycle", "-2"],
                vec!["dispatch", "hl.dsp.focus({ workspace = \"r-2\" })"],
            ),
            (
                vec!["workspace.cycle", "3"],
                vec!["dispatch", "hl.dsp.focus({ workspace = \"r+3\" })"],
            ),
            (vec!["session.exit"], vec!["dispatch", "hl.dsp.exit()"]),
            (
                vec!["output.power", "off", "eDP-2"],
                vec![
                    "dispatch",
                    "hl.dsp.dpms({ action = \"off\", monitor = \"eDP-2\" })",
                ],
            ),
            (
                vec!["output.power", "on"],
                vec!["dispatch", "hl.dsp.dpms({ action = \"on\" })"],
            ),
            (
                vec!["config.autoreload", "off"],
                vec![
                    "eval",
                    "hl.config({ misc = { disable_autoreload = true } })",
                ],
            ),
            (
                vec!["config.autoreload", "on"],
                vec![
                    "eval",
                    "hl.config({ misc = { disable_autoreload = false } })",
                ],
            ),
            (
                vec!["cursor.set", "Bibata", "24"],
                vec!["setcursor", "Bibata", "24"],
            ),
            (
                vec!["keyboard.cycleLayout"],
                vec!["switchxkblayout", "all", "next"],
            ),
            (
                vec!["config.reload", "config-only"],
                vec!["reload", "config-only"],
            ),
            (vec!["config.reload"], vec!["reload"]),
            (
                vec!["submap.enter", "resize"],
                vec!["dispatch", "hl.dsp.submap(\"resize\")"],
            ),
            (
                vec!["submap.reset"],
                vec!["dispatch", "hl.dsp.submap(\"reset\")"],
            ),
            (
                vec!["output.enable", "DP-1", "on"],
                vec![
                    "eval",
                    "hl.monitor({ output = \"DP-1\", disabled = false })",
                ],
            ),
            (
                vec!["output.enable", "DP-1", "off"],
                vec!["eval", "hl.monitor({ output = \"DP-1\", disabled = true })"],
            ),
            (
                vec!["workspace.moveToOutput", "2", "DP-1"],
                vec![
                    "dispatch",
                    "hl.dsp.workspace.move({ workspace = \"2\", monitor = \"DP-1\" })",
                ],
            ),
        ];
        for (argv, expected) in cases {
            let fake = FakeCompositor::new(true);
            fake.on_ctl(&expected, b"ok\n");
            let hooks = FakeHooks::default();
            act(&fake, &hooks, &argv).unwrap_or_else(|err| panic!("{argv:?}: {err}"));
            assert_eq!(fake.ctl_calls(), vec![strings(&expected)], "{argv:?}");
        }
    }

    #[test]
    fn act_rejects_missing_args_and_unknown_without_dispatch() {
        for argv in [
            vec!["window.focus"],
            vec!["window.moveToWorkspace", "0x1"],
            vec!["cursor.set", "only-theme"],
            vec!["window.place", "0x1", "1"],
            vec!["output.power", "sideways"],
            vec!["gameMode"],
            vec!["decoration.gameMode", "sideways"],
        ] {
            let fake = FakeCompositor::new(true);
            let hooks = FakeHooks::default();
            assert!(act(&fake, &hooks, &argv).is_err(), "{argv:?}");
            assert!(
                fake.ctl_calls().is_empty(),
                "{argv:?} reached the compositor"
            );
        }
        let fake = FakeCompositor::new(true);
        let hooks = FakeHooks::default();
        let err = act(&fake, &hooks, &["bogus.action"]).unwrap_err();
        assert!(err.contains("unknown action"), "{err}");
        // No live session: fail fast, nothing dispatched.
        let dead = FakeCompositor::new(false);
        assert!(act(&dead, &hooks, &["window.focus", "0x1"]).is_err());
        assert!(dead.ctl_calls().is_empty());
    }

    #[test]
    fn act_output_power_is_idempotent_literal() {
        let fake = FakeCompositor::new(true);
        fake.on_ctl(&["dispatch", "hl.dsp.dpms({ action = \"on\" })"], b"ok\n");
        let hooks = FakeHooks::default();
        act(&fake, &hooks, &["output.power", "on"]).unwrap();
        act(&fake, &hooks, &["output.power", "on"]).unwrap();
        assert_eq!(fake.ctl_calls().len(), 2, "never a toggle");
    }

    #[test]
    fn act_output_enable_carries_no_layout_fields() {
        let fake = FakeCompositor::new(true);
        fake.on_ctl(
            &[
                "eval",
                "hl.monitor({ output = \"DP-1\", disabled = false })",
            ],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        act(&fake, &hooks, &["output.enable", "DP-1", "on"]).unwrap();
        let sent = fake.ctl_calls()[0][1].clone();
        for forbidden in ["mode", "position", "scale"] {
            assert!(
                !sent.contains(forbidden),
                "{sent} must not carry {forbidden}"
            );
        }
    }

    #[test]
    fn summon_raises_by_title_preferring_live() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["clients"],
            br#"[{"address":"0xold","title":"Other","initialTitle":"Target"},{"address":"0xlive","title":"Target","initialTitle":"SomethingElse"}]"#,
        );
        fake.on_query(&["activeworkspace"], br#"{"id":5}"#);
        fake.on_ctl(
            &[
                "dispatch",
                "hl.dsp.window.move({ workspace = 5, window = \"address:0xlive\" })",
            ],
            b"ok\n",
        );
        fake.on_ctl(
            &["dispatch", "hl.dsp.focus({ window = \"address:0xlive\" })"],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        act(&fake, &hooks, &["window.summon", "Target"]).unwrap();
        assert_eq!(
            fake.ctl_calls(),
            vec![
                strings(&[
                    "dispatch",
                    "hl.dsp.window.move({ workspace = 5, window = \"address:0xlive\" })"
                ]),
                strings(&["dispatch", "hl.dsp.focus({ window = \"address:0xlive\" })"]),
            ]
        );
        // Absent title: error, zero dispatch.
        let fake2 = FakeCompositor::new(true);
        fake2.on_query(
            &["clients"],
            br#"[{"address":"0x1","title":"Nope","initialTitle":""}]"#,
        );
        assert!(act(&fake2, &hooks, &["window.summon", "Target"]).is_err());
        assert!(fake2.ctl_calls().is_empty());
    }

    #[test]
    fn nightlight_temp_clamps() {
        assert_eq!(nightlight_temp(&[]), 4000);
        assert_eq!(nightlight_temp(&["".into()]), 4000);
        assert_eq!(nightlight_temp(&["junk".into()]), 4000);
        assert_eq!(nightlight_temp(&["500".into()]), 1000);
        assert_eq!(nightlight_temp(&["99999".into()]), 25000);
        assert_eq!(nightlight_temp(&["2700".into()]), 2700);
    }

    #[test]
    fn window_hide_routes_focused_to_helper() {
        let fake = FakeCompositor::new(true);
        fake.on_ctl(&["dispatch", "hl.dsp.window.move({ workspace = \"special:scratch\", window = \"address:0x9\", follow = false })"], b"ok\n");
        let hooks = FakeHooks::default();
        act(&fake, &hooks, &["window.hide", "0x9"]).unwrap();
        act(&fake, &hooks, &["window.hide", "focused"]).unwrap();
        assert_eq!(
            hooks.helper_calls.lock().unwrap().clone(),
            vec![vec!["hide".to_string()]]
        );
        assert!(act(&fake, &hooks, &["window.hide"]).is_err());
    }

    #[test]
    fn touchpad_flips_pads_and_tracks_state() {
        let _guard = env_lock();
        let dir = TempDir::new("touchpad-act");
        std::env::set_var("XDG_STATE_HOME", dir.path());
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["devices"],
            br#"{"mice":[{"name":"synps/2-touchpad"},{"name":"Logitech USB Mouse"}]}"#,
        );
        fake.on_ctl(
            &[
                "eval",
                "hl.device({ name = \"synps/2-touchpad\", enabled = false })",
            ],
            b"ok\n",
        );
        fake.on_ctl(
            &[
                "eval",
                "hl.device({ name = \"synps/2-touchpad\", enabled = true })",
            ],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        let flag = dir.path().join("redku/touchpad.disabled");

        act(&fake, &hooks, &["input.touchpad", "off"]).unwrap();
        assert!(flag.exists(), "off must write the flag file");
        let out = act(&fake, &hooks, &["input.touchpad", "status"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "off");

        act(&fake, &hooks, &["input.touchpad", "on"]).unwrap();
        assert!(!flag.exists(), "on must remove the flag file");

        // restore with no flag: silent no-op, no eval.
        let before = fake.ctl_calls().len();
        act(&fake, &hooks, &["input.touchpad", "restore"]).unwrap();
        assert_eq!(fake.ctl_calls().len(), before);
        std::env::remove_var("XDG_STATE_HOME");
    }

    #[test]
    fn touchpad_restore_pushes_pad_speed_even_when_not_off() {
        let _guard = env_lock();
        let dir = TempDir::new("touchpad-speed");
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        std::fs::create_dir_all(dir.path().join("redku")).unwrap();
        std::fs::write(
            dir.path().join("redku/desktop.json"),
            br#"{"desktop":{"input":{"touchSensitivity":0.35}}}"#,
        )
        .unwrap();
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["devices"],
            br#"{"mice":[{"name":"synps/2-touchpad"},{"name":"Logitech USB Mouse"}]}"#,
        );
        fake.on_ctl(
            &[
                "eval",
                "hl.device({ name = \"synps/2-touchpad\", sensitivity = 0.35 })\n",
            ],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        // No off flag: the speed push still happens (reload case).
        act(&fake, &hooks, &["input.touchpad", "restore"]).unwrap();
        let calls = fake.ctl_calls();
        assert!(
            calls.iter().any(|call| call.iter().any(|arg| {
                arg.contains("sensitivity = 0.35") && arg.contains("synps/2-touchpad")
            })),
            "pad speed not pushed: {calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|call| call.iter().any(|arg| arg.contains("Logitech"))),
            "mouse device named in pad speed: {calls:?}"
        );
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn pad_speed_lua_follows_unset_touch_sensitivity() {
        let mut input = crate::config_store::Input::default();
        assert_eq!(pad_speed_lua(&input, &["pad".to_string()]), "");
        input.touch_sensitivity = Some(-0.5);
        assert_eq!(
            pad_speed_lua(&input, &["pad".to_string()]),
            "hl.device({ name = \"pad\", sensitivity = -0.5 })\n"
        );
        assert_eq!(pad_speed_lua(&input, &[]), "");
    }

    #[test]
    fn focus_follows_mouse_reports_store_mode() {
        let _guard = env_lock();
        let dir = TempDir::new("ffm");
        std::fs::create_dir_all(dir.path().join("redku")).unwrap();
        std::fs::write(
            dir.path().join("redku/desktop.json"),
            br#"{"desktop":{"input":{"followMouse":2}}}"#,
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        let fake = FakeCompositor::new(true);
        fake.on_ctl(&["getoption", "input:follow_mouse", "-j"], br#"{"int":0}"#);
        fake.on_ctl(
            &["eval", "hl.config({ input = { follow_mouse = 0 } })"],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        let out = act(&fake, &hooks, &["input.focusFollowsMouse", "0"]).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out).trim(),
            "2",
            "store wins over live"
        );
        assert_eq!(
            fake.ctl_calls(),
            vec![strings(&[
                "eval",
                "hl.config({ input = { follow_mouse = 0 } })"
            ])]
        );
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn cursor_visibility_reports_previous() {
        let fake = FakeCompositor::new(true);
        fake.on_ctl(
            &["getoption", "cursor:invisible", "-j"],
            br#"{"bool":true}"#,
        );
        fake.on_ctl(
            &["eval", "hl.config({ cursor = { invisible = false } })"],
            b"ok\n",
        );
        let hooks = FakeHooks::default();
        let out = act(&fake, &hooks, &["cursor.visibility", "visible"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "hidden");
        let fake2 = FakeCompositor::new(true);
        fake2.on_ctl(&["getoption", "cursor:invisible", "-j"], br#"{"int":0}"#);
        fake2.on_ctl(
            &["eval", "hl.config({ cursor = { invisible = true } })"],
            b"ok\n",
        );
        let out = act(&fake2, &hooks, &["cursor.visibility", "hidden"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "visible");
    }

    #[test]
    fn window_place_converts_output_local_only() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["monitors", "all"],
            br#"[{"id":0,"name":"DP-1","width":2560,"height":1440,"scale":1.25,"x":100,"y":50}]"#,
        );
        fake.on_query(&["clients"], br#"[{"address":"0x1","floating":false}]"#);
        for argv in [
            "hl.dsp.window.float({ action = \"toggle\", window = \"address:0x1\" })",
            "hl.dsp.window.move({ monitor = \"DP-1\", window = \"address:0x1\" })",
            "hl.dsp.window.resize({ x = 800, y = 600, exact = true, window = \"address:0x1\" })",
            // 100+1600, 50+180 — origin add only, no scale re-application.
            "hl.dsp.window.move({ x = 1700, y = 230, window = \"address:0x1\" })",
        ] {
            fake.on_ctl(&["dispatch", argv], b"ok\n");
        }
        let hooks = FakeHooks::default();
        act(
            &fake,
            &hooks,
            &["window.place", "0x1", "1600", "180", "800", "600", "DP-1"],
        )
        .unwrap();
        assert_eq!(fake.ctl_calls().len(), 4);
    }

    #[test]
    fn window_place_rejects_zero_scale_before_mutation() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["monitors", "all"],
            br#"[{"id":0,"name":"DP-1","width":2560,"height":1440,"scale":0,"x":0,"y":0}]"#,
        );
        let hooks = FakeHooks::default();
        let err = act(
            &fake,
            &hooks,
            &["window.place", "0x1", "0", "0", "10", "10", "DP-1"],
        )
        .unwrap_err();
        assert!(err.contains("invalid scale"), "{err}");
        assert!(fake.ctl_calls().is_empty());
    }

    #[test]
    fn cursor_reassert_uses_resolved_store_theme() {
        let _guard = env_lock();
        let dir = TempDir::new("cursor-reassert");
        std::fs::create_dir_all(dir.path().join("redku")).unwrap();
        std::fs::write(
            dir.path().join("redku/desktop.json"),
            br#"{"desktop":{"cursor":{"theme":"DYNAMIC","size":18}}}"#,
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        let fake = FakeCompositor::new(true);
        fake.on_ctl(&["setcursor", "Bibata-Material-Redku", "18"], b"ok\n");
        let hooks = FakeHooks::default();
        act(&fake, &hooks, &["cursor.reassert"]).unwrap();
        assert_eq!(
            fake.ctl_calls(),
            vec![strings(&["setcursor", "Bibata-Material-Redku", "18"])]
        );
        std::env::remove_var("XDG_CONFIG_HOME");
    }
}
