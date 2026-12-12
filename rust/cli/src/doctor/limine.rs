//! Limine boot-menu layout and UEFI entry reconcilers, mirroring
//! `doctor/reconcile_limine.go`: the tool-managed
//! /boot/limine.conf layout (shadow migration, legacy bootloader
//! retirement) and the missing-NVRAM-entry restore, plus the
//! shared Limine helpers the other limine modules use.

use std::collections::HashSet;
use std::path::PathBuf;

pub(crate) const LIMINE_ESP_CONF: &str = "/boot/limine.conf";
pub(crate) const LIMINE_SHADOW: &str = "/boot/limine/limine.conf";
pub(crate) const LIMINE_LEGACY_EFI: &str = "/boot/EFI/limine/limine.efi";
pub(crate) const LIMINE_TOOL_EFI: &str = "/boot/EFI/limine/limine_x64.efi";
pub(crate) const LIMINE_DEFAULTS_PATH: &str = "/etc/default/limine";

/// The branding globals, mirroring system/boot/limine/limine.conf:
/// keep the two in sync so a doctored box matches a fresh install.
const LIMINE_BRANDING: &str = "timeout: 3\ndefault_entry: 1\nremember_last_entry: yes\ninterface_branding: Redku Bootloader\ninterface_branding_color: C75D2B\ninterface_help_color: C75D2B\nhash_mismatch_panic: no\n\nterm_background: 060607\nbackdrop: 060607\nterm_palette: 060607;EAE2D5;C75D2B;3A3630;88A57D;C75D2B;8C857A;EAE2D5\nterm_palette_bright: 141210;EAE2D5;C75D2B;3A3630;88A57D;C75D2B;8C857A;EAE2D5\nterm_foreground: EAE2D5\nterm_foreground_bright: EAE2D5\nterm_background_bright: 141210\n";

/// The limine paths a reconciler looks at. Go's package vars are
/// fields here so tests point them at a temp ESP.
#[derive(Debug, Clone)]
pub(crate) struct LiminePaths {
    pub esp_conf: String,
    pub shadow: String,
    pub legacy_efi: String,
    pub tool_efi: String,
    pub defaults: String,
}

impl LiminePaths {
    pub(crate) fn new(hooks: &super::Hooks) -> LiminePaths {
        LiminePaths {
            esp_conf: LIMINE_ESP_CONF.to_string(),
            shadow: LIMINE_SHADOW.to_string(),
            legacy_efi: LIMINE_LEGACY_EFI.to_string(),
            tool_efi: limine_efi_path(hooks),
            defaults: LIMINE_DEFAULTS_PATH.to_string(),
        }
    }
}

/// Whether Redku's Limine tooling manages this boot.
pub(crate) fn limine_managed_boot(hooks: &super::Hooks) -> bool {
    if super::dnf_host(hooks) {
        return false;
    }
    if super::has_pacman(hooks) {
        return crate::sys::has("limine-entry-tool") || crate::sys::has("limine-mkinitcpio");
    }
    matches!((hooks.package_manager)(), Ok(m) if m == "xbps") && (hooks.package_installed)("limine")
}

pub(crate) fn unmanaged_boot_result(hooks: &super::Hooks) -> super::RecResult {
    if super::dnf_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Fedora uses GRUB; this boot-menu check does not apply",
        ));
    }
    super::ok_res(redku_i18n::t(
        "Redku's Limine tooling does not manage this boot",
    ))
}

pub(crate) fn limine_efi_path(hooks: &super::Hooks) -> String {
    if super::xbps_host(hooks) {
        "/boot/EFI/redku/BOOTX64.EFI".to_string()
    } else {
        LIMINE_TOOL_EFI.to_string()
    }
}

pub(crate) fn limine_efi_loader(hooks: &super::Hooks) -> String {
    if super::xbps_host(hooks) {
        "\\EFI\\redku\\BOOTX64.EFI".to_string()
    } else {
        "\\EFI\\limine\\limine_x64.efi".to_string()
    }
}

/// Checks whether path exists, distinguishing genuine absence
/// (ENOENT) from access or I/O errors.
pub(crate) fn probe_presence(path: &str) -> Result<bool, std::io::Error> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// One probed file: content, existence, readability, and the
/// inspection error when unreadable for a non-ENOENT reason.
pub(crate) struct ProbeFile {
    pub content: String,
    pub exists: bool,
    pub readable: bool,
    pub error: Option<std::io::Error>,
}

