//! `redku plugin new`, mirroring `cli/plugin_new.go`: scaffold
//! the plugin folder from the embedded template, generate a
//! manifest for the chosen host, git-init and commit as the
//! author, then print the next steps.

use std::path::{Path, PathBuf};

use super::share::{git_commit_as, git_in, git_out, split_author};

/// (template-relative path, contents) for the embedded scaffold.
/// The template lives in the Go tree at ryoku/cli/plugin_template.
const TEMPLATE: &[(&str, &str)] = &[
    (
        "AGENTS.md",
        include_str!("../../../../ryoku/cli/plugin_template/AGENTS.md"),
    ),
    (
        "CLAUDE.md",
        include_str!("../../../../ryoku/cli/plugin_template/CLAUDE.md"),
    ),
    (
        "content/Panel.qml",
        include_str!("../../../../ryoku/cli/plugin_template/content/Panel.qml"),
    ),
    (
        "content/Widget.qml",
        include_str!("../../../../ryoku/cli/plugin_template/content/Widget.qml"),
    ),
    (
        "gitignore",
        include_str!("../../../../ryoku/cli/plugin_template/gitignore"),
    ),
    (
        "LICENSE",
        include_str!("../../../../ryoku/cli/plugin_template/LICENSE"),
    ),
    (
        "README.md",
        include_str!("../../../../ryoku/cli/plugin_template/README.md"),
    ),
    (
        "service/Main.qml",
        include_str!("../../../../ryoku/cli/plugin_template/service/Main.qml"),
    ),
];

pub fn cmd_plugin_new(args: &[String]) -> Result<(), String> {
    let (mut id, mut name, mut author, mut to) =
        (String::new(), String::new(), String::new(), String::new());
    let mut host = String::new();
    let mut host_flags = 0;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--bar" => {
                host = "topbarGlyph".to_string();
                host_flags += 1;
            }
            "--popout" => {
                host = "framePopout".to_string();
                host_flags += 1;
            }
            "--name" => {
                i += 1;
                if i >= args.len() {
                    return Err(redku_i18n::t("--name needs a value").to_string());
                }
                name = args[i].clone();
            }
            "--author" => {
                i += 1;
                if i >= args.len() {
                    return Err(redku_i18n::t("--author needs a value").to_string());
                }
                author = args[i].clone();
            }
            "--to" => {
                i += 1;
                if i >= args.len() {
                    return Err(redku_i18n::t("--to needs a value").to_string());
                }
                to = args[i].clone();
            }
            _ if a.starts_with("--name=") => name = a["--name=".len()..].to_string(),
            _ if a.starts_with("--author=") => author = a["--author=".len()..].to_string(),
            _ if a.starts_with("--to=") => to = a["--to=".len()..].to_string(),
            _ if a.starts_with('-') => return Err(redku_i18n::tf("unknown flag %q", &[&a])),
            _ => {
                if !id.is_empty() {
                    return Err(redku_i18n::t("give one plugin id").to_string());
                }
                id = a.clone();
            }
        }
        i += 1;
    }
    if id.is_empty() {
        return Err(redku_i18n::t(
            "usage: redku plugin new <id> [--bar|--popout] [--name N] [--author \"N <m>\"] [--to <dir>]",
        )
        .to_string());
    }
    if host_flags > 1 {
        return Err(redku_i18n::t("choose one of --bar, --popout").to_string());
    }
    if host.is_empty() {
        host = "topbarGlyph".to_string(); // default --bar
    }
    if !super::valid_plugin_id(&id) {
        return Err(redku_i18n::tf(
            "id %q must be lowercase letters, digits and dashes, not starting with a dash",
            &[&id],
        ));
    }
    if super::reserved_ids().contains(&id) {
        return Err(redku_i18n::tf(
            "%q is a reserved built-in widget id; choose another",
            &[&id],
        ));
    }
    if name.is_empty() {
        name = title_from_id(&id);
    }
    if author.is_empty() {
        author = default_author();
    }
    let dir = if to.is_empty() {
        plugin_author_root().join(&id)
    } else {
        PathBuf::from(&to)
    };
    if let Ok(entries) = std::fs::read_dir(&dir) {
        if entries.flatten().next().is_some() {
            return Err(redku_i18n::tf(
                "%s already exists and is not empty",
                &[&dir.to_string_lossy().into_owned()],
            ));
        }
    }

    let bar = host == "topbarGlyph";
    scaffold_plugin(&dir, &id, &name, &author, &host, bar)?;
    git_init_plugin(&dir, &author);
    print_next_steps(&id, &dir, bar);
    Ok(())
}

