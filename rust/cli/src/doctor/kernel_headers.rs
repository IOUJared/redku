//! Kernel header packages, mirroring
//! `doctor/reconcile_kernel_headers.go`: every installed Arch kernel
//! (named by /usr/lib/modules/<version>/pkgbase) should have its
//! matching <kernel>-headers package installed.

use std::collections::HashSet;
use std::path::PathBuf;

pub(crate) fn installed_kernel_header_packages(
    hooks: &super::Hooks,
) -> Result<Vec<String>, String> {
    let modules_dir = PathBuf::from((hooks.kernel_headers_modules_dir)());
    let entries = std::fs::read_dir(&modules_dir)
        .map_err(|err| format!("read {}: {err}", modules_dir.display()))?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut headers: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let pkgbase_path = modules_dir.join(entry.file_name()).join("pkgbase");
        let data = match std::fs::read_to_string(&pkgbase_path) {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(format!(
                    "read kernel metadata for {}: {err}",
                    entry.file_name().to_string_lossy()
                ));
            }
        };
        let kernel = data.trim().to_string();
        if !kernel.starts_with("linux")
            || kernel.chars().any(|c| c.is_whitespace() || c == '/')
            || !(hooks.package_installed)(&kernel)
        {
            continue;
        }
        let header = format!("{kernel}-headers");
        if seen.insert(header.clone()) {
            headers.push(header);
        }
    }
    headers.sort();
    Ok(headers)
}

pub(crate) fn reconcile_kernel_headers(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (note, applicable) = super::pacman_host("kernel header packages", hooks);
    if !applicable {
        return note.expect("pacmanHost returns a note when not applicable");
    }
    let headers = match installed_kernel_header_packages(hooks) {
        Ok(headers) => headers,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not inspect installed kernels: %v",
                &[&err],
            ));
        }
    };
    if headers.is_empty() {
        return super::note_res(redku_i18n::t(
            "no installed Arch kernel packages were found",
        ));
    }
    let mut missing: Vec<String> = Vec::new();
    let mut unavailable: Vec<String> = Vec::new();
    for name in &headers {
        if (hooks.package_installed)(name) {
            continue;
        }
        if !(hooks.kernel_header_available)(name) {
            unavailable.push(name.clone());
            continue;
        }
        missing.push(name.clone());
    }
    if missing.is_empty() {
        if !unavailable.is_empty() {
            return super::note_res(redku_i18n::tf(
                "matching kernel headers are not available in enabled repositories, so skipped: %s",
                &[&unavailable.join(", ")],
            ));
        }
        return super::ok_res(redku_i18n::t("every installed kernel has matching headers"));
    }
    let advice = (hooks.install_advice)(&missing);
    if check_only {
        let result = super::would_res(redku_i18n::tf(
            "matching kernel headers are missing: %s",
            &[&missing.join(", ")],
        ))
        .with_fix(advice);
        return with_unavailable_kernel_headers(result, &unavailable);
    }
    if (hooks.package_install)(&missing) != super::EXIT_OK {
        let result = super::warn_res(redku_i18n::tf(
            "could not install matching kernel headers: %s",
            &[&missing.join(", ")],
        ))
        .with_fix(advice);
        return with_unavailable_kernel_headers(result, &unavailable);
    }
    with_unavailable_kernel_headers(
        super::fixed_res(redku_i18n::tf(
            "installed matching kernel headers: %s",
            &[&missing.join(", ")],
        )),
        &unavailable,
    )
}

fn with_unavailable_kernel_headers(
    mut result: super::RecResult,
    unavailable: &[String],
) -> super::RecResult {
    if !unavailable.is_empty() {
        result.detail.push_str(&redku_i18n::tf(
            "; not available in enabled repositories, so skipped: %s",
            &[&unavailable.join(", ")],
        ));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::temp_dir;
    use std::rc::Rc;

    fn kernel_tree(kernels: &[(&str, &str)]) -> PathBuf {
        let root = temp_dir("kernel-tree");
        for (version, pkgbase) in kernels {
            let dir = root.join(version);
            std::fs::create_dir_all(&dir).unwrap();
            if !pkgbase.is_empty() {
                std::fs::write(dir.join("pkgbase"), format!("{pkgbase}\n")).unwrap();
            }
        }
        root
    }

    fn header_hooks(
        root: &std::path::Path,
        installed: &[&str],
        available: Option<&[&str]>,
    ) -> super::super::Hooks {
        let installed_set: HashSet<String> = installed.iter().map(|s| s.to_string()).collect();
        let available_set: Option<HashSet<String>> =
            available.map(|names| names.iter().map(|s| s.to_string()).collect());
        super::super::Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            kernel_headers_modules_dir: Rc::new({
                let root = root.to_string_lossy().into_owned();
                move || root.clone()
            }),
            package_installed: Rc::new(move |name: &str| installed_set.contains(name)),
            kernel_header_available: Rc::new(move |name: &str| {
                available_set
                    .as_ref()
                    .map(|set| set.contains(name))
                    .unwrap_or(true)
            }),
            package_install: Rc::new(|_| super::super::EXIT_OK),
            install_advice: Rc::new(|names: &[String]| format!("install {}", names.join(" "))),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn installed_kernel_header_packages_cases() {
        let root = kernel_tree(&[
            ("7.2.11-arch1-1", "linux"),
            ("7.3.0-cachyos-bore-lto", "linux-cachyos-bore-lto"),
            ("stale", "linux-zen"),
            ("module-only", ""),
            ("invalid", "linux bad"),
        ]);
        let hooks = header_hooks(&root, &["linux", "linux-cachyos-bore-lto"], None);
        let got = installed_kernel_header_packages(&hooks).unwrap();
        assert_eq!(got, ["linux-cachyos-bore-lto-headers", "linux-headers"]);
    }

    #[test]
    fn reconcile_kernel_headers_installs_only_missing_matches() {
        let root = kernel_tree(&[("7.2.11-arch1-1", "linux")]);
        let hooks = header_hooks(&root, &["linux"], None);
        let result = reconcile_kernel_headers(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(result.detail.contains("linux-headers"), "{result:?}");

        // Already present -> ok.
        let hooks = header_hooks(&root, &["linux", "linux-headers"], None);
        let result = reconcile_kernel_headers(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Unavailable in repos -> note, skipped.
        let hooks = header_hooks(&root, &["linux"], Some(&[]));
        let result = reconcile_kernel_headers(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.detail.contains("linux-headers"), "{result:?}");
    }
}