pub(crate) fn probe_file(path: &str) -> ProbeFile {
    match std::fs::read(path) {
        Ok(bytes) => ProbeFile {
            content: String::from_utf8_lossy(&bytes).into_owned(),
            exists: true,
            readable: true,
            error: None,
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => ProbeFile {
            content: String::new(),
            exists: false,
            readable: false,
            error: None,
        },
        Err(err) => ProbeFile {
            content: String::new(),
            exists: true,
            readable: false,
            error: Some(err),
        },
    }
}

pub(crate) fn is_hex4(s: &str) -> bool {
    s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit())
}

pub(crate) fn efibootmgr_output() -> String {
    crate::sys::run_out("efibootmgr", &[]).unwrap_or_default()
}

pub(crate) fn efibootmgr_verbose() -> String {
    crate::sys::run_out("efibootmgr", &["-v"]).unwrap_or_default()
}

/// The loader label of an efibootmgr entry line ("Limine"), or ""
/// when the line is not a boot entry.
pub(crate) fn limine_boot_label(line: &str) -> String {
    if line.len() < 8 || !is_hex4(&line[4..8]) {
        return String::new();
    }
    let rest = line[8..].strip_prefix('*').unwrap_or(&line[8..]).trim();
    if let Some((label, _)) = rest.split_once('\t') {
        return label.trim().to_string();
    }
    rest.split_whitespace().next().unwrap_or("").to_string()
}

/// NVRAM boot numbers whose loader is the legacy hand-copied
/// \EFI\limine\limine.efi (never limine_x64.efi).
pub(crate) fn stale_limine_boot_nums(efibootmgr: &str) -> Vec<String> {
    let mut nums = Vec::new();
    for line in efibootmgr.lines() {
        if !line.starts_with("Boot") || line.len() < 8 {
            continue;
        }
        let num = &line[4..8];
        if !is_hex4(num) {
            continue;
        }
        if line.contains("\\limine.efi") {
            nums.push(num.to_string());
        }
    }
    nums
}

/// Whether any active NVRAM entry boots the package-refreshed
/// limine (label "Limine" or a loader path to limine_x64.efi /
/// the Void redku path), but NOT the legacy entry.
pub(crate) fn has_ryoku_boot_entry(efibootmgr: &str) -> bool {
    for line in efibootmgr.lines() {
        if line.len() < 9
            || !line.starts_with("Boot")
            || !is_hex4(&line[4..8])
            || !line[8..].starts_with('*')
        {
            continue;
        }
        let lower = line.to_lowercase();
        if lower.contains("\\limine_x64.efi")
            || lower.contains("\\efi\\redku\\bootx64.efi")
            || limine_boot_label(line) == "Limine"
        {
            return true;
        }
    }
    false
}

/// Derives the efibootmgr --disk and --part from the ESP mount
/// source, its parent-disk name, and the partition number.
pub(crate) fn parse_esp_disk_part(
    source: &str,
    pkname: &str,
    partition: &str,
) -> Option<(String, String)> {
    let source = source.trim();
    let pkname = pkname.trim();
    let part = partition.trim();
    if !source.starts_with("/dev/") || pkname.is_empty() || part.is_empty() {
        return None;
    }
    Some((format!("/dev/{pkname}"), part.to_string()))
}

fn esp_disk_part() -> Option<(String, String)> {
    let src = crate::sys::run_out("findmnt", &["-n", "-o", "SOURCE", "--target", "/boot"])
        .ok()?
        .trim()
        .to_string();
    let pk = crate::sys::run_out("lsblk", &["-no", "PKNAME", &src]).ok()?;
    let base = src.rsplit('/').next().unwrap_or(&src);
    let partition = super::report::read_file_safe(&format!("/sys/class/block/{base}/partition"));
    parse_esp_disk_part(&src, &pk, &partition)
}

/// Writes the UEFI boot entry the installer writes.
pub(crate) fn register_ryoku_boot_entry(hooks: &super::Hooks) -> Result<(), String> {
    let (disk, part) = esp_disk_part().ok_or_else(|| {
        redku_i18n::t("could not determine the ESP disk and partition").to_string()
    })?;
    crate::sys::sudo(&[
        "efibootmgr",
        "--create",
        "--disk",
        &disk,
        "--part",
        &part,
        "--label",
        "Redku",
        "--loader",
        &limine_efi_loader(hooks),
        "--unicode",
    ])
}