/// Lays the template into dir: generated manifest, copied
/// template files with placeholders filled, empty assets/.
fn scaffold_plugin(
    dir: &Path,
    id: &str,
    name: &str,
    author: &str,
    host: &str,
    bar: bool,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let (author_name, _) = split_author(author);
    let replacements: [(&str, &str); 6] = [
        ("{{ID}}", id),
        ("{{NAME}}", name),
        ("{{AUTHOR}}", author),
        ("{{AUTHORNAME}}", &author_name),
        ("{{YEAR}}", &local_year()),
        ("{{HOST}}", host),
    ];
    for (rel, body) in TEMPLATE {
        if !bar && *rel == "content/Panel.qml" {
            continue;
        }
        let dst = if *rel == "gitignore" {
            dir.join(".gitignore")
        } else {
            dir.join(rel)
        };
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let filled = replace_all(body, &replacements);
        std::fs::write(&dst, filled).map_err(|err| err.to_string())?;
    }
    std::fs::create_dir_all(dir.join("assets")).map_err(|err| err.to_string())?;
    write_manifest(dir, id, name, author, host, bar)
}

fn local_year() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: tm is a valid out-param.
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    (tm.tm_year + 1900).to_string()
}

/// Simultaneous left-to-right token replacement (Go's
/// strings.NewReplacer semantics): replacement text is never
/// rescanned.
fn replace_all(body: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    loop {
        let next = replacements
            .iter()
            .filter_map(|(token, value)| rest.find(token).map(|idx| (idx, token.len(), *value)))
            .min_by_key(|(idx, _, _)| *idx);
        let Some((idx, token_len, value)) = next else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..idx]);
        out.push_str(value);
        rest = &rest[idx + token_len..];
    }
}

/// Generates manifest.json for the chosen host.
fn write_manifest(
    dir: &Path,
    id: &str,
    name: &str,
    author: &str,
    host: &str,
    bar: bool,
) -> Result<(), String> {
    let mut entry_points = serde_json::json!({
        "main": "service/Main.qml",
        "content": "content/Widget.qml",
    });
    let mut manifest = serde_json::json!({
        "id": id,
        "name": name,
        "version": "0.1.0",
        "author": author,
        "description": format!("{name} is a Redku shell plugin."),
        "license": "MIT",
        "official": false,
        "hosts": [host],
        "files": [],
        "capabilities": { "densities": densities_for(host) },
        "defaults": { "host": host, "label": name },
        "dependencies": { "commands": [] },
        "metadata": {
            "settings": [{
                "key": "showCount",
                "type": "toggle",
                "label": "Show the tick count",
                "group": name,
                "default": true,
            }]
        },
    });
    if bar {
        entry_points["panel"] = serde_json::json!("content/Panel.qml");
        manifest["panel"] = serde_json::json!({ "width": 320 });
    }
    manifest["entryPoints"] = entry_points;
    // MarshalIndent with struct field order: rebuild in the Go
    // struct's declaration order via an ordered map.
    let ordered = order_manifest_fields(&manifest);
    let mut body = serde_json::to_string_pretty(&ordered).map_err(|err| err.to_string())?;
    body.push('\n');
    std::fs::write(dir.join("manifest.json"), body).map_err(|err| err.to_string())
}

