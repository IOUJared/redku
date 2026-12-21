//! Theming, wallpaper, bar, icons, browser host (theming.go and kin):
//! the palette pipeline workers, the theme catalogue projection, and
//! the dispatch verbs the daemon routes here (theme, gtk, wallpaper,
//! bar). Subsystem bodies live in the submodules below.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::daemon::Daemon;
#[cfg(test)]
use crate::settings::SettingsStore;

pub(crate) mod bar;
pub(crate) mod browserhost;
pub(crate) mod desktopentries;
pub(crate) mod icons;
pub(crate) mod matugen_svc;
pub(crate) mod perfconfig;
pub(crate) mod updates;
pub(crate) mod usertheme;
pub(crate) mod wallpaper;

#[path = "themes_data.rs"]
mod themes_data;

// --- theme catalogue projection (themecatalog.go) ----------------------------

pub(crate) const THEME_SWATCH_ROLES: &[&str] = &[
    "surface",
    "onSurface",
    "primary",
    "secondary",
    "tertiary",
    "error",
    "outline",
];

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ThemeCard {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "label")]
    pub label: String,
    #[serde(rename = "provider", skip_serializing_if = "String::is_empty", default)]
    pub provider: String,
    #[serde(
        rename = "dynamic",
        skip_serializing_if = "std::ops::Not::not",
        default
    )]
    pub dynamic: bool,
    #[serde(rename = "icon", skip_serializing_if = "String::is_empty", default)]
    pub icon: String,
    #[serde(rename = "dark", skip_serializing_if = "std::ops::Not::not", default)]
    pub dark: bool,
    #[serde(rename = "sw", skip_serializing_if = "Vec::is_empty", default)]
    pub sw: Vec<String>,
    #[serde(rename = "preview", skip_serializing_if = "String::is_empty", default)]
    pub preview: String,
}

// One-to-one with ThemeCard's fields; catalog builders pass them positionally.
#[allow(clippy::too_many_arguments)]
pub(crate) fn theme_card(
    id: &str,
    label: &str,
    provider: Option<&str>,
    dynamic: bool,
    icon: &str,
    dark: bool,
    sw: Vec<String>,
    preview: &str,
) -> ThemeCard {
    ThemeCard {
        id: id.to_string(),
        label: label.to_string(),
        provider: provider.unwrap_or("").to_string(),
        dynamic,
        icon: icon.to_string(),
        dark,
        sw,
        preview: preview.to_string(),
    }
}

fn theme_label_override(name: &str) -> Option<&'static str> {
    match name {
        "Rose Pine" => Some("Ros\u{e9} Pine"),
        _ => None,
    }
}

pub(crate) fn theme_catalog_cards() -> Vec<ThemeCard> {
    let mut out: Vec<ThemeCard> = vec![
        theme_card(
            "Default",
            "Default",
            None,
            true,
            "palette",
            false,
            Vec::new(),
            "",
        ),
        theme_card(
            "Wallpaper",
            "Wallpaper",
            None,
            true,
            "wallpaper",
            false,
            Vec::new(),
            "",
        ),
    ];
    let palettes: HashMap<&str, &[(&str, &str)]> = themes_data::THEME_PALETTES
        .iter()
        .map(|(n, roles)| (*n, *roles))
        .collect();
    for name in themes_data::THEME_CATALOG_NAMES {
        let Some(roles) = palettes.get(name) else {
            continue;
        };
        let pal_of = |role: &str| -> String {
            roles
                .iter()
                .find(|(k, _)| *k == role)
                .map(|(_, v)| v.to_string())
                .unwrap_or_default()
        };
        let sw: Vec<String> = THEME_SWATCH_ROLES.iter().map(|r| pal_of(r)).collect();
        let label = theme_label_override(name).unwrap_or(name).to_string();
        let dark = match matugen_svc::hex_luma(&pal_of("surface")) {
            Some(l) => l < 0.5,
            None => true,
        };
        out.push(theme_card(name, &label, None, false, "", dark, sw, ""));
    }
    out.extend(usertheme::user_theme_cards());
    out
}

pub fn theme_catalog_json() -> String {
    serde_json::to_string(&theme_catalog_cards()).unwrap_or_default()
}

// --- preserved stub signatures (CLI entries in main.rs) ------------------------

pub fn matugen_preview(path: &str) -> Result<(), String> {
    matugen_svc::matugen_preview_print(path)
}

pub fn run_icons(args: &[String]) -> i32 {
    icons::run_icons(args)
}

pub fn run_no_display_entries() -> i32 {
    desktopentries::run_no_display_entries()
}

pub fn run_browser_host() -> i32 {
    browserhost::run_browser_host()
}

// --- qs ipc helpers (actions.go) ------------------------------------------------

pub(crate) fn qs_select(name: &str) -> Vec<String> {
    let shell_dir = std::env::var("REDKU_SHELL_DIR").unwrap_or_default();
    if !shell_dir.is_empty() {
        vec![
            "-p".to_string(),
            PathBuf::from(shell_dir)
                .join("quickshell")
                .join(name)
                .to_string_lossy()
                .to_string(),
        ]
    } else {
        vec!["-c".to_string(), name.to_string()]
    }
}

fn qs_ipc(argv: &[String], config: &str, func: &str) -> String {
    let mut out_text = String::new();
    let mut last_err = String::new();
    for _ in 0..10 {
        match std::process::Command::new("qs")
            .args(argv)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(out) => {
                out_text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if out.status.success() {
                    return "ok".to_string();
                }
                last_err = format!("exit {}", out.status.code().unwrap_or(-1));
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let msg = out_text.trim();
    let msg = if msg.is_empty() {
        last_err.as_str()
    } else {
        msg
    };
    format!("err qs ipc {config}/{func}: {msg}")
}

pub(crate) fn ipc_call(config: &str, target: &str, func: &str, arg: &str) -> String {
    let mut argv = qs_select(config);
    argv.extend(["ipc", "call", target, func].iter().map(|s| s.to_string()));
    if !arg.is_empty() {
        argv.push(arg.to_string());
    }
    qs_ipc(&argv, config, func)
}

pub(crate) fn ipc_call_n(config: &str, target: &str, func: &str, args: &[String]) -> String {
    let mut argv = qs_select(config);
    argv.extend(["ipc", "call", target, func].iter().map(|s| s.to_string()));
    argv.extend(args.iter().cloned());
    qs_ipc(&argv, config, func)
}

// --- paint worker (theming.go paintWorker) --------------------------------------

static PAINT_TX: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
static LEDS_TX: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
static WM_CLIENT: OnceLock<redku_wm::Client> = OnceLock::new();

fn wm_client() -> &'static redku_wm::Client {
    WM_CLIENT.get_or_init(redku_wm::Client::open)
}

/// scheduleTheme: nudge the palette worker, coalescing bursts.
pub(crate) fn schedule_theme() {
    if let Some(tx) = PAINT_TX.get() {
        let _ = tx.try_send(());
    }
}

/// Invoked after the paint worker finishes applying a theme
/// (matugen has written `colors.json`). The settings registrar
/// installs a hook that republishes the settings frame: GPUI bar
/// segments re-read the palette files when a settings frame
/// arrives, and a wallpaper or theme change otherwise produces
/// no post-matugen frame (the change frame publishes before
/// `schedule_theme`, and a pure wallpaper set publishes none at
/// all), leaving every GPUI segment on the previous palette
/// indefinitely. A plain slot (not `OnceLock`) so registration
/// order between the settings and theming registrars does not
/// matter.
static PAINT_DONE_HOOK: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

pub(crate) fn set_paint_done_hook(hook: Arc<dyn Fn() + Send + Sync>) {
    *PAINT_DONE_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

fn notify_paint_done() {
    let hook = PAINT_DONE_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook();
    }
}

fn leds_signal() {
    if let Some(tx) = LEDS_TX.get() {
        let _ = tx.try_send(());
    }
}

fn apply_border_colors() {
    let wm = wm_client();
    if !wm.can(redku_wm_protocol::CAP_PALETTE_BORDER) {
        return;
    }
    if let Some((active, inactive)) = matugen_svc::palette_border_colors() {
        let _ = wm.act(
            redku_wm_protocol::ACTION_BORDER_COLORS,
            &[active.as_str(), inactive.as_str()],
        );
    }
}

mod kill_ffi {
    #[allow(non_camel_case_types)]
    pub type c_int = i32;
    extern "C" {
        pub fn kill(pid: c_int, sig: c_int) -> c_int;
    }
}

/// readLivePreview (theming.go): the Hub's preview marker survives only
/// while its pid lives.
pub(crate) fn read_live_preview(path: &Path) -> Option<serde_json::Value> {
    let bytes = std::fs::read(path).ok()?;
    let rec: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            let _ = std::fs::remove_file(path);
            return None;
        }
    };
    let draft = rec.get("draft").cloned().filter(|d| !d.is_null());
    let pid = rec.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
    let Some(draft) = draft else {
        let _ = std::fs::remove_file(path);
        return None;
    };
    const ESRCH: i32 = 3;
    let dead = if pid <= 1 {
        true
    } else {
        let rc = unsafe { kill_ffi::kill(pid as i32, 0) };
        rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH)
    };
    if dead {
        let _ = std::fs::remove_file(path);
        return None;
    }
    Some(draft)
}

fn reassert_preview() {
    let wm = wm_client();
    if !wm.can(redku_wm_protocol::CAP_LIVE_CONFIG_EVAL) {
        return;
    }
    let marker = perfconfig::ryoku_config_dir().join(".desktop-preview.json");
    let Some(draft) = read_live_preview(&marker) else {
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "redku-desktop-preview-{}-{}.json",
        std::process::id(),
        nanos
    ));
    if std::fs::write(&tmp, serde_json::to_vec(&draft).unwrap_or_default()).is_err() {
        return;
    }
    let _ = wm.preview(&tmp.to_string_lossy());
    let _ = std::fs::remove_file(&tmp);
}

fn paint_once() {
    if matugen_svc::static_theme_active() {
        let name = matugen_svc::static_theme_name();
        if !name.is_empty() {
            if let Err(e) = matugen_svc::matugen_apply_static(&name) {
                eprintln!("paintWorker matugen static: {e}");
                return;
            }
            let wm = wm_client();
            if wm.can(redku_wm_protocol::CAP_CONFIG_RELOAD) {
                let _ = wm.act(redku_wm_protocol::ACTION_CONFIG_RELOAD, &["config-only"]);
            }
            apply_border_colors();
            reassert_preview();
            leds_signal();
            notify_paint_done();
        }
        return;
    }
    let pic = wallpaper::read_state();
    if pic.is_empty() || !wallpaper::is_file(&pic) {
        return;
    }
    if !matugen_svc::matugen_follows() {
        return;
    }
    if let Err(e) = matugen_svc::matugen_apply(&pic) {
        eprintln!("paintWorker matugen: {e}");
        return;
    }
    let wm = wm_client();
    if wm.can(redku_wm_protocol::CAP_CONFIG_RELOAD) {
        let _ = wm.act(redku_wm_protocol::ACTION_CONFIG_RELOAD, &["config-only"]);
    }
    apply_border_colors();
    reassert_preview();
    leds_signal();
    notify_paint_done();
}

pub(crate) fn theme_apps_enabled() -> bool {
    match std::fs::read(perfconfig::ryoku_config_dir().join("theme.json")) {
        Ok(b) => {
            let v: serde_json::Value = match serde_json::from_slice(&b) {
                Ok(v) => v,
                Err(_) => return true,
            };
            v.get("themeApps").and_then(|x| x.as_bool()).unwrap_or(true)
        }
        Err(_) => true,
    }
}

pub(crate) fn blank_gtk(cfg_base: &Path) {
    const OFF: &str = "/* Redku: app theming is off; apps use their own colours. */\n";
    for rel in ["gtk-3.0/gtk.css", "gtk-4.0/gtk.css"] {
        let p = cfg_base.join(rel);
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&p, OFF);
    }
}

// --- watchers ---------------------------------------------------------------------

fn knobs_signature(path: &std::path::Path) -> Option<(u64, Option<SystemTime>, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok(), meta.ino()))
}

fn watch_knobs() {
    let path = matugen_svc::matugen_knobs_path();
    let mut last = std::fs::read(&path).ok();
    let mut last_sig = knobs_signature(&path);
    loop {
        // Stat-only check every 2 s; the full read happens only when
        // the signature changes (was: full read every 500 ms).
        std::thread::sleep(Duration::from_secs(2));
        let sig = knobs_signature(&path);
        if sig != last_sig {
            last_sig = sig;
            let current = std::fs::read(&path).ok();
            if current != last {
                let first = last.is_none() && current.is_some();
                last = current;
                if !first {
                    schedule_theme();
                }
            }
        }
    }
}