/// Stage + `sudo cp` (the ESP is vfat: no owners to set).
pub(crate) fn write_boot_file(path: &str, contents: &str) -> Result<(), String> {
    use std::io::Write as _;
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp: PathBuf = std::env::temp_dir().join(format!(
        "redku-limine-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let write = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        file.write_all(contents.as_bytes())
            .map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    let result = crate::sys::sudo(&["cp", &tmp.to_string_lossy(), path]);
    let _ = std::fs::remove_file(&tmp);
    result
}

fn uefi_boot() -> bool {
    std::fs::metadata("/sys/firmware/efi").is_ok()
}

fn clear_limine_last_booted_entry() -> Result<(), String> {
    crate::limine_efi::clear_last_booted_entry_with_sudo(
        crate::limine_efi::EFI_VARS_DIR,
        &|args: &[&str]| crate::sys::sudo(args),
    )
}

/// Clears Limine's remembered entry when it remembers and this is
/// a UEFI boot.
pub(crate) fn clear_remembered_limine_entry(conf: &str) -> Result<(), String> {
    if !limine_remembers_last_entry(conf) || !uefi_boot() {
        return Ok(());
    }
    clear_limine_last_booted_entry()
}

pub(crate) fn limine_remembers_last_entry(conf: &str) -> bool {
    for line in conf.lines() {
        if let Some(value) = line.trim().strip_prefix("remember_last_entry:") {
            return value.trim().eq_ignore_ascii_case("yes");
        }
    }
    false
}

// ---- the layout reconciler -----------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutOutcome {
    Skip,
    Ok,
    Unreadable,
    Migrate,
}

/// The slice of /boot the layout reconciler looks at.
#[derive(Debug, Default)]
struct LimineLayoutState {
    limine_installed: bool,
    esp_conf_exists: bool,
    esp_conf: String,
    esp_conf_readable: bool,
    shadow_exists: bool,
    shadow_conf: String,
    shadow_readable: bool,
    legacy_efi_exists: bool,
    legacy_efi_inaccessible: bool,
    tool_efi_exists: bool,
    tool_efi_inaccessible: bool,
    permission_denied: bool,
    other_inspection_error: bool,
    installer_tool: bool,
}

impl LimineLayoutState {
    fn record_inspection_error(&mut self, err: Option<std::io::Error>) {
        let Some(err) = err else { return };
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            self.permission_denied = true;
        } else {
            self.other_inspection_error = true;
        }
    }
}

/// Picks the branch from observed state. Pure, no IO.
fn plan_limine_layout(s: &LimineLayoutState, paths: &LiminePaths) -> (LayoutOutcome, Vec<String>) {
    if !s.limine_installed {
        return (LayoutOutcome::Skip, Vec::new());
    }
    if (s.esp_conf_exists && !s.esp_conf_readable)
        || (s.shadow_exists && !s.shadow_readable)
        || s.legacy_efi_inaccessible
        || s.tool_efi_inaccessible
    {
        return (LayoutOutcome::Unreadable, Vec::new());
    }
    if !s.esp_conf_exists && !s.shadow_exists {
        return (LayoutOutcome::Skip, Vec::new());
    }
    let mut actions = Vec::new();
    if s.shadow_exists {
        actions.push(redku_i18n::tf(
            "merge %s into %s and remove it (it shadows the generated boot entries: kernels, snapshots)",
            &[&paths.shadow, &paths.esp_conf],
        ));
    } else if limine_has_boot_tree(&s.esp_conf) {
        if limine_default_entry(&s.esp_conf) == "1" {
            actions.push(redku_i18n::t(
                "point default_entry at the newest kernel (entry 1 is the Redku directory, which cannot autoboot)",
            ).to_string());
        }
        if limine_dirty_root(&s.esp_conf) {
            actions.push(redku_i18n::t(
                "strip the leftover boot stanza from the Redku boot-menu directory (a directory that is also a boot entry cannot autoboot; the countdown loops)",
            ).to_string());
        }
    }
    if s.legacy_efi_exists {
        actions.push(redku_i18n::tf(
            "retire the stale hand-copied bootloader %s for the package-refreshed %s",
            &[&paths.legacy_efi, &paths.tool_efi],
        ));
    }
    if actions.is_empty() {
        (LayoutOutcome::Ok, actions)
    } else {
        (LayoutOutcome::Migrate, actions)
    }
}

