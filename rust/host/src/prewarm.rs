//! File-manager warm window: `redku-host app-prewarm files` parks one empty
//! Nautilus window on a hidden special workspace at login, and `app-role
//! files` claims it synchronously before asking Nautilus to navigate.
//!
//! Why not a service: `nautilus --gapplication-service` exits after ~10 s
//! idle, long before a typical first Super+E, and activating it still pays
//! several hundred ms. Reusing a mapped window takes ~30 ms.
//!
//! Locale independence: the watcher never inspects a translated "Loading…"
//! title. It identifies the warm window by the unique marker folder name
//! (`Redku File Warmup`, the directory name Nautilus displays as its title)
//! or by the spawned Nautilus pid. Only a process we spawned is ever parked;
//! a normal-workspace window whose title is already a real folder (an early
//! Super+E that navigated it before the watcher's first frame) is surfaced,
//! never hidden.
//!
//! Bounded: the watcher closes the parked window and stops the warm process
//! after `REDKU_FILE_PREWARM_TIMEOUT` seconds (default 300) or on
//! SIGTERM/SIGINT. A SIGKILL can still leave the window parked; the claim in
//! `app-role files` recovers it synchronously on the next press.

use std::fs::OpenOptions;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use redku_wm::protocol::{Frame, Snapshot, Window, Workspace, FRAME_WINDOWS};
use redku_wm::{Client, FrameWait};

use crate::app::{restore_app_environment, scrub_app_environment, App};
use crate::exit::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};
use crate::role::{parse_nautilus, resolve_role, NautilusLaunch};

/// The special workspace the warm window is parked on.
pub const WARM_WORKSPACE: &str = "special:redku-file-warmup";
/// The folder name (and therefore the Nautilus window title) of the warm
/// window: a unique marker directory under `$XDG_RUNTIME_DIR`.
pub const WARM_TITLE: &str = "Redku File Warmup";
pub const LOCK_FILE: &str = "redku-file-prewarm.lock";
pub const TIMEOUT_ENV: &str = "REDKU_FILE_PREWARM_TIMEOUT";
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;
/// How long a pid-matched window on a normal workspace may stay without the
/// marker title before we conclude it is the user's already-navigated window
/// (an early Super+E) and surface it instead of parking it.
const ADOPT_GRACE: Duration = Duration::from_secs(5);
/// Test/tuning override for the grace window, in milliseconds.
const GRACE_ENV: &str = "REDKU_FILE_PREWARM_GRACE_MS";
/// Poll slice: bounds signal and deadline response while staying idle.
const POLL_SLICE: Duration = Duration::from_millis(250);

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: i32) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    INTERRUPTED.store(false, Ordering::SeqCst);
    // SAFETY: the handler only stores to an atomic (async-signal-safe).
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_signal as *const () as libc::sighandler_t);
    }
}

fn is_nautilus_window(window: &Window) -> bool {
    window.app_id.to_ascii_lowercase().contains("nautilus")
}

fn is_warm_workspace(workspace: &str) -> bool {
    workspace == WARM_WORKSPACE
}

fn is_warm_title(title: &str) -> bool {
    title.trim() == WARM_TITLE
}

/// Picks the workspace a user-visible window belongs on: the active normal
/// workspace on the focused output, else any active normal workspace, else
/// the first normal workspace.
pub(crate) fn active_workspace(focused_output: &str, workspaces: &[Workspace]) -> Option<String> {
    let normal_active = || {
        workspaces
            .iter()
            .filter(|workspace| !workspace.special && workspace.active)
    };
    normal_active()
        .find(|workspace| !focused_output.is_empty() && workspace.output == focused_output)
        .or_else(|| normal_active().next())
        .or_else(|| workspaces.iter().find(|workspace| !workspace.special))
        .map(|workspace| workspace.id.clone())
}

pub struct ClaimPlan {
    pub window_id: String,
    pub target_workspace: String,
}

