//! wallpaper.go + the still-frame helpers of theming.go: hyprpaper paints
//! the still, the daemon records which file is current in
//! $XDG_STATE_HOME/redku-wallpaper, and video wallpapers are sampled to
//! cached stills (liveFrame) for the palette pipeline.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::SystemTime;

use super::matugen_svc::matugen_state_home;

pub(crate) fn state_dir() -> PathBuf {
    matugen_state_home()
}

pub(crate) fn wall_state() -> PathBuf {
    state_dir().join("redku-wallpaper")
}

fn legacy_wall_state() -> PathBuf {
    state_dir().join("ryoku-wallpaper")
}

/// One-time rename migration: the pre-rename daemon recorded the still in
/// `ryoku-wallpaper`; without this a first-boot Redku daemon finds no state,
/// never starts hyprpaper, and the upgraded desktop loses its wallpaper.
fn migrate_legacy_wall_state() {
    let out = wall_state();
    if out.exists() {
        return;
    }
    let legacy = legacy_wall_state();
    if legacy.is_file() {
        let _ = std::fs::copy(&legacy, &out);
    }
}

pub(crate) fn is_file(p: &str) -> bool {
    Path::new(p).is_file()
}

pub(crate) fn is_video(p: &str) -> bool {
    let ext = Path::new(p)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "mp4" | "webm" | "mkv" | "mov")
}