fn gather_limine_layout_state(hooks: &super::Hooks, paths: &LiminePaths) -> LimineLayoutState {
    let mut s = LimineLayoutState {
        limine_installed: (hooks.package_installed)("limine"),
        installer_tool: crate::sys::has("limine-install"),
        ..Default::default()
    };
    let esp = probe_file(&paths.esp_conf);
    s.esp_conf = esp.content;
    s.esp_conf_exists = esp.exists;
    s.esp_conf_readable = esp.readable;
    s.record_inspection_error(esp.error);
    let shadow = probe_file(&paths.shadow);
    s.shadow_conf = shadow.content;
    s.shadow_exists = shadow.exists;
    s.shadow_readable = shadow.readable;
    s.record_inspection_error(shadow.error);
    match probe_presence(&paths.legacy_efi) {
        Ok(exists) => s.legacy_efi_exists = exists,
        Err(err) => {
            s.legacy_efi_inaccessible = true;
            s.record_inspection_error(Some(err));
        }
    }
    match probe_presence(&paths.tool_efi) {
        Ok(exists) => s.tool_efi_exists = exists,
        Err(err) => {
            s.tool_efi_inaccessible = true;
            s.record_inspection_error(Some(err));
        }
    }
    s
}

pub(crate) fn reconcile_limine_layout(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    let paths = LiminePaths::new(hooks);
    reconcile_limine_layout_with(check_only, hooks, &paths)
}

fn reconcile_limine_layout_with(
    check_only: bool,
    hooks: &super::Hooks,
    paths: &LiminePaths,
) -> super::RecResult {
    let st = gather_limine_layout_state(hooks, paths);
    let (outcome, actions) = plan_limine_layout(&st, paths);
    match outcome {
        LayoutOutcome::Skip => {
            return super::ok_res(redku_i18n::t("not a limine-managed boot on this box"))
        }
        LayoutOutcome::Unreadable => {
            let conf_unreadable = (st.esp_conf_exists && !st.esp_conf_readable)
                || (st.shadow_exists && !st.shadow_readable);
            let efi_inaccessible = st.legacy_efi_inaccessible || st.tool_efi_inaccessible;
            let detail = match (conf_unreadable, efi_inaccessible) {
                (true, true) => "cannot read limine config or inspect bootloader binaries under /boot to verify the boot menu layout",
                (false, true) => "cannot inspect limine bootloader binaries under /boot to verify the boot menu layout",
                _ => "cannot read the limine config under /boot to verify the boot menu layout",
            };
            return super::inspection_res(
                st.permission_denied && !st.other_inspection_error,
                redku_i18n::t(detail),
            )
            .with_fix(redku_i18n::t("sudo redku doctor --check"));
        }
        LayoutOutcome::Ok => {
            return super::ok_res(redku_i18n::t(
                "boot menu lives in /boot/limine.conf; nothing shadows it",
            ))
        }
        LayoutOutcome::Migrate => {}
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "limine boot layout needs migration: %s",
            &[&actions.join("; ")],
        ))
        .with_fix(redku_i18n::t("redku doctor (applies the migration)"));
    }
    migrate_limine_layout(hooks, paths, &st)
}

