//! Boot menu entries that boot nothing, mirroring
//! `doctor/reconcile_limine_entries.go`: a top-level entry is
//! dead when it boots on its own (no generated sub-entries), it
//! names its image on this ESP, and that image is not there.

use std::collections::HashSet;

use super::limine::{limine_managed_boot, probe_presence, unmanaged_boot_result, LiminePaths};
use super::limine_tree::{limine_default_kernel_path, limine_depth, limine_node_name};

/// One top-level menu entry.
#[derive(Debug, Clone, PartialEq)]
struct LimineEntry {
    title: String,
    from: usize,
    to: usize,
    children: bool,
    image: String,
}

/// Splits a config into its top-level entries. `esp` is where
/// boot():/ resolves.
fn limine_top_entries(conf: &str, esp: &str) -> Vec<LimineEntry> {
    let mut out: Vec<LimineEntry> = Vec::new();
    let lines: Vec<&str> = conf.split('\n').collect();
    let mut current: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start_matches([' ', '\t']);
        match limine_depth(t) {
            0 => {
                if let Some(cur) = current {
                    if !line.trim().is_empty() {
                        out[cur].to = i;
                        let trimmed = line.trim();
                        let img = limine_entry_image_path(trimmed, esp);
                        if !img.is_empty() {
                            out[cur].image = img;
                        }
                        let img = limine_entry_kernel_path(trimmed, esp);
                        if !img.is_empty() {
                            out[cur].image = img;
                        }
                    }
                }
            }
            1 => {
                out.push(LimineEntry {
                    title: limine_node_name(t),
                    from: i,
                    to: i,
                    children: false,
                    image: String::new(),
                });
                current = Some(out.len() - 1);
            }
            _ => {
                if let Some(cur) = current {
                    out[cur].children = true;
                    out[cur].to = i;
                }
            }
        }
    }
    out
}

/// The image a body line names (a UKI "path:" or an initramfs
/// "module_path:"), or "".
pub(crate) fn limine_entry_image_path(body_line: &str, esp: &str) -> String {
    for key in ["path: ", "module_path: "] {
        if let Some(value) = body_line.strip_prefix(key) {
            return resolve_limine_boot_path(value.trim(), esp);
        }
    }
    String::new()
}

/// The image a "kernel_path:" body line names (the flat
/// linux-protocol entry).
fn limine_entry_kernel_path(body_line: &str, esp: &str) -> String {
    match body_line.strip_prefix("kernel_path: ") {
        Some(value) => resolve_limine_boot_path(value.trim(), esp),
        None => String::new(),
    }
}

/// Turns "boot():/EFI/Linux/x.efi#<hash>" into a path under esp,
/// or "" when the value is not boot()-relative.
pub(crate) fn resolve_limine_boot_path(raw: &str, esp: &str) -> String {
    let Some(rest) = raw.strip_prefix("boot():") else {
        return String::new();
    };
    if !rest.starts_with('/') {
        return String::new();
    }
    let rest = match rest.find('#') {
        Some(i) => &rest[..i],
        None => rest,
    };
    format!("{}{rest}", esp.trim_end_matches('/'))
}

/// Evaluates top-level entries with an injected probe. Genuine
/// ENOENT marks an entry dead; any filesystem error marks it
/// inaccessible so callers avoid false deletions.
fn plan_limine_dead_entries(
    entries: &[LimineEntry],
    probe: &dyn Fn(&str) -> Result<bool, std::io::Error>,
) -> (Vec<String>, Vec<String>) {
    let (mut dead, mut inaccessible) = (Vec::new(), Vec::new());
    for entry in entries {
        if entry.children || entry.image.is_empty() || entry.title.is_empty() {
            continue;
        }
        match probe(&entry.image) {
            Err(_) => inaccessible.push(entry.title.clone()),
            Ok(false) => dead.push(entry.title.clone()),
            Ok(true) => {}
        }
    }
    (dead, inaccessible)
}