/// Finds a parked Nautilus window and the workspace to bring it to.
pub(crate) fn claim_plan(snapshot: &Snapshot) -> Option<ClaimPlan> {
    let parked = snapshot
        .windows
        .iter()
        .find(|window| is_nautilus_window(window) && is_warm_workspace(&window.workspace))?;
    let target = active_workspace(&snapshot.focused_output, &snapshot.workspaces)
        .unwrap_or_else(|| "1".to_string());
    Some(ClaimPlan {
        window_id: parked.id.clone(),
        target_workspace: target,
    })
}

/// Moves and focuses a parked Nautilus window on the active workspace. Called
/// synchronously by `app-role files` before asking the running Nautilus
/// service to navigate, so a killed watcher never leaves the keybind
/// pointing at an invisible window. Every wm call is bounded so a wedged
/// provider cannot hang the Super+E process. True when the parked window
/// is visible (or none is parked); false only when a parked window exists
/// but its move/focus failed, so the caller takes the normal cold path
/// instead of activating the hidden window.
pub fn claim_parked_nautilus() -> bool {
    let client = Client::open();
    if !client.available() {
        // Provider state unknown: a parked hidden window may exist, so
        // activating the service could navigate it invisibly. Block and
        // let the caller take the cold-launch path instead.
        return false;
    }
    let Ok(snapshot) = client.state_timeout(Some(Duration::from_millis(1500))) else {
        return false;
    };
    let Some(plan) = claim_plan(&snapshot) else {
        // Nothing parked to surface: Activate can open a visible
        // window through the warm service. Only a parked window
        // whose move fails must block Activate (it would navigate
        // the still-hidden window).
        return true;
    };
    let parked_workspace = snapshot
        .windows
        .iter()
        .find(|window| window.id == plan.window_id)
        .map(|window| window.workspace.clone())
        .unwrap_or_default();
    let bound = Some(Duration::from_millis(1500));
    let moved = if parked_workspace == plan.target_workspace {
        true
    } else {
        client
            .act_output_timeout(
                "window.moveToWorkspace",
                &[plan.window_id.as_str(), plan.target_workspace.as_str()],
                bound,
            )
            .is_ok()
    };
    // Focusing must also succeed: if only the move worked the window would
    // sit visible but unfocused, and a failed move must not report success.
    let focused = moved
        && client
            .act_output_timeout("window.focus", &[plan.window_id.as_str()], bound)
            .is_ok();
    moved && focused
}

/// What the watcher must do after observing a window frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarmEvent {
    /// The warm window mapped on a normal workspace (inline exec rule missed
    /// or was unavailable) and has settled on the marker folder: park it.
    Park { id: String },
    /// The user opened the file manager: bring `focus` to the active
    /// workspace, focus it, and close `close` when that is a distinct parked
    /// window. `keep_warm_pid` is true when `focus` is the window opened by
    /// our spawned warm process, so cleanup must not kill that process.
    Claim {
        focus: String,
        close: Option<String>,
        target: Option<String>,
        keep_warm_pid: bool,
    },
    /// The parked window disappeared (closed by the user/compositor).
    Exit,
    /// A pid-matched window turned out to be the user's own early open:
    /// already visible and navigated, so release it untouched (no
    /// move/focus now or at teardown) and stop watching.
    Release { id: String },
}

/// Pure frame state machine for the parked-window watcher. No locale strings:
/// the marker folder title and the spawned pid are the only identity signals.
pub struct WarmWatch {
    warm_id: Option<String>,
    warm_pid: Option<i64>,
    /// The warm window has shown the marker folder title at least once. A
    /// title change after that is a navigation to a real folder.
    settled: bool,
    /// A pid-matched window on a normal workspace that has not (yet) shown
    /// the marker title. It may still be loading, or it may be the user's
    /// early Super+E that already navigated it.
    pending: Option<String>,
    last_target: Option<String>,
}

impl WarmWatch {
    pub fn new(warm_id: Option<String>, warm_pid: Option<i64>) -> Self {
        WarmWatch {
            warm_id,
            warm_pid,
            settled: false,
            pending: None,
            last_target: None,
        }
    }