/// Applies the plan: config first, then the binary. Every step is
/// separately recoverable; the box stays bootable at any
/// interruption point.
fn migrate_limine_layout(
    hooks: &super::Hooks,
    paths: &LiminePaths,
    st: &LimineLayoutState,
) -> super::RecResult {
    let active_conf = if st.shadow_exists {
        st.shadow_conf.clone()
    } else {
        st.esp_conf.clone()
    };
    let mut done: Vec<String> = Vec::new();

    let needs_merge = st.shadow_exists
        || (limine_has_boot_tree(&st.esp_conf)
            && (limine_default_entry(&st.esp_conf) == "1" || limine_dirty_root(&st.esp_conf)));
    if needs_merge {
        let merged = merge_limine_conf(&st.esp_conf, &st.shadow_conf);
        if st.esp_conf_exists {
            let _ = crate::sys::run(
                "sudo",
                &[
                    "cp",
                    &paths.esp_conf,
                    &format!("{}.redku-bak", paths.esp_conf),
                ],
            );
        }
        if let Err(err) = write_boot_file(&paths.esp_conf, &merged) {
            return super::fail_res(redku_i18n::tf("writing %s: %v", &[&paths.esp_conf, &err]))
                .with_fix(redku_i18n::t(
                    "re-run with sudo available; the old configs were left untouched",
                ));
        }
        if let Err(err) = clear_remembered_limine_entry(&active_conf) {
            return super::fail_res(redku_i18n::tf(
                "clearing Limine's remembered boot entry after migrating %s: %v",
                &[&paths.esp_conf, &err],
            ));
        }
        done.push(redku_i18n::tf(
            "merged boot menu into %s",
            &[&paths.esp_conf],
        ));
        if st.shadow_exists {
            if let Err(err) = crate::sys::run("sudo", &["rm", "-f", &paths.shadow]) {
                return super::fail_res(redku_i18n::tf(
                    "removing the shadowing %s: %v (the merged config is written, but limine still reads the shadow)",
                    &[&paths.shadow, &err],
                ))
                .with_fix(redku_i18n::tf("sudo rm %s", &[&paths.shadow]));
            }
            let _ = crate::sys::run("sudo", &["rmdir", "/boot/limine"]);
            done.push(redku_i18n::tf("removed the shadowing %s", &[&paths.shadow]));
        }
    }

    if st.legacy_efi_exists {
        // Retire the legacy bootloader only once a live NVRAM
        // entry loads the package-refreshed binary.
        if st.installer_tool {
            if let Err(err) = crate::sys::run("sudo", &["limine-install"]) {
                return super::warn_res(redku_i18n::tf(
                    "boot menu migrated (%s), but limine-install failed: %v",
                    &[&done.join("; "), &err],
                ))
                .with_fix(redku_i18n::tf(
                    "sudo limine-install, then sudo rm %s",
                    &[&paths.legacy_efi],
                ));
            }
        } else if crate::sys::exists("/usr/share/limine/BOOTX64.EFI") {
            if let Err(err) = crate::sys::run(
                "sudo",
                &["cp", "/usr/share/limine/BOOTX64.EFI", &paths.tool_efi],
            ) {
                return super::warn_res(redku_i18n::tf(
                    "boot menu migrated (%s), but could not deploy %s: %v",
                    &[&done.join("; "), &paths.tool_efi, &err],
                ))
                .with_fix(redku_i18n::tf(
                    "sudo cp /usr/share/limine/BOOTX64.EFI %s",
                    &[&paths.tool_efi],
                ));
            }
            if !has_ryoku_boot_entry(&efibootmgr_output()) {
                if let Err(err) = register_ryoku_boot_entry(hooks) {
                    return super::warn_res(redku_i18n::tf(
                        "boot menu migrated (%s), but could not register a boot entry for %s (%v); left the current entry in place so the machine still boots",
                        &[&done.join("; "), &paths.tool_efi, &err],
                    ))
                    .with_fix(redku_i18n::t(
                        "install limine-mkinitcpio-hook, then redku doctor",
                    ));
                }
            }
        }
        if crate::sys::exists(&paths.tool_efi) && has_ryoku_boot_entry(&efibootmgr_output()) {
            for boot in stale_limine_boot_nums(&efibootmgr_output()) {
                let _ = crate::sys::run("sudo", &["efibootmgr", "-q", "-b", &boot, "-B"]);
            }
            if let Err(err) = crate::sys::run("sudo", &["rm", "-f", &paths.legacy_efi]) {
                return super::warn_res(redku_i18n::tf(
                    "boot menu migrated (%s), but could not remove the stale %s: %v",
                    &[&done.join("; "), &paths.legacy_efi, &err],
                ))
                .with_fix(redku_i18n::tf("sudo rm %s", &[&paths.legacy_efi]));
            }
            done.push(
                redku_i18n::t("bootloader binary now on the package-refreshed path").to_string(),
            );
        }
    }

    // The shadow may have carried a Windows chainload block;
    // re-assert it against the merged config. Best-effort.
    if crate::sys::has("redku-windows-entry") {
        let _ = crate::sys::run("sudo", &["redku-windows-entry", "sync"]);
    }

    super::fixed_res(redku_i18n::tf(
        "%s (snapshots and new kernels appear in the boot menu from the next boot)",
        &[&done.join("; ")],
    ))
}

/// Has limine-mkinitcpio-hook taken over the file? Either the
/// standalone expanded directory ("/+Redku") or the adopted flat
/// "/Redku Linux" placeholder with "//<kernel>" sub-entries.
pub(crate) fn limine_has_boot_tree(conf: &str) -> bool {
    for line in conf.lines() {
        if line.starts_with("/+") || line.trim_start().starts_with("//") {
            return true;
        }
    }
    false
}

pub(crate) fn limine_default_entry(conf: &str) -> String {
    for line in conf.lines() {
        if let Some(value) = line.trim().strip_prefix("default_entry:") {
            return value.trim().to_string();
        }
    }
    String::new()
}

const PLACEHOLDER_BODY_KEYS: &[&str] = &[
    "protocol:",
    "kernel_path:",
    "module_path:",
    "path:",
    "cmdline:",
];

