//! Read-only snapshot of pacman's local database for doctor's package
//! probes. Doctor used to spawn `redku-host pkg installed/version/owner`
//! (each one a fresh process plus a `pacman -Q`/`-Qo` startup) dozens of
//! times per run; one read of `/var/lib/pacman/local` answers the same
//! questions in-process and keeps the exact pacman meanings: installed
//! names and their `%PROVIDES%`, `%REASON%` for installed-as-dependency,
//! and `%FILES%` ownership.
//!
//! The snapshot is invalidated whenever the local database directory's
//! mtime changes and callers also invalidate it explicitly after every
//! package-mutating hook, so post-install checks never read stale state.
//! `Answer::Unavailable` is returned when the database is missing, corrupt
//! or unreadable, so callers fall back to the live host/pacman commands
//! instead of reporting a wrong answer.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub(crate) const DEFAULT_LOCAL_DB: &str = "/var/lib/pacman/local";

/// Result of a database probe: the database answered, or it cannot be
/// trusted and the caller must use its live command fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer<T> {
    Unavailable,
    Value(T),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackageRecord {
    pub name: String,
    pub version: String,
    pub as_dep: bool,
}

struct Loaded {
    packages: HashMap<String, PackageRecord>,
    /// Provide alias -> providing package, only when unambiguous.
    providers: HashMap<String, String>,
    /// Provide aliases offered by more than one distinct package.
    ambiguous_providers: HashSet<String>,
    /// `usr/bin/<entry>` -> owning package names, sorted like pacman's
    /// package cache order.
    bin_owners: BTreeMap<String, Vec<String>>,
    /// (package directory, package name), sorted by directory name.
    dirs: Vec<(PathBuf, String)>,
    owner_cache: HashMap<String, String>,
    root_mtime: Option<SystemTime>,
    /// False when any package's `files` list could not be read/parsed;
    /// ownership then falls back to live pacman rather than guessing.
    files_complete: bool,
}

enum State {
    Unloaded,
    Unavailable(Option<SystemTime>),
    Loaded(Box<Loaded>),
}

pub(crate) struct PacmanDb {
    root: PathBuf,
    state: State,
}

impl Default for PacmanDb {
    fn default() -> Self {
        Self::at(DEFAULT_LOCAL_DB)
    }
}

impl PacmanDb {
    pub(crate) fn at(root: impl Into<PathBuf>) -> Self {
        PacmanDb {
            root: root.into(),
            state: State::Unloaded,
        }
    }

    /// Drops the snapshot after a package-mutating action so the next
    /// probe re-reads the local database.
    pub(crate) fn invalidate(&mut self) {
        self.state = State::Unloaded;
    }

    fn loaded(&mut self) -> Option<&mut Loaded> {
        let fingerprint = root_fingerprint(&self.root);
        match &self.state {
            State::Loaded(loaded) if loaded.root_mtime == fingerprint => {}
            State::Unavailable(seen) if *seen == fingerprint => return None,
            _ => {
                self.state = match load(&self.root, fingerprint) {
                    Some(loaded) => State::Loaded(Box::new(loaded)),
                    None => State::Unavailable(fingerprint),
                };
            }
        }
        match &mut self.state {
            State::Loaded(loaded) => Some(loaded.as_mut()),
            _ => None,
        }
    }

    /// Whether pacman considers `name` installed, by package name or by a
    /// provided name (`pacman -Q name` resolves both).
    pub(crate) fn installed(&mut self, name: &str) -> Answer<bool> {
        let Some(loaded) = self.loaded() else {
            return Answer::Unavailable;
        };
        if loaded.packages.contains_key(name) {
            return Answer::Value(true);
        }
        if loaded.ambiguous_providers.contains(name) {
            return Answer::Unavailable;
        }
        Answer::Value(loaded.providers.contains_key(name))
    }

    /// Matches `redku-host pkg version <name>`: a direct package reports
    /// its bare version, a provided alias reports the providing package's
    /// name and version (`pacman -Q` prints `bash 5.3.20-1` for `sh`).
    pub(crate) fn version(&mut self, name: &str) -> Answer<Option<String>> {
        let Some(loaded) = self.loaded() else {
            return Answer::Unavailable;
        };
        if let Some(record) = loaded.packages.get(name) {
            return Answer::Value(Some(record.version.clone()));
        }
        if loaded.ambiguous_providers.contains(name) {
            return Answer::Unavailable;
        }
        Answer::Value(
            loaded
                .providers
                .get(name)
                .and_then(|provider| loaded.packages.get(provider))
                .map(|record| format!("{} {}", record.name, record.version)),
        )
    }

    /// Whether `name` is installed as a dependency (`pacman -Qdq`).
    pub(crate) fn installed_as_dep(&mut self, name: &str) -> Answer<bool> {
        let Some(loaded) = self.loaded() else {
            return Answer::Unavailable;
        };
        if !loaded.packages.contains_key(name) && loaded.ambiguous_providers.contains(name) {
            return Answer::Unavailable;
        }
        Answer::Value(
            resolve(loaded, name)
                .map(|record| record.as_dep)
                .unwrap_or(false),
        )
    }