    pub fn pending_id(&self) -> Option<&str> {
        self.pending.as_deref()
    }

    pub fn warm_id(&self) -> Option<&str> {
        self.warm_id.as_deref()
    }

    pub fn warm_pid(&self) -> Option<i64> {
        self.warm_pid
    }

    /// Resolves a pending pid-matched window after `ADOPT_GRACE`: it never
    /// reached the marker folder, so it is a real window (early Super+E) or a
    /// ruleless window that failed to load; surface it instead of hiding it.
    pub fn expire_pending(&mut self) -> Option<WarmEvent> {
        let id = self.pending.take()?;
        self.warm_id = Some(id.clone());
        self.settled = true;
        // The pending window is on a normal workspace by construction
        // (that is how it became pending): it is already the user's
        // visible window. Claiming it now would move/focus it again
        // seconds after the user opened it — release it untouched.
        Some(WarmEvent::Release { id })
    }

    pub fn observe(&mut self, frame: &Frame) -> Option<WarmEvent> {
        // Non-windows frames (the initial `ready` sync frame, focus,
        // outputs, ...) carry no window list: treating them as
        // "parked window vanished" closed the warm window at startup.
        // An empty kind is a windows frame from older providers/tests.
        if !frame.kind.is_empty() && frame.kind != FRAME_WINDOWS {
            return None;
        }
        self.last_target = active_workspace(&frame.focused_output, &frame.workspaces)
            .or_else(|| self.last_target.clone());

        if self.warm_id.is_none() {
            // An already-parked window (previous watcher/adopted) or our
            // marker window on the warm workspace.
            if let Some(window) = frame
                .windows
                .iter()
                .find(|window| is_nautilus_window(window) && is_warm_workspace(&window.workspace))
            {
                self.warm_id = Some(window.id.clone());
                self.settled = is_warm_title(&window.title);
                self.pending = None;
                return None;
            }
            // A marker-titled window on a normal workspace: ruleless warm
            // window ready to park.
            if let Some(window) = frame
                .windows
                .iter()
                .find(|window| is_nautilus_window(window) && is_warm_title(&window.title))
            {
                self.warm_id = Some(window.id.clone());
                self.settled = true;
                self.pending = None;
                return Some(WarmEvent::Park {
                    id: window.id.clone(),
                });
            }
            // Pending pid-matched candidate: wait until it shows the marker
            // title (park) or moves to the warm workspace, or until the grace
            // expires in the caller.
            if let Some(pending_id) = self.pending.clone() {
                if let Some(window) = frame.windows.iter().find(|w| w.id == pending_id) {
                    if !is_nautilus_window(window) {
                        self.pending = None;
                    } else if is_warm_workspace(&window.workspace) {
                        self.warm_id = Some(window.id.clone());
                        self.pending = None;
                        self.settled = is_warm_title(&window.title);
                        return None;
                    } else if is_warm_title(&window.title) {
                        self.warm_id = Some(window.id.clone());
                        self.pending = None;
                        self.settled = true;
                        return Some(WarmEvent::Park {
                            id: window.id.clone(),
                        });
                    }
                } else {
                    self.pending = None;
                }
            }
            // Our spawned process's window on a normal workspace: could be a
            // ruleless loading window or a user's early navigation. Wait for
            // the marker title; expire_pending surfaces it if that never comes.
            if let Some(window) = frame.windows.iter().find(|window| {
                is_nautilus_window(window)
                    && self.warm_pid == Some(window.pid)
                    && !is_warm_workspace(&window.workspace)
            }) {
                if is_warm_title(&window.title) {
                    self.warm_id = Some(window.id.clone());
                    self.settled = true;
                    return Some(WarmEvent::Park {
                        id: window.id.clone(),
                    });
                }
                if self.pending.as_deref() != Some(window.id.as_str()) {
                    self.pending = Some(window.id.clone());
                }
                return None;
            }
            // A different Nautilus window (user opened Files from elsewhere
            // while prewarm was starting): surface it, close/kill our warm
            // process so it cannot open a stray hidden/extra window.
            if let Some(other) = frame
                .windows
                .iter()
                .find(|window| is_nautilus_window(window) && !is_warm_workspace(&window.workspace))
            {
                return Some(WarmEvent::Claim {
                    focus: other.id.clone(),
                    close: None,
                    target: self.last_target.clone(),
                    keep_warm_pid: self.warm_pid == Some(other.pid),
                });
            }
            return None;
        }

        let warm_id = self.warm_id.clone()?;
        let Some(warm) = frame.windows.iter().find(|window| window.id == warm_id) else {
            // Warm id vanished in the same frame another Nautilus window
            // appeared (close + reopen): leave that live window and its
            // process alone instead of killing the process that owns it.
            if let Some(other) = frame
                .windows
                .iter()
                .find(|window| is_nautilus_window(window))
            {
                return Some(WarmEvent::Release {
                    id: other.id.clone(),
                });
            }
            return Some(WarmEvent::Exit);
        };
        // Another Nautilus window opened: the user launched Files; claim it
        // and close our parked one if distinct.
        if let Some(other) = frame
            .windows
            .iter()
            .find(|window| window.id != warm_id && is_nautilus_window(window))
        {
            return Some(WarmEvent::Claim {
                focus: other.id.clone(),
                close: Some(warm_id),
                target: self.last_target.clone(),
                keep_warm_pid: self.warm_pid == Some(other.pid),
            });
        }
        // The role launcher (or compositor) moved the parked window to a
        // normal workspace: it is now the user's visible window.
        if !is_warm_workspace(&warm.workspace) {
            return Some(WarmEvent::Claim {
                focus: warm_id,
                close: None,
                target: self.last_target.clone(),
                keep_warm_pid: self.warm_pid == Some(warm.pid),
            });
        }
        let title = warm.title.trim();
        if is_warm_title(title) {
            self.settled = true;
            return None;
        }
        if self.settled {
            // After the marker title settled, a title change means the user
            // navigated the reused window to Home/another folder.
            return Some(WarmEvent::Claim {
                focus: warm_id,
                close: None,
                target: self.last_target.clone(),
                keep_warm_pid: self.warm_pid == Some(warm.pid),
            });
        }
        // Still showing a (possibly localized) loading title on the warm
        // workspace: wait until it settles to the marker folder.
        None
    }
}

