//! The SDDM greeter reconcilers, mirroring the greeter section of
//! `doctor/doctor.go`: theme readability for the sddm user, the
//! Wayland greeter display server, and the "default" cursor theme
//! the login screen falls back to.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::PathBuf;

pub(crate) const GREETER_THEME_DIR: &str = "/usr/share/sddm/themes/redku";
const SDDM_WAYLAND_CONF: &str = "/etc/sddm.conf.d/10-redku-wayland.conf";
pub(crate) const GREETER_COMPOSITOR_BIN: &str = "/usr/share/redku/lockscreen/redku-greeter";
const NVIDIA_VENDOR_GLOB: &str = "/sys/class/drm/card*/device/vendor";
const SESSION_WRAPPER_BIN: &str = "/usr/share/redku/lockscreen/redku-wayland-session";
const SDDM_DEFAULT_WAYLAND_SESSION: &str = "/usr/share/sddm/scripts/wayland-session";
const GREETER_ENVIRONMENT: &str =
    "QT_QPA_PLATFORM=wayland,XCURSOR_THEME=Bibata-Modern-Ice,XCURSOR_SIZE=24,QML_XHR_ALLOW_FILE_READ=1";
const DEFAULT_CURSOR_DIR: &str = "/usr/share/icons/default";
const DEFAULT_CURSOR_INDEX: &str = "/usr/share/icons/default/index.theme";
const DEFAULT_CURSOR_THEME: &str = "Bibata-Modern-Ice";

/// Can the unprivileged `sddm` greeter read the theme? sddm is
/// neither the owner nor a group member, so readability rides on the
/// world bits — the theme dir needs o+rx and Main.qml o+r. Root
/// ownership is required too, so a regular user can't swap the QML
/// the login screen loads.
pub(crate) fn greeter_theme_healthy(owner_uid: u32, dir_perm: u32, main_perm: u32) -> bool {
    owner_uid == 0 && dir_perm & 0o005 == 0o005 && main_perm & 0o004 != 0
}

pub(crate) fn reconcile_greeter_theme(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let dir = PathBuf::from(GREETER_THEME_DIR);
    let Ok(di) = std::fs::metadata(&dir) else {
        return super::ok_res(redku_i18n::t("no Redku greeter theme installed"));
    };
    let Ok(mi) = std::fs::metadata(dir.join("Main.qml")) else {
        return super::ok_res(redku_i18n::t("no Redku greeter theme installed"));
    };
    if greeter_theme_healthy(
        di.uid(),
        di.permissions().mode() & 0o777,
        mi.permissions().mode() & 0o777,
    ) {
        return super::ok_res(redku_i18n::t("greeter theme readable by the sddm greeter"));
    }
    let fix = format!(
        "sudo chown -R root:root {GREETER_THEME_DIR} && sudo chmod -R a+rX {GREETER_THEME_DIR}"
    );
    if check_only {
        return super::would_res(redku_i18n::t(
            "greeter theme unreadable by the sddm greeter; SDDM falls back to its default",
        ))
        .with_fix(fix);
    }
    if let Err(err) = crate::sys::sudo(&["chown", "-R", "root:root", GREETER_THEME_DIR]) {
        return super::fail_res(redku_i18n::tf(
            "could not fix greeter theme ownership: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    if let Err(err) = crate::sys::sudo(&["chmod", "-R", "a+rX", GREETER_THEME_DIR]) {
        return super::fail_res(redku_i18n::tf(
            "could not fix greeter theme permissions: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    super::fixed_res(redku_i18n::t(
        "normalized greeter theme so the sddm greeter can read it",
    ))
}

/// Whether a DRM card carries NVIDIA's vendor id.
fn nvidia_drm_present() -> bool {
    for vendor in super::conflicting_files::glob_paths(NVIDIA_VENDOR_GLOB) {
        if let Ok(body) = std::fs::read_to_string(&vendor) {
            if body.trim() == "0x10de" {
                return true;
            }
        }
    }
    false
}

/// The greeter compositor. When the redku-greeter wrapper is present
/// it runs weston --shell=kiosk at each output's top mode; else
/// plain weston at its preferred mode. On NVIDIA the weston
/// cursor-plane path silently drops the greeter pointer, so the
/// fallback runs the pixman renderer.
fn greeter_compositor() -> String {
    if crate::sys::exists(GREETER_COMPOSITOR_BIN) {
        return GREETER_COMPOSITOR_BIN.to_string();
    }
    if nvidia_drm_present() {
        return "weston --shell=kiosk --renderer=pixman".to_string();
    }
    "weston --shell=kiosk".to_string()
}

fn sddm_wayland_body() -> String {
    let compositor = greeter_compositor();
    // SessionCommand wraps the session start with a wait for the
    // greeter (weston) to exit before the compositor probes KMS.
    let session = if crate::sys::exists(SESSION_WRAPPER_BIN) {
        SESSION_WRAPPER_BIN
    } else {
        SDDM_DEFAULT_WAYLAND_SESSION
    };
    format!(
        "[General]\nDisplayServer=wayland\nGreeterEnvironment={GREETER_ENVIRONMENT}\n\n[Wayland]\nCompositorCommand={compositor}\nSessionCommand={session}\n"
    )
}

/// Moves the SDDM greeter to Wayland. SDDM's default X11 greeter is
/// orphaned when a Wayland session starts. Only ever writes our own
/// conf, and only once weston is installed.
pub(crate) fn reconcile_greeter_display_server(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    if !crate::sys::exists(GREETER_THEME_DIR) {
        return super::ok_res(redku_i18n::t("no Redku greeter installed"));
    }
    if !crate::sys::exists("/usr/bin/weston") {
        return super::warn_res(redku_i18n::t(
            "the Wayland greeter needs weston, which is not installed yet",
        ))
        .with_fix("redku update");
    }
    let want = sddm_wayland_body();
    let have = super::report::read_file_safe(SDDM_WAYLAND_CONF);
    if have == want.trim_end_matches('\n') {
        return super::ok_res(redku_i18n::t("SDDM greeter runs on Wayland (weston kiosk)"));
    }
    if !have.is_empty() {
        if check_only {
            return super::would_res(redku_i18n::t(
                "SDDM greeter config is out of date (the pinned cursor theme, the compositor wrapper)",
            ))
            .with_fix("redku doctor");
        }
        if let Err(err) = super::snapper::write_root_file(SDDM_WAYLAND_CONF, &want, "0644") {
            return super::fail_res(redku_i18n::tf(
                "could not write %s: %v",
                &[&SDDM_WAYLAND_CONF, &err],
            ))
            .with_fix(redku_i18n::t("check sudo access, then re-run redku doctor"));
        }
        return super::fixed_res(redku_i18n::t(
            "refreshed the SDDM greeter config; the login screen pointer uses the shipped cursor theme",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "SDDM greeter still runs on X11; it is orphaned when a Wayland session starts and keeps drawing power",
        ))
        .with_fix("redku doctor");
    }
    if let Err(err) = super::snapper::write_root_file(SDDM_WAYLAND_CONF, &want, "0644") {
        return super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&SDDM_WAYLAND_CONF, &err],
        ))
        .with_fix(redku_i18n::t("check sudo access, then re-run redku doctor"));
    }
    super::fixed_res(redku_i18n::t(
        "moved the SDDM greeter to Wayland (weston kiosk); it is torn down cleanly at login now",
    ))
}