pub(crate) fn limine_dirty_root(conf: &str) -> bool {
    strip_limine_placeholder_body(conf) != conf
}

/// Removes the flat-placeholder boot stanza wedged under the
/// "/Redku Linux" directory title (keeping title, comments, and
/// sub-entries). No-op unless the placeholder is a directory.
pub(crate) fn strip_limine_placeholder_body(conf: &str) -> String {
    let lines: Vec<&str> = conf.split('\n').collect();
    let Some(start) = lines.iter().position(|l| *l == "/Redku Linux") else {
        return conf.to_string();
    };
    let mut drop: HashSet<usize> = HashSet::new();
    let mut is_dir = false;
    for (i, raw) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = raw.trim();
        if trimmed.starts_with("//") {
            is_dir = true;
            break;
        }
        if raw.starts_with('/') {
            break;
        }
        if trimmed.is_empty() || PLACEHOLDER_BODY_KEYS.iter().any(|k| trimmed.starts_with(k)) {
            drop.insert(i);
        }
    }
    if !is_dir || drop.is_empty() {
        return conf.to_string();
    }
    lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop.contains(i))
        .map(|(_, l)| *l)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Global options the canonical branding header owns.
const LIMINE_BRANDED_KEYS: &[&str] = &[
    "timeout:",
    "default_entry:",
    "remember_last_entry:",
    "interface_branding:",
    "interface_branding_color:",
    "interface_branding_colour:",
    "interface_help_color:",
    "interface_help_colour:",
    "interface_help_color_bright:",
    "interface_help_colour_bright:",
    "hash_mismatch_panic:",
    "term_background:",
    "backdrop:",
    "wallpaper:",
    "term_palette:",
    "term_palette_bright:",
    "term_foreground:",
    "term_foreground_bright:",
    "term_background_bright:",
];

/// The only globals set over a user's value.
const LIMINE_FORCED_KEYS: &[&str] = &["interface_branding:", "hash_mismatch_panic:"];

fn limine_line_key(trimmed: &str) -> String {
    match trimmed.find(':') {
        Some(i) => trimmed[..=i].to_lowercase(),
        None => String::new(),
    }
}

fn limine_branded_key(trimmed_line: &str) -> bool {
    let lower = trimmed_line.to_lowercase();
    LIMINE_BRANDED_KEYS.iter().any(|k| lower.starts_with(k))
}

fn limine_forced_key(trimmed: &str) -> bool {
    let k = limine_line_key(trimmed);
    LIMINE_FORCED_KEYS.contains(&k.as_str())
}

/// prelude (global options before the first menu entry) and body
/// (the first "/" entry line to EOF, verbatim).
pub(crate) fn split_limine_conf(conf: &str) -> (String, String) {
    let lines: Vec<&str> = conf.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with('/') {
            return (lines[..i].join("\n"), lines[i..].join("\n"));
        }
    }
    (conf.to_string(), String::new())
}

