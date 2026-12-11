//! Plugin foreign-API compatibility scan: reads a plugin tree without
//! executing it and compares its requirements with the interfaces the
//! active provider declares. Bounds make a scan that cannot cover the
//! full tree an error instead of a false "compatible". Mirrors
//! `ryoku/wm/compat.go`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_TOTAL_BYTES: u64 = 8 << 20;
const MAX_FILES: usize = 4096;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Compatibility {
    #[serde(rename = "ok")]
    pub ok: bool,
    pub requires: Vec<String>,
    pub reason: String,
}

struct Pattern {
    api: &'static str,
    needles: &'static [&'static [u8]],
}

const PATTERNS: &[Pattern] = &[
    Pattern {
        api: "hyprctl",
        needles: &[b"hyprctl"],
    },
    Pattern {
        api: "hyprland-ipc",
        needles: &[
            b"HYPRLAND_INSTANCE_SIGNATURE",
            b".socket.sock",
            b".socket2.sock",
        ],
    },
    Pattern {
        api: "quickshell-hyprland",
        needles: &[b"Quickshell.Hyprland"],
    },
];

/// Compares the plugin tree at `dir` against the served interfaces.
pub fn compatibility_for(dir: &str, served: &[String]) -> Result<Compatibility, String> {
    let requires = scan_foreign_apis(Path::new(dir))?;
    let available: HashSet<&str> = served.iter().map(String::as_str).collect();
    let missing: Vec<String> = requires
        .iter()
        .filter(|api| !available.contains(api.as_str()))
        .cloned()
        .collect();
    let mut result = Compatibility {
        ok: missing.is_empty(),
        requires,
        reason: String::new(),
    };
    if !missing.is_empty() {
        result.reason = format!(
            "running window manager does not provide: {}",
            missing.join(", ")
        );
    }
    Ok(result)
}

fn resolve(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|err| format!("compat: resolve plugin directory: {err}"))
}

fn path_within(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok()
}

struct Scanner {
    root: PathBuf,
    found: HashSet<String>,
    seen_dirs: HashSet<PathBuf>,
    seen_files: HashSet<PathBuf>,
    total_bytes: u64,
    entry_count: usize,
}

fn scan_foreign_apis(dir: &Path) -> Result<Vec<String>, String> {
    let root = resolve(dir)?;
    let info = std::fs::metadata(&root)
        .map_err(|err| format!("compat: inspect plugin directory: {err}"))?;
    if !info.is_dir() {
        return Err(format!(
            "compat: plugin path is not a directory: {}",
            dir.display()
        ));
    }
    let mut scanner = Scanner {
        root,
        found: HashSet::new(),
        seen_dirs: HashSet::new(),
        seen_files: HashSet::new(),
        total_bytes: 0,
        entry_count: 0,
    };
    scanner.walk(&scanner.root.clone())?;
    let mut requires: Vec<String> = scanner.found.into_iter().collect();
    requires.sort();
    Ok(requires)
}

impl Scanner {
    fn walk(&mut self, current: &Path) -> Result<(), String> {
        let real_dir = std::fs::canonicalize(current)
            .map_err(|err| format!("compat: resolve {}: {err}", current.display()))?;
        if !path_within(&self.root, &real_dir) {
            return Err(format!(
                "compat: symlink escapes plugin directory: {}",
                current.display()
            ));
        }
        if !self.seen_dirs.insert(real_dir.clone()) {
            return Ok(());
        }
        let entries = std::fs::read_dir(&real_dir)
            .map_err(|err| format!("compat: read {}: {err}", real_dir.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|err| format!("compat: read {}: {err}", real_dir.display()))?;
            self.entry_count += 1;
            if self.entry_count > MAX_FILES {
                return Err(format!("compat: plugin has more than {MAX_FILES} entries"));
            }
            let path = entry.path();
            let entry_info = std::fs::symlink_metadata(&path)
                .map_err(|err| format!("compat: inspect {}: {err}", path.display()))?;
            if entry_info.file_type().is_symlink() {
                let target = std::fs::canonicalize(&path)
                    .map_err(|err| format!("compat: resolve {}: {err}", path.display()))?;
                if !path_within(&self.root, &target) {
                    return Err(format!(
                        "compat: symlink escapes plugin directory: {}",
                        path.display()
                    ));
                }
                let target_info = std::fs::metadata(&target)
                    .map_err(|err| format!("compat: inspect {}: {err}", path.display()))?;
                if target_info.is_dir() {
                    self.walk(&target)?;
                    continue;
                }
                if target_info.is_file()
                    && compatibility_source(&entry.file_name().to_string_lossy(), &target_info)
                {
                    self.scan_file(&target, &target_info)?;
                }
                continue;
            }
            if entry_info.is_dir() {
                self.walk(&path)?;
                continue;
            }
            if entry_info.is_file()
                && compatibility_source(&entry.file_name().to_string_lossy(), &entry_info)
            {
                self.scan_file(&path, &entry_info)?;
            }
        }
        Ok(())
    }