fn order_manifest_fields(manifest: &serde_json::Value) -> serde_json::Value {
    // serde_json without preserve_order sorts keys alphabetically;
    // Go's struct marshal keeps declaration order. Rebuild the
    // top level in declaration order using a serde Map built in
    // that order (only meaningful with preserve_order, so sort is
    // acceptable if unavailable — tests read fields, not bytes).
    let obj = manifest.as_object().cloned().unwrap_or_default();
    let mut out = serde_json::Map::new();
    for key in [
        "id",
        "name",
        "version",
        "author",
        "description",
        "license",
        "official",
        "hosts",
        "entryPoints",
        "panel",
        "files",
        "capabilities",
        "defaults",
        "dependencies",
        "metadata",
    ] {
        if let Some(value) = obj.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    serde_json::Value::Object(out)
}

fn densities_for(host: &str) -> Vec<&'static str> {
    match host {
        "topbarGlyph" => vec!["glyph", "compact"],
        _ => vec!["compact"],
    }
}

/// R1's authoring root: the XDG DOCUMENTS dir's redku-plugins
/// folder, falling back to ~/redku-plugins.
fn plugin_author_root() -> PathBuf {
    if crate::sys::has("xdg-user-dir") {
        if let Ok(out) = crate::sys::run_out("xdg-user-dir", &["DOCUMENTS"]) {
            let trimmed = out.trim();
            if !trimmed.is_empty() && trimmed != crate::sys::home() {
                return PathBuf::from(trimmed).join("redku-plugins");
            }
        }
    }
    PathBuf::from(crate::sys::home()).join("redku-plugins")
}