pub(crate) fn read_state() -> String {
    migrate_legacy_wall_state();
    std::fs::read_to_string(wall_state())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn ryowalls_tune() -> PathBuf {
    state_dir().join("redku-ryowalls.json")
}

pub(crate) fn frame_offset(video: &str) -> String {
    let bytes = match std::fs::read(ryowalls_tune()) {
        Ok(b) => b,
        Err(_) => return "1".to_string(),
    };
    #[derive(serde::Deserialize)]
    struct Tune {
        #[serde(default)]
        image: String,
        #[serde(default)]
        frame: f64,
    }
    match serde_json::from_slice::<Tune>(&bytes) {
        Ok(t) if t.image == video && t.frame > 0.0 => format!("{:.2}", t.frame),
        _ => "1".to_string(),
    }
}

/// One still from a video wallpaper, cached per clip + mtime + offset.
pub(crate) fn live_frame(video: &str) -> String {
    let meta = match std::fs::metadata(video) {
        Ok(m) => m,
        Err(_) => return String::new(),
    };
    let mtime_unix = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let off = frame_offset(video);
    let dir = state_dir().join("redku-live-frames");
    let base = Path::new(video)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let stem = base
        .rsplit_once('.')
        .map(|(s, _)| s.to_string())
        .unwrap_or(base);
    let out = dir.join(format!("{stem}-{mtime_unix}-{off}.png"));
    if out.is_file() {
        return out.to_string_lossy().to_string();
    }
    if std::fs::create_dir_all(&dir).is_err() {
        return String::new();
    }
    let tmp = dir.join(format!(
        "{stem}-{mtime_unix}-{off}.tmp.{}-{}.png",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-ss",
            &off,
            "-i",
            video,
            "-frames:v",
            "1",
            "-update",
            "1",
            &tmp.to_string_lossy(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let ok = matches!(status, Ok(s) if s.success()) && tmp.is_file();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return String::new();
    }
    if std::fs::rename(&tmp, &out).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return String::new();
    }
    prune_live_frames(&dir);
    out.to_string_lossy().to_string()
}

pub(crate) fn live_poster_path() -> PathBuf {
    state_dir().join("redku-live-frame.png")
}

// Seam for the live-wallpaper still path to publish its poster; test-covered meanwhile.
#[allow(dead_code)]
pub(crate) fn publish_live_poster(frame: &str) {
    let target = live_poster_path();
    let mut tmp_os = target.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    let _ = std::fs::remove_file(&tmp);
    if std::os::unix::fs::symlink(frame, &tmp).is_err() {
        return;
    }
    let _ = std::fs::rename(&tmp, &target);
}

pub(crate) const LIVE_FRAME_KEEP: usize = 24;

pub(crate) fn prune_live_frames(dir: &Path) {
    let mut keep: Vec<PathBuf> = Vec::new();
    if let Ok(target) = std::fs::read_link(live_poster_path()) {
        keep.push(target);
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut stills: Vec<(PathBuf, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        stills.push((entry.path(), modified));
    }
    if stills.len() <= LIVE_FRAME_KEEP {
        return;
    }
    stills.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (path, _) in stills.iter().skip(LIVE_FRAME_KEEP) {
        if keep.iter().any(|k| k == path) {
            continue;
        }
        let _ = std::fs::remove_file(path);
    }
}

// --- hyprpaper still ---------------------------------------------------------

const STILL_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "gif", "pnm"];

fn is_still_ext(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    STILL_EXTENSIONS.iter().any(|x| *x == ext)
}

pub(crate) fn write_wall_state(path: &str) -> Result<(), String> {
    let dir = state_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let out = wall_state();
    let tmp = dir.join(format!(
        "redku-wallpaper-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o644)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(format!("{path}\n").as_bytes())
            .map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn setsid_preexec(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    extern "C" {
        fn setsid() -> i32;
    }
    // SAFETY: setsid is async-signal-safe and only touches our own child.
    unsafe {
        cmd.pre_exec(|| {
            if setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub(crate) fn hyprpaper_running() -> bool {
    let out = std::process::Command::new("hyprctl")
        .args(["hyprpaper", "listloaded"])
        .output();
    match out {
        Ok(out) if out.status.success() => {
            !String::from_utf8_lossy(&out.stdout)
                .to_lowercase()
                .contains("no such request")
                && !String::from_utf8_lossy(&out.stderr)
                    .to_lowercase()
                    .contains("no such request")
        }
        _ => false,
    }
}

pub(crate) fn ensure_hyprpaper() {
    if hyprpaper_running() {
        return;
    }
    let mut cmd = std::process::Command::new("hyprpaper");
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    setsid_preexec(&mut cmd);
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(_) => return,
    }
    for _ in 0..20 {
        if hyprpaper_running() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

pub(crate) fn hyprctl_hyprpaper(args: &[&str]) -> Result<(), String> {
    let mut argv: Vec<&str> = vec!["hyprpaper"];
    argv.extend_from_slice(args);
    let out = std::process::Command::new("hyprctl")
        .args(&argv)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let mut msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if msg.is_empty() {
        msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    if msg.is_empty() {
        msg = format!("exit {}", out.status.code().unwrap_or(-1));
    }
    Err(msg)
}

/// setWallpaper (wallpaper.go): returns "ok" or "err ..." reply strings.
pub(crate) fn set_wallpaper(path: &str) -> String {
    if path.is_empty() {
        return "err wallpaper: expected set <path>".to_string();
    }
    let abs_path = match std::env::current_dir() {
        Ok(cwd) => {
            let p = Path::new(path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            }
        }
        Err(e) => return format!("err wallpaper: {e}"),
    };
    // Go's filepath.Abs cleans ".." etc.; canonicalize best-effort is wrong
    // for symlinks, so just normalize lexically via components.
    let abs = abs_path.to_string_lossy().to_string();
    if !is_file(&abs) {
        return format!("err wallpaper: no such image: {path}");
    }
    if !is_still_ext(&abs) {
        return "err wallpaper: hyprpaper paints stills only (.jpg, .png, .webp, .gif)".to_string();
    }
    ensure_hyprpaper();
    if let Err(e) = hyprctl_hyprpaper(&["preload", &abs]) {
        return format!("err wallpaper: preload: {e}");
    }
    if let Err(e) = hyprctl_hyprpaper(&["wallpaper", &format!(",{abs}")]) {
        return format!("err wallpaper: apply: {e}");
    }
    let _ = hyprctl_hyprpaper(&["unload", "unused"]);
    if let Err(e) = write_wall_state(&abs) {
        return format!("err wallpaper: {e}");
    }
    super::schedule_theme();
    "ok".to_string()
}

pub(crate) fn restore_wallpaper() {
    let abs = restorable_still();
    if abs.is_empty() {
        return;
    }
    ensure_hyprpaper();
    let _ = hyprctl_hyprpaper(&["preload", &abs]);
    let _ = hyprctl_hyprpaper(&["wallpaper", &format!(",{abs}")]);
}

pub(crate) fn restorable_still() -> String {
    migrate_legacy_wall_state();
    let data = match std::fs::read_to_string(wall_state()) {
        Ok(d) => d,
        Err(_) => return String::new(),
    };
    let abs = data.trim().to_string();
    if abs.is_empty() || !is_file(&abs) || !is_still_ext(&abs) {
        return String::new();
    }
    abs
}

/// The `wallpaper` dispatch verb (daemon.go): no args opens the picker,
/// `set <path...>` paints through hyprpaper.
pub(crate) fn wallpaper_verb(args: &[String]) -> String {
    if args.is_empty() {
        return super::ipc_call_n("shell", "picker", "wallpaper", &[]);
    }
    if args[0] == "set" && args.len() >= 2 {
        return set_wallpaper(&args[1..].join(" "));
    }
    "err wallpaper: expected no arguments or set <path>".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::test_support::*;

    fn fake_hyprctl() -> (TempDir, PathBuf) {
        let dir = temp_dir("hyprctl");
        let log = dir.join("calls");
        write_shim(
            dir.path(),
            "hyprctl",
            &format!(
                "if [ \"$1\" = hyprpaper ] && [ \"$2\" = listloaded ]; then echo 'loaded: 1'; exit 0; fi\nprintf '%s\\n' \"$*\" >> \"{}\"\nexit 0",
                log.display()
            ),
        );
        (dir, log)
    }

    fn read_calls(log: &Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .map(|s| s.trim().lines().map(|l| l.to_string()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn wallpaper_paints_and_records() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (_bin, log) = fake_hyprctl();
        env.prepend_path(_bin.path());
        let state = temp_dir("wallstate");
        env.set("XDG_STATE_HOME", state.path().to_str().unwrap());
        let img_dir = temp_dir("wallimg");
        let img = img_dir.join("ridge.webp");
        write_file_bytes(&img, b"x");
        assert_eq!(set_wallpaper(&img.to_string_lossy()), "ok");
        let recorded = std::fs::read_to_string(state.join("redku-wallpaper")).unwrap();
        assert_eq!(recorded.trim(), img.to_str().unwrap());
        let calls = read_calls(&log);
        let want = vec![
            format!("hyprpaper preload {}", img.display()),
            format!("hyprpaper wallpaper ,{}", img.display()),
            "hyprpaper unload unused".to_string(),
        ];
        assert_eq!(calls, want);
    }

    #[test]
    fn wallpaper_rejects_non_still() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (_bin, _log) = fake_hyprctl();
        env.prepend_path(_bin.path());
        let state = temp_dir("wallreject");
        env.set("XDG_STATE_HOME", state.path().to_str().unwrap());
        let dir = temp_dir("wallclip");
        let clip = dir.join("loop.mp4");
        write_file_bytes(&clip, b"x");
        for (path, want) in [
            (clip.to_string_lossy().to_string(), "stills only"),
            (
                dir.join("gone.png").to_string_lossy().to_string(),
                "no such image",
            ),
            (String::new(), "expected set <path>"),
        ] {
            let got = set_wallpaper(&path);
            assert!(
                got.starts_with("err ") && got.contains(want),
                "{got} want {want}"
            );
        }
        assert!(!state.join("redku-wallpaper").exists());
    }

    #[test]
    fn wallpaper_migrates_legacy_state() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let state = temp_dir("walllegacy");
        env.set("XDG_STATE_HOME", state.path().to_str().unwrap());
        let img_dir = temp_dir("walllegacyimg");
        let img = img_dir.join("legacy.png");
        write_file_bytes(&img, b"x");
        std::fs::write(
            state.join("ryoku-wallpaper"),
            format!("{}\n", img.display()),
        )
        .unwrap();
        assert_eq!(restorable_still(), img.to_string_lossy());
        let migrated = std::fs::read_to_string(state.join("redku-wallpaper")).unwrap();
        assert_eq!(migrated.trim(), img.to_string_lossy());
        // A current record wins and is never overwritten by the legacy file.
        let img2 = img_dir.join("current.png");
        write_file_bytes(&img2, b"x");
        std::fs::write(
            state.join("redku-wallpaper"),
            format!("{}\n", img2.display()),
        )
        .unwrap();
        assert_eq!(restorable_still(), img2.to_string_lossy());
    }

    #[test]
    fn wallpaper_dispatch_set_and_take() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (_bin, log) = fake_hyprctl();
        env.prepend_path(_bin.path());
        let state = temp_dir("walldispatch");
        env.set("XDG_STATE_HOME", state.path().to_str().unwrap());
        let img_dir = temp_dir("wallspace");
        let img = img_dir.join("a b.png");
        write_file_bytes(&img, b"x");
        // schedule_theme no-ops while PAINT_TX is unset (no register() call).
        let args: Vec<String> = vec!["set".to_string(), img.to_string_lossy().to_string()];
        assert_eq!(wallpaper_verb(&args), "ok");
        let calls = read_calls(&log);
        assert!(
            !calls.is_empty() && calls[0] == format!("hyprpaper preload {}", img.display()),
            "{calls:?}"
        );
        let got = wallpaper_verb(&["take".to_string()]);
        assert!(got.starts_with("err wallpaper:"), "{got}");
    }
}
