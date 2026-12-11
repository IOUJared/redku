//! The keybind legend the Hub keybinds page and the Super+K cheatsheet
//! draw: the effective legend the active window-manager provider reports
//! through the seam, grouped into catalogue-order sections. Mirrors
//! `keybinds.go`.

use std::collections::HashMap;
use std::io::Write;

use redku_wm_protocol::BindRow;
use serde::Serialize;

/// One legend row: every `BindRow` field, plus `desc` (the row's label) and
/// `combo` (the shipped default chord) under the names the Hub page and the
/// cheatsheet already read.
#[derive(Debug, Clone, Serialize)]
struct Bind {
    #[serde(flatten)]
    row: BindRow,
    desc: String,
    combo: String,
}

#[derive(Debug, Clone, Serialize)]
struct Category {
    name: String,
    binds: Vec<Bind>,
}

#[derive(Debug, Clone, Serialize)]
struct Legend {
    categories: Vec<Category>,
}

/// Groups the provider's effective legend into sections in the order the
/// rows arrive: a category opens the first time one of its rows appears, and
/// every later row for it lands under that same header. On a provider error
/// there is no honest legend to draw, so the result is the empty set and the
/// Hub shows its empty state.
fn keybinds() -> Legend {
    let mut legend = Legend {
        categories: Vec::new(),
    };
    let rows = match redku_wm::Client::open().binds() {
        Ok(rows) => rows,
        Err(_) => return legend,
    };
    let mut at: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let index = match at.get(&row.category) {
            Some(index) => *index,
            None => {
                let index = legend.categories.len();
                at.insert(row.category.clone(), index);
                legend.categories.push(Category {
                    name: row.category.clone(),
                    binds: Vec::new(),
                });
                index
            }
        };
        legend.categories[index].binds.push(Bind {
            desc: row.label.clone(),
            combo: row.default.clone(),
            row,
        });
    }
    legend
}