    /// The package owning `path`, matching `pacman -Qoq path`: the path is
    /// resolved like pacman's `query_fileowner`/`path_search` (parent
    /// canonicalised, final component literal, relative paths resolved from
    /// the current directory, missing paths kept literal), then compared
    /// exactly against each package's `%FILES%`. A file returns only the
    /// first owner in package-cache order; a directory returns every owner
    /// in package-cache order joined by newlines. An empty string means no
    /// installed package owns the path. Incomplete snapshots return
    /// Unavailable so the caller can ask live pacman.
    pub(crate) fn owner(&mut self, path: &str) -> Answer<String> {
        let Some(query) = owner_query(path) else {
            return Answer::Value(String::new());
        };
        let Some(loaded) = self.loaded() else {
            return Answer::Unavailable;
        };
        if !loaded.files_complete {
            return Answer::Unavailable;
        }
        if query.relative.starts_with("usr/bin/") {
            // Every package's `%FILES%` fed bin_owners, so a miss here is
            // also pacman's answer (no other package can own the path).
            return Answer::Value(owners_answer(
                loaded.bin_owners.get(&query.relative),
                query.directory,
            ));
        }
        if let Some(owner) = loaded.owner_cache.get(&query.relative) {
            return Answer::Value(owner.clone());
        }
        let mut owners: Vec<String> = Vec::new();
        let needle = query.relative.as_bytes();
        for (dir, name) in &loaded.dirs {
            let Ok(data) = std::fs::read(dir.join("files")) else {
                return Answer::Unavailable;
            };
            if file_list_contains(&data, needle) {
                owners.push(name.clone());
                if !query.directory {
                    break;
                }
            }
        }
        let owner = if query.directory {
            owners.join("\n")
        } else {
            owners.first().cloned().unwrap_or_default()
        };
        loaded.owner_cache.insert(query.relative, owner.clone());
        Answer::Value(owner)
    }
}

fn root_fingerprint(root: &Path) -> Option<SystemTime> {
    std::fs::metadata(root).ok().and_then(|m| m.modified().ok())
}

fn resolve<'a>(loaded: &'a Loaded, name: &str) -> Option<&'a PackageRecord> {
    loaded.packages.get(name).or_else(|| {
        loaded
            .providers
            .get(name)
            .and_then(|pkg| loaded.packages.get(pkg))
    })
}

struct OwnerQuery {
    /// Path relative to pacman's root (`/`), already carrying the trailing
    /// `/` pacman appends when the target is a directory.
    relative: String,
    directory: bool,
}

fn owners_answer(owners: Option<&Vec<String>>, directory: bool) -> String {
    match owners {
        None => String::new(),
        Some(owners) if directory => owners.join("\n"),
        Some(owners) => owners.first().cloned().unwrap_or_default(),
    }
}

/// Mirrors pacman's `query_fileowner` path preparation:
/// - trailing slashes are stripped while remembering a directory hint;
/// - lstat decides existence and directory-ness (a final symlink is not
///   followed; a missing path keeps the trailing-slash hint);
/// - a bare missing name is searched in `PATH`;
/// - the parent is canonicalised (`lrealpath`) while the final component
///   stays literal; when the parent cannot be resolved the literal path is
///   kept, and a path that is still relative is outside the root.
fn owner_query(path: &str) -> Option<OwnerQuery> {
    if path.is_empty() {
        return None;
    }
    let bytes = path.as_bytes();
    let mut end = bytes.len();
    let mut trailing_slash = false;
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
        trailing_slash = true;
    }
    let trimmed = &path[..end];
    let mut resolved_input = trimmed.to_string();
    let mut missing = true;
    let mut lstat_is_dir = false;
    if let Ok(metadata) = std::fs::symlink_metadata(trimmed) {
        missing = false;
        lstat_is_dir = metadata.file_type().is_dir();
    } else if !trimmed.contains('/') {
        if let Some((found, is_dir)) = search_path(trimmed) {
            resolved_input = found;
            missing = false;
            lstat_is_dir = is_dir;
        }
    }
    let full_path = match lrealpath(&resolved_input) {
        Some(resolved) => resolved,
        None => resolved_input,
    };
    if !full_path.starts_with('/') {
        return None;
    }
    let is_dir = if missing {
        trailing_slash
    } else {
        lstat_is_dir
    };
    let mut full = full_path;
    if is_dir {
        full.push('/');
    }
    let relative = full.strip_prefix('/')?.to_string();
    Some(OwnerQuery {
        relative,
        directory: is_dir,
    })
}

fn search_path(name: &str) -> Option<(String, bool)> {
    let path = std::env::var_os("PATH")?;
    for dir in path.to_string_lossy().split(':') {
        // An empty PATH component is the current directory, not root.
        let candidate = if dir.is_empty() {
            format!("./{name}")
        } else {
            let dir = dir.trim_end_matches('/');
            format!("{dir}/{name}")
        };
        if let Ok(metadata) = std::fs::symlink_metadata(&candidate) {
            return Some((candidate, metadata.file_type().is_dir()));
        }
    }
    None
}