/// Points the freedesktop "default" cursor theme at the shipped
/// Bibata set. Kept as an Inherits= stub, not a copy, so it tracks
/// whatever Bibata ships.
fn default_cursor_index_body() -> String {
    format!("[Icon Theme]\nName=Default\nComment=Redku default cursor\nInherits={DEFAULT_CURSOR_THEME}\n")
}

/// The system already has a "default" cursor theme — our
/// index.theme, a foreign one, or a real cursors/ dir. Any of these
/// means the fallback resolves, so we must not clobber it.
fn default_cursor_established() -> bool {
    crate::sys::exists(DEFAULT_CURSOR_INDEX)
        || crate::sys::exists(&format!("{DEFAULT_CURSOR_DIR}/cursors"))
}

/// Keeps the login screen pointer visible: where the greeter or
/// weston falls back to the "default" cursor theme, a box with no
/// /usr/share/icons/default draws no pointer at all. Only ever
/// creates the stub when absent.
pub(crate) fn reconcile_greeter_cursor(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    if !crate::sys::exists(GREETER_THEME_DIR) {
        return super::ok_res(redku_i18n::t("no Redku greeter installed"));
    }
    if default_cursor_established() {
        return super::ok_res(redku_i18n::t(
            "the \"default\" cursor theme resolves; the login screen has a pointer",
        ));
    }
    if !super::cursor_theme::cursor_theme_installed(
        DEFAULT_CURSOR_THEME,
        &[PathBuf::from("/usr/share/icons")],
    ) {
        return super::warn_res(redku_i18n::tf(
            "cursor theme %s is not on disk yet; the login screen pointer cannot be pinned",
            &[&quoted(DEFAULT_CURSOR_THEME)],
        ))
        .with_fix("redku update");
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "no \"default\" cursor theme; the SDDM greeter draws no pointer at system start or after logout",
        ))
        .with_fix("redku doctor");
    }
    if let Err(err) =
        super::snapper::write_root_file(DEFAULT_CURSOR_INDEX, &default_cursor_index_body(), "0644")
    {
        return super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&DEFAULT_CURSOR_INDEX, &err],
        ))
        .with_fix(redku_i18n::t("check sudo access, then re-run redku doctor"));
    }
    super::fixed_res(redku_i18n::tf(
        "pointed the \"default\" cursor theme at %s; the login screen has a pointer now",
        &[&DEFAULT_CURSOR_THEME],
    ))
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeter_theme_healthy_cases() {
        assert!(greeter_theme_healthy(0, 0o755, 0o644));
        assert!(greeter_theme_healthy(0, 0o005, 0o004));
        assert!(!greeter_theme_healthy(1000, 0o755, 0o644), "user-owned dir");
        assert!(
            !greeter_theme_healthy(0, 0o750, 0o644),
            "no world rx on dir"
        );
        assert!(
            !greeter_theme_healthy(0, 0o755, 0o640),
            "Main.qml not world-readable"
        );
    }

    #[test]
    fn default_cursor_index_body_shape() {
        let body = default_cursor_index_body();
        assert!(body.contains("Inherits=Bibata-Modern-Ice"), "{body}");
        assert!(body.starts_with("[Icon Theme]\n"), "{body}");
    }
}