/// Removes those entries, title line and body, and repoints
/// default_entry when it named one of them.
fn limine_drop_entries(conf: &str, esp: &str, titles: &[String]) -> (String, bool) {
    if titles.is_empty() {
        return (conf.to_string(), false);
    }
    let drop: HashSet<&str> = titles.iter().map(String::as_str).collect();
    let entries = limine_top_entries(conf, esp);
    let mut cut: HashSet<usize> = HashSet::new();
    for entry in &entries {
        if !drop.contains(entry.title.as_str()) {
            continue;
        }
        for i in entry.from..=entry.to {
            cut.insert(i);
        }
    }
    if cut.is_empty() {
        return (conf.to_string(), false);
    }
    let next: String = conf
        .split('\n')
        .enumerate()
        .filter(|(i, _)| !cut.contains(i))
        .map(|(_, l)| l)
        .collect::<Vec<_>>()
        .join("\n");
    // default_entry: "<title>" or "<title>/<kernel>" dies with the entry.
    let mut next = next;
    let cur = super::limine::limine_default_entry(&next);
    let cur = cur.trim();
    if !cur.is_empty() {
        let head = cur.split('/').next().unwrap_or(cur);
        if drop.contains(head) {
            let want = limine_default_kernel_path(&next);
            if !want.is_empty() {
                next = next.replace(
                    &format!("default_entry: {cur}"),
                    &format!("default_entry: {want}"),
                );
            }
        }
    }
    (next, true)
}

pub(crate) fn reconcile_limine_dead_entries(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    let paths = LiminePaths::new(hooks);
    reconcile_limine_dead_entries_with(check_only, hooks, &paths)
}