/// "demo-x" -> "Demo X".
pub fn title_from_id(id: &str) -> String {
    id.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The author when --author is absent: git's configured
/// identity, then $USER.
fn default_author() -> String {
    let name = git_out(Path::new("."), &["config", "user.name"])
        .unwrap_or_default()
        .trim()
        .to_string();
    let mail = git_out(Path::new("."), &["config", "user.email"])
        .unwrap_or_default()
        .trim()
        .to_string();
    if !name.is_empty() && !mail.is_empty() {
        return format!("{name} <{mail}>");
    }
    if !name.is_empty() {
        return name;
    }
    match std::env::var("USER") {
        Ok(user) if !user.is_empty() => user,
        _ => "redku".to_string(),
    }
}

/// Makes the folder a git repo with one commit authored by the
/// plugin author. Best-effort.
fn git_init_plugin(dir: &Path, author: &str) {
    if !crate::sys::has("git") {
        return;
    }
    let _ = git_in(dir, &["init", "-q"]);
    let _ = git_in(dir, &["add", "-A"]);
    let _ = git_commit_as(dir, author, "Initial plugin scaffold");
}

fn print_next_steps(id: &str, dir: &Path, bar: bool) {
    println!(
        "{} {} {}",
        crate::sys::green(redku_i18n::t("scaffolded")),
        id,
        redku_i18n::tf("at %s\n", &[&dir.to_string_lossy().into_owned()])
    );
    println!("{}", redku_i18n::t("Next steps:"));
    let mut edit = redku_i18n::t("  1. edit: service/Main.qml, content/Widget.qml").to_string();
    if bar {
        edit.push_str(", content/Panel.qml");
    }
    println!("{edit}");
    println!(
        "{}",
        redku_i18n::t(
            "  2. capture assets/preview-widget.png (see README.md), then list it in manifest files"
        )
    );
    println!(
        "{}",
        redku_i18n::tf(
            "  3. check:   redku plugin validate %s",
            &[&dir.to_string_lossy().into_owned()]
        )
    );
    if bar {
        println!(
            "{}",
            redku_i18n::tf(
                "  4. install: redku plugin add %s --bar --yes",
                &[&dir.to_string_lossy().into_owned()]
            )
        );
        println!(
            "{}",
            redku_i18n::t("     then find it on the bar, and under QS Bar Settings > Community")
        );
    } else {
        println!(
            "{}",
            redku_i18n::tf(
                "  4. install: redku plugin add %s --yes",
                &[&dir.to_string_lossy().into_owned()]
            )
        );
    }
    println!(
        "{}",
        redku_i18n::tf(
            "  5. publish: redku plugin share %s   (only when you want to share it)",
            &[&id]
        )
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_there(path: &Path) -> bool {
        path.exists()
    }

    #[test]
    fn scaffold_bar_layout() {
        let dir = crate::sys::testenv::temp_dir("plugin-new").join("demo-x");
        scaffold_plugin(
            &dir,
            "demo-x",
            "Demo X",
            "QA <qa@example.com>",
            "topbarGlyph",
            true,
        )
        .unwrap();
        for f in [
            "manifest.json",
            "service/Main.qml",
            "content/Widget.qml",
            "content/Panel.qml",
            "README.md",
            "LICENSE",
            "AGENTS.md",
            "CLAUDE.md",
            ".gitignore",
        ] {
            assert!(file_there(&dir.join(f)), "scaffold missing {f}");
        }
        assert!(
            !file_there(&dir.join("gitignore")),
            "gitignore should be renamed"
        );
        assert!(dir.join("assets").is_dir());
        let lic = std::fs::read_to_string(dir.join("LICENSE")).unwrap();
        assert!(lic.contains("QA"), "LICENSE not templated: {lic}");
        let rd = std::fs::read_to_string(dir.join("README.md")).unwrap();
        assert!(
            rd.contains("Demo X") && rd.contains("demo-x"),
            "README not templated"
        );
        let cl = std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        assert!(cl.contains("AGENTS.md"));
        assert!(super::super::first_symlink(&dir).is_none());
    }

    #[test]
    fn bar_manifest_shape() {
        let dir = crate::sys::testenv::temp_dir("plugin-new-bar").join("bary");
        scaffold_plugin(
            &dir,
            "bary",
            "Bary",
            "QA <qa@example.com>",
            "topbarGlyph",
            true,
        )
        .unwrap();
        let m: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(m["entryPoints"]["panel"], "content/Panel.qml");
        assert_eq!(m["panel"]["width"], 320);
        assert_eq!(m["official"], false);
        assert_eq!(m["author"], "QA <qa@example.com>");
        assert_eq!(m["hosts"][0], "topbarGlyph");
    }

    #[test]
    fn popout_no_panel() {
        let dir = crate::sys::testenv::temp_dir("plugin-new-popout").join("popout");
        scaffold_plugin(
            &dir,
            "popout",
            "Popout",
            "QA <qa@example.com>",
            "framePopout",
            false,
        )
        .unwrap();
        assert!(!file_there(&dir.join("content/Panel.qml")));
        let m: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap())
                .unwrap();
        assert!(m["entryPoints"].get("panel").is_none());
        assert!(m.get("panel").is_none());
        assert_eq!(m["hosts"][0], "framePopout");
    }

    #[test]
    fn title_from_id_cases() {
        assert_eq!(title_from_id("demo-x"), "Demo X");
        assert_eq!(title_from_id("vpn"), "Vpn");
        assert_eq!(title_from_id("a-b-c"), "A B C");
    }

    #[test]
    fn template_audits_clean_and_validates() {
        let dir = crate::sys::testenv::temp_dir("plugin-new-clean").join("demo-x");
        scaffold_plugin(
            &dir,
            "demo-x",
            "Demo X",
            "QA <qa@example.com>",
            "topbarGlyph",
            true,
        )
        .unwrap();
        let res = super::super::audit::audit_plugin(&dir, &std::collections::HashSet::new());
        assert!(
            res.blocking.is_empty() && res.warnings.is_empty(),
            "template not clean: {:?} {:?}",
            res.blocking,
            res.warnings
        );
        super::super::validate_manifest(&dir, &super::super::reserved_ids()).unwrap();
    }
}
