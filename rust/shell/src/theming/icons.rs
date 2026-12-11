//! icons.go: resolve desktop icon names to concrete SVG/PNG files by
//! walking the active theme's inheritance chain, without Qt's icon
//! engine. `redku-shell icons` prints the whole index as JSON (no names)
//! or one resolved path per line (with names).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IconIndex {
    pub theme: String,
    pub chain: Vec<String>,
    pub icons: BTreeMap<String, String>,
}

fn better(a: (i32, i64, bool), b: (i32, i64, bool)) -> bool {
    if a.0 != b.0 {
        return a.0 > b.0;
    }
    if a.1 != b.1 {
        return a.1 > b.1;
    }
    a.2 && !b.2
}

type Cand = (String, i32, i64, bool); // (path, tier, size, svg)

pub(crate) fn run_icons(args: &[String]) -> i32 {
    let idx = build_icon_index();
    if args.is_empty() {
        match serde_json::to_string(&idx) {
            Ok(s) => {
                println!("{s}");
                0
            }
            Err(e) => {
                eprintln!("redku-shell: icons: {e}");
                1
            }
        }
    } else {
        for name in args {
            println!("{}", resolve_icon_name(name, &idx));
        }
        0
    }
}

pub(crate) fn resolve_icon_name(name: &str, idx: &IconIndex) -> String {
    if name.is_empty() {
        return String::new();
    }
    if name.starts_with('/') {
        if Path::new(name).exists() {
            return name.to_string();
        }
        return String::new();
    }
    idx.icons.get(name).cloned().unwrap_or_default()
}

pub(crate) fn build_icon_index() -> IconIndex {
    build_index(&current_icon_theme(), &icon_roots(), "/usr/share/pixmaps")
}

pub(crate) fn build_index(theme: &str, roots: &[PathBuf], pixmaps_dir: &str) -> IconIndex {
    let chain = icon_theme_chain(theme, roots);
    let mut icons: BTreeMap<String, String> = BTreeMap::new();
    for t in &chain {
        let mut best: BTreeMap<String, Cand> = BTreeMap::new();
        for root in roots {
            scan_theme_dir(&root.join(t), &mut best);
        }
        for (name, cand) in best {
            icons.entry(name).or_insert(cand.0);
        }
    }
    scan_pixmaps(Path::new(pixmaps_dir), &mut icons);
    IconIndex {
        theme: theme.to_string(),
        chain,
        icons,
    }
}

pub(crate) fn current_icon_theme() -> String {
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let s = s.trim().trim_matches(|c| c == '\'' || c == '"');
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    let s = gtk_icon_theme_name();
    if !s.is_empty() {
        return s;
    }
    "hicolor".to_string()
}

fn gtk_icon_theme_name() -> String {
    let cfg = match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"),
    };
    let data = match std::fs::read(cfg.join("gtk-3.0").join("settings.ini")) {
        Ok(d) => d,
        Err(_) => return String::new(),
    };
    for line in String::from_utf8_lossy(&data).lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("gtk-icon-theme-name") {
            let rest = rest.trim();
            if let Some(v) = rest.strip_prefix('=') {
                return v.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn icon_roots() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let data_home = match std::env::var("XDG_DATA_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(&home).join(".local").join("share"),
    };
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut roots = vec![data_home.join("icons"), PathBuf::from(&home).join(".icons")];
    for d in data_dirs.split(':') {
        if !d.is_empty() {
            roots.push(PathBuf::from(d).join("icons"));
        }
    }
    roots
}

pub(crate) fn icon_theme_chain(theme: &str, roots: &[PathBuf]) -> Vec<String> {
    fn visit(t: &str, roots: &[PathBuf], seen: &mut HashSet<String>, chain: &mut Vec<String>) {
        if t.is_empty() || !seen.insert(t.to_string()) {
            return;
        }
        chain.push(t.to_string());
        for parent in theme_inherits(t, roots) {
            visit(&parent, roots, seen, chain);
        }
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    visit(theme, roots, &mut seen, &mut chain);
    if !seen.contains("hicolor") {
        chain.push("hicolor".to_string());
    }
    chain
}

fn theme_inherits(theme: &str, roots: &[PathBuf]) -> Vec<String> {
    for root in roots {
        if let Ok(data) = std::fs::read(root.join(theme).join("index.theme")) {
            return parse_inherits(&data);
        }
    }
    Vec::new()
}

pub(crate) fn parse_inherits(data: &[u8]) -> Vec<String> {
    let mut section = String::new();
    for raw in String::from_utf8_lossy(data).lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            continue;
        }
        if section != "Icon Theme" {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Inherits") {
            let rest = rest.trim();
            if let Some(v) = rest.strip_prefix('=') {
                return v
                    .split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect();
            }
        }
    }
    Vec::new()
}