struct PrewarmLock {
    _file: std::fs::File,
}

fn acquire_lock(path: &Path) -> Option<PrewarmLock> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()?;
    // SAFETY: flock on our open descriptor; LOCK_NB never blocks.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if !locked {
        return None;
    }
    Some(PrewarmLock { _file: file })
}

fn spawn_warm(app: &mut App, launch: &NautilusLaunch, warm_dir: &str) -> Result<i64, String> {
    let saved = scrub_app_environment();
    let mut argv: Vec<&str> = launch.args.iter().map(String::as_str).collect();
    argv.push(warm_dir);
    let result = app.run_detached(&launch.program, &argv, &[], "");
    restore_app_environment(saved);
    if result.code == 0 {
        Ok(result.pid as i64)
    } else {
        Err("could not start the warm file manager".to_string())
    }
}

fn apply_claim(
    app: &mut App,
    client: &Client,
    focus: &str,
    close: Option<&str>,
    target: Option<String>,
) -> bool {
    let fresh_target = client
        .state_timeout(Some(Duration::from_millis(1500)))
        .ok()
        .and_then(|snapshot| active_workspace(&snapshot.focused_output, &snapshot.workspaces));
    let target = fresh_target.or(target).unwrap_or_else(|| "1".to_string());
    let bound = Some(Duration::from_millis(1500));
    let moved =
        match client.act_output_timeout("window.moveToWorkspace", &[focus, target.as_str()], bound)
        {
            Ok(_) => true,
            Err(err) => {
                app.write_stderr(&format!("redku-host: app-prewarm: move: {err}\n"));
                false
            }
        };
    let focused = match client.act_output_timeout("window.focus", &[focus], bound) {
        Ok(_) => true,
        Err(err) => {
            app.write_stderr(&format!("redku-host: app-prewarm: focus: {err}\n"));
            false
        }
    };
    if let Some(close_id) = close.filter(|close_id| *close_id != focus) {
        if let Err(err) = client.act_output_timeout("window.close", &[close_id], bound) {
            app.write_stderr(&format!("redku-host: app-prewarm: close: {err}\n"));
        }
    }
    moved && focused
}

