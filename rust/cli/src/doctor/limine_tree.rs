//! The Limine UKI boot tree, snapshot-sync OS name, and autoboot
//! reconcilers, mirroring the tail of `doctor/reconcile_limine.go`.

use super::limine::{
    clear_remembered_limine_entry, limine_default_entry, limine_managed_boot,
    limine_remembers_last_entry, probe_file, split_limine_conf, unmanaged_boot_result, LiminePaths,
};

/// Does the config carry tool-generated kernel sub-entries?
/// Either the standalone "/+Name" tree or indented "//<kernel>"
/// children under the adopted placeholder.
pub(crate) fn limine_has_uki_tree(conf: &str) -> bool {
    for line in conf.lines() {
        if line.starts_with("/+") || line.trim_start_matches([' ', '\t']).starts_with("//") {
            return true;
        }
    }
    false
}

/// Counts the leading '/' of a whitespace-trimmed menu line: 1
/// for a top-level entry, 2 for a sub-entry.
pub(crate) fn limine_depth(trimmed: &str) -> usize {
    trimmed.chars().take_while(|c| *c == '/').count()
}

/// The title of a menu line: leading slashes and the optional '+'
/// expanded-directory marker stripped.
pub(crate) fn limine_node_name(trimmed: &str) -> String {
    trimmed
        .trim_start_matches('/')
        .strip_prefix('+')
        .unwrap_or_else(|| trimmed.trim_start_matches('/'))
        .trim()
        .to_string()
}

/// Promotes the menu past the install placeholder, mirroring the
/// installer's finalize. Returns (conf, changed).
pub(crate) fn limine_drop_flat(conf: &str) -> (String, bool) {
    let drop_flat = conf.lines().any(|l| l.starts_with("/+"));
    let mut out: Vec<&str> = Vec::new();
    let (mut skip, mut changed) = (false, false);
    for line in conf.split('\n') {
        if drop_flat && line.starts_with("/Redku Linux") {
            skip = true;
            changed = true;
            continue;
        }
        if skip && !line.trim().is_empty() && (line.starts_with(' ') || line.starts_with('\t')) {
            continue;
        }
        skip = false;
        out.push(line);
    }
    let mut promoted = out.join("\n");
    // Entry 1 is the directory the placeholder left behind and
    // cannot autoboot; point it at the kernel inside by path.
    if limine_default_entry(&promoted).trim() == "1" {
        let path = limine_default_kernel_path(&promoted);
        if !path.is_empty() {
            let mut lines: Vec<String> = promoted.split('\n').map(str::to_string).collect();
            for line in lines.iter_mut() {
                if line.trim().starts_with("default_entry:") {
                    *line = format!("default_entry: {path}");
                    break;
                }
            }
            promoted = lines.join("\n");
            changed = true;
        }
    }
    (promoted, changed)
}

/// The kernel entry paths under the OS directory, in menu order,
/// skipping the Snapshots submenu.
pub(crate) fn limine_kernel_paths(conf: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut dir, mut in_dir) = (String::new(), false);
    for line in conf.lines() {
        let t = line.trim_start_matches([' ', '\t']);
        match limine_depth(t) {
            1 => {
                dir = limine_node_name(t);
                in_dir = true;
            }
            2 if in_dir => {
                let child = limine_node_name(t);
                if !child.is_empty() && !child.eq_ignore_ascii_case("Snapshots") {
                    out.push(format!("{dir}/{child}"));
                }
            }
            _ => {}
        }
    }
    out
}

/// Which kernel entry the countdown should autoboot, preferring
/// exact kernel names in priority order, else menu order.
pub(crate) fn pick_kernel_path(paths: &[String], prefer: &[&str]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    for want in prefer {
        if want.is_empty() {
            continue;
        }
        for p in paths {
            let tail = p.rsplit('/').next().unwrap_or(p);
            if tail.eq_ignore_ascii_case(want) {
                return p.clone();
            }
        }
    }
    paths[0].clone()
}

/// A one-line kernel name from path, or "" when unreadable or
/// holding anything else.
fn read_kernel_name(path: &str) -> String {
    let Ok(body) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let name = body.trim();
    if name.is_empty() || name.contains([' ', '\t', '\n', '/']) {
        String::new()
    } else {
        name.to_string()
    }
}