/// Builds the migrated /boot/limine.conf: the canonical branding
/// header, then non-branding globals the base prelude carried,
/// then the base's entries verbatim, autoboot ensured.
pub(crate) fn merge_limine_conf(esp_conf: &str, shadow_conf: &str) -> String {
    let base = if !limine_has_boot_tree(esp_conf) && !shadow_conf.is_empty() {
        shadow_conf
    } else {
        esp_conf
    };
    let (prelude, body) = split_limine_conf(base);
    let body = strip_limine_placeholder_body(&body);

    let mut base_branded: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut extras: Vec<&str> = Vec::new();
    for line in prelude.split('\n') {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if limine_branded_key(t) {
            let k = limine_line_key(t);
            base_branded.entry(k).or_insert_with(|| line.to_string());
            continue;
        }
        extras.push(line);
    }

    let mut out = String::new();
    out.push_str("# Redku limine config -- branding globals + generated entries. managed by\n");
    out.push_str("# limine-mkinitcpio-hook / limine-snapper-sync (entries) and redku (globals).\n");
    let mut emitted: HashSet<String> = HashSet::new();
    for line in LIMINE_BRANDING.trim_end_matches('\n').split('\n') {
        let t = line.trim();
        if limine_branded_key(t) {
            let k = limine_line_key(t);
            emitted.insert(k.clone());
            if !limine_forced_key(t) {
                if let Some(bl) = base_branded.get(&k) {
                    out.push_str(bl);
                    out.push('\n');
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    for key in LIMINE_BRANDED_KEYS {
        let kk = key.to_lowercase();
        if !emitted.contains(&kk) {
            if let Some(bl) = base_branded.get(&kk) {
                out.push_str(bl);
                out.push('\n');
            }
        }
    }
    if !extras.is_empty() {
        out.push_str(&extras.join("\n"));
        out.push('\n');
    }
    if !body.is_empty() {
        out.push('\n');
        out.push_str(&body);
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    let (out, _) = super::limine_tree::limine_ensure_autoboot(&out);
    out
}

// ---- reconciler: limine UEFI boot entry -----------------------------------------

pub(crate) fn reconcile_limine_boot_entry(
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
    match probe_presence(&paths.tool_efi) {
        Err(err) => {
            return super::inspection_res(
                err.kind() == std::io::ErrorKind::PermissionDenied,
                redku_i18n::tf(
                    "cannot inspect %s to verify the UEFI boot entry",
                    &[&paths.tool_efi],
                ),
            )
            .with_fix(redku_i18n::t("sudo redku doctor --check"));
        }
        Ok(false) => return super::ok_res(redku_i18n::t("not a limine-managed boot on this box")),
        Ok(true) => {}
    }
    if !crate::sys::has("efibootmgr") {
        return super::ok_res(redku_i18n::t("no efibootmgr to inspect the UEFI boot menu"));
    }
    let out = efibootmgr_output();
    if out.is_empty() {
        return super::ok_res(redku_i18n::t("no UEFI boot entries to check"));
    }
    if has_ryoku_boot_entry(&out) {
        return super::ok_res(redku_i18n::t("Redku UEFI boot entry present"));
    }
    if !stale_limine_boot_nums(&out).is_empty() {
        return super::ok_res(redku_i18n::t(
            "legacy limine boot entry present; the layout migration owns it",
        ));
    }
    let fix = format!(
        "sudo efibootmgr --create --disk <ESP disk> --part <ESP part> --label Redku --loader '{}' --unicode",
        limine_efi_loader(hooks)
    );
    if check_only {
        return super::would_res(redku_i18n::t(
            "no UEFI boot entry loads the Redku bootloader; the boot option is missing from firmware",
        ))
        .with_fix(fix);
    }
    if let Err(err) = register_ryoku_boot_entry(hooks) {
        return super::fail_res(redku_i18n::tf(
            "the Redku UEFI boot entry is missing and could not be re-registered: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    super::fixed_res(redku_i18n::t(
        "re-registered the missing Redku UEFI boot entry",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESP_CONF_WITH_TREE: &str = "timeout: 5\ndefault_entry: 1\nremember_last_entry: yes\n/+Redku\n    //linux\n        path: boot():/EFI/Linux/linux.efi\n";

    fn layout_state(esp: &str) -> LimineLayoutState {
        LimineLayoutState {
            limine_installed: true,
            esp_conf_exists: true,
            esp_conf: esp.to_string(),
            esp_conf_readable: true,
            ..Default::default()
        }
    }

    fn default_paths() -> LiminePaths {
        LiminePaths {
            esp_conf: LIMINE_ESP_CONF.to_string(),
            shadow: LIMINE_SHADOW.to_string(),
            legacy_efi: LIMINE_LEGACY_EFI.to_string(),
            tool_efi: LIMINE_TOOL_EFI.to_string(),
            defaults: LIMINE_DEFAULTS_PATH.to_string(),
        }
    }

    #[test]
    fn probe_file_distinguishes_absent_from_unreadable() {
        let dir = crate::sys::testenv::temp_dir("limine-probe");
        let absent = probe_file(&dir.join("nope.conf").to_string_lossy());
        assert!(!absent.exists && !absent.readable && absent.error.is_none());
        let present = dir.join("limine.conf");
        std::fs::write(&present, b"timeout: 3\n").unwrap();
        let read = probe_file(&present.to_string_lossy());
        assert!(read.exists && read.readable && read.content == "timeout: 3\n");
    }

    #[test]
    fn plan_layout_shadow_migrates() {
        let mut s = layout_state(ESP_CONF_WITH_TREE);
        s.shadow_exists = true;
        s.shadow_readable = true;
        let (outcome, actions) = plan_limine_layout(&s, &default_paths());
        assert_eq!(outcome, LayoutOutcome::Migrate);
        assert_eq!(actions.len(), 1);
        assert!(actions[0].contains("shadows"), "{}", actions[0]);
    }

    #[test]
    fn plan_layout_clean_tree_is_ok() {
        let conf = "timeout: 3\ndefault_entry: Redku/linux\n/+Redku\n    //linux\n";
        let s = layout_state(conf);
        let (outcome, _) = plan_limine_layout(&s, &default_paths());
        assert_eq!(outcome, LayoutOutcome::Ok);
    }

    #[test]
    fn plan_layout_unreadable_wins_over_missing() {
        let mut s = layout_state(ESP_CONF_WITH_TREE);
        s.esp_conf_readable = false;
        s.legacy_efi_inaccessible = true;
        let (outcome, _) = plan_limine_layout(&s, &default_paths());
        assert_eq!(outcome, LayoutOutcome::Unreadable);
    }

    #[test]
    fn plan_layout_skips_when_nothing_there() {
        let mut s = layout_state("");
        s.esp_conf_exists = false;
        let (outcome, _) = plan_limine_layout(&s, &default_paths());
        assert_eq!(outcome, LayoutOutcome::Skip);
    }

    #[test]
    fn plan_layout_not_installed_skips() {
        let mut s = layout_state(ESP_CONF_WITH_TREE);
        s.limine_installed = false;
        let (outcome, _) = plan_limine_layout(&s, &default_paths());
        assert_eq!(outcome, LayoutOutcome::Skip);
    }

    #[test]
    fn merge_preserves_user_prelude_and_entries() {
        let esp = "timeout: 9\ninterface_branding: Mine\nquiet: yes\ndefault_entry: 1\n/+Redku\n    //linux\n        path: boot():/EFI/Linux/linux.efi\n";
        let merged = merge_limine_conf(esp, "");
        // User branding value is forced; non-branding extras and
        // the tree survive; timeout keeps the user's 9.
        assert!(
            merged.contains("interface_branding: Redku Bootloader"),
            "{merged}"
        );
        assert!(merged.contains("timeout: 9"), "{merged}");
        assert!(merged.contains("quiet: yes"), "{merged}");
        assert!(merged.contains("/+Redku"), "{merged}");
        assert!(merged.contains("//linux"), "{merged}");
    }

    #[test]
    fn merge_shadow_base_when_esp_flat() {
        let esp = "timeout: 5\n/Redku Linux\n    kernel_path: boot():/vmlinuz-linux\n";
        let shadow =
            "timeout: 7\nquiet: yes\n/Redku Linux\n    kernel_path: boot():/vmlinuz-linux\n";
        let merged = merge_limine_conf(esp, shadow);
        assert!(merged.contains("quiet: yes"), "{merged}");
    }

    #[test]
    fn boot_entry_parsing() {
        let out = "Boot0001* Redku\tHD(1,GPT,abc)/File(\\EFI\\limine\\limine_x64.efi)\nBoot0002  Other\nBoot0003* Old\tHD(1)/File(\\EFI\\limine\\limine.efi)\n";
        assert!(has_ryoku_boot_entry(out));
        assert_eq!(stale_limine_boot_nums(out), vec!["0003"]);
        assert!(!has_ryoku_boot_entry("Boot0001  Redku x64 unstarred\n"));
        assert_eq!(limine_boot_label("Boot0004* Limine\tVenHw(x)"), "Limine");
    }

    #[test]
    fn parse_esp_disk_part_cases() {
        assert_eq!(
            parse_esp_disk_part("/dev/nvme0n1p1", "nvme0n1", "1"),
            Some(("/dev/ nvme0n1".replace(" ", ""), "1".to_string()))
        );
        assert_eq!(parse_esp_disk_part("UUID=abc", "sda", "1"), None);
        assert_eq!(parse_esp_disk_part("/dev/sda1", "", "1"), None);
        assert_eq!(parse_esp_disk_part("/dev/sda1", "sda", ""), None);
    }

    #[test]
    fn strip_placeholder_body_cases() {
        let conf = "timeout: 3\n/Redku Linux\n    protocol: linux\n    kernel_path: boot():/vmlinuz-linux\n    comment: keep me\n    //linux\n        path: boot():/EFI/Linux/linux.efi\n";
        let stripped = strip_limine_placeholder_body(conf);
        assert!(!stripped.contains("kernel_path:"), "{stripped}");
        assert!(stripped.contains("comment: keep me"), "{stripped}");
        assert!(stripped.contains("//linux"), "{stripped}");
        // Flat placeholder (no sub-entry) is untouched.
        let flat = "/Redku Linux\n    kernel_path: boot():/vmlinuz-linux\n";
        assert_eq!(strip_limine_placeholder_body(flat), flat);
    }
}