fn current_sun_window(
    now: SystemTime,
    sunrise: SystemTime,
    sunset: SystemTime,
) -> (SystemTime, SystemTime) {
    let mut sr = sunrise;
    let mut ss = sunset;
    while ss <= now {
        sr += Duration::from_secs(86400);
        ss += Duration::from_secs(86400);
    }
    (sr, ss)
}

fn watch_sun_mode() {
    let mut last = String::new();
    loop {
        std::thread::sleep(Duration::from_secs(15));
        if matugen_svc::read_matugen_knobs().mode != "sun" {
            last.clear();
            continue;
        }
        let Some((sunrise0, sunset0)) = matugen_svc::sun_window() else {
            continue;
        };
        let now = SystemTime::now();
        let (sunrise, sunset) = current_sun_window(now, sunrise0, sunset0);
        let got = if matugen_svc::is_daytime(now, sunrise, sunset) {
            "light"
        } else {
            "dark"
        };
        if !last.is_empty() && got != last {
            schedule_theme();
        }
        last = got.to_string();
    }
}

// --- registration + verb handlers ---------------------------------------------------

pub fn register(daemon: &Daemon) {
    // Dispatch hooks (dispatch.rs): bar CLI verbs, wallpaper set, theme
    // removal and gtk reload land here.
    daemon.install_hooks(|hooks| {
        hooks.bar_cli = Some(Arc::new(|_daemon: &Daemon, args: &[String]| {
            bar::bar_cli(args)
        }));
        hooks.wallpaper_set = Some(Arc::new(|_daemon: &Daemon, path: &str| {
            wallpaper::set_wallpaper(path)
        }));
        hooks.remove_user_theme = Some(Arc::new(|id: &str| usertheme::remove_user_theme(id)));
        hooks.gtk_reload = Some(Arc::new(|mode: &str| {
            matugen_svc::matugen_reload(mode, matugen_svc::kde_emitter_signal());
        }));
    });
    let (paint_tx, paint_rx) = mpsc::sync_channel::<()>(1);
    let _ = PAINT_TX.set(paint_tx);
    std::thread::spawn(move || {
        while paint_rx.recv().is_ok() {
            paint_once();
        }
    });
    let (leds_tx, leds_rx) = mpsc::sync_channel::<()>(1);
    let _ = LEDS_TX.set(leds_tx);
    std::thread::spawn(move || {
        while leds_rx.recv().is_ok() {
            let _ = std::process::Command::new(matugen_svc::find_hub_bin())
                .args(["lighting", "accent"])
                .status();
        }
    });
    std::thread::spawn(watch_knobs);
    std::thread::spawn(watch_sun_mode);
    std::thread::spawn(wallpaper::restore_wallpaper);
    updates::register(daemon);
}

#[cfg(test)]
pub(crate) fn theme_verb_with_store(args: &[String], store: &Arc<SettingsStore>) -> String {
    if args.is_empty() {
        return "err theme: expected a scheme name (or `catalog`)".to_string();
    }
    if args[0] == "remove" && args.len() >= 2 {
        let id = args[1..].join(" ");
        if store.theme_name() == id {
            if let Err(e) = store.patch("theme.theme", Some(serde_json::json!("Default"))) {
                return format!("err theme: {e}");
            }
        }
        return match usertheme::remove_user_theme(&id) {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("err theme: {e}"),
        };
    }
    let name = args.join(" ");
    match store.patch("theme.theme", Some(serde_json::json!(name))) {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err theme: {e}"),
    }
}

/// The `wallpaper` dispatch verb (daemon.go).
#[allow(dead_code)]
pub fn wallpaper_verb(args: &[String]) -> String {
    wallpaper::wallpaper_verb(args)
}

#[cfg(test)]
mod tests {
    use super::bar::*;
    use super::icons::*;
    use super::matugen_svc::*;
    use super::usertheme::*;
    use super::wallpaper::*;
    use super::*;
    use crate::settings::test_support::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn paint_done_hook_fires_for_registered_callback() {
        // M1 (round 3): the settings registrar's post-matugen
        // republish rides this hook; registering then notifying
        // must invoke it exactly once per notify, and clearing
        // (re-registering) must not fire the previous hook again.
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = Arc::clone(&hits);
        set_paint_done_hook(Arc::new(move || {
            h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        notify_paint_done();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        set_paint_done_hook(Arc::new(|| {}));
        notify_paint_done();
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "replaced hook must not fire"
        );
    }

    fn is_hex(s: &str) -> bool {
        s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
    }

    #[test]
    fn theming_is_video() {
        for (p, want) in [
            ("/x/a.mp4", true),
            ("/x/a.MP4", true),
            ("/x/a.webm", true),
            ("/x/a.mkv", true),
            ("/x/a.mov", true),
            ("/x/a.jpg", false),
            ("/x/a.png", false),
            ("/x/a.gif", false),
            ("/x/plain", false),
        ] {
            assert_eq!(is_video(p), want, "{p}");
        }
    }

    #[test]
    fn theming_frame_offset() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let dir = temp_dir("state");
        env.set("XDG_STATE_HOME", dir.path().to_str().unwrap());
        let video = "/home/x/Pictures/livewalls/clip.mp4";
        assert_eq!(frame_offset(video), "1");
        write_file(
            &dir.join("redku-ryowalls.json"),
            &format!("{{\"image\":\"{video}\",\"frame\":3.5}}"),
        );
        assert_eq!(frame_offset(video), "3.50");
        assert_eq!(frame_offset("/home/x/other.mp4"), "1");
        write_file(
            &dir.join("redku-ryowalls.json"),
            &format!("{{\"image\":\"{video}\",\"frame\":0}}"),
        );
        assert_eq!(frame_offset(video), "1");
    }

    #[test]
    fn theming_live_frame_per_clip() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let state = temp_dir("livestate");
        env.set("XDG_STATE_HOME", state.path().to_str().unwrap());
        let bin = temp_dir("livebin");
        let runs = state.join("ffmpeg.runs");
        let clips = temp_dir("clips");
        let one = clips.join("one.mp4");
        let two = clips.join("two.mp4");
        write_file_bytes(&one, b"x");
        write_file_bytes(&two, b"x");
        // Count only invocations for this clip: lock-free tests that spawn
        // a real ffmpeg inherit this shim through PATH while it is first.
        write_shim(
            bin.path(),
            "ffmpeg",
            &format!(
                "o=\"\"; for a in \"$@\"; do o=\"$a\"; if [ \"$a\" = \"{}\" ]; then printf x >> \"{}\"; fi; done; : > \"$o\"",
                one.display(),
                runs.display()
            ),
        );
        env.prepend_path(bin.path());
        let first = live_frame(&one.to_string_lossy());
        assert!(
            !first.is_empty() && first.contains("redku-live-frames"),
            "{first}"
        );
        assert_eq!(live_frame(&one.to_string_lossy()), first);
        assert_eq!(std::fs::read(&runs).map(|b| b.len()).unwrap_or(0), 1);
        let other = live_frame(&two.to_string_lossy());
        assert_ne!(other, first);
        write_file(
            &state.join("redku-ryowalls.json"),
            &format!("{{\"image\":\"{}\",\"frame\":4}}", one.display()),
        );
        assert_ne!(live_frame(&one.to_string_lossy()), first);
    }

    #[test]
    fn theming_read_live_preview() {
        let dir = temp_dir("preview");
        let path = dir.join(".desktop-preview.json");
        let write = |pid: i64| {
            write_file(
                &path,
                &serde_json::json!({
                    "pid": pid,
                    "draft": { "desktop": { "input": { "followMouse": 1 } } }
                })
                .to_string(),
            );
        };
        write(std::process::id() as i64);
        assert!(read_live_preview(&path).is_some());
        assert!(path.exists());
        // A dead pid: spawn a short-lived child and reuse its (now dead) pid.
        let dead_pid = {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let pid = child.id() as i64;
            let _ = child.wait();
            pid
        };
        write(dead_pid);
        // The pid may already have been recycled; only assert when dead.
        let alive = unsafe { kill_ffi::kill(dead_pid as i32, 0) } == 0;
        if !alive {
            assert!(read_live_preview(&path).is_none());
            assert!(!path.exists());
        }
        write(1);
        assert!(read_live_preview(&path).is_none());
        write_file(&path, "not json");
        assert!(read_live_preview(&path).is_none());
    }

    #[test]
    fn theming_live_poster_pointer() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let state = temp_dir("posterstate");
        env.set("XDG_STATE_HOME", state.path().to_str().unwrap());
        let dir = state.join("redku-live-frames");
        std::fs::create_dir_all(&dir).unwrap();
        let current = dir.join("now.png");
        write_file_bytes(&current, b"x");
        publish_live_poster(&current.to_string_lossy());
        let got = std::fs::read_link(live_poster_path()).unwrap();
        assert_eq!(got, current);
        // Fill past the keep bound with *newer* stills (sequential writes
        // have increasing mtimes), so `current` is the oldest and would be
        // pruned without the poster protection.
        for i in 0..=LIVE_FRAME_KEEP {
            write_file_bytes(&dir.join(format!("old-{i:02}.png")), b"x");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        prune_live_frames(&dir);
        assert!(current.exists(), "poster still was pruned");
        assert!(
            live_poster_path().exists(),
            "poster pointer no longer resolves"
        );
    }