fn reconcile_limine_dead_entries_with(
    check_only: bool,
    hooks: &super::Hooks,
    paths: &LiminePaths,
) -> super::RecResult {
    if !(hooks.package_installed)("limine") {
        return super::ok_res(redku_i18n::t("not a limine-managed boot on this box"));
    }
    let conf = match std::fs::read_to_string(&paths.esp_conf) {
        Ok(conf) => conf,
        Err(_) => {
            return super::note_res(redku_i18n::tf(
                "no readable %s; the layout reconciler owns that",
                &[&paths.esp_conf],
            ))
        }
    };
    if !conf.contains("\n/") && !conf.starts_with('/') {
        return super::ok_res(redku_i18n::t("no boot menu entries to check"));
    }
    let (dead, inaccessible) =
        plan_limine_dead_entries(&limine_top_entries(&conf, "/boot"), &probe_presence);
    if !inaccessible.is_empty() {
        return super::warn_res(redku_i18n::tf(
            "cannot inspect boot images on /boot to verify boot menu entries: %s",
            &[&inaccessible.join(", ")],
        ))
        .with_fix(redku_i18n::t("sudo redku doctor --check"));
    }
    if dead.is_empty() {
        return super::ok_res(redku_i18n::t(
            "every boot menu entry points at an image that is there",
        ));
    }
    let list = dead.join(", ");
    if check_only {
        return super::would_res(redku_i18n::tf(
            "boot menu entr(ies) that boot nothing: %s (the image they name is not on the boot partition, so picking one drops to the Limine console)",
            &[&list],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor removes them and keeps the countdown on a kernel that exists",
        ));
    }
    let (next, changed) = limine_drop_entries(&conf, "/boot", &dead);
    if !changed {
        return super::ok_res(redku_i18n::t(
            "every boot menu entry points at an image that is there",
        ));
    }
    let next = format!("{}\n", next.trim_end_matches('\n'));
    if let Err(err) = super::snapper::write_root_file(&paths.esp_conf, &next, "0644") {
        return super::fail_res(redku_i18n::tf(
            "could not remove the dead boot menu entr(ies) %s: %v",
            &[&list, &err],
        ))
        .with_fix(redku_i18n::tf(
            "edit %s by hand and delete: %s",
            &[&paths.esp_conf, &list],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "removed %d boot menu entr(ies) that boot nothing: %s",
        &[&dead.len(), &list],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADOPTED_CONF: &str = "timeout: 3\ndefault_entry: Redku Linux/linux\nremember_last_entry: yes\n\n/Redku Linux\n  //linux\n    protocol: efi\n    path: boot():/EFI/Linux/ryoku_linux.efi#abc\n     //Snapshots\n     ///2026-09-06\n     ////linux\n     protocol: efi\n     path: boot():/machine/limine_history/ryoku_linux.efi_sha256_x#abc\n\n/Redku Linux (CachyOS)\n    protocol: linux\n    kernel_path: boot():/vmlinuz-linux-cachyos\n    module_path: boot():/initramfs-linux-cachyos.img\n\n/EFI fallback\n    protocol: efi\n    path: boot():/EFI/BOOT/BOOTX64.EFI\n\n/Windows\n    protocol: efi_chainload\n    image_path: guid(1234):/EFI/Microsoft/Boot/bootmgfw.efi\n";

    #[test]
    fn dead_entries_by_evidence() {
        let entries = limine_top_entries(ADOPTED_CONF, "/boot");
        let present = [
            "/boot/EFI/Linux/ryoku_linux.efi",
            "/boot/EFI/BOOT/BOOTX64.EFI",
        ];
        let (dead, inaccessible) =
            plan_limine_dead_entries(&entries, &|path: &str| Ok(present.contains(&path)));
        assert_eq!(dead, vec!["Redku Linux (CachyOS)"]);
        assert!(inaccessible.is_empty());
    }

    #[test]
    fn drop_entries_keeps_the_rest() {
        let (next, changed) = limine_drop_entries(
            ADOPTED_CONF,
            "/boot",
            &["Redku Linux (CachyOS)".to_string()],
        );
        assert!(changed);
        assert!(!next.contains("(CachyOS)"), "{next}");
        assert!(!next.contains("vmlinuz-linux-cachyos"), "{next}");
        for keep in [
            "timeout: 3",
            "/Redku Linux\n",
            "//linux",
            "////linux",
            "/EFI fallback",
            "/Windows",
            "guid(1234):/EFI/Microsoft/Boot/bootmgfw.efi",
        ] {
            assert!(next.contains(keep), "{keep:?} was lost:\n{next}");
        }
        let (again, changed) = limine_drop_entries(&next, "/boot", &[]);
        assert!(
            !changed && again == next,
            "config with nothing dead must be a fixed point"
        );
    }

    #[test]
    fn drop_entries_repoints_the_default() {
        let conf = ADOPTED_CONF.replacen(
            "default_entry: Redku Linux/linux",
            "default_entry: Redku Linux (CachyOS)",
            1,
        );
        let (next, changed) =
            limine_drop_entries(&conf, "/boot", &["Redku Linux (CachyOS)".to_string()]);
        assert!(changed);
        assert!(
            !next.contains("default_entry: Redku Linux (CachyOS)"),
            "{next}"
        );
        assert!(next.contains("default_entry: Redku Linux/linux"), "{next}");
    }

    #[test]
    fn plan_distinguishes_missing_from_inaccessible() {
        let entries = limine_top_entries(ADOPTED_CONF, "/boot");
        let probe = |path: &str| -> Result<bool, std::io::Error> {
            if path.contains("cachyos") {
                Err(std::io::Error::from_raw_os_error(13))
            } else {
                Ok(true)
            }
        };
        let (dead, inaccessible) = plan_limine_dead_entries(&entries, &probe);
        assert!(dead.is_empty());
        assert_eq!(inaccessible, vec!["Redku Linux (CachyOS)"]);
    }

    #[test]
    fn entries_with_children_are_never_dead() {
        let conf = "/Redku Linux\n    //linux\n        path: boot():/EFI/Linux/linux.efi\n";
        let entries = limine_top_entries(conf, "/boot");
        let (dead, _) = plan_limine_dead_entries(&entries, &|_| Ok(false));
        assert!(dead.is_empty());
    }

    #[test]
    fn resolve_boot_path_cases() {
        assert_eq!(
            resolve_limine_boot_path("boot():/EFI/Linux/x.efi#abc123", "/boot"),
            "/boot/EFI/Linux/x.efi"
        );
        assert_eq!(resolve_limine_boot_path("boot():/x", "/boot/"), "/boot/x");
        assert_eq!(resolve_limine_boot_path("guid(x)/y", "/boot"), "");
        assert_eq!(resolve_limine_boot_path("boot():relative", "/boot"), "");
    }
}
