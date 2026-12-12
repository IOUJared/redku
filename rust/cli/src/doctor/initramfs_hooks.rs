//! The initramfs HOOKS drop-in reconcilers, mirroring
//! `doctor/reconcile_initramfs.go`: the GPU trim (drop
//! denylisted nouveau from autodetect) and console keys (unlock
//! prompt follows the console layout, Num Lock on) hooks, each
//! inserted at the one position where it takes effect.

const INITRAMFS_DROP_IN: &str = "/etc/mkinitcpio.conf.d/redku.conf";
const GPU_TRIM_HOOK: &str = "/usr/lib/initcpio/install/redku-gpu-trim";
const GPU_TRIM_NAME: &str = "redku-gpu-trim";
const CONSOLE_KEYS_INSTALL_HOOK: &str = "/usr/lib/initcpio/install/redku-console-keys";
const CONSOLE_KEYS_RUNTIME_HOOK: &str = "/usr/lib/initcpio/hooks/redku-console-keys";
const CONSOLE_KEYS_NAME: &str = "redku-console-keys";

/// Inserts `name` into a HOOKS= line right after `anchor`, and
/// reports whether it changed anything. A line without the
/// anchor is left alone.
fn with_hook_after(conf: &str, anchor: &str, name: &str) -> (String, bool) {
    let mut lines: Vec<String> = conf.split('\n').map(str::to_string).collect();
    let mut changed = false;
    for line in lines.iter_mut() {
        if !line.trim().starts_with("HOOKS=(") {
            continue;
        }
        let Some(open) = line.find('(') else {
            continue;
        };
        let Some(shut) = line.rfind(')') else {
            continue;
        };
        if shut < open {
            continue;
        }
        let hooks: Vec<&str> = line[open + 1..shut].split_whitespace().collect();
        if hooks.contains(&name) {
            continue;
        }
        let Some(at) = hooks.iter().position(|h| *h == anchor) else {
            continue;
        };
        let mut trimmed: Vec<&str> = Vec::with_capacity(hooks.len() + 1);
        trimmed.extend_from_slice(&hooks[..=at]);
        trimmed.push(name);
        trimmed.extend_from_slice(&hooks[at + 1..]);
        *line = format!("{}{}{}", &line[..=open], trimmed.join(" "), &line[shut..]);
        changed = true;
    }
    if !changed {
        return (conf.to_string(), false);
    }
    (lines.join("\n"), true)
}

/// Inserts redku-gpu-trim right after autodetect: the hook edits
/// autodetect's allowlist, which only exists once autodetect ran
/// and is only read by the hooks after it.
fn with_gpu_trim(conf: &str) -> (String, bool) {
    with_hook_after(conf, "autodetect", GPU_TRIM_NAME)
}

/// Inserts redku-console-keys right after udev: the hook must run
/// before Plymouth starts.
fn with_console_keys(conf: &str) -> (String, bool) {
    with_hook_after(conf, "udev", CONSOLE_KEYS_NAME)
}

fn mkinitcpio_host() -> bool {
    crate::sys::has("mkinitcpio")
}

pub(crate) fn reconcile_initramfs_gpu_trim(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if super::dnf_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Fedora uses dracut; this image-trim check does not apply",
        ));
    }
    if super::xbps_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Void boots a kernel plus a dracut initramfs image; the mkinitcpio GPU-trim check does not apply",
        ));
    }
    if !mkinitcpio_host() {
        return super::ok_res(redku_i18n::t(
            "mkinitcpio does not manage the initramfs on this host",
        ));
    }
    if !crate::sys::exists(GPU_TRIM_HOOK) {
        return super::ok_res(redku_i18n::t(
            "the initramfs GPU trim hook is not installed yet",
        ));
    }
    let conf = super::report::read_file_safe(INITRAMFS_DROP_IN);
    if !conf.contains("HOOKS=(") {
        return super::ok_res(redku_i18n::t("no Redku initramfs HOOKS drop-in to trim"));
    }
    let (next, changed) = with_gpu_trim(&conf);
    if !changed {
        return super::ok_res(redku_i18n::t(
            "the initramfs leaves the denylisted nouveau driver out",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "the initramfs still carries the denylisted nouveau driver and its GSP firmware (~107 MiB per kernel image, which is what fills a 2 GiB boot partition and strands a kernel update on the old image)",
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor  (adds %s to %s and rebuilds the images)",
            &[&GPU_TRIM_NAME, &INITRAMFS_DROP_IN],
        ));
    }
    if let Err(err) =
        super::snapper::write_root_file(INITRAMFS_DROP_IN, &format!("{next}\n"), "0644")
    {
        return super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&INITRAMFS_DROP_IN, &err],
        ))
        .with_fix(redku_i18n::t("re-run with sudo access"));
    }
    if let Err(err) = super::nvidia_modeset::rebuild_initramfs(hooks) {
        return super::fail_res(redku_i18n::tf(
            "added %s to %s, but the image rebuild failed: %v",
            &[&GPU_TRIM_NAME, &INITRAMFS_DROP_IN, &err],
        ))
        .with_fix(redku_i18n::t(
            "sudo limine-mkinitcpio || sudo mkinitcpio -P",
        ));
    }
    super::fixed_res(redku_i18n::t(
        "dropped the denylisted nouveau driver from the initramfs and rebuilt the kernel images (~107 MiB of boot partition back per kernel)",
    ))
}