    #[test]
    fn theming_catalog_projection() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("catdata");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        let cat = theme_catalog_cards();
        assert_eq!(cat.len(), themes_data::THEME_CATALOG_NAMES.len() + 2);
        assert_eq!(cat[0].id, "Default");
        assert!(cat[0].dynamic && cat[0].icon == "palette" && cat[0].sw.is_empty());
        assert_eq!(cat[1].id, "Wallpaper");
        assert!(cat[1].dynamic && cat[1].icon == "wallpaper" && cat[1].sw.is_empty());
        let palettes: std::collections::HashMap<&str, &[(&str, &str)]> =
            themes_data::THEME_PALETTES
                .iter()
                .map(|(n, r)| (*n, *r))
                .collect();
        for (i, name) in themes_data::THEME_CATALOG_NAMES.iter().enumerate() {
            let card = &cat[i + 2];
            assert_eq!(card.id, *name);
            assert!(!card.dynamic);
            assert!(!card.label.is_empty());
            let pal = palettes[name];
            let pal_of = |role: &str| {
                pal.iter()
                    .find(|(k, _)| *k == role)
                    .map(|(_, v)| *v)
                    .unwrap_or("")
            };
            assert_eq!(card.sw.len(), THEME_SWATCH_ROLES.len());
            for (j, role) in THEME_SWATCH_ROLES.iter().enumerate() {
                assert!(is_hex(&card.sw[j]), "{name} swatch {j} = {:?}", card.sw[j]);
                assert_eq!(card.sw[j], pal_of(role), "{name} swatch {role}");
            }
            let want_dark = match hex_luma(pal_of("surface")) {
                Some(l) => l < 0.5,
                None => true,
            };
            assert_eq!(card.dark, want_dark, "{name} dark");
        }
        let by_id: std::collections::HashMap<&str, &ThemeCard> =
            cat.iter().map(|c| (c.id.as_str(), c)).collect();
        assert_eq!(by_id["Rose Pine"].label, "Ros\u{e9} Pine");
        assert!(by_id["Catppuccin Mocha"].dark);
        assert_eq!(by_id["Catppuccin Mocha"].sw[2], "#b4befe");
    }

    #[test]
    fn theming_catalog_json_valid() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("catjson");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        let cards: Vec<serde_json::Value> =
            serde_json::from_str(&theme_catalog_json()).expect("catalog json");
        assert_eq!(cards.len(), themes_data::THEME_CATALOG_NAMES.len() + 2);
    }

    #[test]
    fn theming_apply_by_catalog_id() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("applydata");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        let dir = temp_dir("apply");
        let p = dir.join("shell.json");
        write_file(&p, "{}");
        let s = crate::settings::SettingsStore::new(&p);
        for card in theme_catalog_cards() {
            s.patch("theme.theme", Some(json!(card.id)))
                .unwrap_or_else(|e| panic!("apply {:?}: {e}", card.id));
        }
        assert!(s
            .patch("theme.theme", Some(json!("Not A Real Theme")))
            .is_err());
    }

    fn sample_block() -> NoctaliaColors {
        NoctaliaColors {
            primary: "#ff0000".into(),
            on_primary: "#000000".into(),
            secondary: "#00ff00".into(),
            on_secondary: "#000000".into(),
            tertiary: "#0000ff".into(),
            on_tertiary: "#000000".into(),
            error: "#ff00ff".into(),
            on_error: "#000000".into(),
            surface: "#000000".into(),
            on_surface: "#ffffff".into(),
            surface_variant: "#101010".into(),
            on_surface_variant: "#cccccc".into(),
            outline: "#808080".into(),
            shadow: "#000000".into(),
        }
    }

    #[test]
    fn theming_noctalia_to34_golden() {
        let pal = noctalia_to34(&sample_block()).expect("conversion");
        assert_eq!(pal.len(), 34);
        for (role, v) in &pal {
            assert!(is_hex(v), "{role} = {v}");
        }
        let want: &[(&str, &str)] = &[
            ("surface", "#000000"),
            ("background", "#000000"),
            ("onSurface", "#ffffff"),
            ("primary", "#ff0000"),
            ("surfaceTint", "#ff0000"),
            ("onPrimary", "#000000"),
            ("secondary", "#00ff00"),
            ("tertiary", "#0000ff"),
            ("error", "#ff00ff"),
            ("surfaceVariant", "#101010"),
            ("onSurfaceVariant", "#cccccc"),
            ("surfaceContainerLow", "#080808"),
            ("surfaceContainer", "#101010"),
            ("surfaceContainerHigh", "#373737"),
            ("surfaceContainerHighest", "#535353"),
            ("outlineVariant", "#404040"),
            ("primaryContainer", "#101010"),
            ("scrim", "#000000"),
        ];
        for (role, exp) in want {
            assert_eq!(pal.get(*role).map(|s| s.as_str()), Some(*exp), "{role}");
        }
    }

    #[test]
    fn theming_noctalia_to34_rejects_incomplete() {
        let mut c = sample_block();
        c.on_surface = String::new();
        assert!(noctalia_to34(&c).is_none());
        let mut c2 = sample_block();
        c2.primary = String::new();
        assert!(noctalia_to34(&c2).is_none());
    }

    fn install_fixture_theme(id: &str, label: &str, provider: &str) {
        let dir = user_theme_dir().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let blk = sample_block();
        let scheme = serde_json::json!({
            "dark": {
                "mPrimary": blk.primary, "mOnPrimary": blk.on_primary,
                "mSecondary": blk.secondary, "mOnSecondary": blk.on_secondary,
                "mTertiary": blk.tertiary, "mOnTertiary": blk.on_tertiary,
                "mError": blk.error, "mOnError": blk.on_error,
                "mSurface": blk.surface, "mOnSurface": blk.on_surface,
                "mSurfaceVariant": blk.surface_variant,
                "mOnSurfaceVariant": blk.on_surface_variant,
                "mOutline": blk.outline, "mShadow": blk.shadow
            }
        });
        write_file(&dir.join("scheme.json"), &scheme.to_string());
        write_file(
            &dir.join("meta.json"),
            &json!({ "label": label, "provider": provider }).to_string(),
        );
    }

    #[test]
    fn theming_user_theme_library_flow() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("userlib");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        install_fixture_theme("hancore-sample", "Sample", "HANCORE-linux");
        let pal = lookup_theme_palette("hancore-sample").expect("installed resolves");
        assert_eq!(pal.get("primary").map(|s| s.as_str()), Some("#ff0000"));
        assert!(lookup_theme_palette("Dracula").is_some());
        assert!(lookup_theme_palette("nope").is_none());
        assert!(effective_theme_theme_values()
            .iter()
            .any(|v| v == "hancore-sample"));
        let cat = theme_catalog_cards();
        let card = cat.iter().find(|c| c.id == "hancore-sample").expect("card");
        assert_eq!(card.provider, "HANCORE-linux");
        assert_eq!(card.label, "Sample");
        assert!(card.dark);
        assert_eq!(card.sw.len(), THEME_SWATCH_ROLES.len());
        assert_eq!(card.sw[0], "#000000");
        assert_eq!(card.sw[2], "#ff0000");
    }

    #[test]
    fn theming_user_theme_builtin_not_shadowed() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("usershadow");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        install_fixture_theme("Dracula", "Impostor", "x");
        let pal = lookup_theme_palette("Dracula").expect("builtin");
        assert_ne!(pal.get("primary").map(|s| s.as_str()), Some("#ff0000"));
        assert!(!user_themes().iter().any(|t| t.id == "Dracula"));
    }

    #[test]
    fn theming_user_theme_cards_ignore_preview_art() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("userart");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        install_fixture_theme("with-art", "With Art", "Redku");
        install_fixture_theme("no-art", "No Art", "Redku");
        write_file_bytes(
            &user_theme_dir().join("with-art").join("preview.png"),
            b"\x89PNG\r\n",
        );
        for id in ["with-art", "no-art"] {
            let card = user_theme_cards()
                .into_iter()
                .find(|c| c.id == id)
                .unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(card.sw.len(), THEME_SWATCH_ROLES.len(), "{id}");
            assert!(card.sw.iter().all(|s| !s.is_empty()), "{id} {:?}", card.sw);
        }
    }

    #[test]
    fn theming_remove_user_theme() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("userremove");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        install_fixture_theme("hancore-sample", "Sample", "HANCORE-linux");
        remove_user_theme("hancore-sample").unwrap();
        assert!(!user_theme_dir().join("hancore-sample").exists());
        assert!(remove_user_theme("hancore-sample").is_err());
        assert!(remove_user_theme("Dracula").is_err());
        assert!(remove_user_theme("../evil").is_err());
        assert!(remove_user_theme("").is_err());
    }

    #[test]
    fn theming_dispatch_theme_remove() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("userdispatch");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        install_fixture_theme("hancore-sample", "Sample", "HANCORE-linux");
        let dir = temp_dir("dispatchremove");
        let store = Arc::new(crate::settings::SettingsStore::new(&dir.join("shell.json")));
        store
            .patch("theme.theme", Some(json!("hancore-sample")))
            .unwrap();
        assert_eq!(
            theme_verb_with_store(
                &["remove".to_string(), "hancore-sample".to_string()],
                &store
            ),
            "ok"
        );
        assert!(!user_theme_dir().join("hancore-sample").exists());
        assert_eq!(store.theme_name(), "Default");
    }

    // --- icons -------------------------------------------------------------

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"").unwrap();
    }

    fn write_index_theme(root: &Path, theme: &str, inherits: &str) {
        let dir = root.join(theme);
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = format!("[Icon Theme]\nName={theme}\n");
        if !inherits.is_empty() {
            body.push_str(&format!("Inherits={inherits}\n"));
        }
        write_file(&dir.join("index.theme"), &body);
    }

    #[test]
    fn theming_parse_size_dir() {
        for (input, want) in [
            ("48", 48),
            ("48x48", 48),
            ("256x256", 256),
            ("512x512", 512),
            ("48x48@2x", 96),
            ("32@2x", 64),
            ("scalable", 0),
            ("symbolic", 0),
            ("apps", 0),
            ("", 0),
        ] {
            assert_eq!(parse_size_dir(input), want, "{input}");
        }
    }

    #[test]
    fn theming_parse_inherits() {
        let data =
            b"[Icon Theme]\nName=X\nInherits=a,b, c\n\n[48x48/apps]\nSize=48\nInherits=ignored\n";
        assert_eq!(parse_inherits(data), vec!["a", "b", "c"]);
    }

    #[test]
    fn theming_icon_theme_chain() {
        let root = temp_dir("chain");
        write_index_theme(root.path(), "themeA", "themeB,themeC");
        write_index_theme(root.path(), "themeB", "themeC");
        write_index_theme(root.path(), "themeC", "hicolor");
        assert_eq!(
            icon_theme_chain("themeA", &[root.path().to_path_buf()]),
            vec!["themeA", "themeB", "themeC", "hicolor"]
        );
    }

    #[test]
    fn theming_icons_size_preference() {
        let root = temp_dir("iconroot");
        write_index_theme(root.path(), "theme", "");
        let base = root.join("theme");
        touch(&base.join("16x16/apps/pref.png"));
        touch(&base.join("48x48/apps/pref.png"));
        touch(&base.join("scalable/apps/pref.svg"));
        touch(&base.join("symbolic/apps/pref.svg"));
        touch(&base.join("64x64/apps/raster.png"));
        touch(&base.join("48x48@2x/apps/raster.png"));
        let idx = build_index("theme", &[root.path().to_path_buf()], "");
        assert_eq!(
            idx.icons.get("pref").map(|s| s.as_str()),
            Some(base.join("scalable/apps/pref.svg").to_str().unwrap())
        );
        assert_eq!(
            idx.icons.get("raster").map(|s| s.as_str()),
            Some(base.join("48x48@2x/apps/raster.png").to_str().unwrap())
        );
    }

    #[test]
    fn theming_icons_first_theme_wins() {
        let root = temp_dir("iconfirst");
        write_index_theme(root.path(), "themeA", "themeB");
        write_index_theme(root.path(), "themeB", "");
        touch(&root.join("themeA/16x16/apps/dup.png"));
        touch(&root.join("themeB/scalable/apps/dup.svg"));
        let idx = build_index("themeA", &[root.path().to_path_buf()], "");
        assert_eq!(
            idx.icons.get("dup").map(|s| s.as_str()),
            Some(root.join("themeA/16x16/apps/dup.png").to_str().unwrap())
        );
    }

    #[test]
    fn theming_icons_earlier_root_wins() {
        let user = temp_dir("iconuser");
        let sys = temp_dir("iconsys");
        write_index_theme(user.path(), "theme", "");
        write_index_theme(sys.path(), "theme", "");
        touch(&user.join("theme/scalable/apps/app.svg"));
        touch(&sys.join("theme/scalable/apps/app.svg"));
        let idx = build_index(
            "theme",
            &[user.path().to_path_buf(), sys.path().to_path_buf()],
            "",
        );
        assert_eq!(
            idx.icons.get("app").map(|s| s.as_str()),
            Some(user.join("theme/scalable/apps/app.svg").to_str().unwrap())
        );
    }

    #[test]
    fn theming_icons_pixmaps_fallback() {
        let root = temp_dir("iconpixroot");
        let pix = temp_dir("iconpix");
        write_index_theme(root.path(), "theme", "");
        touch(&root.join("theme/scalable/apps/themed.svg"));
        touch(&pix.join("themed.png"));
        touch(&pix.join("only.png"));
        touch(&pix.join("only.svg"));
        touch(&pix.join("only.xpm"));
        let idx = build_index(
            "theme",
            &[root.path().to_path_buf()],
            pix.path().to_str().unwrap(),
        );
        assert_eq!(
            idx.icons.get("themed").map(|s| s.as_str()),
            Some(
                root.join("theme/scalable/apps/themed.svg")
                    .to_str()
                    .unwrap()
            )
        );
        assert_eq!(
            idx.icons.get("only").map(|s| s.as_str()),
            Some(pix.join("only.svg").to_str().unwrap())
        );
    }

    #[test]
    fn theming_icons_symbolic_and_resolve() {
        let root = temp_dir("iconsym");
        let dir = temp_dir("iconreal");
        write_index_theme(root.path(), "theme", "");
        let base = root.join("theme");
        touch(&base.join("scalable/apps/go-home.svg"));
        touch(&base.join("scalable/apps/go-home-symbolic.svg"));
        let idx = build_index("theme", &[root.path().to_path_buf()], "");
        assert_eq!(
            idx.icons.get("go-home").map(|s| s.as_str()),
            Some(base.join("scalable/apps/go-home.svg").to_str().unwrap())
        );
        assert!(idx.icons.contains_key("go-home-symbolic"));
        let real = dir.join("real.svg");
        touch(&real);
        let mut idx2 = idx.clone();
        idx2.icons.insert(
            "kitty".to_string(),
            "/usr/share/icons/hicolor/scalable/apps/kitty.svg".to_string(),
        );
        assert_eq!(
            resolve_icon_name(&real.to_string_lossy(), &idx2),
            real.to_string_lossy()
        );
        assert_eq!(resolve_icon_name("/no/such/icon.svg", &idx2), "");
        assert_eq!(
            resolve_icon_name("kitty", &idx2),
            "/usr/share/icons/hicolor/scalable/apps/kitty.svg"
        );
        assert_eq!(resolve_icon_name("nope", &idx2), "");
        assert_eq!(resolve_icon_name("", &idx2), "");
    }

    // --- desktop entries + perf flags ---------------------------------------

    #[test]
    fn theming_no_display_entries() {
        let user = temp_dir("deuser");
        let system = temp_dir("desys");
        let write_entry = |path: &Path, no_display: bool| {
            let body = if no_display {
                "[Desktop Entry]\nType=Application\nName=Bridge\nIcon=org.example.bridge\nStartupWMClass=Bridge\nNoDisplay=true\n"
            } else {
                "[Desktop Entry]\nType=Application\nName=Bridge\nIcon=org.example.bridge\nStartupWMClass=Bridge\nNoDisplay=false\n"
            };
            write_file(path, body);
        };
        write_entry(&user.join("org.example.override.desktop"), false);
        write_entry(&user.join("vendor/nested.desktop"), true);
        write_entry(&system.join("org.example.override.desktop"), true);
        write_entry(&system.join("org.example.hidden.desktop"), true);
        touch(&system.join("not-a-desktop.txt"));
        let got = super::desktopentries::no_display_desktop_entries(&[
            user.path().to_path_buf(),
            system.path().to_path_buf(),
        ]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].id, "vendor-nested.desktop");
        assert_eq!(got[1].id, "org.example.hidden.desktop");
        assert_eq!(got[0].name, "Bridge");
        assert_eq!(got[0].icon, "org.example.bridge");
        assert_eq!(got[0].startup_class, "Bridge");
    }

    #[test]
    fn theming_parse_perf_flag() {
        for (body, key, want) in [
            (
                "{\"unloadOverviewWhenIdle\":true}",
                "unloadOverviewWhenIdle",
                true,
            ),
            (
                "{\"unloadOverviewWhenIdle\":false}",
                "unloadOverviewWhenIdle",
                false,
            ),
            (
                "{\"freezeVisualizerWhenIdle\":true}",
                "unloadOverviewWhenIdle",
                false,
            ),
            ("{}", "unloadOverviewWhenIdle", false),
            ("not json", "x", false),
            ("", "x", false),
            ("{\"x\":\"yes\"}", "x", false),
        ] {
            assert_eq!(
                super::perfconfig::parse_perf_flag(body.as_bytes(), key),
                want,
                "{body} {key}"
            );
        }
    }

    // --- matugen pure helpers --------------------------------------------------

    fn knobs(prefer: &str, contrast: f64) -> MatugenKnobs {
        let mut k = default_matugen_knobs_for_test();
        k.prefer = prefer.to_string();
        k.contrast = contrast;
        k
    }

    fn default_matugen_knobs_for_test() -> MatugenKnobs {
        MatugenKnobs {
            mode: "smart".to_string(),
            contrast: 0.0,
            lightness_dark: 0.0,
            lightness_light: 0.0,
            prefer: "saturation".to_string(),
            scheme_type: "scheme-tonal-spot".to_string(),
            source_color_index: 0,
            theme_ryoku_apps: true,
            templates: None,
        }
    }

    #[test]
    fn theming_matugen_args() {
        let mut cases: Vec<(MatugenKnobs, &str, Vec<&str>)> = vec![(
            knobs("saturation", 0.2),
            "dark",
            vec![
                "image",
                "/w.png",
                "-t",
                "scheme-tonal-spot",
                "-m",
                "dark",
                "--contrast",
                "0.20",
                "--lightness-dark",
                "-0.03",
                "--lightness-light",
                "0.00",
                "--source-color-index",
                "0",
                "--prefer",
                "saturation",
                "--json",
                "hex",
                "--dry-run",
            ],
        )];
        let mut k2 = knobs("value", 0.5);
        k2.lightness_dark = 0.3;
        k2.lightness_light = -0.2;
        k2.source_color_index = 2;
        cases.push((
            k2,
            "light",
            vec![
                "image",
                "/w.png",
                "-t",
                "scheme-tonal-spot",
                "-m",
                "light",
                "--contrast",
                "0.50",
                "--lightness-dark",
                "0.27",
                "--lightness-light",
                "-0.20",
                "--source-color-index",
                "2",
                "--prefer",
                "value",
                "--json",
                "hex",
                "--dry-run",
            ],
        ));
        cases.push((
            knobs("darkness", 5.0),
            "dark",
            vec![
                "image",
                "/w.png",
                "-t",
                "scheme-tonal-spot",
                "-m",
                "dark",
                "--contrast",
                "1.00",
                "--lightness-dark",
                "-0.03",
                "--lightness-light",
                "0.00",
                "--source-color-index",
                "0",
                "--prefer",
                "darkness",
                "--json",
                "hex",
                "--dry-run",
            ],
        ));
        cases.push((
            knobs("less-saturation", -5.0),
            "light",
            vec![
                "image",
                "/w.png",
                "-t",
                "scheme-tonal-spot",
                "-m",
                "light",
                "--contrast",
                "-1.00",
                "--lightness-dark",
                "-0.03",
                "--lightness-light",
                "0.00",
                "--source-color-index",
                "0",
                "--prefer",
                "less-saturation",
                "--json",
                "hex",
                "--dry-run",
            ],
        ));
        let mut k5 = knobs("saturation", 0.0);
        k5.scheme_type = "scheme-vibrant".to_string();
        cases.push((
            k5,
            "dark",
            vec![
                "image",
                "/w.png",
                "-t",
                "scheme-vibrant",
                "-m",
                "dark",
                "--contrast",
                "0.00",
                "--lightness-dark",
                "-0.03",
                "--lightness-light",
                "0.00",
                "--source-color-index",
                "0",
                "--prefer",
                "saturation",
                "--json",
                "hex",
                "--dry-run",
            ],
        ));
        for (k, mode, want) in &cases {
            let got = matugen_args("/w.png", k, mode).expect("args");
            assert_eq!(got, *want);
        }
        // Rejections.
        assert!(matugen_args("/w.png", &knobs("saturation", 0.0), "smart").is_err());
        assert!(matugen_args("/w.png", &knobs("nope", 0.0), "dark").is_err());
        let mut bad = knobs("saturation", 0.0);
        bad.scheme_type = "scheme-nope".to_string();
        assert!(matugen_args("/w.png", &bad, "dark").is_err());
    }

    #[test]
    fn theming_matugen_knobs_store() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("knobhome");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        let redku = home.join(".config/redku");
        std::fs::create_dir_all(&redku).unwrap();
        let k = read_matugen_knobs();
        assert_eq!(k.mode, "smart");
        assert_eq!(k.prefer, "saturation");
        assert!(k.theme_ryoku_apps);
        assert_eq!(k.scheme_type, "scheme-tonal-spot");
        write_file(
            &redku.join("matugen.json"),
            "{\"engine\":\"matugen\",\"schemeType\":\"scheme-vibrant\",\"mode\":\"dark\",\"contrast\":0.2,\"lightnessDark\":0.1,\"lightnessLight\":-0.1,\"prefer\":\"value\",\"sourceColorIndex\":3,\"themeRyokuApps\":false,\"templates\":{\"kitty\":true,\"btop\":false,\"gtk\":true}}",
        );
        let k = read_matugen_knobs();
        assert_eq!(k.mode, "dark");
        assert_eq!(k.contrast, 0.2);
        assert_eq!(k.lightness_dark, 0.1);
        assert_eq!(k.lightness_light, -0.1);
        assert_eq!(k.prefer, "value");
        assert_eq!(k.scheme_type, "scheme-vibrant");
        assert_eq!(k.source_color_index, 3);
        assert!(!k.theme_ryoku_apps);
        let t = k.templates.as_ref().expect("roster");
        assert_eq!(t.get("kitty"), Some(&true));
        assert_eq!(t.get("btop"), Some(&false));
        assert_eq!(t.get("gtk"), Some(&true));
        // Stored schemeType reaches argv.
        let args = matugen_args("/w.png", &k, "dark").unwrap();
        let pos = args.iter().position(|a| a == "-t").unwrap();
        assert_eq!(args[pos + 1], "scheme-vibrant");
    }

    #[test]
    fn theming_smart_mode() {
        for (luma, want) in [
            (0.00, "dark"),
            (0.10, "dark"),
            (0.4999, "dark"),
            (0.50, "light"),
            (0.90, "light"),
            (1.00, "light"),
        ] {
            assert_eq!(smart_mode(luma), want, "{luma}");
        }
    }

    #[test]
    fn theming_resolve_mode_both_branches() {
        // Real ffmpeg via PATH: serialize against the fake-ffmpeg shim tests.
        let _guard = env_lock();
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return; // ffmpeg decode seam unavailable on this box
        }
        let home = temp_dir("resolvehome");
        let dark_png = home.join("dark.png");
        let light_png = home.join("light.png");
        write_file_bytes(&dark_png, &solid_png(16, 16, 12, 12, 12));
        write_file_bytes(&light_png, &solid_png(16, 16, 240, 240, 240));
        assert_eq!(resolve_mode("smart", &dark_png.to_string_lossy()), "dark");
        assert_eq!(resolve_mode("smart", &light_png.to_string_lossy()), "light");
        assert_eq!(resolve_mode("dark", &light_png.to_string_lossy()), "dark");
        assert_eq!(resolve_mode("light", &dark_png.to_string_lossy()), "light");
    }

    #[test]
    fn theming_resolve_mode_video_reads_clip() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let bin = temp_dir("videobin");
        write_shim(
            bin.path(),
            "ffmpeg",
            "case \"$*\" in\n  *white.mp4*) head -c 128 /dev/zero | tr '\\0' '\\377' ;;\n  *black.mp4*) head -c 128 /dev/zero ;;\n  *) exit 1 ;;\nesac",
        );
        env.prepend_path(bin.path());
        assert_eq!(resolve_mode("smart", "/clips/white.mp4"), "light");
        assert_eq!(resolve_mode("smart", "/clips/black.mp4"), "dark");
        assert_eq!(resolve_mode("smart", "/clips/broken.mp4"), "dark");
        assert_eq!(resolve_mode("dark", "/clips/white.mp4"), "dark");
    }

    #[test]
    fn theming_resolve_mode_sun() {
        let home = temp_dir("sunhome");
        let dark_png = home.join("dark.png");
        write_file_bytes(&dark_png, &solid_png(16, 16, 12, 12, 12));
        let img = dark_png.to_string_lossy().to_string();
        let now = SystemTime::now();
        observe_sun_window(
            now - Duration::from_secs(3600),
            now + Duration::from_secs(3600),
        );
        assert_eq!(resolve_mode("sun", &img), "light");
        observe_sun_window(
            now + Duration::from_secs(3600),
            now + Duration::from_secs(3 * 3600),
        );
        assert_eq!(resolve_mode("sun", &img), "dark");
        // No window: reset by observing a window in the distant past is not
        // "none"; the None case is covered by construction (empty global in
        // a fresh process). Here just assert smart fallback path via dark png
        // when window is absent is exercised by theming_resolve_mode_*.
    }

    #[test]
    fn theming_base16_color8_and_colors_json() {
        let mut pal: Palette = Palette::new();
        for (k, v) in [
            ("surface", "#13140d"),
            ("on_surface", "#e4e3d7"),
            ("outline", "#909283"),
            ("surface_variant", "#46483c"),
            ("primary", "#bdce80"),
            ("secondary", "#c4caa9"),
            ("tertiary", "#a1d0c5"),
            ("error", "#ffb4ab"),
        ] {
            pal.insert(k.to_string(), v.to_string());
        }
        let b16 = matugen_base16(&pal);
        assert_eq!(b16.get("color8").map(|s| s.as_str()), Some("#909283"));
        assert_eq!(b16.get("color0").map(|s| s.as_str()), Some("#13140d"));
        assert_eq!(b16.get("background").map(|s| s.as_str()), Some("#13140d"));
        assert_eq!(b16.get("color7").map(|s| s.as_str()), Some("#e4e3d7"));
        assert_eq!(b16.get("foreground").map(|s| s.as_str()), Some("#e4e3d7"));
        // Full role alignment.
        let mut full: Palette = Palette::new();
        for (snake, _) in MATUGEN_ROLE_KEYS {
            full.insert(snake.to_string(), "#123456".to_string());
        }
        let out = matugen_colors_json(&full);
        for want in [
            "surface",
            "surfaceVariant",
            "surfaceContainerLowest",
            "surfaceContainerLow",
            "surfaceContainer",
            "surfaceContainerHigh",
            "surfaceContainerHighest",
            "inverseSurface",
            "inverseOnSurface",
            "surfaceTint",
            "primary",
            "primaryContainer",
            "secondary",
            "secondaryContainer",
            "tertiary",
            "tertiaryContainer",
            "error",
            "errorContainer",
            "outline",
            "outlineVariant",
            "onSurface",
            "onSurfaceVariant",
            "onPrimary",
            "onPrimaryContainer",
            "onSecondary",
            "onSecondaryContainer",
            "onTertiary",
            "onTertiaryContainer",
            "onError",
            "onErrorContainer",
            "shadow",
            "scrim",
        ] {
            assert!(out.contains_key(want), "missing {want}");
        }
    }

    #[test]
    fn theming_template_group_and_filter() {
        for (block, want) in [
            ("gtk3", "gtk"),
            ("gtk4", "gtk"),
            ("vesktop", "discord"),
            ("equibop", "discord"),
            ("qt6ct", "qt"),
            ("kde", "qt"),
            ("hypr", "hyprland"),
            ("kitty", "kitty"),
            ("btop", "btop"),
        ] {
            assert_eq!(template_group(block), want, "{block}");
        }
        const CORE: &str = "[config]\n# preamble kept always\n\n[templates.kitty]\ninput_path = \"~/a\"\noutput_path = \"~/b\"\n\n[templates.hypr]\ninput_path = \"~/c\"\noutput_path = \"~/d\"\n\n[templates.qt6ct]\ninput_path = \"~/e\"\noutput_path = \"~/f\"\npost_hook = \"recolor-folders\"\n";
        let roster = |g: &str| matches!(g, "kitty" | "qt");
        let out = filter_matugen_config(CORE, &roster);
        assert!(out.contains("[config]") && out.contains("preamble kept always"));
        assert!(out.contains("[templates.kitty]"));
        assert!(!out.contains("[templates.hypr]"));
        assert!(out.contains("[templates.qt6ct]") && out.contains("post_hook"));
        const APPS: &str = "[config]\n[templates.gtk3]\noutput_path = \"~/g3\"\n[templates.gtk4]\noutput_path = \"~/g4\"\n[templates.vesktop]\noutput_path = \"~/v\"\n[templates.kde]\noutput_path = \"~/kde\"\n";
        let on = |g: &str| matches!(g, "discord" | "qt");
        let got = filter_matugen_config(APPS, &on);
        assert!(!got.contains("[templates.gtk3]") && !got.contains("[templates.gtk4]"));
        assert!(got.contains("[templates.vesktop]"));
        assert!(got.contains("[templates.kde]"));
        // Absent-from-roster defaults on.
        let toml = "[config]\n\n[templates.kitty]\ni = 1\n\n[templates.fish]\ni = 2\n\n[templates.btop]\ni = 3\n";
        let got = filter_matugen_config(toml, &|g: &str| match g {
            "kitty" => true,
            "btop" => false,
            _ => true,
        });
        assert!(got.contains("[templates.fish]"));
        assert!(!got.contains("[templates.btop]"));
    }

    fn gtk_reload_env(
        env: &mut EnvGuard,
        theme_json: &str,
        colors_json: &str,
    ) -> (TempDir, TempDir, PathBuf) {
        let home = temp_dir("gtkhome");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        let cfg = home.join(".config/redku");
        let cache = home.join(".cache/redku");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        if !theme_json.is_empty() {
            write_file(&cfg.join("theme.json"), theme_json);
        }
        if !colors_json.is_empty() {
            write_file(&cache.join("colors.json"), colors_json);
        }
        let bin = temp_dir("gtkbin");
        let log = home.join("calls.log");
        write_shim(
            bin.path(),
            "gsettings",
            &format!("printf '%s\\n' \"gsettings $*\" >> \"{}\"", log.display()),
        );
        write_shim(
            bin.path(),
            "pkill",
            &format!("printf '%s\\n' \"pkill $*\" >> \"{}\"", log.display()),
        );
        write_shim(
            bin.path(),
            "qs",
            &format!("printf '%s\\n' \"qs $*\" >> \"{}\"", log.display()),
        );
        env.prepend_path(bin.path());
        (home, bin, log)
    }

    #[test]
    fn theming_matugen_reload() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (_home, _bin, log) = gtk_reload_env(
            &mut env,
            "{\"gtkTheme\":\"adw\",\"gnomeAccent\":true}",
            "{\"primary\":\"#ffb59b\"}",
        );
        let read_calls =
            |log: &Path| -> String { std::fs::read_to_string(log).unwrap_or_default() };
        matugen_reload("dark", None);
        let got = read_calls(&log);
        assert!(
            got.contains("gsettings set org.gnome.desktop.interface color-scheme prefer-dark"),
            "{got}"
        );
        assert!(
            got.contains("gsettings set org.gnome.desktop.interface accent-color orange"),
            "{got}"
        );
        assert!(
            got.contains("gsettings set org.gnome.desktop.interface gtk-theme Adwaita"),
            "{got}"
        );
        assert!(
            got.contains("gsettings set org.gnome.desktop.interface gtk-theme adw-gtk3-dark"),
            "{got}"
        );
        assert!(
            !got.contains("gtk-theme \n") && !got.ends_with("gtk-theme "),
            "{got}"
        );
        assert!(got.contains("pkill -USR1 -x kitty"), "{got}");
        let _ = std::fs::write(&log, "");
        matugen_reload("light", None);
        let got = read_calls(&log);
        assert!(got.contains("color-scheme prefer-light"), "{got}");
        assert!(got.contains("gtk-theme adw-gtk3"), "{got}");
    }

    #[test]
    fn theming_matugen_reload_system_no_gtk() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (_home, _bin, log) = gtk_reload_env(
            &mut env,
            "{\"gtkTheme\":\"system\",\"gnomeAccent\":false}",
            "{\"primary\":\"#3584e4\"}",
        );
        matugen_reload("light", None);
        let got = std::fs::read_to_string(&log).unwrap_or_default();
        for line in got.lines() {
            assert!(
                !line.contains("gtk-theme"),
                "system wrote gtk-theme: {line}"
            );
            assert!(
                !line.contains("accent-color"),
                "accent off wrote accent: {line}"
            );
        }
        assert!(got.contains("color-scheme prefer-light"), "{got}");
        assert!(got.contains("pkill -USR1 -x kitty"), "{got}");
    }

    #[test]
    fn theming_resolve_gtk_theme() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("gtkres");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        let redku = home.join(".config/redku");
        std::fs::create_dir_all(&redku).unwrap();
        let path = redku.join("theme.json");
        let cases: &[(&str, &str, &str)] = &[
            ("{\"gtkTheme\":\"adw\"}", "adw-gtk3-dark", "adw-gtk3"),
            ("{\"gtkTheme\":\"adwaita\"}", "Adwaita-dark", "Adwaita"),
            ("{\"gtkTheme\":\"system\"}", "", ""),
            ("{\"gtkTheme\":\"nonsense\"}", "adw-gtk3-dark", "adw-gtk3"),
            ("{}", "adw-gtk3-dark", "adw-gtk3"),
            ("", "adw-gtk3-dark", "adw-gtk3"),
        ];
        for (theme, dark, light) in cases {
            if theme.is_empty() {
                let _ = std::fs::remove_file(&path);
            } else {
                write_file(&path, theme);
            }
            assert_eq!(resolve_gtk_theme("dark"), *dark, "{theme}");
            assert_eq!(resolve_gtk_theme("light"), *light, "{theme}");
        }
    }

    #[test]
    fn theming_nearest_gnome_accent() {
        for (hex, want) in [
            ("#ffb59b", "orange"),
            ("#3584e4", "blue"),
            ("#9141ac", "purple"),
            ("#8a8f98", "slate"),
        ] {
            assert_eq!(nearest_gnome_accent(hex).as_deref(), Some(want), "{hex}");
        }
        for (name, hex) in GNOME_NAMED_ACCENTS_FOR_TEST {
            assert_eq!(nearest_gnome_accent(hex).as_deref(), Some(*name), "{name}");
        }
        assert!(nearest_gnome_accent("not-a-colour").is_none());
    }

    const GNOME_NAMED_ACCENTS_FOR_TEST: &[(&str, &str)] = &[
        ("blue", "#3584e4"),
        ("teal", "#2190a4"),
        ("green", "#3a944a"),
        ("yellow", "#c88800"),
        ("orange", "#ed5b00"),
        ("red", "#e62d42"),
        ("pink", "#d56199"),
        ("purple", "#9141ac"),
        ("slate", "#6f8396"),
    ];

    #[test]
    fn theming_neutralize_hex() {
        let gray_val = |hex: &str| -> i64 {
            let out = neutralize_hex(hex);
            let r: i64 = i64::from_str_radix(&out[1..3], 16).unwrap();
            let g: i64 = i64::from_str_radix(&out[3..5], 16).unwrap();
            let b: i64 = i64::from_str_radix(&out[5..7], 16).unwrap();
            assert_eq!(r, g);
            assert_eq!(g, b);
            r
        };
        assert_eq!(gray_val("#000000"), 0);
        assert_eq!(gray_val("#ffffff"), 255);
        assert!(gray_val("#005ac1") < gray_val("#adc6ff"));
        assert_eq!(neutralize_hex("nope"), "nope");
    }

    #[test]
    fn theming_mean_chroma_separates() {
        // Real ffmpeg via PATH: serialize against the fake-ffmpeg shim tests.
        let _guard = env_lock();
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = temp_dir("chroma");
        let gray = dir.join("gray.png");
        let red = dir.join("red.png");
        write_file_bytes(&gray, &solid_png(16, 16, 128, 128, 128));
        write_file_bytes(&red, &solid_png(16, 16, 200, 40, 40));
        assert!(image_chroma(&gray.to_string_lossy()).unwrap_or(0.0) < ACHROMATIC_CHROMA);
        assert!(image_chroma(&red.to_string_lossy()).unwrap_or(0.0) > ACHROMATIC_CHROMA);
        // And the in-memory saturation helper agrees on raw pixels.
        let gray_px: Vec<u8> = (0..16 * 16).flat_map(|_| [128u8, 128, 128]).collect();
        assert!(mean_saturation(&gray_px).unwrap() < ACHROMATIC_CHROMA);
    }

    #[test]
    fn theming_palette_border_colors() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("borderhome");
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        assert!(palette_border_colors().is_none());
        write_file(
            &matugen_colors_path(),
            "{\"color4\":\"#12ab34\",\"background\":\"#010203\"}",
        );
        assert_eq!(
            palette_border_colors(),
            Some(("#12ab34".to_string(), "#010203".to_string()))
        );
    }

    #[test]
    fn theming_sync_follow_wallpaper() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("syncfollow");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        let redku = home.join(".config/redku");
        std::fs::create_dir_all(&redku).unwrap();
        let path = redku.join("theme.json");
        write_file(&path, "{\"followWallpaper\":false,\"themeApps\":true}");
        let read = |path: &Path| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        };
        sync_follow_wallpaper("Wallpaper");
        let got = read(&path);
        assert_eq!(got["followWallpaper"], json!(true));
        assert_eq!(got["themeApps"], json!(true));
        sync_follow_wallpaper("Dracula");
        assert_eq!(read(&path)["followWallpaper"], json!(false));
        sync_follow_wallpaper("Default");
        assert_eq!(read(&path)["followWallpaper"], json!(true));
        write_file(&path, "{\"scheme\":\"dark\",\"themeApps\":true}");
        sync_follow_wallpaper("Default");
        assert_eq!(read(&path)["followWallpaper"], json!(false));
    }

    #[test]
    fn theming_matugen_follows() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("follows");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        let redku = home.join(".config/redku");
        std::fs::create_dir_all(&redku).unwrap();
        let cases: &[(bool, &str, bool)] = &[
            (true, "Wallpaper", true),
            (true, "Default", true),
            (true, "", true),
            (false, "Wallpaper", false),
            (true, "Nord Dark", false),
        ];
        for (follow, theme, want) in cases {
            write_file(
                &redku.join("theme.json"),
                &format!("{{\"followWallpaper\":{follow}}}"),
            );
            write_file(
                &redku.join("shell.json"),
                &format!("{{\"theme\":{{\"theme\":{theme:?}}}}}"),
            );
            assert_eq!(matugen_follows(), *want, "follow={follow} theme={theme}");
        }
    }

    #[test]
    fn theming_apply_font() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let config_home = temp_dir("fonthome");
        env.set("XDG_CONFIG_HOME", config_home.path().to_str().unwrap());
        std::fs::create_dir_all(config_home.join("kitty")).unwrap();
        let bin = temp_dir("fontbin");
        let log = config_home.join("calls.log");
        write_shim(
            bin.path(),
            "gsettings",
            &format!("printf '%s\\n' \"gsettings $*\" >> \"{}\"", log.display()),
        );
        write_shim(
            bin.path(),
            "pkill",
            &format!("printf '%s\\n' \"pkill $*\" >> \"{}\"", log.display()),
        );
        env.prepend_path(bin.path());
        let calls = |log: &Path| -> String { std::fs::read_to_string(log).unwrap_or_default() };
        let kitty_font = |config_home: &Path| -> String {
            std::fs::read_to_string(config_home.join("kitty/current-font.conf")).unwrap()
        };
        apply_font(b"{\"fontFamily\":\"Space Grotesk\",\"fontSize\":13}");
        let got = calls(&log);
        assert!(
            got.contains("gsettings set org.gnome.desktop.interface font-name Space Grotesk 13"),
            "{got}"
        );
        assert!(
            got.contains("monospace-font-name JetBrainsMono Nerd Font 13"),
            "{got}"
        );
        assert_eq!(
            kitty_font(config_home.path()),
            "font_family JetBrainsMono Nerd Font\nfont_size 13\n"
        );
        apply_font(b"{\"fontFamily\":\"Space Grotesk\",\"terminalFontFamily\":\"Maple Mono NF\",\"fontSize\":12}");
        let got = calls(&log);
        assert!(got.contains("font-name Space Grotesk 12"), "{got}");
        assert!(
            got.contains("monospace-font-name Maple Mono NF 12"),
            "{got}"
        );
        assert_eq!(
            kitty_font(config_home.path()),
            "font_family Maple Mono NF\nfont_size 12\n"
        );
        assert_eq!(
            frame_sigs(b"{\"fontFamily\":\"Fira Sans\",\"terminalFontFamily\":\"Maple Mono NF\",\"fontSize\":12}").1,
            "Fira Sans\u{1f}Maple Mono NF\u{1f}12"
        );
        assert_eq!(frame_sigs(b"{}").1, "\u{1f}\u{1f}0");
    }

    #[test]
    fn theming_carrier_keeps_both_looks() {
        let out = br##"{"colors":{
        "surface":{"dark":{"color":"#101010"},"default":{"color":"#f0f0f0"},"light":{"color":"#f0f0f0"}},
        "primary":{"default":{"color":"#336699"}}}}"##;
        let (active, dark, light) = parse_matugen_palette(out, "light").unwrap();
        let carrier = matugen_carrier(
            &matugen_shell_palette(&active),
            &matugen_shell_palette(&dark),
            &matugen_shell_palette(&light),
            "light",
        );
        let hex = |role: &str, mode: &str| -> String {
            carrier["colors"][role][mode]["hex"]
                .as_str()
                .unwrap_or("")
                .to_string()
        };
        for (role, mode, want) in [
            ("surface", "default", "#f0f0f0"),
            ("surface", "dark", "#101010"),
            ("surface", "light", "#f0f0f0"),
            ("surface_argb", "dark", "#ff101010"),
            ("background", "dark", "#101010"),
            ("primary", "dark", "#336699"),
            ("primary", "light", "#336699"),
        ] {
            assert_eq!(hex(role, mode), want, "{role}.{mode}");
        }
        assert_eq!(carrier["mode"], json!("light"));
    }

    #[test]
    fn theming_apply_kde_colors() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("kdehome");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        write_file(
            &kdeglobals_path(),
            "[General]\nColorScheme=SomethingElse\nfont=Comic Sans,11\n\n[Icons]\nTheme=breeze-dark\n\n[KDE]\nwidgetStyle=Darkly\n\n[Colors:View]\nBackgroundNormal=#ffffff\n\n[Colors:Header][Inactive]\nBackgroundNormal=#ffffff\n",
        );
        write_file(
            &matugen_kde_colors_path(),
            "[Colors:View]\nBackgroundNormal=#101010\nBackgroundAlternate=#181818\n\n[Colors:Header][Inactive]\nBackgroundNormal=#101010\n\n[WM]\nactiveBackground=#202020\n",
        );
        let emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let e2 = Arc::clone(&emitted);
        let emitter = move || {
            e2.store(true, std::sync::atomic::Ordering::SeqCst);
        };
        apply_kde_colors(Some(&emitter));
        let out = std::fs::read_to_string(kdeglobals_path()).unwrap();
        for want in [
            "font=Comic Sans,11",
            "Theme=breeze-dark",
            "widgetStyle=Darkly",
            "ColorScheme=SomethingElse",
            "BackgroundNormal=#101010",
            "BackgroundAlternate=#181818",
            "[Colors:Header][Inactive]",
            "activeBackground=#202020",
        ] {
            assert!(out.contains(want), "missing {want}:\n{out}");
        }
        assert!(!out.contains("#ffffff"), "{out}");
        assert!(emitted.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn theming_apply_kde_colors_without_file() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("kdenofile");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        write_file(
            &matugen_kde_colors_path(),
            "[Colors:View]\nBackgroundNormal=#101010\n",
        );
        std::fs::create_dir_all(kdeglobals_path().parent().unwrap()).unwrap();
        apply_kde_colors(None);
        let out = std::fs::read_to_string(kdeglobals_path()).unwrap();
        assert!(out.contains("BackgroundNormal=#101010"), "{out}");
    }

    #[test]
    fn theming_render_filtered_xdg() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("renderxdg");
        let cfg_home = home.join("profile/.config");
        let cache_home = home.join("profile/.cache");
        let data_home = home.join("profile/data");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", cfg_home.to_str().unwrap());
        env.set("XDG_CACHE_HOME", cache_home.to_str().unwrap());
        env.set("XDG_DATA_HOME", data_home.to_str().unwrap());
        let bin = temp_dir("renderbin");
        let seen = home.join("seen.toml");
        write_shim(
            bin.path(),
            "matugen",
            &format!("cp \"$2\" \"{}\"", seen.display()),
        );
        env.prepend_path(bin.path());
        std::fs::create_dir_all(cache_home.join("redku")).unwrap();
        let src = cfg_home.join("matugen/config.toml");
        write_file(
            &src,
            "[config]\n\n[templates.kitty]\ninput_path = \"~/.config/matugen/templates/kitty-colors.conf\"\noutput_path = \"~/.config/kitty/current-theme.conf\"\n\n[templates.hypr]\ninput_path = \"~/.config/matugen/templates/hypr-colors.lua\"\noutput_path = \"~/.cache/redku/hypr-colors.lua\"\n\n[templates.telegram]\ninput_path = \"~/.config/matugen/templates/telegram.tdesktop-theme\"\noutput_path = \"~/.local/share/TelegramDesktop/tdata/matugen.tdesktop-theme\"\n",
        );
        assert!(matugen_render_filtered(
            &src,
            &home.join("carrier.json"),
            &|_g: &str| true
        ));
        let got = std::fs::read_to_string(&seen).unwrap();
        for want in [
            format!(
                "input_path = \"{}/matugen/templates/kitty-colors.conf\"",
                cfg_home.display()
            ),
            format!(
                "output_path = \"{}/kitty/current-theme.conf\"",
                cfg_home.display()
            ),
            format!(
                "output_path = \"{}/redku/hypr-colors.lua\"",
                cache_home.display()
            ),
            format!(
                "output_path = \"{}/TelegramDesktop/tdata/matugen.tdesktop-theme\"",
                data_home.display()
            ),
        ] {
            assert!(got.contains(&want), "missing {want}:\n{got}");
        }
        assert!(!got.contains("~/"), "{got}");
        // expand with unset XDG falls back to HOME defaults.
        let mut env2 = EnvGuard::new();
        env2.set("HOME", "/home/u");
        env2.remove("XDG_CONFIG_HOME");
        env2.remove("XDG_CACHE_HOME");
        env2.remove("XDG_DATA_HOME");
        assert_eq!(
            expand_matugen_home("a = \"~/.config/x\"\nb = \"~/.cache/y\"\nc = \"~/.local/share/z\"\nd = \"~/.steam/s\""),
            "a = \"/home/u/.config/x\"\nb = \"/home/u/.cache/y\"\nc = \"/home/u/.local/share/z\"\nd = \"~/.steam/s\""
        );
    }

    fn fake_matugen_json(dark: &str, def: &str, light: &str) -> String {
        let roles = [
            "surface",
            "surface_variant",
            "surface_container_lowest",
            "surface_container_low",
            "surface_container",
            "surface_container_high",
            "surface_container_highest",
            "inverse_surface",
            "inverse_on_surface",
            "surface_tint",
            "primary",
            "primary_container",
            "secondary",
            "secondary_container",
            "tertiary",
            "tertiary_container",
            "error",
            "error_container",
            "outline",
            "outline_variant",
            "on_surface",
            "on_surface_variant",
            "on_primary",
            "on_primary_container",
            "on_secondary",
            "on_secondary_container",
            "on_tertiary",
            "on_tertiary_container",
            "on_error",
            "on_error_container",
            "shadow",
            "scrim",
            "background",
            "on_background",
            "inverse_primary",
        ];
        let mut colors = serde_json::Map::new();
        for r in roles {
            colors.insert(
                r.to_string(),
                json!({ "dark": { "color": dark }, "default": { "color": def }, "light": { "color": light } }),
            );
        }
        json!({ "colors": colors }).to_string()
    }

    #[test]
    fn theming_matugen_apply_invokes_binary() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("applyhome");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        let bin = temp_dir("applybin");
        env.prepend_path(bin.path());
        write_shim(bin.path(), "redku-cmd-folders", "exit 0");
        let log = home.join("matugen.argv");
        let json_dark = home.join("dark.json");
        let json_light = home.join("light.json");
        write_file(
            &json_dark,
            &fake_matugen_json("#0a0a0a", "#0b0b0b", "#0c0c0c"),
        );
        write_file(
            &json_light,
            &fake_matugen_json("#f0f0f0", "#f1f1f1", "#f2f2f2"),
        );
        write_shim(
            bin.path(),
            "matugen",
            &format!(
                "printf '%s\\n' \"$*\" >> \"{}\"\nmode=dark\nprev=\nfor a in \"$@\"; do case \"$prev\" in -m) mode=\"$a\";; esac; prev=\"$a\"; done\ncase \"$1\" in\n  image) if [ \"$mode\" = light ]; then cat \"{}\"; else cat \"{}\"; fi ;;\nesac",
                log.display(),
                json_light.display(),
                json_dark.display()
            ),
        );
        write_shim(bin.path(), "gsettings", ":");
        write_shim(bin.path(), "pkill", ":");
        write_shim(bin.path(), "qs", ":");
        write_shim(bin.path(), "redku-cursor-material-recolor", "exit 1");
        let mg_dir = home.join(".config/matugen");
        std::fs::create_dir_all(&mg_dir).unwrap();
        write_file(&mg_dir.join("config.toml"), "[config]\n");
        write_file(&mg_dir.join("apps.toml"), "[config]\n");
        let redku = home.join(".config/redku");
        std::fs::create_dir_all(redku.join("palette-bridge")).unwrap();
        write_file(&redku.join("palette-bridge/matugen.toml"), "[config]\n");
        let dark_wall = home.join("dark-wall.png");
        let light_wall = home.join("light-wall.png");
        write_file_bytes(&dark_wall, &solid_png(16, 16, 12, 12, 12));
        write_file_bytes(&light_wall, &solid_png(16, 16, 240, 240, 240));
        let colors_path = home.join(".cache/redku/colors.json");
        let combos: &[(&str, &str, &str, &Path, f64, String, &str)] = &[];
        let _ = combos;
        let cases: Vec<(&str, &str, &str, PathBuf, f64, String, &str)> = vec![
            (
                "smart dark",
                "smart",
                "saturation",
                dark_wall.clone(),
                0.0,
                format!("image {} -t scheme-tonal-spot -m dark --contrast 0.00 --lightness-dark -0.03 --lightness-light 0.00 --source-color-index 0 --prefer saturation --json hex --dry-run", dark_wall.display()),
                "#0a0a0a",
            ),
            (
                "smart light",
                "smart",
                "saturation",
                light_wall.clone(),
                0.0,
                format!("image {} -t scheme-tonal-spot -m light --contrast 0.00 --lightness-dark -0.03 --lightness-light 0.00 --source-color-index 0 --prefer saturation --json hex --dry-run", light_wall.display()),
                "#f2f2f2",
            ),
            (
                "explicit light",
                "light",
                "value",
                dark_wall.clone(),
                0.5,
                format!("image {} -t scheme-tonal-spot -m light --contrast 0.50 --lightness-dark -0.03 --lightness-light 0.00 --source-color-index 0 --prefer value --json hex --dry-run", dark_wall.display()),
                "#f2f2f2",
            ),
        ];
        for (name, mode, prefer, img, contrast, want_args, want_surface) in &cases {
            let _ = std::fs::remove_file(&log);
            let _ = std::fs::remove_file(&colors_path);
            write_file(
                &redku.join("matugen.json"),
                &format!("{{\"engine\":\"matugen\",\"mode\":\"{mode}\",\"prefer\":\"{prefer}\",\"contrast\":{contrast},\"themeRyokuApps\":true}}"),
            );
            matugen_apply(&img.to_string_lossy())
                .unwrap_or_else(|e| panic!("{name}: matugenApply: {e}"));
            let logged = std::fs::read_to_string(&log).expect("argv log");
            assert!(
                logged.contains(want_args),
                "{name}: argv missing\nwant: {want_args}\ngot:\n{logged}"
            );
            let carrier = home.join(".cache/redku/matugen-carrier.json");
            let active_bridge = home.join(".cache/redku/active-matugen.toml");
            let want_bridge = format!("-c {} json {}", active_bridge.display(), carrier.display());
            assert!(
                logged.contains(&want_bridge),
                "{name}: bridge render missing\nwant: {want_bridge}\ngot:\n{logged}"
            );
            let pal: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&colors_path).unwrap()).unwrap();
            for k in ["background", "foreground", "color0", "color4", "color8"] {
                assert!(
                    !pal[k].as_str().unwrap_or("").is_empty(),
                    "{name}: missing base16 {k}"
                );
            }
            for k in [
                "surface",
                "onSurface",
                "primary",
                "onPrimary",
                "surfaceContainerHigh",
                "outline",
                "shadow",
                "scrim",
            ] {
                assert!(
                    !pal[k].as_str().unwrap_or("").is_empty(),
                    "{name}: missing role {k}"
                );
            }
            assert_eq!(
                pal["surface"].as_str(),
                Some(*want_surface),
                "{name} surface"
            );
        }
    }

    #[test]
    fn theming_matugen_apply_neutralizes() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("neutralhome");
        env.set("HOME", home.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        let bin = temp_dir("neutralbin");
        env.prepend_path(bin.path());
        write_shim(bin.path(), "redku-cmd-folders", "exit 0");
        // Blue fallback JSON with palettes.
        let mut doc: serde_json::Value =
            serde_json::from_str(&fake_matugen_json("#adc6ff", "#adc6ff", "#445e91")).unwrap();
        doc.as_object_mut().unwrap().insert(
            "palettes".to_string(),
            json!({
                "primary": { "40": { "color": "#005ac1" }, "80": { "color": "#adc6ff" } },
                "secondary": { "80": { "color": "#bfc6dc" } }
            }),
        );
        let blue = home.join("blue.json");
        write_file(&blue, &doc.to_string());
        write_shim(
            bin.path(),
            "matugen",
            &format!("case \"$1\" in image) cat \"{}\";; esac", blue.display()),
        );
        write_shim(bin.path(), "gsettings", ":");
        write_shim(bin.path(), "pkill", ":");
        write_shim(bin.path(), "qs", ":");
        write_shim(bin.path(), "redku-cursor-material-recolor", "exit 1");
        let mg_dir = home.join(".config/matugen");
        std::fs::create_dir_all(&mg_dir).unwrap();
        write_file(&mg_dir.join("config.toml"), "[config]\n");
        write_file(&mg_dir.join("apps.toml"), "[config]\n");
        let redku = home.join(".config/redku");
        std::fs::create_dir_all(&redku).unwrap();
        write_file(
            &redku.join("matugen.json"),
            "{\"mode\":\"dark\",\"prefer\":\"saturation\",\"themeRyokuApps\":true}",
        );
        let colors_path = home.join(".cache/redku/colors.json");
        let tones_path = home.join(".cache/redku/tones.json");
        let gray = home.join("gray.png");
        let colour = home.join("colour.png");
        write_file_bytes(&gray, &solid_png(16, 16, 30, 30, 30));
        write_file_bytes(&colour, &solid_png(16, 16, 200, 40, 40));
        let is_gray = |hex: &str| -> bool {
            hex.len() == 7
                && hex[1..3].eq_ignore_ascii_case(&hex[3..5])
                && hex[3..5].eq_ignore_ascii_case(&hex[5..7])
        };
        let read_pal = |p: &Path| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
        };
        matugen_apply(&gray.to_string_lossy()).unwrap();
        assert!(
            is_gray(read_pal(&colors_path)["primary"].as_str().unwrap()),
            "gray wall primary not gray"
        );
        let tones = read_pal(&tones_path);
        assert!(
            is_gray(tones["primary"]["80"].as_str().unwrap()),
            "tones not gray"
        );
        matugen_apply(&colour.to_string_lossy()).unwrap();
        assert!(
            !is_gray(read_pal(&colors_path)["primary"].as_str().unwrap()),
            "colour wall was neutralized"
        );
    }

    #[test]
    fn theming_restorable_still() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let dir = temp_dir("restorable");
        env.set("XDG_STATE_HOME", dir.path().to_str().unwrap());
        assert_eq!(restorable_still(), "");
        let still = dir.join("wall.png");
        let clip = dir.join("wall.mp4");
        write_file_bytes(&still, b"x");
        write_file_bytes(&clip, b"x");
        write_wall_state(&still.to_string_lossy()).unwrap();
        assert_eq!(restorable_still(), still.to_str().unwrap());
        write_wall_state(&clip.to_string_lossy()).unwrap();
        assert_eq!(restorable_still(), "");
        write_wall_state(&dir.join("gone.png").to_string_lossy()).unwrap();
        assert_eq!(restorable_still(), "");
        write_wall_state("").unwrap();
        assert_eq!(restorable_still(), "");
    }

    // --- bar ---------------------------------------------------------------------

    const CATALOG_FIXTURE: &str = r#"[
      { "id": "launcher",   "gid": "G1",  "label": "Launcher",        "gloss": "g", "category": "Bar",
        "desc": "The mark that opens the launcher and this panel.",
        "settings": [
          { "key": "launcherLogoMode", "type": "choice", "label": "Mark", "options": ["text", "icon"] },
          { "key": "launcherLogoText", "type": "choice", "label": "Wordmark", "options": ["redku", "omarchy", "hyprland", "arch", "omacom"] },
          { "key": "launcherLogoIcon", "type": "choice", "label": "Glyph", "options": ["redku", "arch", "dragon"] } ] },
      { "id": "workspaces", "gid": "G2",  "label": "Workspaces",      "gloss": "g",   "category": "Bar",
        "settings": [
          { "key": "workspaceMode",     "type": "choice", "label": "Shown",            "options": ["active", "5", "10"] },
          { "key": "workspaceStyle",    "type": "choice", "label": "Marker",           "options": ["default", "numbers", "magic", "kanji", "rings", "aurora", "pacman"] },
          { "key": "isolateMonitors",   "type": "toggle", "label": "Isolate monitors" } ] },
      { "id": "status",     "gid": "G3",  "label": "Status",          "visKey": "status",   "desc": "Arch update, tray, notifications" },
      { "id": "vitals",     "gid": "G20", "label": "CPU & RAM",       "visKey": "vitals" },
      { "id": "volume",     "gid": "G6",  "label": "Volume",          "visKey": "volume",
        "settings": [ { "key": "audioBoost", "type": "toggle", "label": "Allow over 100%" } ] },
      { "id": "clock",      "gid": "G8",  "label": "Clock",           "desc": "weather, clock, date, indicators",
        "settings": [ { "key": "clock12h", "type": "toggle", "label": "12-hour" },
                      { "key": "weatherImperial", "type": "toggle", "label": "Fahrenheit" },
                      { "key": "weather", "type": "toggle", "label": "Weather", "visKey": true } ] },
      { "id": "media",      "gid": "G9",  "label": "Now playing",     "visKey": "mpris",
        "settings": [ { "key": "mprisBarStyle", "type": "choice", "label": "Style", "options": ["default", "full"] },
                      { "key": "mprisTitleWidth", "type": "int", "label": "Title width", "min": 88, "max": 400 } ] },
      { "id": "quick",      "gid": "G10", "label": "Quick",           "visKey": "quick",    "desc": "keep awake, media, theme" },
      { "id": "network",    "gid": "G11", "label": "Network",         "visKey": "network" },
      { "id": "power",      "gid": "G14", "label": "Power",           "visKey": "power" },
      { "id": "bluetooth",  "gid": "G15", "label": "Bluetooth",       "visKey": "bluetooth" },
      { "id": "storage",    "gid": "G18", "label": "Storage",         "visKey": "storage" },
      { "id": "layout",     "gid": "G19", "label": "Keyboard layout", "visKey": "layout" }
    ]"#;

    fn test_catalog() -> Vec<CatalogWidget> {
        serde_json::from_str(CATALOG_FIXTURE).expect("fixture parses")
    }

    fn bar_layout_of(ids: &[&str]) -> BarLayout {
        BarLayout {
            version: 1,
            left: ids.iter().map(|s| s.to_string()).collect(),
            center: vec!["m".to_string()],
            right: vec!["x".to_string(), "y".to_string()],
        }
    }

    type BarMoveCase<'a> = (
        &'a str,
        &'a str,
        &'a str,
        Placement,
        Option<(Vec<&'a str>, Vec<&'a str>, Vec<&'a str>)>,
    );

    #[test]
    fn theming_bar_layout_move() {
        let base = BarLayout {
            version: 1,
            left: vec!["a".into(), "b".into(), "c".into()],
            center: vec!["m".into()],
            right: vec!["x".into(), "y".into()],
        };
        let cases: Vec<BarMoveCase> = vec![
            (
                "index within",
                "c",
                "left",
                Placement {
                    has_index: true,
                    index: 0,
                    before: String::new(),
                    after: String::new(),
                },
                Some((vec!["c", "a", "b"], vec!["m"], vec!["x", "y"])),
            ),
            (
                "index past end clamps",
                "a",
                "left",
                Placement {
                    has_index: true,
                    index: 99,
                    before: String::new(),
                    after: String::new(),
                },
                Some((vec!["b", "c", "a"], vec!["m"], vec!["x", "y"])),
            ),
            (
                "before anchor",
                "y",
                "left",
                Placement {
                    has_index: false,
                    index: 0,
                    before: "b".into(),
                    after: String::new(),
                },
                Some((vec!["a", "y", "b", "c"], vec!["m"], vec!["x"])),
            ),
            (
                "after anchor",
                "x",
                "left",
                Placement {
                    has_index: false,
                    index: 0,
                    before: String::new(),
                    after: "a".into(),
                },
                Some((vec!["a", "x", "b", "c"], vec!["m"], vec!["y"])),
            ),
            (
                "cross to center",
                "a",
                "center",
                Placement::default(),
                Some((vec!["b", "c"], vec!["m", "a"], vec!["x", "y"])),
            ),
            (
                "unknown anchor",
                "a",
                "right",
                Placement {
                    has_index: false,
                    index: 0,
                    before: "nope".into(),
                    after: String::new(),
                },
                None,
            ),
            ("unknown section", "a", "middle", Placement::default(), None),
        ];
        for (name, id, section, p, want) in cases {
            let got = layout_move(&base, id, section, &p);
            match want {
                None => assert!(got.is_err(), "{name}"),
                Some((l, c, r)) => {
                    let got = got.unwrap();
                    assert_eq!(got.left, l, "{name} left");
                    assert_eq!(got.center, c, "{name} center");
                    assert_eq!(got.right, r, "{name} right");
                    assert_eq!(base.left, vec!["a", "b", "c"], "{name}: input mutated");
                }
            }
        }
        let _ = bar_layout_of(&["a"]);
    }

    #[test]
    fn theming_bar_normalize_layout() {
        let known = vec![
            KnownWidget {
                id: "a".into(),
                section: "left".into(),
            },
            KnownWidget {
                id: "b".into(),
                section: "left".into(),
            },
            KnownWidget {
                id: "m".into(),
                section: "center".into(),
            },
            KnownWidget {
                id: "x".into(),
                section: "right".into(),
            },
            KnownWidget {
                id: "plug".into(),
                section: "center".into(),
            },
        ];
        let inp = BarLayout {
            version: 0,
            left: vec!["a".into(), "a".into(), "b".into()],
            center: vec!["m".into(), "stale".into()],
            right: vec!["x".into()],
        };
        let got = normalize_layout(&inp, &known);
        assert_eq!(got.left, vec!["a", "b"]);
        assert_eq!(got.center, vec!["m", "plug"]);
        assert_eq!(got.right, vec!["x"]);
        assert_eq!(got.version, 1);
        let known2 = vec![
            KnownWidget {
                id: "a".into(),
                section: "right".into(),
            },
            KnownWidget {
                id: "b".into(),
                section: "right".into(),
            },
        ];
        let got2 = normalize_layout(
            &BarLayout {
                version: 0,
                left: vec![],
                center: vec![],
                right: vec!["a".into()],
            },
            &known2,
        );
        assert_eq!(got2.right, vec!["a", "b"]);
    }

    #[test]
    fn theming_bar_defaults_and_visibility() {
        let cat = test_catalog();
        assert_eq!(layout_defaults(&cat), shipped_layout());
        let partial = vec![
            CatalogWidget {
                id: "launcher".into(),
                ..Default::default()
            },
            CatalogWidget {
                id: "clock".into(),
                ..Default::default()
            },
        ];
        let gp = layout_defaults(&partial);
        assert_eq!(gp.left, vec!["launcher"]);
        assert_eq!(gp.center, vec!["clock"]);
        assert!(gp.right.is_empty());
        let vis = visibility_defaults(&cat);
        assert!(vis.contains_key("weather"));
        assert_eq!(vis.get("weather"), Some(&true));
        assert_eq!(vis.get("status"), Some(&true));
        assert_eq!(vis.get("power"), Some(&false));
        assert_eq!(vis.get("bluetooth"), Some(&false));
    }

    #[test]
    fn theming_bar_list_rows() {
        let l = BarLayout {
            version: 1,
            left: vec!["launcher".into(), "clock".into()],
            center: vec![],
            right: vec!["plug".into()],
        };
        let mut meta = std::collections::HashMap::new();
        meta.insert(
            "launcher".to_string(),
            WidgetMeta {
                label: "Launcher".into(),
                kind: "builtin".into(),
                shown: true,
            },
        );
        meta.insert(
            "clock".to_string(),
            WidgetMeta {
                label: "Clock".into(),
                kind: "builtin".into(),
                shown: false,
            },
        );
        meta.insert(
            "plug".to_string(),
            WidgetMeta {
                label: "My Plugin".into(),
                kind: "plugin".into(),
                shown: true,
            },
        );
        let rows = bar_list_rows(&l, &meta);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, "launcher");
        assert_eq!(rows[0].section, "left");
        assert_eq!(rows[0].index, 0);
        assert_eq!(rows[1].index, 1);
        assert!(!rows[1].shown);
        assert_eq!(rows[2].kind, "plugin");
        let ghost = BarLayout {
            version: 1,
            left: vec!["ghost".into()],
            center: vec![],
            right: vec![],
        };
        assert!(bar_list_rows(&ghost, &meta).is_empty());
    }

    fn setting(typ: &str, options: &[&str], min: Option<i64>, max: Option<i64>) -> CatalogSetting {
        CatalogSetting {
            key: "k".into(),
            typ: typ.into(),
            label: String::new(),
            options: options.iter().map(|s| s.to_string()).collect(),
            min,
            max,
            vis_key: None,
        }
    }

    #[test]
    fn theming_bar_validate_builtin() {
        let cases: Vec<(CatalogSetting, &str, Option<&str>)> = vec![
            (
                setting("choice", &["text", "icon"], None, None),
                "icon",
                Some("\"icon\""),
            ),
            (
                setting("choice", &["text", "icon"], None, None),
                "video",
                None,
            ),
            (setting("toggle", &[], None, None), "on", Some("true")),
            (setting("toggle", &[], None, None), "false", Some("false")),
            (setting("toggle", &[], None, None), "maybe", None),
            (
                setting("multi", &["claude", "codex", "opencode"], None, None),
                "claude,codex",
                Some("[\"claude\",\"codex\"]"),
            ),
            (
                setting("multi", &["claude"], None, None),
                "claude,gemini",
                None,
            ),
            (setting("int", &[], Some(0), Some(10)), "5", Some("5")),
            (setting("int", &[], Some(0), Some(10)), "99", None),
            (setting("int", &[], Some(0), Some(10)), "-1", None),
            (setting("int", &[], Some(0), Some(10)), "five", None),
            (
                setting("text", &[], None, None),
                "hi there",
                Some("\"hi there\""),
            ),
            (setting("colour", &[], None, None), "x", None),
        ];
        for (s, raw, want) in cases {
            let got = validate_builtin_setting(&s, raw);
            match want {
                Some(w) => assert_eq!(got.map(|v| v.to_string()), Ok(w.to_string()), "{raw}"),
                None => assert!(got.is_err(), "{raw}"),
            }
        }
    }

    #[test]
    fn theming_bar_validate_plugin() {
        let choice = json!({"type": "choice", "options": [{"value": "red", "label": "Red"}, {"value": "blue", "label": "Blue"}]});
        let slider = json!({"type": "slider", "min": 0.0, "max": 1.0});
        let cases: Vec<(serde_json::Value, &str, Option<&str>)> = vec![
            (choice.clone(), "blue", Some("\"blue\"")),
            (choice.clone(), "green", None),
            (json!({"type": "toggle"}), "on", Some("true")),
            (json!({"type": "toggle"}), "x", None),
            (slider.clone(), "0.5", Some("0.5")),
            (slider.clone(), "2", None),
            (json!({"type": "text"}), "hello", Some("\"hello\"")),
        ];
        for (ms, raw, want) in cases {
            let got = validate_plugin_setting(&ms, raw);
            match want {
                Some(w) => assert_eq!(got.map(|v| v.to_string()), Ok(w.to_string()), "{raw}"),
                None => assert!(got.is_err(), "{raw}"),
            }
        }
    }

    fn bar_test_store() -> (TempDir, Arc<crate::settings::SettingsStore>) {
        let root = temp_dir("barroot");
        let cat_path = root.join("quickshell/shell/modules/bar/barstyles/qsbar/core/widgets.json");
        write_file(&cat_path, CATALOG_FIXTURE);
        let store = Arc::new(crate::settings::SettingsStore::new(
            &root.join("shell.json"),
        ));
        (root, store)
    }

    fn bar_dispatch(store: &crate::settings::SettingsStore, line: &str) -> String {
        let args: Vec<String> = line.split_whitespace().map(|s| s.to_string()).collect();
        bar_cli_with_store(&args, store)
    }

    #[test]
    fn theming_bar_verbs_through_store() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (root, store) = bar_test_store();
        env.set("REDKU_SHELL_DIR", root.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", root.join("config").to_str().unwrap());
        env.set("XDG_DATA_HOME", root.join("data").to_str().unwrap());
        env.set("REDKU_PLUGINS_DIR", "");
        let out = bar_dispatch(&store, "list --json");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&out).expect("list json");
        assert_eq!(rows[0]["id"], json!("launcher"));
        assert_eq!(rows[0]["section"], json!("left"));
        assert_eq!(rows[0]["index"], json!(0));
        for r in &rows {
            if r["id"] == json!("power") || r["id"] == json!("bluetooth") {
                assert_eq!(r["shown"], json!(false), "{r}");
            }
        }
        assert_eq!(
            bar_dispatch(&store, "move clock --section left --index 0"),
            "ok"
        );
        let layout = parse_layout(&store.raw_snapshot());
        assert_eq!(layout.left[0], "clock");
        assert!(!layout.center.iter().any(|x| x == "clock"));
        assert_eq!(bar_dispatch(&store, "show power"), "ok");
        assert_eq!(
            parse_widgets(&store.raw_snapshot()).get("power"),
            Some(&true)
        );
        assert_eq!(bar_dispatch(&store, "hide status"), "ok");
        assert_eq!(
            parse_widgets(&store.raw_snapshot()).get("status"),
            Some(&false)
        );
        assert!(bar_dispatch(&store, "hide launcher").starts_with("err bar"));
        assert_eq!(
            bar_dispatch(&store, "set launcher launcherLogoText arch"),
            "ok"
        );
        assert_eq!(
            store.raw_snapshot()["qsbar"]["launcherLogoText"],
            json!("arch")
        );
        assert!(bar_dispatch(&store, "set launcher launcherLogoText nope").starts_with("err bar"));
        assert_eq!(bar_dispatch(&store, "set volume audioBoost on"), "ok");
        assert_eq!(store.raw_snapshot()["qsbar"]["audioBoost"], json!(true));
        assert_eq!(bar_dispatch(&store, "set media mprisTitleWidth 300"), "ok");
        assert_eq!(store.raw_snapshot()["qsbar"]["mprisTitleWidth"], json!(300));
        assert!(bar_dispatch(&store, "set media mprisTitleWidth 401").starts_with("err bar"));
        assert_eq!(bar_dispatch(&store, "position bottom"), "ok");
        assert_eq!(bar_dispatch(&store, "form islands"), "ok");
        let qs = store.raw_snapshot()["qsbar"].clone();
        assert_eq!(qs["barPosition"], json!("bottom"));
        assert_eq!(qs["barShellStyle"], json!("islands"));
        assert!(bar_dispatch(&store, "form sideways").starts_with("err bar"));
        assert_eq!(bar_dispatch(&store, "defaults"), "ok");
        assert_eq!(parse_layout(&store.raw_snapshot()).center[0], "clock");
        let w = parse_widgets(&store.raw_snapshot());
        assert_eq!(w.get("power"), Some(&false));
        assert_eq!(w.get("bluetooth"), Some(&false));
        assert_eq!(w.get("status"), Some(&true));
        assert_eq!(w.get("weather"), Some(&true));
    }

    #[test]
    fn theming_bar_isolate_monitors_and_clock_format() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (root, store) = bar_test_store();
        env.set("REDKU_SHELL_DIR", root.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", root.join("config").to_str().unwrap());
        env.set("XDG_DATA_HOME", root.join("data").to_str().unwrap());
        assert_eq!(
            bar_dispatch(&store, "set workspaces isolateMonitors on"),
            "ok"
        );
        assert_eq!(
            store.raw_snapshot()["qsbar"]["isolateMonitors"],
            json!(true)
        );
        assert_eq!(
            bar_dispatch(&store, "set workspaces isolateMonitors off"),
            "ok"
        );
        assert_eq!(
            store.raw_snapshot()["qsbar"]["isolateMonitors"],
            json!(false)
        );
        for (value, want24) in [("off", true), ("on", false)] {
            assert_eq!(
                bar_dispatch(&store, &format!("set clock clock12h {value}")),
                "ok"
            );
            assert_eq!(
                store.raw_snapshot()["general"]["clock_format_24_h"],
                json!(want24)
            );
            let reloaded = crate::settings::SettingsStore::new(store.path());
            assert_eq!(
                reloaded.raw_snapshot()["general"]["clock_format_24_h"],
                json!(want24)
            );
        }
    }

    #[test]
    fn theming_bar_catalog_with_plugin() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (root, store) = bar_test_store();
        env.set("REDKU_SHELL_DIR", root.path().to_str().unwrap());
        env.set("XDG_CONFIG_HOME", root.join("config").to_str().unwrap());
        env.set("XDG_DATA_HOME", root.join("data").to_str().unwrap());
        let plugins_dir = root.join("extra-plugins");
        let man_dir = plugins_dir.join("myplug");
        std::fs::create_dir_all(&man_dir).unwrap();
        write_file(
            &man_dir.join("manifest.json"),
            "{\"id\":\"myplug\",\"name\":\"My Plugin\",\"version\":\"2.1.0\",\"hosts\":[\"topbarGlyph\",\"framePopout\"],\"defaults\":{\"bar\":{\"section\":\"center\"}},\"metadata\":{\"settings\":[{\"key\":\"accent\",\"type\":\"choice\",\"label\":\"Accent\",\"options\":[{\"value\":\"red\",\"label\":\"Red\"},{\"value\":\"blue\",\"label\":\"Blue\"}],\"default\":\"red\"}]}}",
        );
        env.set("REDKU_PLUGINS_DIR", plugins_dir.to_str().unwrap());
        let pj = root.join("config/redku");
        std::fs::create_dir_all(&pj).unwrap();
        write_file(
            &pj.join("plugins.json"),
            "{\"myplug\":{\"enabled\":true,\"host\":\"topbarGlyph\"}}",
        );
        let out = bar_dispatch(&store, "catalog --json");
        let entries: Vec<serde_json::Value> = serde_json::from_str(&out).expect("catalog json");
        let found = entries
            .iter()
            .find(|e| e["id"] == json!("myplug"))
            .expect("plugin");
        assert_eq!(found["kind"], json!("plugin"));
        assert!(found["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h == &json!("topbarGlyph")));
        assert_eq!(found["pluginDir"], json!(man_dir.to_string_lossy()));
        let out = bar_dispatch(&store, "list --json");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        let pr = rows
            .iter()
            .find(|r| r["id"] == json!("myplug"))
            .expect("row");
        assert_eq!(pr["section"], json!("center"));
        assert_eq!(pr["shown"], json!(true));
        assert_eq!(pr["kind"], json!("plugin"));
    }

    #[test]
    fn theming_updates_interval_parsing() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("updhome");
        env.set("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap());
        env.set("HOME", home.path().to_str().unwrap());
        let cfg = home.join(".config/redku/hub.toml");
        assert_eq!(super::updates::read_update_interval(), "daily");
        write_file(&cfg, "update_interval = \"hourly\"\n");
        assert_eq!(super::updates::read_update_interval(), "hourly");
        write_file(&cfg, "# comment\nupdate_interval = \"off\"\n");
        assert_eq!(super::updates::update_check_interval(), None);
        write_file(&cfg, "update_interval = \"weekly\"\n");
        assert_eq!(
            super::updates::update_check_interval(),
            Some(std::time::Duration::from_secs(7 * 24 * 3600))
        );
    }

    #[test]
    fn theming_browser_palette_shape() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let home = temp_dir("browserhome");
        env.set("XDG_CACHE_HOME", home.join(".cache").to_str().unwrap());
        assert!(super::browserhost::browser_palette().is_none());
        write_file(
            &matugen_colors_path(),
            "{\"surface\":\"#101010\",\"primary\":\"#336699\",\"color4\":\"#445577\",\"background\":\"#101010\"}",
        );
        let pal = super::browserhost::browser_palette().expect("palette");
        assert_eq!(pal["mode"], json!("dark"));
        assert_eq!(pal["colors"]["surface"], json!("#101010"));
        assert_eq!(pal["colors"]["primary"], json!("#336699"));
        assert_eq!(pal["colors"]["color4"], json!("#445577"));
        assert_eq!(pal["colors"]["background"], json!("#101010"));
    }
}