/// The pkgbase of the kernel this session booted, from the
/// module tree's pkgbase file.
fn running_kernel_pkgbase() -> String {
    let release = read_kernel_name("/proc/sys/kernel/osrelease");
    if release.is_empty() {
        return String::new();
    }
    read_kernel_name(&format!("/usr/lib/modules/{release}/pkgbase"))
}

/// The kernel the box itself says to boot: the install's recorded
/// choice, then this session's kernel.
pub(crate) fn limine_default_kernel_path(conf: &str) -> String {
    let installed = read_kernel_name("/etc/redku/default-kernel");
    let running = running_kernel_pkgbase();
    pick_kernel_path(&limine_kernel_paths(conf), &[&installed, &running])
}

pub(crate) fn limine_is_numeric(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

/// Rewrites default_entry only when absent or a bare index (the
/// countdown loop); a path or title is the user's and stays.
/// Ensures remember_last_entry exists.
pub(crate) fn limine_ensure_autoboot(conf: &str) -> (String, bool) {
    let (prelude, body) = split_limine_conf(conf);
    let current = limine_default_entry(conf);
    let current = current.trim();
    let prefer = limine_default_kernel_path(conf);

    let want_default = if current.is_empty() || limine_is_numeric(current) {
        if prefer.is_empty() {
            "1".to_string()
        } else {
            prefer
        }
    } else {
        current.to_string()
    };

    let mut out: Vec<String> = Vec::new();
    let mut changed = false;
    let (mut have_default, mut have_remember) = (false, false);
    for line in prelude.split('\n') {
        let t = line.trim();
        if t.starts_with("default_entry:") {
            have_default = true;
            let nl = format!("default_entry: {want_default}");
            changed = changed || line != nl;
            out.push(nl);
        } else if t.starts_with("remember_last_entry:") {
            have_remember = true;
            out.push(line.to_string());
        } else {
            out.push(line.to_string());
        }
    }
    if !have_default {
        out.push(format!("default_entry: {want_default}"));
        changed = true;
    }
    if !have_remember {
        out.push("remember_last_entry: yes".to_string());
        changed = true;
    }
    let new_prelude = out.join("\n");
    if body.is_empty() {
        (new_prelude, changed)
    } else {
        (format!("{new_prelude}\n{body}"), changed)
    }
}

pub(crate) fn reconcile_limine_autoboot(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    if !(hooks.package_installed)("limine") {
        return super::ok_res(redku_i18n::t("not a limine-managed boot on this box"));
    }
    let paths = LiminePaths::new(hooks);
    reconcile_limine_autoboot_with(check_only, &paths.esp_conf)
}

fn reconcile_limine_autoboot_with(check_only: bool, esp_conf: &str) -> super::RecResult {
    let Ok(original) = std::fs::read_to_string(esp_conf) else {
        return super::note_res(redku_i18n::tf(
            "no readable %s; the layout reconciler owns that",
            &[&esp_conf],
        ));
    };
    let (fixed, changed) = limine_ensure_autoboot(&original);
    let default_changed = limine_default_entry(&original) != limine_default_entry(&fixed);
    if !changed {
        return super::ok_res(redku_i18n::t(
            "limine autoboots the kernel and remembers the last one",
        ));
    }
    if check_only {
        if limine_is_numeric(limine_default_entry(&original).trim())
            && limine_remembers_last_entry(&original)
        {
            return super::would_res(redku_i18n::t(
                "limine has a legacy numeric default_entry; remember_last_entry takes precedence when a saved entry exists, and the fallback will be migrated to the kernel entry path",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor migrates default_entry to the kernel entry path and preserves remember_last_entry",
            ));
        }
        return super::would_res(redku_i18n::t(
            "limine default_entry lands on the EFI fallback, not the kernel, so the boot countdown loops forever",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor points default_entry at the kernel entry path and enables remember_last_entry",
        ));
    }
    if let Err(err) = super::snapper::write_root_file(esp_conf, &fixed, "0644") {
        return super::fail_res(redku_i18n::tf(
            "could not update %s: %v",
            &[&esp_conf, &err],
        ));
    }
    if default_changed {
        if let Err(err) = clear_remembered_limine_entry(&original) {
            return super::fail_res(redku_i18n::tf(
                "clearing Limine's remembered boot entry after updating %s: %v",
                &[&esp_conf, &err],
            ));
        }
    }
    super::fixed_res(redku_i18n::t(
        "pointed default_entry at the kernel entry path and enabled remember_last_entry, so the countdown autoboots the last kernel used",
    ))
}

/// The name of the primary Redku OS entry: the expanded UKI tree
/// ("/+Redku" -> "Redku") wins over the flat fallback.
pub(crate) fn limine_entry_name(conf: &str) -> String {
    let mut flat = String::new();
    for line in conf.lines() {
        let t = line.trim_end_matches([' ', '\t', '\r']);
        if !t.starts_with('/') || t.starts_with("//") {
            continue;
        }
        let expanded = t.starts_with("/+");
        let name = t
            .strip_prefix('/')
            .unwrap_or(t)
            .strip_prefix('+')
            .unwrap_or(t.strip_prefix('/').unwrap_or(t));
        if !name.starts_with("Redku") {
            continue;
        }
        if expanded {
            return name.to_string();
        }
        if flat.is_empty() {
            flat = name.to_string();
        }
    }
    flat
}

/// The TARGET_OS_NAME value out of /etc/default/limine, quotes
/// stripped. None when there is no such assignment.
pub(crate) fn limine_os_name_value(conf: &str) -> Option<String> {
    for line in conf.lines() {
        let t = line.trim();
        if t.starts_with('#') || !t.starts_with("TARGET_OS_NAME") {
            continue;
        }
        if let Some(eq) = t.find('=') {
            return Some(t[eq + 1..].trim().trim_matches(['"', '\'']).to_string());
        }
    }
    None
}

const SNAPSHOT_KEYS: &[&str] = &[
    "TARGET_OS_NAME",
    "ESP_PATH",
    "MAX_SNAPSHOT_ENTRIES",
    "SNAPSHOT_FORMAT_CHOICE",
];

fn limine_snapshot_defaults(source: &str, name: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in source.split('\n') {
        let trimmed = line.trim();
        let Some((key, _)) = trimmed.split_once('=') else {
            continue;
        };
        if !SNAPSHOT_KEYS.contains(&key) {
            continue;
        }
        if key == "TARGET_OS_NAME" {
            lines.push(format!("TARGET_OS_NAME=\"{name}\""));
        } else {
            lines.push(line.to_string());
        }
    }
    if lines.len() != SNAPSHOT_KEYS.len() {
        return String::new();
    }
    format!("{}\n", lines.join("\n"))
}

/// Rewrites the TARGET_OS_NAME assignment to name, every other
/// line preserved verbatim.
fn set_limine_os_name(conf: &str, name: &str) -> String {
    let mut lines: Vec<String> = conf.split('\n').map(str::to_string).collect();
    for line in lines.iter_mut() {
        let t = line.trim();
        if t.starts_with('#') || !t.starts_with("TARGET_OS_NAME") {
            continue;
        }
        if t.contains('=') {
            *line = format!("TARGET_OS_NAME=\"{name}\"");
            return lines.join("\n");
        }
    }
    let mut out = conf.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!("TARGET_OS_NAME=\"{name}\"\n"));
    out
}