pub(crate) fn reconcile_initramfs_console_keys(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if super::dnf_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Fedora uses dracut; this console-key image check does not apply",
        ));
    }
    if super::xbps_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Void boots a kernel plus a dracut initramfs image; the mkinitcpio console-key check does not apply",
        ));
    }
    if !mkinitcpio_host() {
        return super::ok_res(redku_i18n::t(
            "mkinitcpio does not manage the initramfs on this host",
        ));
    }
    if !crate::sys::exists(CONSOLE_KEYS_INSTALL_HOOK)
        || !crate::sys::exists(CONSOLE_KEYS_RUNTIME_HOOK)
    {
        return super::ok_res(redku_i18n::t(
            "the initramfs console-key hook is not installed yet",
        ));
    }
    let conf = super::report::read_file_safe(INITRAMFS_DROP_IN);
    if !conf.contains("HOOKS=(") {
        return super::ok_res(redku_i18n::t("no Redku initramfs HOOKS drop-in to update"));
    }
    let (next, changed) = with_console_keys(&conf);
    if !changed {
        return super::ok_res(redku_i18n::t(
            "the initramfs unlock prompt reads keys in the user's console layout with Num Lock on",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "the initramfs unlock prompt can fall back to a US layout with Num Lock off, so a passphrase set in the installer is rejected at boot",
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor  (adds %s to %s and rebuilds the images)",
            &[&CONSOLE_KEYS_NAME, &INITRAMFS_DROP_IN],
        ));
    }
    if let Err(err) =
        super::snapper::write_root_file(INITRAMFS_DROP_IN, &format!("{next}\n"), "0644")
    {
        return super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&INITRAMFS_DROP_IN, &err],
        ))
        .with_fix(redku_i18n::t("re-run with sudo access"));
    }
    if let Err(err) = super::nvidia_modeset::rebuild_initramfs(hooks) {
        return super::fail_res(redku_i18n::tf(
            "added %s to %s, but the image rebuild failed: %v",
            &[&CONSOLE_KEYS_NAME, &INITRAMFS_DROP_IN, &err],
        ))
        .with_fix(redku_i18n::t(
            "sudo limine-mkinitcpio || sudo mkinitcpio -P",
        ));
    }
    super::fixed_res(redku_i18n::t(
        "the initramfs unlock prompt now reads keys in the user's console layout with Num Lock on; rebuilt the kernel images",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_gpu_trim_cases() {
        let conf = "HOOKS=(base udev autodetect modconf block filesystems fsck)\n";
        let (out, changed) = with_gpu_trim(conf);
        assert!(changed);
        assert_eq!(
            out,
            "HOOKS=(base udev autodetect redku-gpu-trim modconf block filesystems fsck)\n"
        );
        // Already present: no change.
        let (out2, changed2) = with_gpu_trim(&out);
        assert!(!changed2 && out2 == out);
        // No autodetect: left alone.
        let conf = "HOOKS=(base udev modconf)\n";
        let (out3, changed3) = with_gpu_trim(conf);
        assert!(!changed3 && out3 == conf);
    }

    #[test]
    fn with_console_keys_cases() {
        let conf = "HOOKS=(base udev autodetect modconf)\n";
        let (out, changed) = with_console_keys(conf);
        assert!(changed);
        assert_eq!(
            out,
            "HOOKS=(base udev redku-console-keys autodetect modconf)\n"
        );
        let (out2, changed2) = with_console_keys(&out);
        assert!(!changed2 && out2 == out);
    }

    #[test]
    fn hooks_line_variants() {
        // Leading whitespace and trailing comment survive the splice.
        let conf = "  HOOKS=(autodetect udev) # mine\n";
        let (out, changed) = with_gpu_trim(conf);
        assert!(changed);
        assert_eq!(out, "  HOOKS=(autodetect redku-gpu-trim udev) # mine\n");
        // Malformed line (no close paren) is untouched.
        let conf = "HOOKS=(autodetect udev\n";
        let (out, changed) = with_gpu_trim(conf);
        assert!(!changed && out == conf);
    }
}