/// Canonicalises the directory part of `path` and appends its final
/// component literally (pacman's `lrealpath`). `None` means the parent
/// could not be resolved and the caller keeps the literal path.
fn lrealpath(path: &str) -> Option<String> {
    let base = match path.rfind('/') {
        Some(index) => &path[index + 1..],
        None => path,
    };
    if base == "." || base == ".." {
        return std::fs::canonicalize(path)
            .ok()
            .map(|resolved| resolved.to_string_lossy().into_owned());
    }
    let parent = match path.rfind('/') {
        Some(0) => "/",
        Some(index) => &path[..index],
        None => ".",
    };
    let resolved = std::fs::canonicalize(parent).ok()?;
    let resolved = resolved.to_string_lossy();
    if resolved.ends_with('/') {
        Some(format!("{resolved}{base}"))
    } else {
        Some(format!("{resolved}/{base}"))
    }
}

/// True when the local database `files` content lists `relative` exactly
/// under its `%FILES%` section.
fn file_list_contains(data: &[u8], relative: &[u8]) -> bool {
    let mut in_files = false;
    for line in data.split(|&byte| byte == b'\n') {
        if line == b"%FILES%" {
            in_files = true;
            continue;
        }
        if line.starts_with(b"%") && line.ends_with(b"%") && line.len() > 2 {
            in_files = false;
            continue;
        }
        if in_files && line == relative {
            return true;
        }
    }
    false
}

fn parse_files(data: &[u8]) -> Result<Vec<String>, ()> {
    let mut files = Vec::new();
    let mut in_files = false;
    let mut saw_header = false;
    for line in data.split(|&byte| byte == b'\n') {
        if line == b"%FILES%" {
            in_files = true;
            saw_header = true;
            continue;
        }
        if line.starts_with(b"%") && line.ends_with(b"%") && line.len() > 2 {
            in_files = false;
            continue;
        }
        if in_files && !line.is_empty() {
            let text = std::str::from_utf8(line).map_err(|_| ())?;
            files.push(text.to_string());
        }
    }
    if !saw_header && !data.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Err(());
    }
    Ok(files)
}