pub fn print_keybinds(out: &mut dyn Write) -> Result<(), String> {
    let body = serde_json::to_string(&keybinds()).map_err(|err| err.to_string())?;
    out.write_all(body.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Installs a fake `redku-wm-<name>` on PATH that prints `out` on every
    /// verb, and forces detection to it via `REDKU_WM`. Callers hold
    /// `crate::test_support::env_lock` and restore via the returned guard's
    /// drop order (env is restored by `EnvGuard` below, mirroring
    /// `t.Setenv`).
    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, std::ffi::OsString)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn stub_provider(dir: &crate::test_support::TempDir, name: &str, out: &str) {
        // printf is a shell builtin, so the script needs no tool from PATH;
        // that lets the test hold PATH to just this dir and still emit the
        // stubbed answer. The Go answer carries no single quotes.
        let script = format!("#!/bin/sh\nprintf '%s' '{out}'\n");
        let path = dir.write(&format!("redku-wm-{name}"), script.as_bytes());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn stub_env(dir: &crate::test_support::TempDir, name: &str) -> EnvGuard {
        EnvGuard::set(&[
            ("PATH", dir.path().as_os_str().to_os_string()),
            ("REDKU_WM", std::ffi::OsString::from(name)),
        ])
    }

    fn cat_by_name<'a>(legend: &'a Legend, name: &str) -> Option<&'a Category> {
        legend.categories.iter().find(|c| c.name == name)
    }

    // The rows carry `locked`/`rebindable` explicitly: the real provider
    // always emits them (no omitempty in Go), and the Rust BindRow decode
    // is strict where Go's unmarshal defaulted the omitted fields to false.
    const ROWS: &str = r#"[
  {"id":"window.close","category":"Windows","label":"Close window","keys":["Super","Q"],"default":"SUPER + Q","chord":"SUPER + Q","kind":"wm","rebindable":true,"locked":false},
  {"id":"app.terminal","category":"Apps","label":"Terminal","hint":"Open a terminal","keys":["Super","Enter"],"default":"SUPER + Return","chord":"SUPER + X","kind":"app","rebindable":true,"locked":false},
  {"id":"window.fullscreen","category":"Windows","label":"Fullscreen","keys":["Super","F"],"default":"SUPER + F","chord":"SUPER + F","kind":"wm","rebindable":true,"locked":false,"unhonored":"this action has no provider binding"},
  {"id":"extra.center","category":"Extra","label":"Center column","keys":["Super","C"],"default":"SUPER + C","chord":"SUPER + C","kind":"wm","rebindable":false,"locked":false}
]"#;

    #[test]
    fn groups_rows_in_arrival_order() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("keybinds-stub");
        stub_provider(&dir, "stub", ROWS);
        let _env = stub_env(&dir, "stub");

        let legend = keybinds();

        let names: Vec<&str> = legend.categories.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Windows", "Apps", "Extra"]);

        let win = cat_by_name(&legend, "Windows").expect("Windows category");
        assert_eq!(win.binds.len(), 2);
        assert_eq!(win.binds[0].row.id, "window.close");
        assert_eq!(win.binds[1].row.id, "window.fullscreen");
        // desc mirrors Label, combo mirrors Default.
        assert_eq!(win.binds[0].desc, "Close window");
        assert_eq!(win.binds[0].combo, "SUPER + Q");
        assert_eq!(
            win.binds[1].row.unhonored,
            "this action has no provider binding"
        );

        let apps = cat_by_name(&legend, "Apps").expect("Apps category");
        assert_eq!(apps.binds.len(), 1);
        // combo is the default chord, not the rebound effective chord.
        assert_eq!(apps.binds[0].combo, "SUPER + Return");
        assert_eq!(apps.binds[0].row.chord, "SUPER + X");
        assert_eq!(apps.binds[0].row.hint, "Open a terminal");

        assert_eq!(cat_by_name(&legend, "Extra").unwrap().binds.len(), 1);
    }

    #[test]
    fn json_shape() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("keybinds-shape");
        stub_provider(
            &dir,
            "stub",
            r#"[{"id":"window.close","category":"Windows","label":"Close window","keys":["Super","Q"],"default":"SUPER + Q","chord":"SUPER + Q","kind":"wm","rebindable":true,"locked":false}]"#,
        );
        let _env = stub_env(&dir, "stub");

        let raw = serde_json::to_string(&keybinds()).unwrap();
        let got: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let binds = got["categories"][0]["binds"].as_array().unwrap();
        assert_eq!(binds.len(), 1);
        let bind = binds[0].as_object().unwrap();
        for field in [
            "keys",
            "combo",
            "desc",
            "rebindable",
            "id",
            "kind",
            "locked",
            "default",
            "chord",
            "label",
            "category",
        ] {
            assert!(bind.contains_key(field), "missing {field:?}: {raw}");
        }
    }

    #[test]
    fn empty_on_provider_error() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("keybinds-empty");
        let _env = stub_env(&dir, "missing");

        let legend = keybinds();
        assert!(
            legend.categories.is_empty(),
            "provider error must yield the empty set, not an error"
        );
        // Serialized as [] (the Go empty non-nil slice), never null.
        assert_eq!(
            serde_json::to_string(&legend).unwrap(),
            r#"{"categories":[]}"#
        );
    }

    #[test]
    fn print_keybinds_writes_compact_json_and_newline() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("keybinds-print");
        stub_provider(
            &dir,
            "stub",
            r#"[{"id":"window.close","category":"Windows","label":"Close window","keys":["Super","Q"],"default":"SUPER + Q","chord":"SUPER + Q","kind":"wm","rebindable":true,"locked":false}]"#,
        );
        let _env = stub_env(&dir, "stub");

        let mut out: Vec<u8> = Vec::new();
        print_keybinds(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text:?}");
        let got: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(got["categories"][0]["binds"][0]["desc"], "Close window");
        assert_eq!(got["categories"][0]["binds"][0]["combo"], "SUPER + Q");
    }
}