    fn scan_file(&mut self, path: &Path, info: &std::fs::Metadata) -> Result<(), String> {
        let real_path = std::fs::canonicalize(path)
            .map_err(|err| format!("compat: resolve {}: {err}", path.display()))?;
        if !self.seen_files.insert(real_path.clone()) {
            return Ok(());
        }
        if info.len() > MAX_FILE_BYTES {
            return Err(format!(
                "compat: source exceeds {MAX_FILE_BYTES} bytes: {}",
                path.display()
            ));
        }
        let content = read_capped(&real_path, MAX_FILE_BYTES + 1)
            .map_err(|err| format!("compat: read {}: {err}", path.display()))?;
        if content.len() as u64 > MAX_FILE_BYTES {
            return Err(format!(
                "compat: source exceeds {MAX_FILE_BYTES} bytes: {}",
                path.display()
            ));
        }
        if self.total_bytes + content.len() as u64 > MAX_TOTAL_BYTES {
            return Err(format!(
                "compat: plugin sources exceed {MAX_TOTAL_BYTES} bytes"
            ));
        }
        self.total_bytes += content.len() as u64;
        for pattern in PATTERNS {
            if self.found.contains(pattern.api) {
                continue;
            }
            for needle in pattern.needles {
                if contains_bytes(&content, needle) {
                    self.found.insert(pattern.api.to_string());
                    break;
                }
            }
        }
        Ok(())
    }
}

fn read_capped(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut out = Vec::new();
    file.by_ref().take(cap).read_to_end(&mut out)?;
    Ok(out)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn compatibility_source(name: &str, info: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let extension = Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "qml" | "js" | "mjs" | "cjs" | "sh" | "py" => true,
        _ => info.mode() & 0o111 != 0,
    }
}

/// Detected foreign APIs by file scan, for tests and callers that only
/// need the requirement list.
pub fn scan_requires(dir: &Path) -> Result<Vec<String>, String> {
    scan_foreign_apis(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> TempDir {
            let path = std::env::temp_dir().join(format!(
                "redku-wm-compat-test-{label}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
        fn write(&self, name: &str, body: &str) -> PathBuf {
            let path = self.0.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, body).unwrap();
            path
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn hyprctl_plugin(dir: &TempDir) {
        dir.write(
            "plugin.qml",
            "exec hyprctl dispatch closewindow\nimport Quickshell.Hyprland\n",
        );
        dir.write(
            "ipc.js",
            "const s = process.env.HYPRLAND_INSTANCE_SIGNATURE;\n",
        );
    }

    #[test]
    fn detects_foreign_apis_sorted() {
        let dir = TempDir::new("detect");
        hyprctl_plugin(&dir);
        let requires = scan_requires(&dir.0).unwrap();
        assert_eq!(
            requires,
            vec!["hyprctl", "hyprland-ipc", "quickshell-hyprland"]
        );
        let result = compatibility_for(dir.0.to_str().unwrap(), &[]).unwrap();
        assert!(!result.ok);
        assert_eq!(
            result.reason,
            "running window manager does not provide: hyprctl, hyprland-ipc, quickshell-hyprland"
        );
    }

    #[test]
    fn served_apis_pass_with_golden_json() {
        let dir = TempDir::new("served");
        dir.write("a.qml", "import Quickshell.Hyprland\n");
        let served = vec!["quickshell-hyprland".to_string()];
        let result = compatibility_for(dir.0.to_str().unwrap(), &served).unwrap();
        assert!(result.ok);
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            r#"{"ok":true,"requires":["quickshell-hyprland"],"reason":""}"#
        );
        let empty_dir = TempDir::new("empty");
        let result = compatibility_for(empty_dir.0.to_str().unwrap(), &[]).unwrap();
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            r#"{"ok":true,"requires":[],"reason":""}"#
        );
    }

    #[test]
    fn scans_executables_and_ignores_other_files() {
        let dir = TempDir::new("kinds");
        let exe = dir.write("tool", "hyprctl dispatch\n");
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir.write("notes.txt", "hyprctl dispatch\n");
        let requires = scan_requires(&dir.0).unwrap();
        assert_eq!(requires, vec!["hyprctl"]);
    }

    #[test]
    fn rejects_symlink_escape() {
        let dir = TempDir::new("escape-in");
        let outside = TempDir::new("escape-out");
        outside.write("evil.qml", "hyprctl\n");
        std::os::unix::fs::symlink(outside.0.join("evil.qml"), dir.0.join("link.qml")).unwrap();
        let err = scan_requires(&dir.0).unwrap_err();
        assert!(err.contains("symlink escapes plugin directory"), "{err}");
    }

    #[test]
    fn follows_internal_symlink_once() {
        let dir = TempDir::new("internal");
        dir.write("real.qml", "hyprctl\n");
        std::os::unix::fs::symlink(dir.0.join("real.qml"), dir.0.join("alias.qml")).unwrap();
        let requires = scan_requires(&dir.0).unwrap();
        assert_eq!(requires, vec!["hyprctl"]);
    }

    #[test]
    fn rejects_oversized_source() {
        let dir = TempDir::new("oversized");
        let path = dir.0.join("big.qml");
        let mut file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        file.flush().unwrap();
        let err = scan_requires(&dir.0).unwrap_err();
        assert!(err.contains("source exceeds"), "{err}");
    }
}