fn load(root: &Path, root_mtime: Option<SystemTime>) -> Option<Loaded> {
    let mut entries: Vec<_> = std::fs::read_dir(root).ok()?.flatten().collect();
    let mut package_dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.drain(..) {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => package_dirs.push(path),
            Ok(kind) if kind.is_file() => {
                // `ALPM_DB_VERSION` sits beside the package directories.
                if entry.file_name() != "ALPM_DB_VERSION" {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if package_dirs.is_empty() {
        return None;
    }
    package_dirs.sort();

    let mut packages: HashMap<String, PackageRecord> = HashMap::new();
    let mut provide_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut bin_owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut dirs: Vec<(PathBuf, String)> = Vec::new();
    let mut files_complete = true;

    for dir in &package_dirs {
        let desc = std::fs::read(dir.join("desc")).ok()?;
        let (provides, record) = parse_desc(&String::from_utf8_lossy(&desc))?;
        if packages.contains_key(&record.name) {
            return None;
        }
        for provide in provides {
            let providers = provide_map.entry(provide).or_default();
            if !providers.contains(&record.name) {
                providers.push(record.name.clone());
            }
        }
        match std::fs::read(dir.join("files")) {
            Ok(files) => match parse_files(&files) {
                Ok(entries) => {
                    for entry in entries {
                        if entry.starts_with("usr/bin/") {
                            let owners = bin_owners.entry(entry).or_default();
                            if !owners.contains(&record.name) {
                                owners.push(record.name.clone());
                            }
                        }
                    }
                }
                Err(()) => files_complete = false,
            },
            Err(_) => files_complete = false,
        }
        dirs.push((dir.clone(), record.name.clone()));
        packages.insert(record.name.clone(), record);
    }
    if packages.is_empty() {
        return None;
    }
    let mut providers: HashMap<String, String> = HashMap::new();
    let mut ambiguous_providers: HashSet<String> = HashSet::new();
    for (provide, mut packages_for) in provide_map {
        packages_for.sort();
        packages_for.dedup();
        if let Some(first) = packages_for.first() {
            if packages_for.len() == 1 {
                providers.insert(provide, first.clone());
            } else {
                ambiguous_providers.insert(provide);
            }
        }
    }
    for owners in bin_owners.values_mut() {
        owners.sort();
        owners.dedup();
    }
    dirs.sort_by(|(_, left), (_, right)| left.cmp(right));
    Some(Loaded {
        packages,
        providers,
        ambiguous_providers,
        bin_owners,
        dirs,
        owner_cache: HashMap::new(),
        root_mtime,
        files_complete,
    })
}

fn parse_desc(text: &str) -> Option<(Vec<String>, PackageRecord)> {
    let mut name = String::new();
    let mut version = String::new();
    let mut as_dep = false;
    let mut provides: Vec<String> = Vec::new();
    let mut section = "";
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('%') && trimmed.ends_with('%') && trimmed.len() > 2 {
            section = trimmed;
            continue;
        }
        match section {
            "%NAME%" => name = trimmed.to_string(),
            "%VERSION%" => version = trimmed.to_string(),
            "%REASON%" => as_dep = trimmed == "1",
            "%PROVIDES%" => {
                let provide = trimmed.split('=').next().unwrap_or("").trim();
                if !provide.is_empty() {
                    provides.push(provide.to_string());
                }
            }
            _ => {}
        }
    }
    if name.is_empty() || version.is_empty() {
        return None;
    }
    Some((
        provides,
        PackageRecord {
            name,
            version,
            as_dep,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_package(root: &Path, dir: &str, desc: &str, files: &str) {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("desc"), desc).unwrap();
        std::fs::write(path.join("files"), files).unwrap();
    }

    fn fixture(label: &str) -> PathBuf {
        let root = crate::sys::testenv::temp_dir(label);
        add_package(
            &root,
            "bash-5.3.20-1",
            "%NAME%\nbash\n\n%VERSION%\n5.3.20-1\n\n%REASON%\n1\n\n%PROVIDES%\nsh\n",
            "%FILES%\nusr/\nusr/bin/\nusr/bin/bash\nusr/bin/sh\n",
        );
        add_package(
            &root,
            "redku-desktop-0.1.0-1",
            "%NAME%\nredku-desktop\n\n%VERSION%\n0.1.0-1\n\n%REASON%\n0\n",
            "%FILES%\nusr/bin/redku-shell\nusr/share/polkit-1/rules.d/50-redku.rules\n",
        );
        root
    }

    #[test]
    fn installed_matches_names_and_provides() {
        let root = fixture("pacman-db-installed");
        let mut db = PacmanDb::at(&root);
        assert_eq!(db.installed("bash"), Answer::Value(true));
        assert_eq!(db.installed("sh"), Answer::Value(true));
        assert_eq!(db.installed("redku-desktop"), Answer::Value(true));
        assert_eq!(db.installed("limine"), Answer::Value(false));
    }

    #[test]
    fn version_keeps_the_provider_name_prefix_and_dependency_reason_matches_pacman() {
        let root = fixture("pacman-db-version");
        let mut db = PacmanDb::at(&root);
        assert_eq!(
            db.version("bash"),
            Answer::Value(Some("5.3.20-1".to_string()))
        );
        // `pacman -Q sh` prints "bash 5.3.20-1"; `redku-host pkg version sh`
        // strips only an exact "<name> " prefix, so the provider name stays.
        assert_eq!(
            db.version("sh"),
            Answer::Value(Some("bash 5.3.20-1".to_string()))
        );
        assert_eq!(
            db.version("redku-desktop"),
            Answer::Value(Some("0.1.0-1".to_string()))
        );
        assert_eq!(db.version("limine"), Answer::Value(None));
        assert_eq!(db.installed_as_dep("bash"), Answer::Value(true));
        assert_eq!(db.installed_as_dep("sh"), Answer::Value(true));
        assert_eq!(db.installed_as_dep("redku-desktop"), Answer::Value(false));
        assert_eq!(db.installed_as_dep("limine"), Answer::Value(false));
    }

    #[test]
    fn ambiguous_providers_fall_back_instead_of_guessing() {
        let root = crate::sys::testenv::temp_dir("pacman-db-ambiguous");
        add_package(
            &root,
            "a-1-1",
            "%NAME%\na\n\n%VERSION%\n1-1\n\n%PROVIDES%\nshared\n",
            "%FILES%\n",
        );
        add_package(
            &root,
            "b-1-1",
            "%NAME%\nb\n\n%VERSION%\n2-1\n\n%PROVIDES%\nshared\n",
            "%FILES%\n",
        );
        let mut db = PacmanDb::at(&root);
        assert_eq!(db.installed("shared"), Answer::Unavailable);
        assert_eq!(db.version("shared"), Answer::Unavailable);
        assert_eq!(db.installed_as_dep("shared"), Answer::Unavailable);
        assert_eq!(db.installed("a"), Answer::Value(true));
    }

    #[test]
    fn owner_reads_bin_fast_path_and_other_paths() {
        let root = fixture("pacman-db-owner");
        let mut db = PacmanDb::at(&root);
        assert_eq!(db.owner("/usr/bin/bash"), Answer::Value("bash".into()));
        assert_eq!(
            db.owner("/usr/bin/redku-shell"),
            Answer::Value("redku-desktop".into())
        );
        assert_eq!(
            db.owner("/usr/share/polkit-1/rules.d/50-redku.rules"),
            Answer::Value("redku-desktop".into())
        );
        assert_eq!(db.owner("/etc/unowned.conf"), Answer::Value(String::new()));
    }

    #[test]
    fn owner_normalizes_parent_like_pacman_and_does_not_follow_final_symlink() {
        let root = fixture("pacman-db-owner-paths");
        let dir = crate::sys::testenv::temp_dir("pacman-db-owner-links");
        let link = dir.join("bash-link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/usr/bin/bash", &link).unwrap();
        let mut db = PacmanDb::at(&root);
        // Parent directories are canonicalised and trailing/duplicate
        // separators and `.`/`..` segments collapse the way pacman -Qoq does.
        for path in [
            "/usr/bin/bash",
            "//usr/bin/bash",
            "/usr/bin//bash",
            "/usr/bin/./bash",
            "/usr/bin/../bin/bash",
            "/usr/bin/bash/",
        ] {
            assert_eq!(db.owner(path), Answer::Value("bash".into()), "{path}");
        }
        // A final symlink is not followed by pacman -Qoq; the symlinked
        // file itself is not in %FILES%.
        assert_eq!(
            db.owner(link.to_str().unwrap()),
            Answer::Value(String::new()),
            "final symlink must not be followed"
        );
        // A symlinked parent directory is canonicalised.
        let binlink = dir.join("binlink");
        let _ = std::fs::remove_file(&binlink);
        std::os::unix::fs::symlink("/usr/bin", &binlink).unwrap();
        let through_parent = binlink.join("bash");
        assert_eq!(
            db.owner(through_parent.to_str().unwrap()),
            Answer::Value("bash".into())
        );
    }

    #[test]
    fn missing_corrupt_or_unreadable_database_is_unavailable() {
        let missing = crate::sys::testenv::temp_dir("pacman-db-missing").join("nope");
        let _ = std::fs::remove_dir_all(&missing);
        let mut db = PacmanDb::at(&missing);
        assert_eq!(db.installed("bash"), Answer::Unavailable);
        assert_eq!(db.owner("/usr/bin/bash"), Answer::Unavailable);
        assert_eq!(db.version("bash"), Answer::Unavailable);
        assert_eq!(db.installed_as_dep("bash"), Answer::Unavailable);

        // An empty local DB directory is corrupt, not an installed set.
        let empty = crate::sys::testenv::temp_dir("pacman-db-empty");
        std::fs::create_dir_all(&empty).unwrap();
        let _ = std::fs::remove_file(empty.join("ALPM_DB_VERSION"));
        std::fs::write(empty.join("ALPM_DB_VERSION"), "9\n").unwrap();
        let mut db = PacmanDb::at(&empty);
        assert_eq!(db.installed("bash"), Answer::Unavailable);

        // A package directory with an unreadable or malformed desc makes
        // the whole snapshot untrustworthy.
        let broken = crate::sys::testenv::temp_dir("pacman-db-broken");
        add_package(
            &broken,
            "ok-1-1",
            "%NAME%\nok\n\n%VERSION%\n1-1\n",
            "%FILES%\n",
        );
        add_package(&broken, "bad-1-1", "not a desc\n", "%FILES%\n");
        let mut db = PacmanDb::at(&broken);
        assert_eq!(db.installed("ok"), Answer::Unavailable);
        assert_eq!(db.owner("/usr/bin/ok"), Answer::Unavailable);

        // Missing `files` keeps name/version lookups useful but makes
        // ownership fall back rather than claim unowned.
        let no_files = crate::sys::testenv::temp_dir("pacman-db-no-files");
        let dir = no_files.join("solo-1-1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("desc"),
            "%NAME%\nsolo\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
        )
        .unwrap();
        let _ = std::fs::remove_file(dir.join("files"));
        let mut db = PacmanDb::at(&no_files);
        assert_eq!(db.installed("solo"), Answer::Value(true));
        assert_eq!(db.owner("/usr/bin/solo"), Answer::Unavailable);

        // A `files` file without its %FILES% header is corrupt, not an
        // empty ownership list; ownership must also fall back.
        let bad_files = crate::sys::testenv::temp_dir("pacman-db-bad-files");
        add_package(
            &bad_files,
            "solo-1-1",
            "%NAME%\nsolo\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
            "usr/bin/solo\n",
        );
        let mut db = PacmanDb::at(&bad_files);
        assert_eq!(db.installed("solo"), Answer::Value(true));
        assert_eq!(db.owner("/usr/bin/solo"), Answer::Unavailable);

        // An unreadable desc (here a directory where the file belongs)
        // makes the snapshot unavailable rather than silently omitting the
        // package.
        let unreadable = crate::sys::testenv::temp_dir("pacman-db-unreadable");
        let pkg = unreadable.join("solo-1-1");
        std::fs::create_dir_all(pkg.join("desc")).unwrap();
        std::fs::write(pkg.join("files"), "%FILES%\nusr/bin/solo\n").unwrap();
        let mut db = PacmanDb::at(&unreadable);
        assert_eq!(db.installed("solo"), Answer::Unavailable);
        assert_eq!(db.owner("/usr/bin/solo"), Answer::Unavailable);
    }

    #[test]
    fn snapshot_reloads_when_the_database_directory_changes_and_after_invalidation() {
        let root = fixture("pacman-db-reload");
        let mut db = PacmanDb::at(&root);
        assert_eq!(db.installed("late"), Answer::Value(false));
        std::thread::sleep(std::time::Duration::from_millis(20));
        add_package(
            &root,
            "late-1-1",
            "%NAME%\nlate\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
            "%FILES%\nusr/bin/late\n",
        );
        assert_eq!(db.installed("late"), Answer::Value(true));
        assert_eq!(db.owner("/usr/bin/late"), Answer::Value("late".into()));

        // A desc rewrite does not change the local DB directory mtime;
        // explicit invalidation after mark_apps_explicit must reload it.
        let dir = root.join("late-1-1");
        std::fs::write(
            dir.join("desc"),
            "%NAME%\nlate\n\n%VERSION%\n1-2\n\n%REASON%\n1\n",
        )
        .unwrap();
        assert_eq!(db.installed_as_dep("late"), Answer::Value(false));
        db.invalidate();
        assert_eq!(db.installed_as_dep("late"), Answer::Value(true));
        assert_eq!(db.version("late"), Answer::Value(Some("1-2".to_string())));
    }

    #[test]
    fn database_appearing_later_is_picked_up() {
        let root = crate::sys::testenv::temp_dir("pacman-db-appears");
        let _ = std::fs::remove_dir_all(&root);
        let mut db = PacmanDb::at(&root);
        assert_eq!(db.installed("bash"), Answer::Unavailable);
        add_package(
            &root,
            "bash-5.3.20-1",
            "%NAME%\nbash\n\n%VERSION%\n5.3.20-1\n\n%REASON%\n0\n",
            "%FILES%\nusr/bin/bash\n",
        );
        assert_eq!(db.installed("bash"), Answer::Value(true));
    }

    #[test]
    fn owner_returns_first_file_owner_and_all_directory_owners_like_pacman() {
        let root = crate::sys::testenv::temp_dir("pacman-db-multi-owner");
        let local = root.join("local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("ALPM_DB_VERSION"), "9\n").unwrap();
        add_package(
            &local,
            "aaa-1-1",
            "%NAME%\naaa\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
            "%FILES%\nopt/shared\nusr/bin/foo\nopt/dir/\netc/passwd\n",
        );
        add_package(
            &local,
            "zzz-1-1",
            "%NAME%\nzzz\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
            "%FILES%\nopt/shared\nusr/bin/foo\nopt/dir/\n",
        );
        let mut db = PacmanDb::at(&local);
        // pacman -Qoq stops at the first matching package for files, in
        // package-cache (name) order; it prints every matching package for
        // directories.
        assert_eq!(db.owner("/opt/shared"), Answer::Value("aaa".into()));
        assert_eq!(db.owner("/usr/bin/foo"), Answer::Value("aaa".into()));
        assert_eq!(db.owner("/opt/dir/"), Answer::Value("aaa\nzzz".into()));
        assert_eq!(db.owner("/opt/dir//"), Answer::Value("aaa\nzzz".into()));
        // A directory only exists for pacman when the query names it as a
        // directory (missing path with a trailing slash, or an existing
        // directory); a missing directory without the slash is unowned.
        assert_eq!(db.owner("/opt/dir"), Answer::Value(String::new()));
        assert_eq!(db.owner("/opt/shared/"), Answer::Value(String::new()));
        // An absolute path whose parent cannot be resolved stays literal
        // instead of collapsing `..` into a root-relative DB key.
        assert_eq!(
            db.owner("/nonexistent/../opt/shared"),
            Answer::Value(String::new())
        );
        assert_eq!(
            db.owner("/nonexistent/../usr/bin/foo"),
            Answer::Value(String::new())
        );
        // Relative and bare-name resolution is covered by
        // `owner_matches_pacman_for_cwd_relative_bare_and_dot_dot_directories`
        // with an explicit, restored CWD and PATH.
    }

    fn add_synthetic_package(local: &Path, name: &str, files: &str) {
        let dir = local.join(format!("{name}-1-1"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("desc"),
            format!("%NAME%\n{name}\n\n%VERSION%\n1-1\n\n%REASON%\n0\n"),
        )
        .unwrap();
        std::fs::write(dir.join("files"), format!("%FILES%\n{files}")).unwrap();
    }

    fn pacman_qoq(dbpath: &Path, path: &str) -> Option<String> {
        let output = std::process::Command::new("pacman")
            .args(["--dbpath", dbpath.to_str().unwrap(), "-Qoq", "--", path])
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("LANGUAGE", "C")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Synthetic `--dbpath` parity: every case is compared against the real
    /// `pacman -Qoq` binary, including multi-owner files/directories,
    /// missing package-owned directories, symlinks and unresolvable `..`.
    /// CWD-sensitive cases live in
    /// `owner_matches_pacman_for_cwd_relative_bare_and_dot_dot_directories`.
    #[test]
    fn owner_matches_pacman_on_synthetic_dbpath_fixtures() {
        if std::process::Command::new("pacman")
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("pacman unavailable; skipping synthetic --dbpath parity");
            return;
        }
        let _env = crate::sys::testenv::env_lock();
        let _cwd = crate::doctor::ScopedCwd::set(std::path::Path::new("/"));
        let base = crate::sys::testenv::temp_dir("pacman-db-synth-parity");
        let dbpath = base.join("db");
        let local = dbpath.join("local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("ALPM_DB_VERSION"), "9\n").unwrap();
        let sys_dir = base.join("sys");
        std::fs::create_dir_all(sys_dir.join("realdir")).unwrap();
        std::fs::create_dir_all(sys_dir.join("parentdir")).unwrap();
        std::fs::write(sys_dir.join("parentdir").join("file"), "").unwrap();
        std::fs::write(sys_dir.join("realfile"), "").unwrap();
        std::os::unix::fs::symlink(sys_dir.join("realdir"), sys_dir.join("realdir-link")).unwrap();
        std::os::unix::fs::symlink(sys_dir.join("realfile"), sys_dir.join("realfile-link"))
            .unwrap();
        std::os::unix::fs::symlink(sys_dir.join("parentdir"), sys_dir.join("parentlink")).unwrap();
        let sys = sys_dir.to_string_lossy().into_owned();
        let rel = sys.strip_prefix('/').unwrap().to_string();
        let unique = format!("redku-synth-{}", std::process::id());
        let aaa_files = format!(
            "{rel}/shared\n{rel}/realfile\n{rel}/realdir/\n{rel}/missingdir/\n{rel}/parentdir/file\n{rel}/realdir/only-file\nusr/bin/{unique}\netc/passwd\n"
        );
        let zzz_files = format!(
            "{rel}/shared\n{rel}/realfile\n{rel}/realdir/\n{rel}/missingdir/\nusr/bin/{unique}\n"
        );
        add_synthetic_package(&local, "aaa", &aaa_files);
        add_synthetic_package(&local, "zzz", &zzz_files);
        add_synthetic_package(&local, "under", &format!("{rel}/realdir/under-only-file\n"));
        add_synthetic_package(&local, "filesystem", "etc/passwd\n");

        let paths = vec![
            format!("{sys}/shared"),
            format!("{sys}/shared/"),
            format!("{sys}/realfile"),
            format!("{sys}/realfile/"),
            format!("{sys}/realdir"),
            format!("{sys}/realdir/"),
            format!("{sys}/realdir//"),
            format!("{sys}/missingdir"),
            format!("{sys}/missingdir/"),
            format!("{sys}/realdir-link"),
            format!("{sys}/realdir-link/"),
            format!("{sys}/realfile-link"),
            format!("{sys}/realfile-link/"),
            format!("{sys}/parentlink/file"),
            format!("{sys}/parentdir/../shared"),
            format!("{sys}/realdir/../realdir"),
            format!("{sys}/realdir/.."),
            format!("{sys}/nonexistent-component/../shared"),
            format!("/nonexistent-component/../usr/bin/{unique}"),
            format!("/usr/bin/{unique}"),
            format!("/usr/bin/{unique}/"),
            "/etc/passwd".to_string(),
            String::new(),
            // Relative from an explicitly controlled CWD (`/`).
            format!("usr/bin/{unique}"),
            "etc/passwd".to_string(),
            "./etc/passwd".to_string(),
        ];
        let mut db = PacmanDb::at(&local);
        let mut mismatches = Vec::new();
        for path in &paths {
            let Some(expected) = pacman_qoq(&dbpath, path) else {
                eprintln!("pacman --dbpath unavailable; skipping synthetic parity");
                return;
            };
            let got = match db.owner(path) {
                Answer::Value(owner) => owner,
                Answer::Unavailable => {
                    mismatches.push(format!("{path:?}: local DB unavailable"));
                    continue;
                }
            };
            if got != expected {
                mismatches.push(format!("{path:?}: local={got:?} pacman={expected:?}"));
            }
        }
        // Pin the semantics even if pacman ever changes: multi-owner file
        // first-only, missing owned directory all owners, relative never
        // root-relative, symlinked final entry unowned.
        assert_eq!(
            db.owner(&format!("{sys}/shared")),
            Answer::Value("aaa".into())
        );
        assert_eq!(
            db.owner(&format!("{sys}/missingdir/")),
            Answer::Value("aaa\nzzz".into())
        );
        assert_eq!(
            db.owner(&format!("{sys}/realdir")),
            Answer::Value("aaa\nzzz".into()),
            "directory query must not include file-under owners"
        );
        assert_eq!(
            db.owner(&format!("/nonexistent-component/../usr/bin/{unique}")),
            Answer::Value(String::new())
        );
        assert_eq!(
            db.owner(&format!("usr/bin/{unique}")),
            Answer::Value("aaa".into()),
            "relative path from `/` must resolve through its parent"
        );
        assert_eq!(
            db.owner("etc/passwd"),
            Answer::Value("aaa".into()),
            "relative path from `/` resolves to the first file owner"
        );
        assert!(
            mismatches.is_empty(),
            "synthetic owner parity mismatches: {mismatches:#?}"
        );
    }

    /// CWD/PATH-controlled parity against real pacman: bare PATH names,
    /// relative-from-CWD paths, directory paths ending in `/.` or `/..`, and
    /// empty/relative PATH components. The process CWD and PATH are set and
    /// restored under `env_lock`.
    #[test]
    fn owner_matches_pacman_for_cwd_relative_bare_and_dot_dot_directories() {
        use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
        if std::process::Command::new("pacman")
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("pacman unavailable; skipping CWD/bare-name parity");
            return;
        }
        let _env = env_lock();
        let base = temp_dir("pacman-db-cwd-parity");
        let dbpath = base.join("db");
        let local = dbpath.join("local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("ALPM_DB_VERSION"), "9\n").unwrap();
        let cwd_dir = base.join("cwd");
        std::fs::create_dir_all(cwd_dir.join("relbin")).unwrap();
        std::fs::write(cwd_dir.join("relbin").join("qs"), "").unwrap();
        let cwd_rel = cwd_dir
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        add_synthetic_package(
            &local,
            "aaa",
            "usr/bin/\nusr/bin/bash\nusr/bin/sh\nusr/bin/qs\nusr/share/\netc/\n",
        );
        add_synthetic_package(&local, "under", "usr/\n");
        add_synthetic_package(&local, "filesystem", "etc/passwd\nrun/\n");
        add_synthetic_package(
            &local,
            "quickshell-synth",
            &format!("{cwd_rel}/relbin/qs\n"),
        );

        let mut db = PacmanDb::at(&local);
        let mut mismatches = Vec::new();
        let mut check = |db: &mut PacmanDb, path: &str| {
            let Some(expected) = pacman_qoq(&dbpath, path) else {
                return;
            };
            let got = match db.owner(path) {
                Answer::Value(owner) => owner,
                Answer::Unavailable => "<unavailable>".to_string(),
            };
            if got != expected {
                mismatches.push(format!("{path:?}: local={got:?} pacman={expected:?}"));
            }
        };

        {
            let _cwd = crate::doctor::ScopedCwd::set(std::path::Path::new("/"));
            let _path = EnvGuard::set(&[("PATH", "/usr/bin:/bin")]);
            for path in [
                // Directory paths ending in `/.` and `/..` resolve like pacman.
                "/usr/share/.",
                "/usr/share/..",
                "/usr/bin/.",
                "/usr/bin/..",
                "/etc/.",
                "/var/run/.",
                "/usr/bin",
                "/usr/share",
                "/usr/",
                "/.",
                "/..",
                // Relative from `/`.
                "usr/bin/bash",
                "etc/passwd",
                "./usr/bin/sh",
                "usr/bin/qs",
                // Bare PATH names resolved through /usr/bin.
                "bash",
                "sh",
                "qs",
                "redku-synth-missing-bare",
                "",
            ] {
                check(&mut db, path);
            }
        }

        // Empty PATH component means CWD, not root: bare `run` must not
        // resolve to `/run` when CWD does not contain it.
        {
            let _cwd = crate::doctor::ScopedCwd::set(&cwd_dir);
            let _path = EnvGuard::set(&[("PATH", ":/nonexistent")]);
            check(&mut db, "run");
            check(&mut db, "qs");
        }

        // A relative PATH component resolves through its canonical parent.
        {
            let _cwd = crate::doctor::ScopedCwd::set(&cwd_dir);
            let _path = EnvGuard::set(&[("PATH", "relbin")]);
            check(&mut db, "qs");
        }

        assert!(
            mismatches.is_empty(),
            "CWD/bare/dot-dot parity mismatches: {mismatches:#?}"
        );
        let _cwd = crate::doctor::ScopedCwd::set(std::path::Path::new("/"));
        assert_eq!(
            db.owner("/usr/share/."),
            Answer::Value("aaa".into()),
            "`/usr/share/.` is the /usr/share/ directory entry"
        );
        assert_eq!(
            db.owner("/usr/share/.."),
            Answer::Value("under".into()),
            "`/usr/share/..` is the /usr/ directory entry"
        );
        assert_eq!(
            db.owner("/var/run/."),
            Answer::Value("filesystem".into()),
            "`/var/run/.` follows the /var/run -> /run parent symlink"
        );
    }

    /// Live parity corpus: the local-DB owner must agree with `pacman -Qoq`
    /// on real paths, `..`/`.`/duplicate slashes, symlinked parents and
    /// final symlinks. Skipped on hosts without pacman's local DB.
    #[test]
    fn owner_matches_live_pacman_on_a_parity_corpus() {
        let root = Path::new(DEFAULT_LOCAL_DB);
        if !root.is_dir() || !Path::new("/usr/bin/bash").exists() {
            eprintln!("pacman local DB unavailable; skipping live ownership parity corpus");
            return;
        }
        let dir = crate::sys::testenv::temp_dir("pacman-db-live-parity");
        let final_link = dir.join("bash-link");
        let parent_link = dir.join("bin-link");
        let _ = std::fs::remove_file(&final_link);
        let _ = std::fs::remove_file(&parent_link);
        std::os::unix::fs::symlink("/usr/bin/bash", &final_link).unwrap();
        std::os::unix::fs::symlink("/usr/bin", &parent_link).unwrap();
        let mut paths: Vec<String> = [
            "/usr/bin/bash",
            "/bin/sh",
            "/usr/bin/sh",
            "/bin/bash",
            "/usr/bin/../bin/bash",
            "/usr/bin/./..//bin/bash",
            "//usr/bin///bash",
            "/usr/bin/bash/",
            "/usr/bin/../bash",
            "/bin/../usr/bin/bash",
            "/etc/passwd",
            "/etc/./passwd",
            "/usr/share/polkit-1/rules.d/50-redku.rules",
            "/nonexistent/redku-owner-probe",
        ]
        .iter()
        .map(|path| path.to_string())
        .collect();
        paths.push(final_link.to_string_lossy().into_owned());
        paths.push(parent_link.join("bash").to_string_lossy().into_owned());
        let mut db = PacmanDb::at(root);
        let mut mismatches = Vec::new();
        for path in &paths {
            let expected = std::process::Command::new("pacman")
                .args(["-Qoq", "--", path])
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .env("LANGUAGE", "C")
                .stdin(std::process::Stdio::null())
                .output()
                .expect("run pacman -Qoq");
            let expected = if expected.status.success() {
                String::from_utf8_lossy(&expected.stdout).trim().to_string()
            } else {
                String::new()
            };
            let got = match db.owner(path) {
                Answer::Value(owner) => owner,
                Answer::Unavailable => {
                    mismatches.push(format!("{path}: local DB unavailable"));
                    continue;
                }
            };
            if got != expected {
                mismatches.push(format!("{path}: local={got:?} pacman={expected:?}"));
            }
        }
        assert!(
            mismatches.is_empty(),
            "owner parity mismatches: {mismatches:#?}"
        );
    }
}