fn scan_theme_dir(dir: &Path, best: &mut BTreeMap<String, Cand>) {
    fn walk(
        cur: &Path,
        theme_dir: &Path,
        best: &mut BTreeMap<String, Cand>,
        seen: &mut HashSet<PathBuf>,
    ) {
        let key = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
        if !seen.insert(key) {
            return;
        }
        let entries = match std::fs::read_dir(cur) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let p = entry.path();
            if let Some((cand, iname)) = classify_icon(theme_dir, &p, &name) {
                let cand_better = match best.get(&iname) {
                    Some(prev) => better((cand.1, cand.2, cand.3), (prev.1, prev.2, prev.3)),
                    None => false,
                };
                if !best.contains_key(&iname) || cand_better {
                    best.insert(iname, cand);
                }
                continue;
            }
            let ft = match entry.file_type() {
                Ok(f) => f,
                Err(_) => continue,
            };
            let is_dir = if ft.is_symlink() {
                std::fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false)
            } else {
                ft.is_dir()
            };
            if is_dir {
                walk(&p, theme_dir, best, seen);
            }
        }
    }
    let mut seen = HashSet::new();
    walk(dir, dir, best, &mut seen);
}

fn classify_icon(theme_dir: &Path, p: &Path, base: &str) -> Option<(Cand, String)> {
    let ext = Path::new(base)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if ext != ".svg" && ext != ".png" && ext != ".xpm" {
        return None;
    }
    let name = base
        .strip_suffix(
            Path::new(base)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default()
                .as_str(),
        )
        .unwrap_or(base)
        .to_string();
    let rel = p.strip_prefix(theme_dir).ok()?;
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    let svg = ext == ".svg";
    let mut is_scalable = false;
    let mut is_symbolic = name.ends_with("-symbolic");
    let mut size: i64 = 0;
    if comps.len() > 1 {
        for c in &comps[..comps.len() - 1] {
            match c.as_str() {
                "scalable" => is_scalable = true,
                "symbolic" => is_symbolic = true,
                _ => {}
            }
            let s = parse_size_dir(c);
            if s > size {
                size = s;
            }
        }
    }
    let tier = if is_symbolic {
        1
    } else if is_scalable && svg {
        3
    } else {
        2
    };
    if is_scalable && size == 0 {
        size = 1 << 20;
    }
    Some(((p.to_string_lossy().to_string(), tier, size, svg), name))
}

pub(crate) fn parse_size_dir(name: &str) -> i64 {
    let mut mult: i64 = 1;
    let mut base = name;
    if let Some(i) = name.find('@') {
        let suffix = &name[i + 1..];
        base = &name[..i];
        if let Some(m) = suffix.strip_suffix('x') {
            if let Ok(n) = m.parse::<i64>() {
                if n > 0 {
                    mult = n;
                }
            }
        }
    }
    let end = base
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(base.len());
    if end == 0 {
        return 0;
    }
    match base[..end].parse::<i64>() {
        Ok(n) => n * mult,
        Err(_) => 0,
    }
}

fn scan_pixmaps(dir: &Path, icons: &mut BTreeMap<String, String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let rank = |ext: &str| -> i64 {
        match ext {
            ".svg" => 3,
            ".png" => 2,
            ".xpm" => 1,
            _ => 0,
        }
    };
    let mut best: BTreeMap<String, Cand> = BTreeMap::new();
    for entry in entries.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let ext = Path::new(&name)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        let r = rank(&ext);
        if r == 0 {
            continue;
        }
        let stem = Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let replace = match best.get(&stem) {
            Some(cur) => r > cur.2,
            None => true,
        };
        if replace {
            best.insert(
                stem,
                (
                    entry.path().to_string_lossy().to_string(),
                    0,
                    r,
                    ext == ".svg",
                ),
            );
        }
    }
    for (name, cand) in best {
        icons.entry(name).or_insert(cand.0);
    }
}