fn cleanup_warm(app: &mut App, client: &Client, warm_id: Option<&str>, warm_pid: Option<i64>) {
    let bound = Some(Duration::from_millis(1000));
    if let Some(id) = warm_id {
        let _ = client.act_output_timeout("window.close", &[id], bound);
    }
    if let Some(pid) = warm_pid.filter(|pid| *pid > 0) {
        // SAFETY: pid is the child we spawned; ESRCH (already exited) is
        // ignored. SIGTERM lets Nautilus shut down cleanly.
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        let _ = app;
    }
}

fn runtime_dir(app: &App) -> String {
    let dir = app.getenv("XDG_RUNTIME_DIR");
    if dir.is_empty() {
        "/tmp".to_string()
    } else {
        dir
    }
}

fn adopt_grace(app: &App) -> Duration {
    app.getenv(GRACE_ENV)
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(ADOPT_GRACE)
}

fn prewarm_timeout(app: &App) -> Duration {
    let secs = app
        .getenv(TIMEOUT_ENV)
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// `redku-host app-prewarm <role>`: park one warm Nautilus window on the
/// hidden warm workspace at login and watch for the first real file-manager
/// open. Best effort; a missing provider, non-Nautilus file manager, or a
/// second watcher is a silent no-op. Only `files` is prewarmed.
pub fn app_prewarm_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 || args[1].is_empty() {
        app.write_stderr("usage: redku-host app-prewarm <role>\n");
        return EXIT_USAGE;
    }
    let role = &args[1];
    if role != "files" {
        return EXIT_OK;
    }
    let (cmd, _stored) = resolve_role(app, role);
    let Some(parsed) = parse_nautilus(&cmd) else {
        return EXIT_OK;
    };
    let program = if app.look_path(&parsed.program) {
        parsed.program
    } else if app.look_path("nautilus") {
        "nautilus".to_string()
    } else {
        return EXIT_OK;
    };
    let launch = NautilusLaunch {
        program,
        args: parsed.args,
    };
    let runtime = runtime_dir(app);
    let Some(_lock) = acquire_lock(&Path::new(&runtime).join(LOCK_FILE)) else {
        return EXIT_OK;
    };
    let client = Client::open();
    if !client.available() {
        return EXIT_OK;
    }
    let Ok(snapshot) = client.state_timeout(Some(Duration::from_millis(1500))) else {
        return EXIT_OK;
    };
    let existing: Vec<&Window> = snapshot
        .windows
        .iter()
        .filter(|window| is_nautilus_window(window))
        .collect();
    let mut watch = if let Some(parked) = existing
        .iter()
        .find(|window| is_warm_workspace(&window.workspace))
    {
        WarmWatch::new(Some(parked.id.clone()), None)
    } else if !existing.is_empty() {
        // A Nautilus window is already open: the process is warm already.
        return EXIT_OK;
    } else {
        let warm_dir = Path::new(&runtime).join(WARM_TITLE);
        if let Err(err) = std::fs::create_dir_all(&warm_dir) {
            app.write_stderr(&format!("redku-host: app-prewarm: warm dir: {err}\n"));
            return EXIT_FAILURE;
        }
        let pid = match spawn_warm(app, &launch, &warm_dir.to_string_lossy()) {
            Ok(pid) => pid,
            Err(err) => {
                app.write_stderr(&format!("redku-host: app-prewarm: {err}\n"));
                return EXIT_FAILURE;
            }
        };
        WarmWatch::new(None, if pid > 0 { Some(pid) } else { None })
    };
    let Ok(mut watcher) = client.watch(&["windows"]) else {
        cleanup_warm(app, &client, watch.warm_id(), watch.warm_pid());
        return EXIT_FAILURE;
    };
    install_signal_handlers();
    let deadline = Instant::now() + prewarm_timeout(app);
    let grace = adopt_grace(app);
    let mut pending_since: Option<Instant> = None;
    let mut outcome = EXIT_OK;
    let mut keep_warm_pid = false;
    let mut claimed_warm = false;
    let mut closed_warm: Option<String> = None;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if let Some(since) = pending_since {
            if now.duration_since(since) >= grace {
                pending_since = None;
                if let Some(WarmEvent::Release { .. }) = watch.expire_pending() {
                    // User's own early window: already visible — leave
                    // it (and its process) exactly as-is, stop watching.
                    keep_warm_pid = true;
                    claimed_warm = true;
                    break;
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let slice = remaining.min(POLL_SLICE).min(
            pending_since
                .map(|since| (since + grace).saturating_duration_since(Instant::now()))
                .unwrap_or(POLL_SLICE),
        );
        match watcher.next_frame_timeout(slice) {
            FrameWait::Closed => break,
            FrameWait::Timeout => {
                if pending_since.is_none() && watch.pending_id().is_some() {
                    pending_since = Some(Instant::now());
                }
                continue;
            }
            FrameWait::Frame(frame) => {
                let had_pending = watch.pending_id().is_some();
                let event = watch.observe(&frame);
                if watch.pending_id().is_some() && !had_pending {
                    pending_since = Some(Instant::now());
                } else if watch.pending_id().is_none() {
                    pending_since = None;
                }
                let Some(event) = event else {
                    continue;
                };
                match event {
                    WarmEvent::Park { id } => {
                        if let Err(err) = client.act_output_timeout(
                            "window.moveToWorkspace",
                            &[id.as_str(), WARM_WORKSPACE],
                            Some(Duration::from_millis(1500)),
                        ) {
                            app.write_stderr(&format!("redku-host: app-prewarm: park: {err}\n"));
                        }
                    }
                    WarmEvent::Claim {
                        focus,
                        close,
                        target,
                        keep_warm_pid: keep,
                    } => {
                        keep_warm_pid = keep;
                        claimed_warm = watch.warm_id() == Some(focus.as_str());
                        closed_warm = close.clone();
                        if !apply_claim(app, &client, &focus, close.as_deref(), target) {
                            outcome = EXIT_FAILURE;
                        }
                        break;
                    }
                    WarmEvent::Release { .. } => {
                        keep_warm_pid = true;
                        claimed_warm = true;
                        break;
                    }
                    WarmEvent::Exit => break,
                }
            }
        }
    }
    // A claimed window (either kept as the focus window or paired with an
    // already-closed parked window) must survive teardown. Timeout, signal,
    // stream end, or an abort before our window mapped: close the parked
    // window and stop the warm process so nothing stays hidden or resident.
    let claimed = closed_warm.is_some() || keep_warm_pid || claimed_warm;
    if !claimed {
        cleanup_warm(app, &client, watch.warm_id(), watch.warm_pid());
    }
    let _ = watcher.finish();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use redku_wm::protocol::{Window, FRAME_READY};

    fn nautilus(id: &str, title: &str, workspace: &str) -> Window {
        Window {
            id: id.to_string(),
            app_id: "org.gnome.Nautilus".to_string(),
            title: title.to_string(),
            workspace: workspace.to_string(),
            ..Default::default()
        }
    }

    fn workspace(id: &str, output: &str, active: bool, special: bool) -> Workspace {
        Workspace {
            id: id.to_string(),
            name: id.to_string(),
            output: output.to_string(),
            active,
            special,
            ..Default::default()
        }
    }

    fn frame(windows: Vec<Window>, workspaces: Vec<Workspace>) -> Frame {
        Frame {
            kind: FRAME_WINDOWS.to_string(),
            focused_output: "DP-1".to_string(),
            windows,
            workspaces,
            ..Default::default()
        }
    }

    fn workspaces() -> Vec<Workspace> {
        vec![
            workspace("1", "DP-1", true, false),
            workspace("2", "DP-2", true, false),
            workspace(WARM_WORKSPACE, "DP-1", false, true),
        ]
    }

    #[test]
    fn active_workspace_prefers_focused_output() {
        let ws = workspaces();
        assert_eq!(active_workspace("DP-2", &ws).as_deref(), Some("2"));
        assert_eq!(active_workspace("missing", &ws).as_deref(), Some("1"));
        assert_eq!(active_workspace("DP-1", &[]), None);
    }

    #[test]
    fn claim_plan_finds_only_parked_nautilus() {
        let mut snapshot = Snapshot {
            focused_output: "DP-1".to_string(),
            workspaces: workspaces(),
            ..Default::default()
        };
        snapshot.windows = vec![nautilus("w1", "Home", "1")];
        assert!(claim_plan(&snapshot).is_none());
        snapshot.windows = vec![nautilus("w2", WARM_TITLE, WARM_WORKSPACE)];
        let plan = claim_plan(&snapshot).expect("parked plan");
        assert_eq!(plan.window_id, "w2");
        assert_eq!(plan.target_workspace, "1");
    }

    #[test]
    fn watcher_parks_ruleless_warm_window_then_claims_on_navigation() {
        let mut watch = WarmWatch::new(None, Some(4242));
        let mut loading = nautilus("w1", "Chargement…", "1");
        loading.pid = 4242;
        // Localized loading on a normal workspace waits for the marker title.
        assert_eq!(watch.observe(&frame(vec![loading], workspaces())), None);
        assert_eq!(watch.pending_id(), Some("w1"));
        let f = frame(vec![nautilus("w1", WARM_TITLE, "1")], workspaces());
        assert_eq!(
            watch.observe(&f),
            Some(WarmEvent::Park {
                id: "w1".to_string()
            })
        );
        // Parked and settled: nothing to do.
        let f = frame(
            vec![nautilus("w1", WARM_TITLE, WARM_WORKSPACE)],
            workspaces(),
        );
        assert_eq!(watch.observe(&f), None);
        // Super+E reuses the parked window and navigates to Home.
        let f = frame(vec![nautilus("w1", "Home", WARM_WORKSPACE)], workspaces());
        assert!(matches!(
            watch.observe(&f),
            Some(WarmEvent::Claim { focus, close: None, .. }) if focus == "w1"
        ));
    }

    #[test]
    fn watcher_ignores_localized_loading_on_parked_window() {
        let mut watch = WarmWatch::new(Some("w1".to_string()), None);
        // A non-English loading title on the warm workspace is not a real
        // folder navigation; it must not be surfaced early.
        let f = frame(
            vec![nautilus("w1", "Chargement…", WARM_WORKSPACE)],
            workspaces(),
        );
        assert_eq!(watch.observe(&f), None);
        let f = frame(
            vec![nautilus("w1", WARM_TITLE, WARM_WORKSPACE)],
            workspaces(),
        );
        assert_eq!(watch.observe(&f), None);
        let f = frame(vec![nautilus("w1", "Home", WARM_WORKSPACE)], workspaces());
        assert!(matches!(
            watch.observe(&f),
            Some(WarmEvent::Claim { focus, .. }) if focus == "w1"
        ));
    }

    #[test]
    fn early_super_e_on_pid_matched_normal_window_is_never_parked() {
        let mut watch = WarmWatch::new(None, Some(4242));
        // The watcher's first observation is already the user's Home window
        // on workspace 1 (role.rs Activate navigated the freshly mapped warm
        // window before the watcher saw a loading frame).
        let mut home = nautilus("w1", "Home", "1");
        home.pid = 4242;
        let f = frame(vec![home], workspaces());
        assert_eq!(watch.observe(&f), None, "must not park a navigated window");
        assert_eq!(watch.pending_id(), Some("w1"));
        let event = watch.expire_pending().expect("grace releases the window");
        assert_eq!(
            event,
            WarmEvent::Release {
                id: "w1".to_string()
            },
            "already-visible user window must be released, not moved/focused again"
        );
    }

    #[test]
    fn watcher_ignores_ready_frame_before_windows() {
        let mut watch = WarmWatch::new(Some("w1".to_string()), None);
        let mut ready = frame(vec![], workspaces());
        ready.kind = FRAME_READY.to_string();
        assert_eq!(watch.observe(&ready), None, "ready frame must not exit");
        let gone = frame(vec![], workspaces());
        assert_eq!(watch.observe(&gone), Some(WarmEvent::Exit));
    }

    #[test]
    fn watcher_claims_new_window_and_closes_parked_one() {
        let mut watch = WarmWatch::new(None, None);
        let f = frame(
            vec![nautilus("w1", WARM_TITLE, WARM_WORKSPACE)],
            workspaces(),
        );
        assert_eq!(watch.observe(&f), None);
        let f = frame(
            vec![
                nautilus("w1", WARM_TITLE, WARM_WORKSPACE),
                nautilus("w2", "Chargement…", "1"),
            ],
            workspaces(),
        );
        assert!(matches!(
            watch.observe(&f),
            Some(WarmEvent::Claim { focus, close: Some(close), .. })
                if focus == "w2" && close == "w1"
        ));
    }

    #[test]
    fn watcher_claims_role_parked_window_moved_off_warm_workspace() {
        let mut watch = WarmWatch::new(Some("w1".to_string()), None);
        let f = frame(vec![nautilus("w1", WARM_TITLE, "1")], workspaces());
        assert!(matches!(
            watch.observe(&f),
            Some(WarmEvent::Claim { focus, close: None, .. }) if focus == "w1"
        ));
    }

    #[test]
    fn watcher_never_parks_a_users_window_opened_during_prewarm() {
        let mut watch = WarmWatch::new(None, Some(4242));
        let user = nautilus("u1", "Home", "1");
        let f = frame(vec![user], workspaces());
        match watch.observe(&f) {
            Some(WarmEvent::Claim {
                focus,
                close: None,
                keep_warm_pid,
                ..
            }) => {
                assert_eq!(focus, "u1");
                assert!(!keep_warm_pid, "a foreign pid must not be kept warm");
            }
            other => panic!("expected Claim, got {other:?}"),
        }
    }

    #[test]
    fn watcher_exits_when_parked_window_is_closed() {
        let mut watch = WarmWatch::new(Some("w1".to_string()), None);
        let f = frame(vec![], workspaces());
        assert_eq!(watch.observe(&f), Some(WarmEvent::Exit));
    }

    #[test]
    fn app_prewarm_usage_and_non_nautilus_roles_are_noops() {
        use crate::testutil::{temp_dir, test_app, FakeRunner};
        let dir = temp_dir("prewarm-noop");
        let runner = FakeRunner::new();
        let (mut app, _, stderr) = test_app(
            runner.clone(),
            &[
                ("HOME", dir.to_str().unwrap()),
                ("XDG_RUNTIME_DIR", dir.to_str().unwrap()),
            ],
        );
        assert_eq!(
            app_prewarm_verb(&mut app, &["app-prewarm".to_string()]),
            EXIT_USAGE
        );
        assert!(stderr.text().contains("usage: redku-host app-prewarm"));
        assert_eq!(
            app_prewarm_verb(
                &mut app,
                &["app-prewarm".to_string(), "terminal".to_string()]
            ),
            EXIT_OK
        );
        assert!(runner.commands().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
