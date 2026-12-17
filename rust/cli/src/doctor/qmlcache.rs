//! The Quickshell QML disk cache, mirroring
//! `doctor/reconcile_qmlcache.go`: quickshell never drops a compiled
//! unit, so the cache grows forever. Pruning while the shell runs is
//! fine, since Qt recompiles anything missing.

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a cache file may sit unused before it counts as stale.
const QML_CACHE_MAX_IDLE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(crate) fn qml_cache_dir() -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_CACHE_HOME", ".cache"))
        .join("quickshell")
        .join("qmlcache")
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct QmlCacheScan {
    files: usize,
    size: u64,
    stale: Vec<(PathBuf, u64)>,
    stale_size: u64,
}

/// The shell may be writing the cache mid-walk, so vanished entries get
/// skipped. A missing root dir reads as an empty scan.
pub(crate) fn scan_qml_cache(dir: &Path, cutoff: SystemTime) -> std::io::Result<QmlCacheScan> {
    let mut scan = QmlCacheScan::default();
    if !dir.exists() {
        return Ok(scan);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Ok(info) = entry.metadata() else {
                continue;
            };
            let size = info.len();
            scan.files += 1;
            scan.size += size;
            if qml_cache_last_use(&info) < cutoff {
                scan.stale.push((path, size));
                scan.stale_size += size;
            }
        }
    }
    Ok(scan)
}

/// Noatime mounts only record creation in atime, and a rewritten unit
/// counts as used.
fn qml_cache_last_use(info: &Metadata) -> SystemTime {
    let modified = info.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let atime = info.atime();
    let accessed = if atime > 0 {
        SystemTime::UNIX_EPOCH + Duration::from_secs(atime as u64)
    } else {
        SystemTime::UNIX_EPOCH
    };
    modified.max(accessed)
}

pub(crate) fn reconcile_qml_cache(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let dir = qml_cache_dir();
    let cutoff = SystemTime::now() - QML_CACHE_MAX_IDLE;
    let scan = match scan_qml_cache(&dir, cutoff) {
        Ok(scan) => scan,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read %s: %v",
                &[&dir.to_string_lossy(), &err.to_string()],
            ));
        }
    };
    if scan.files == 0 {
        return super::ok_res(redku_i18n::t("no QML cache yet"));
    }
    let human = super::boot_space::human_size;
    if scan.stale.is_empty() {
        return super::ok_res(redku_i18n::tf(
            "QML cache is %s in %d files, none unused for 30 days",
            &[&human(scan.size), &scan.files.to_string()],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "QML cache is %s; %d files (%s) unused for 30 days",
            &[
                &human(scan.size),
                &scan.stale.len().to_string(),
                &human(scan.stale_size),
            ],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor removes them; Qt recompiles any it needs",
        ));
    }
    let mut removed = 0usize;
    let mut freed = 0u64;
    for (path, size) in &scan.stale {
        match std::fs::remove_file(path) {
            Ok(()) => {
                removed += 1;
                freed += size;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "removed %d QML cache files, then could not remove %s: %v",
                    &[
                        &removed.to_string(),
                        &path.to_string_lossy(),
                        &err.to_string(),
                    ],
                ));
            }
        }
    }
    super::fixed_res(redku_i18n::tf(
        "removed %d QML cache files (%s) unused for 30 days; %s remain",
        &[
            &removed.to_string(),
            &human(freed),
            &human(scan.size - freed),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::fs::File;
    use std::time::Duration;

    fn set_mtime(path: &Path, when: SystemTime) {
        // Atime counts as use too (the scan takes the later of the two),
        // so both are set, like Go's UtimesNano fixture.
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(when)
                .set_accessed(when),
        )
        .unwrap();
    }

    #[test]
    fn scan_marks_only_long_unused_files_stale() {
        let root = temp_dir("qmlcache-scan");
        let old = root.join("old.qmlc");
        let fresh = root.join("fresh.qmlc");
        let nested = root.join("sub").join("old2.qmlc");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&old, b"12345").unwrap();
        std::fs::write(&fresh, b"123").unwrap();
        std::fs::write(&nested, b"12").unwrap();
        let now = SystemTime::now();
        set_mtime(&old, now - Duration::from_secs(31 * 24 * 60 * 60));
        set_mtime(&nested, now - Duration::from_secs(31 * 24 * 60 * 60));

        let scan = scan_qml_cache(&root, now - QML_CACHE_MAX_IDLE).unwrap();
        assert_eq!(scan.files, 3);
        assert_eq!(scan.size, 10);
        assert_eq!(scan.stale.len(), 2, "{scan:?}");
        assert_eq!(scan.stale_size, 7);
    }

    #[test]
    fn scan_missing_dir_is_empty() {
        let scan = scan_qml_cache(
            Path::new("/definitely/not/here-qmlcache"),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(scan, QmlCacheScan::default());
    }

    #[test]
    fn reconcile_removes_stale_and_keeps_fresh() {
        let _lock = env_lock();
        let cache = temp_dir("qmlcache-home");
        let _guard = EnvGuard::set(&[("XDG_CACHE_HOME", &cache.to_string_lossy())]);
        let dir = cache.join("quickshell").join("qmlcache");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old.qmlc");
        let fresh = dir.join("fresh.qmlc");
        std::fs::write(&old, b"12345").unwrap();
        std::fs::write(&fresh, b"123").unwrap();
        let now = SystemTime::now();
        set_mtime(&old, now - Duration::from_secs(40 * 24 * 60 * 60));

        let hooks = super::super::Hooks::default();
        let checked = reconcile_qml_cache(true, &hooks);
        assert_eq!(
            checked.status,
            super::super::RecStatus::WouldFix,
            "{checked:?}"
        );
        assert!(old.exists(), "check mode removed a file");

        let fixed = reconcile_qml_cache(false, &hooks);
        assert_eq!(fixed.status, super::super::RecStatus::Fixed, "{fixed:?}");
        assert!(!old.exists());
        assert!(fresh.exists());
    }
}