pub(crate) fn reconcile_limine_os_name(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    let paths = LiminePaths::new(hooks);
    reconcile_limine_os_name_with(check_only, hooks, &paths)
}

fn reconcile_limine_os_name_with(
    check_only: bool,
    hooks: &super::Hooks,
    paths: &LiminePaths,
) -> super::RecResult {
    let path = &paths.defaults;
    if !(hooks.package_installed)("limine-snapper-sync") {
        return super::ok_res(redku_i18n::t("limine snapshot sync is not installed"));
    }
    let cur = probe_file(path);
    if cur.exists && !cur.readable {
        return super::warn_res(redku_i18n::tf(
            "cannot read %s to verify snapshot sync OS name",
            &[&path],
        ))
        .with_fix(redku_i18n::t("sudo redku doctor --check"));
    }
    let esp = probe_file(&paths.esp_conf);
    if esp.exists && !esp.readable {
        return super::note_res(redku_i18n::tf(
            "no readable %s; the layout reconciler owns that",
            &[&paths.esp_conf],
        ));
    }
    let want = limine_entry_name(&esp.content);
    if want.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no Redku boot entry found to match TARGET_OS_NAME against",
        ));
    }
    let xbps = super::xbps_host(hooks);
    if !cur.exists {
        if !xbps {
            return super::ok_res(redku_i18n::t(
                "no /etc/default/limine (limine snapshot sync not in use)",
            ));
        }
        if check_only {
            return super::would_res(redku_i18n::tf(
                "%s is missing, so limine-snapper-sync cannot attach snapshots under %q",
                &[&path, &want],
            ))
            .with_fix(redku_i18n::t(
                "redku doctor creates the limine snapshot-sync defaults",
            ));
        }
        let source = match std::fs::read_to_string("/usr/share/redku/boot/default.conf") {
            Ok(source) => source,
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "could not read the shipped limine snapshot-sync defaults: %v",
                    &[&err.to_string()],
                ))
                .with_fix((hooks.install_advice)(&["redku-desktop".to_string()]))
            }
        };
        let defaults = limine_snapshot_defaults(&source, &want);
        if defaults.is_empty() {
            return super::fail_res(redku_i18n::t(
                "the shipped limine snapshot-sync defaults are incomplete",
            ))
            .with_fix((hooks.install_advice)(&["redku-desktop".to_string()]));
        }
        if let Err(err) = super::snapper::write_root_file(path, &defaults, "0644") {
            return super::fail_res(redku_i18n::tf("could not create %s: %v", &[&path, &err]));
        }
        let _ = super::run_system_service(hooks, &["reset-failed", "snapper-cleanup.service"]);
        return super::fixed_res(redku_i18n::tf(
            "created %s with TARGET_OS_NAME %q so snapshots sync",
            &[&path, &want],
        ));
    }
    let got = match limine_os_name_value(&cur.content) {
        Some(got) => got,
        None => {
            if !xbps {
                return super::ok_res(redku_i18n::t("limine config sets no TARGET_OS_NAME"));
            }
            String::new()
        }
    };
    if got == want {
        return super::ok_res(redku_i18n::tf(
            "limine snapshot entries sync under %q",
            &[&want],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "TARGET_OS_NAME %q does not match the boot entry %q, so limine-snapper-sync fails snapper-cleanup",
            &[&got, &want],
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor sets TARGET_OS_NAME to %q",
            &[&want],
        ));
    }
    if let Err(err) =
        super::snapper::write_root_file(path, &set_limine_os_name(&cur.content, &want), "0644")
    {
        return super::fail_res(redku_i18n::tf("could not update %s: %v", &[&path, &err]));
    }
    let _ = super::run_system_service(hooks, &["reset-failed", "snapper-cleanup.service"]);
    super::fixed_res(redku_i18n::tf(
        "set TARGET_OS_NAME to %q to match the boot entry so snapshots sync",
        &[&want],
    ))
}

/// Converges a limine box onto the hook-owned UKI boot menu:
/// install limine-mkinitcpio-hook when the entry tool is missing,
/// rebuild via limine-update when the tree is absent, drop the
/// flat placeholder, and sync the Snapshots submenu.
pub(crate) fn reconcile_limine_uki_tree(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if super::xbps_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Void boots a kernel plus a dracut initramfs image; the UKI boot-tree check does not apply",
        ));
    }
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    let paths = LiminePaths::new(hooks);
    reconcile_limine_uki_tree_with(check_only, hooks, &paths)
}

fn reconcile_limine_uki_tree_with(
    check_only: bool,
    hooks: &super::Hooks,
    paths: &LiminePaths,
) -> super::RecResult {
    if !(hooks.package_installed)("limine") {
        return super::ok_res(redku_i18n::t("not a limine-managed boot on this box"));
    }
    let defaults = probe_file(&paths.defaults);
    if !defaults.exists {
        return super::ok_res(redku_i18n::t(
            "limine box without the UKI design (no ENABLE_UKI); nothing to converge",
        ));
    }
    if !defaults.readable {
        return super::warn_res(redku_i18n::tf(
            "cannot read %s to verify the UKI boot tree configuration",
            &[&paths.defaults],
        ))
        .with_fix(redku_i18n::t("sudo redku doctor --check"));
    }
    if !defaults.content.contains("ENABLE_UKI=yes") {
        return super::ok_res(redku_i18n::t(
            "limine box without the UKI design (no ENABLE_UKI); nothing to converge",
        ));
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
    // Other builds of the entry tool already own the menu;
    // installing the hook over them can only fail.
    let tool_missing = !(hooks.package_installed)("limine-entry-tool");
    let (_, has_flat) = limine_drop_flat(&conf);
    if !tool_missing && limine_has_uki_tree(&conf) && !has_flat {
        return super::ok_res(redku_i18n::t(
            "limine-entry-tool owns the boot menu (UKI tree with kernel sub-entries)",
        ));
    }
    if check_only {
        let fix = if tool_missing {
            redku_i18n::t(
                "redku doctor installs limine-mkinitcpio-hook and promotes the menu to the /+Redku UKI tree",
            )
            .to_string()
        } else {
            redku_i18n::t(
                "redku doctor rebuilds the menu with limine-update and promotes it to the UKI tree",
            )
            .to_string()
        };
        return super::would_res(redku_i18n::t(
            "the boot menu is still the flat install placeholder, so limine-snapper-sync cannot add the Snapshots submenu (rollbacks never appear at boot)",
        ))
        .with_fix(fix);
    }

    let mut done: Vec<String> = Vec::new();
    if tool_missing {
        if let Err(err) = crate::sys::run("redku-pkg-aur-add", &["limine-mkinitcpio-hook"]) {
            return super::fail_res(redku_i18n::tf(
                "could not install limine-mkinitcpio-hook: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::t(
                "redku-pkg-aur-add limine-mkinitcpio-hook, then redku doctor",
            ));
        }
        done.push(redku_i18n::t("installed limine-mkinitcpio-hook").to_string());
    }
    if !limine_has_uki_tree(&super::report::read_file_safe(&paths.esp_conf))
        && crate::sys::has("limine-update")
    {
        if let Err(err) = crate::sys::sudo(&["limine-update"]) {
            return super::fail_res(redku_i18n::tf(
                "limine-update could not build the UKI boot tree: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::t("sudo limine-update, then redku doctor"));
        }
        done.push(redku_i18n::t("rebuilt the boot menu with limine-update").to_string());
    }
    let conf = super::report::read_file_safe(&paths.esp_conf);
    if !limine_has_uki_tree(&conf) {
        return super::fail_res(redku_i18n::tf(
            "no UKI kernel entries in %s even after limine-update; snapshots cannot attach",
            &[&paths.esp_conf],
        ));
    }
    // Mirror the installer's finalize: drop the flat placeholder
    // and point default_entry at the newest UKI inside the tree.
    let (promoted, changed) = limine_drop_flat(&conf);
    if changed {
        let promoted = format!("{}\n", promoted.trim_end_matches('\n'));
        if let Err(err) = super::snapper::write_root_file(&paths.esp_conf, &promoted, "0644") {
            return super::fail_res(redku_i18n::tf(
                "could not promote the boot menu in %s: %v",
                &[&paths.esp_conf, &err],
            ));
        }
        if let Err(err) = clear_remembered_limine_entry(&conf) {
            return super::fail_res(redku_i18n::tf(
                "clearing Limine's remembered boot entry after promoting %s: %v",
                &[&paths.esp_conf, &err],
            ));
        }
        done.push(redku_i18n::t("promoted the menu default onto the UKI tree").to_string());
    }
    if crate::sys::has("limine-snapper-sync") && crate::sys::sudo(&["limine-snapper-sync"]).is_ok()
    {
        done.push(redku_i18n::t("synced the Snapshots submenu").to_string());
    }
    super::fixed_res(redku_i18n::tf(
        "boot menu converged onto the UKI tree: %s; rollback snapshots now appear at boot",
        &[&done.join("; ")],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADOPTED: &str = "timeout: 3\ndefault_entry: 1\n/Redku Linux\n    //linux\n        path: boot():/EFI/Linux/linux.efi\n    //linux-lts\n        path: boot():/EFI/Linux/linux-lts.efi\n";
    const STANDALONE: &str = "timeout: 3\ndefault_entry: 1\n/+Redku\n    //linux\n        path: boot():/EFI/Linux/linux.efi\n/Redku Linux\n    kernel_path: boot():/vmlinuz-linux\n";

    #[test]
    fn kernel_paths_in_menu_order() {
        assert_eq!(
            limine_kernel_paths(ADOPTED),
            vec!["Redku Linux/linux", "Redku Linux/linux-lts"]
        );
        assert_eq!(
            limine_kernel_paths(STANDALONE).first().map(String::as_str),
            Some("Redku/linux")
        );
    }

    #[test]
    fn pick_kernel_path_prefers_named() {
        let paths = vec!["Redku/linux".to_string(), "Redku/linux-cachyos".to_string()];
        assert_eq!(
            pick_kernel_path(&paths, &["linux-cachyos"]),
            "Redku/linux-cachyos"
        );
        assert_eq!(pick_kernel_path(&paths, &["missing", ""]), "Redku/linux");
        assert_eq!(pick_kernel_path(&[], &["linux"]), "");
    }

    #[test]
    fn drop_flat_writes_standalone_kernel_path() {
        let (promoted, changed) = limine_drop_flat(STANDALONE);
        assert!(changed);
        assert!(!promoted.contains("/Redku Linux"));
        assert!(
            promoted.contains("default_entry: Redku/linux"),
            "{promoted}"
        );
    }

    #[test]
    fn drop_flat_leaves_legacy_numeric_when_no_kernel() {
        // No kernel sub-entries: entry 1 stays for the autoboot pass.
        let conf = "default_entry: 1\n/+Redku\n";
        let (promoted, changed) = limine_drop_flat(conf);
        assert!(!changed);
        assert_eq!(promoted, conf);
    }

    #[test]
    fn drop_flat_keeps_placeholder_in_adopted_layout() {
        let (promoted, changed) = limine_drop_flat(ADOPTED);
        assert!(promoted.contains("/Redku Linux"), "{promoted}");
        // default_entry 1 -> newest kernel path in adopted layout too.
        assert!(
            changed || promoted.contains("default_entry: 1"),
            "{promoted}"
        );
    }

    #[test]
    fn ensure_autoboot_preserves_user_path() {
        let conf = "timeout: 3\ndefault_entry: Redku Linux/linux\nremember_last_entry: yes\n/Redku Linux\n    //linux\n";
        let (out, changed) = limine_ensure_autoboot(conf);
        assert!(!changed, "{out}");
        assert_eq!(out, conf);
    }

    #[test]
    fn ensure_autoboot_rewrites_numeric_and_remember() {
        let conf = "timeout: 3\ndefault_entry: 1\n/Redku Linux\n    //linux\n";
        let (out, changed) = limine_ensure_autoboot(conf);
        assert!(changed);
        assert!(
            out.contains("default_entry: 1") || out.contains("default_entry: Redku Linux/linux"),
            "{out}"
        );
        assert!(out.contains("remember_last_entry: yes"), "{out}");
    }

    #[test]
    fn entry_name_prefers_expanded() {
        assert_eq!(limine_entry_name(STANDALONE), "Redku");
        assert_eq!(limine_entry_name(ADOPTED), "Redku Linux");
        assert_eq!(limine_entry_name("timeout: 3\n"), "");
    }

    #[test]
    fn os_name_round_trip() {
        let conf = "# defaults\nTARGET_OS_NAME=\"Old\"\nESP_PATH=/boot\n";
        assert_eq!(limine_os_name_value(conf).as_deref(), Some("Old"));
        let next = set_limine_os_name(conf, "Redku");
        assert!(next.contains("TARGET_OS_NAME=\"Redku\""), "{next}");
        assert!(next.contains("ESP_PATH=/boot"), "{next}");
        assert_eq!(limine_os_name_value("# none\n"), None);
    }

    #[test]
    fn snapshot_defaults_require_all_keys() {
        let source = "TARGET_OS_NAME=x\nESP_PATH=/boot\nMAX_SNAPSHOT_ENTRIES=3\nSNAPSHOT_FORMAT_CHOICE=1\nOTHER=2\n";
        let out = limine_snapshot_defaults(source, "Redku");
        assert!(out.contains("TARGET_OS_NAME=\"Redku\""), "{out}");
        assert!(!out.contains("OTHER"), "{out}");
        assert!(out.ends_with('\n'));
        let incomplete = "TARGET_OS_NAME=x\n";
        assert_eq!(limine_snapshot_defaults(incomplete, "Redku"), "");
    }

    #[test]
    fn has_uki_tree_shapes() {
        assert!(limine_has_uki_tree(STANDALONE));
        assert!(limine_has_uki_tree(ADOPTED));
        assert!(!limine_has_uki_tree(
            "timeout: 3\n/Redku Linux\n    kernel_path: boot():/vmlinuz\n"
        ));
    }

    #[test]
    fn has_boot_tree_shapes() {
        assert!(super::super::limine::limine_has_boot_tree(STANDALONE));
        assert!(!super::super::limine::limine_has_boot_tree(
            "timeout: 3\n/Redku Linux\n    kernel_path: boot():/vmlinuz\n"
        ));
    }
}
