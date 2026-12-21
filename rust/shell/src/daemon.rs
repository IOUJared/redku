//! The daemon: one Unix socket, one control plane. Owns the topic/call
//! registries, the D-Bus services, the supervised shell components, and
//! the per-connection framing (one-shot verbs, subscribe streams, and
//! multiplexed calls on one socket). Mirrors `daemon.go` + `statestream.go`
//! framing; subsystem bodies live in their own modules.
//!
//! The original skeleton contract is preserved: `Daemon { topics, calls }`
//! with `register_topic`/`register_event_topic`/`topic`/`register_call`/
//! `quit_receiver`/`signal_quit`, and `run_daemon` calling
//! `lifecycle::bootstrap`, then `dbus_services::register_services`, then
//! settings/theming/clipboard/network/media/nightlight/input/lifecycle
//! `register` in that order, then the accept loop. Fields and methods past
//! that skeleton are additive: subsystem state other chunks share, plus
//! `DaemonHooks`, the plug points the owning chunks install their verb
//! handlers into (settings patch, bar CLI, wallpaper, sounds, ...).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{watch, Notify};

use crate::lifecycle::sleepwake::SleepCycle;
use crate::lifecycle::wmclient::WmCache;
use crate::lifecycle::LockRecoveryPolicy;
use crate::topics::{CallRegistry, TopicRegistry};

extern "C" {
    fn umask(mask: u32) -> u32;
}

pub const SIGTERM: i32 = 15;
pub const SIGKILL: i32 = 9;

type ShellIpcFn = dyn Fn(&str, &[String]) -> String + Send + Sync;
type SettingsPatchFn = dyn Fn(&str, Value) -> Result<(), String> + Send + Sync;
type DaemonArgsFn = dyn Fn(&Daemon, &[String]) -> String + Send + Sync;
type DaemonStrFn = dyn Fn(&Daemon, &str) -> String + Send + Sync;
type ResultStrFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;
type StrFn = dyn Fn(&str) + Send + Sync;
type KnownSoundFn = dyn Fn(&str) -> bool + Send + Sync;
type OnWmOutputsFn = dyn Fn(&Daemon, &[redku_wm_protocol::Output]) + Send + Sync;
type OnWmKeyboardFn = dyn Fn(&Daemon, &str, &[String]) + Send + Sync;
type HubFn = dyn Fn(&Daemon, &str, &str) -> String + Send + Sync;
type CheatsheetFn = dyn Fn(&Daemon) -> String + Send + Sync;

/// Verb handlers owned by other subsystem chunks. `register` installs the
/// real thing; until it does, dispatch falls back to the Go behaviour for a
/// subsystem that is not ready (for example "settings not ready").
#[derive(Default)]
pub struct DaemonHooks {
    pub shell_ipc: Option<Arc<ShellIpcFn>>,
    pub settings_patch: Option<Arc<SettingsPatchFn>>,
    pub settings_theme_name: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    pub bar_cli: Option<Arc<DaemonArgsFn>>,
    pub wallpaper_set: Option<Arc<DaemonStrFn>>,
    pub remove_user_theme: Option<Arc<ResultStrFn>>,
    pub gtk_reload: Option<Arc<StrFn>>,
    pub record_verb: Option<Arc<DaemonArgsFn>>,
    pub powerprofiles_cli: Option<Arc<DaemonArgsFn>>,
    pub cheatsheet: Option<Arc<CheatsheetFn>>,
    pub hub: Option<Arc<HubFn>>,
    pub play_sound: Option<Arc<StrFn>>,
    pub known_sound: Option<Arc<KnownSoundFn>>,
    pub ensure_locked: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    pub saver_active: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    pub on_wm_outputs: Option<Arc<OnWmOutputsFn>>,
    pub on_wm_keyboard: Option<Arc<OnWmKeyboardFn>>,
    pub on_shell_down: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Supervision bookkeeping shared by the component supervisor (lifecycle)
/// and the verbs that drive it (reload/status/gate).
#[derive(Default)]
pub struct SupState {
    /// Components that already have a supervisor task.
    pub sup: HashSet<String>,
    /// Live child pid per component.
    pub proc: HashMap<String, u32>,
    /// Component -> last line it died with.
    pub last_fail: HashMap<String, String>,
}

/// One dictation toggle (Super+`). `generation` is the identity of the
/// live voxtype watcher, the role Go's stop channel plays.
#[derive(Default)]
pub struct VoiceState {
    pub on: bool,
    pub generation: u64,
    pub stop_tx: Option<watch::Sender<bool>>,
}

/// A pending lid-close suspend transaction. Cancellation arrives on the
/// watch channel; a tombstone (cancelled before it started) carries no
/// channel and stays for a minute so the race closes.
pub struct SuspendRequest {
    pub cancel_tx: watch::Sender<bool>,
}

enum SuspendEntry {
    Active(Arc<SuspendRequest>),
    Tombstone(u64),
}

pub struct Daemon {
    pub topics: Arc<TopicRegistry>,
    pub calls: Arc<CallRegistry>,
    quit_tx: watch::Sender<bool>,
    quit_rx: watch::Receiver<bool>,
    self_ref: Mutex<Option<Weak<Daemon>>>,
    lock_file: Mutex<Option<File>>,
    pub wmc: Arc<redku_wm::Client>,
    pub wm_cache: Arc<WmCache>,
    pub hooks: Arc<Mutex<DaemonHooks>>,
    pub sup_state: Mutex<SupState>,
    gate_want: Mutex<HashMap<String, bool>>,
    gate_notify: Notify,
    hidden_since: Mutex<HashMap<String, std::time::Instant>>,
    park_notify: Notify,
    pub voice: Mutex<VoiceState>,
    pub voice_watch_lock: tokio::sync::Mutex<()>,
    pub lock_quiesced: Arc<AtomicBool>,
    pub osd_state: Mutex<Option<Arc<crate::media::osd::OsdState>>>,
    pub lockkeys_state: Mutex<Option<Arc<crate::lockkeys::LockKeys>>>,
    sleep_cycle: Mutex<Option<Arc<SleepCycle>>>,
    suspend_reqs: Mutex<HashMap<String, SuspendEntry>>,
    suspend_req_seq: Mutex<u64>,
    lock_recovery: Mutex<Option<Arc<LockRecoveryPolicy>>>,
    guard_kick: Notify,
    sun_kick: Notify,
    #[allow(dead_code)]
    paint_kick: Notify,
    #[allow(dead_code)]
    leds_kick: Notify,
}

#[allow(dead_code)]
impl Daemon {
    pub fn new() -> Daemon {
        let (quit_tx, quit_rx) = watch::channel(false);
        Daemon {
            topics: Arc::new(TopicRegistry::default()),
            calls: Arc::new(CallRegistry::default()),
            quit_tx,
            quit_rx,
            self_ref: Mutex::new(None),
            lock_file: Mutex::new(None),
            wmc: Arc::new(redku_wm::Client::open()),
            wm_cache: Arc::new(WmCache::default()),
            hooks: Arc::new(Mutex::new(DaemonHooks::default())),
            sup_state: Mutex::new(SupState::default()),
            gate_want: Mutex::new(HashMap::new()),
            gate_notify: Notify::new(),
            hidden_since: Mutex::new(HashMap::new()),
            park_notify: Notify::new(),
            voice: Mutex::new(VoiceState::default()),
            voice_watch_lock: tokio::sync::Mutex::new(()),
            lock_quiesced: Arc::new(AtomicBool::new(false)),
            osd_state: Mutex::new(None),
            lockkeys_state: Mutex::new(None),
            sleep_cycle: Mutex::new(None),
            suspend_reqs: Mutex::new(HashMap::new()),
            suspend_req_seq: Mutex::new(0),
            lock_recovery: Mutex::new(None),
            guard_kick: Notify::new(),
            sun_kick: Notify::new(),
            paint_kick: Notify::new(),
            leds_kick: Notify::new(),
        }
    }

    pub fn osd(&self) -> Option<Arc<crate::media::osd::OsdState>> {
        self.osd_state.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn lockkeys(&self) -> Option<Arc<crate::lockkeys::LockKeys>> {
        self.lockkeys_state
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    /// Builds the daemon behind an `Arc` and remembers a weak self-pointer
    /// so `register(&daemon)` bodies can spawn tasks that need the whole
    /// daemon (`arc()`).
    pub fn new_shared() -> Arc<Daemon> {
        let daemon = Arc::new(Daemon::new());
        Daemon::set_self_ref_from(&daemon);
        daemon
    }

    /// The owning `Arc<Daemon>`, once `new_shared` (or an explicit
    /// `set_self_ref_from`) has recorded it. Tasks use this to outlive the
    /// `&Daemon` their register function received.
    pub fn arc(&self) -> Option<Arc<Daemon>> {
        let slot = self.self_ref.lock().ok()?;
        slot.as_ref().and_then(|weak| weak.upgrade())
    }

    pub fn set_self_ref_from(arc: &Arc<Daemon>) {
        if let Ok(mut slot) = arc.self_ref.lock() {
            *slot = Some(Arc::downgrade(arc));
        }
    }

    pub fn register_topic(&self, name: &str) -> Arc<crate::topics::StateTopic> {
        self.topics.register(name)
    }

    pub fn register_event_topic(&self, name: &str) -> Arc<crate::topics::StateTopic> {
        self.topics.register_event(name)
    }

    /// Idempotent ordered-topic registration: keeps an existing topic (and any
    /// subscribers or held event) instead of replacing it.
    pub fn ensure_event_topic(&self, name: &str) -> Arc<crate::topics::StateTopic> {
        self.topics.ensure_event(name)
    }

    pub fn topic(&self, name: &str) -> Option<Arc<crate::topics::StateTopic>> {
        self.topics.get(name)
    }

    pub fn register_call<F>(&self, method: &str, handler: F)
    where
        F: Fn(serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    {
        self.calls.register(method, handler);
    }

    /// Registers a call handler that is independent of connection-ordered
    /// state mutations and may run concurrently with other calls on the same
    /// connection (tray interactions waiting on D-Bus apps).
    pub fn register_concurrent_call<F>(&self, method: &str, handler: F)
    where
        F: Fn(serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    {
        self.calls.register_concurrent(method, handler);
    }

    pub fn quit_receiver(&self) -> watch::Receiver<bool> {
        self.quit_tx.subscribe()
    }

    pub fn is_quit(&self) -> bool {
        *self.quit_rx.borrow()
    }

    pub fn signal_quit(&self) {
        let _ = self.quit_tx.send(true);
        // The lock-recovery thread parks on a condvar while idle; wake
        // it so shutdown does not wait for the next confirmed/unlocked.
        if let Ok(slot) = self.lock_recovery.lock() {
            if let Some(policy) = slot.as_ref() {
                policy.wake();
            }
        }
    }

    pub fn hold_lock_file(&self, file: File) {
        if let Ok(mut slot) = self.lock_file.lock() {
            *slot = Some(file);
        }
    }

    pub fn install_hooks<F>(&self, fill: F)
    where
        F: FnOnce(&mut DaemonHooks),
    {
        if let Ok(mut hooks) = self.hooks.lock() {
            fill(&mut hooks);
        }
    }

    /// The focused output out of the warm wm cache; "" on a cold cache.
    pub fn active_monitor(&self) -> String {
        self.wm_cache.active_monitor()
    }

    /// Guarantees a supervisor exists for a component (`go supervise` in Go).
    pub fn ensure_component(&self, name: &str) {
        crate::lifecycle::ensure_component(self, name);
    }

    pub fn gate_allows(&self, name: &str) -> bool {
        match self.gate_want.lock() {
            Ok(want) => want.get(name).copied().unwrap_or(true),
            Err(_) => true,
        }
    }

    pub fn gate_want_lock(&self) -> Option<std::sync::MutexGuard<'_, HashMap<String, bool>>> {
        self.gate_want.lock().ok()
    }

    pub fn hidden_lock(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, HashMap<String, std::time::Instant>>> {
        self.hidden_since.lock().ok()
    }

    pub fn gate_notify(&self) -> &Notify {
        &self.gate_notify
    }

    /// Opens or closes a component's run gate (see lifecycle).
    pub fn set_gate(&self, name: &str, want: bool) {
        crate::lifecycle::set_gate(self, name, want);
    }

    pub fn mark_hidden(&self, name: &str) {
        crate::lifecycle::mark_hidden(self, name);
    }

    pub fn mark_shown(&self, name: &str) {
        crate::lifecycle::mark_shown(self, name);
    }

    pub fn set_palette_visible(&self, name: &str, visible: bool) {
        crate::lifecycle::set_palette_visible(self, name, visible);
    }

    pub fn hidden_since(&self) -> std::collections::HashMap<String, std::time::Instant> {
        self.hidden_since
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default()
    }

    pub fn remove_hidden(&self, name: &str) {
        if let Ok(mut hidden) = self.hidden_since.lock() {
            hidden.remove(name);
        }
    }

    pub fn kick_palette_park(&self) {
        self.park_notify.notify_one();
    }

    pub fn park_notify(&self) -> &Notify {
        &self.park_notify
    }

    /// Records a palette's hidden time; split from `mark_hidden` so the
    /// supervisor can record without re-entering the kick path.
    pub fn record_hidden(&self, name: &str) {
        if let Ok(mut hidden) = self.hidden_since.lock() {
            hidden.insert(name.to_string(), std::time::Instant::now());
        }
    }

    pub fn play_sound(&self, name: &str) {
        let hook = self
            .hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.play_sound.clone());
        if let Some(hook) = hook {
            hook(name);
        }
    }

    pub fn is_lock_quiesced(&self) -> bool {
        self.lock_quiesced.load(Ordering::SeqCst)
    }

    pub fn set_lock_quiesced(&self, value: bool) {
        self.lock_quiesced.store(value, Ordering::SeqCst);
    }

    pub fn current_sleep_cycle(&self) -> Option<Arc<SleepCycle>> {
        self.sleep_cycle.lock().ok().and_then(|cycle| cycle.clone())
    }

    pub fn set_sleep_cycle(&self, cycle: Option<Arc<SleepCycle>>) {
        if let Ok(mut slot) = self.sleep_cycle.lock() {
            *slot = cycle;
        }
        self.kick_qylock_guard_watcher();
    }

    pub fn kick_qylock_guard_watcher(&self) {
        self.guard_kick.notify_one();
    }

    pub fn guard_kick(&self) -> &Notify {
        &self.guard_kick
    }

    pub fn kick_sun_mode(&self) {
        self.sun_kick.notify_one();
    }

    pub fn sun_kick(&self) -> &Notify {
        &self.sun_kick
    }

    pub fn kick_paint_worker(&self) {
        self.paint_kick.notify_one();
    }

    pub fn paint_kick(&self) -> &Notify {
        &self.paint_kick
    }

    pub fn kick_leds_worker(&self) {
        self.leds_kick.notify_one();
    }

    pub fn leds_kick(&self) -> &Notify {
        &self.leds_kick
    }

    pub fn confirm_lock_recovery(&self) {
        if let Ok(slot) = self.lock_recovery.lock() {
            if let Some(policy) = slot.as_ref() {
                policy.confirmed();
            }
        }
    }

    pub fn stop_lock_recovery(&self) {
        if let Ok(slot) = self.lock_recovery.lock() {
            if let Some(policy) = slot.as_ref() {
                policy.unlocked();
            }
        }
    }

    pub fn set_lock_recovery(&self, policy: Arc<LockRecoveryPolicy>) {
        if let Ok(mut slot) = self.lock_recovery.lock() {
            *slot = Some(policy);
        }
    }

    /// Starts a suspend transaction under `token`. A pre-cancelled token
    /// (a tombstone from `cancel_suspend_request`) errors with Go's
    /// `context.Canceled` wording and clears it.
    pub fn start_suspend_request(
        &self,
        token: &str,
    ) -> Result<(watch::Receiver<bool>, Arc<SuspendRequest>), String> {
        if !valid_suspend_token(token) {
            return Err("invalid transaction token".to_string());
        }
        let mut reqs = self
            .suspend_reqs
            .lock()
            .map_err(|_| "suspend registry poisoned".to_string())?;
        match reqs.get(token) {
            Some(SuspendEntry::Tombstone(_)) => {
                reqs.remove(token);
                Err("context canceled".to_string())
            }
            Some(SuspendEntry::Active(_)) => Err("transaction is already active".to_string()),
            None => {
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let request = Arc::new(SuspendRequest { cancel_tx });
                reqs.insert(token.to_string(), SuspendEntry::Active(request.clone()));
                Ok((cancel_rx, request))
            }
        }
    }

    pub fn finish_suspend_request(&self, token: &str, request: &Arc<SuspendRequest>) {
        if let Ok(mut reqs) = self.suspend_reqs.lock() {
            let is_mine = matches!(reqs.get(token), Some(SuspendEntry::Active(active)) if Arc::ptr_eq(active, request));
            if is_mine {
                reqs.remove(token);
            }
        }
        let _ = request.cancel_tx.send(true);
    }

    /// Cancels a live transaction, or tombstones the token for a minute so
    /// a start that races the cancellation still observes it.
    pub fn cancel_suspend_request(&self, token: &str) -> Result<(), String> {
        if !valid_suspend_token(token) {
            return Err("invalid transaction token".to_string());
        }
        let (tombstone_id, weak) = {
            let mut seq = self
                .suspend_req_seq
                .lock()
                .map_err(|_| "suspend registry poisoned".to_string())?;
            let mut reqs = self
                .suspend_reqs
                .lock()
                .map_err(|_| "suspend registry poisoned".to_string())?;
            if let Some(SuspendEntry::Active(active)) = reqs.get(token) {
                let _ = active.cancel_tx.send(true);
                return Ok(());
            }
            *seq += 1;
            let id = *seq;
            reqs.insert(token.to_string(), SuspendEntry::Tombstone(id));
            (id, self.arc().map(|daemon| Arc::downgrade(&daemon)))
        };
        if let Some(weak) = weak {
            let token = token.to_string();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(60));
                if let Some(daemon) = weak.upgrade() {
                    if let Ok(mut reqs) = daemon.suspend_reqs.lock() {
                        let mine = matches!(reqs.get(&token), Some(SuspendEntry::Tombstone(stored)) if *stored == tombstone_id);
                        if mine {
                            reqs.remove(&token);
                        }
                    }
                }
            });
        }
        Ok(())
    }
}

/// A lid-close transaction token: short, printable, shell-safe.
pub fn valid_suspend_token(token: &str) -> bool {
    if token.is_empty() || token.len() > 96 {
        return false;
    }
    token
        .chars()
        .all(|r| r.is_ascii_alphanumeric() || r == '-' || r == '_' || r == '.')
}

pub fn sock_path() -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    dir.join("redku-shell.sock")
}

/// Daemon entry: lock + takeover, component supervision, D-Bus services,
/// topic registration, then the accept loop. Subsystem bodies register
/// themselves into the topic/call registries.
pub async fn run_daemon() -> Result<(), String> {
    let daemon = Daemon::new_shared();
    // Register the shell-ui toggle topics before supervision, the socket, or
    // any client exists: a keypress that arrives while shell-ui is still
    // starting must find its topic addressable and is held for shell-ui's
    // first subscriber rather than dropped.
    crate::dispatch::register_ui_topics(&daemon);
    crate::lifecycle::bootstrap(&daemon).await?;
    crate::dbus_services::register_services(&daemon).await?;
    crate::settings::register(&daemon);
    crate::theming::register(&daemon);
    crate::clipboard::register(&daemon);
    crate::network::register(&daemon);
    crate::media::register(&daemon);
    crate::battery::register_bar_battery(&daemon);
    crate::bar_anchors::register_bar_anchors(&daemon);
    crate::nightlight::register(&daemon);
    crate::input::register(&daemon);
    crate::lifecycle::register(&daemon);

    let path = sock_path();
    // Owner-only socket, atomically: force the umask around the bind so no
    // world-visible window exists to chmod after.
    // SAFETY: umask takes a mode and returns the old one; both calls are
    // process-global but this is the daemon's own startup path.
    let listener = unsafe {
        let old = umask(0o077);
        let bound = tokio::net::UnixListener::bind(&path);
        umask(old);
        bound
    }
    .map_err(|err| format!("listen {}: {err}", path.display()))?;

    // SIGINT/SIGTERM ask for an orderly quit, like Go's signal.Notify.
    {
        let sig_daemon = Arc::clone(&daemon);
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            sig_daemon.signal_quit();
        });
        let sig_daemon = Arc::clone(&daemon);
        tokio::spawn(async move {
            if let Ok(mut term) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                loop {
                    term.recv().await;
                    sig_daemon.signal_quit();
                }
            }
        });
    }

    let mut quit_rx = daemon.quit_rx.clone();
    let result = loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let daemon = Arc::clone(&daemon);
                        tokio::spawn(async move {
                            handle_connection(stream, daemon).await;
                        });
                    }
                    Err(_) => {
                        if *quit_rx.borrow() {
                            break Ok(());
                        }
                        continue;
                    }
                }
            }
            changed = quit_rx.changed() => {
                if changed.is_ok() && *quit_rx.borrow() {
                    break Ok(());
                }
            }
        }
    };
    crate::lifecycle::shutdown_components(&daemon).await;
    let _ = std::fs::remove_file(&path);
    result
}

async fn handle_connection(stream: UnixStream, daemon: Arc<Daemon>) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut first = String::new();
    let line = match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        reader.read_line(&mut first),
    )
    .await
    {
        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
        Ok(Ok(_)) => first.trim().to_string(),
    };
    // The keyring island returns the typed secret on a second line so it
    // never reaches a command line (world-readable /proc cmdline).
    if line.starts_with("keyring-respond") {
        let mut secret = String::new();
        let _ = reader.read_line(&mut secret).await;
        let secret = secret.trim_end_matches(['\r', '\n']).to_string();
        let reply = crate::dispatch::keyring_respond(&daemon, &line, &secret);
        let _ = write_half.write_all(reply.as_bytes()).await;
        let _ = write_half.write_all(b"\n").await;
        return;
    }
    if let Some(topic_name) = line.strip_prefix("subscribe ") {
        let name = topic_name.trim().to_string();
        match daemon.topic(&name) {
            Some(topic) => {
                let (read_half2, write_half2) = (reader.into_inner(), write_half);
                crate::topics::serve_subscription_named(
                    name,
                    topic,
                    write_half2,
                    read_half2,
                    daemon.quit_receiver(),
                )
                .await;
            }
            None => {
                let _ = write_half
                    .write_all(format!("err unknown topic: {name}\n").as_bytes())
                    .await;
            }
        }
        return;
    }
    if line.starts_with("call ") {
        crate::topics::serve_calls(write_half, reader, line, Arc::clone(&daemon.calls)).await;
        return;
    }
    if line.starts_with("clip-copy ") {
        let reply = crate::dispatch::clip_copy(&daemon, &line);
        let _ = write_half.write_all(reply.as_bytes()).await;
        let _ = write_half.write_all(b"\n").await;
        return;
    }
    let reply = crate::dispatch::dispatch_verb(&daemon, &line).await;
    let _ = write_half.write_all(reply.as_bytes()).await;
    let _ = write_half.write_all(b"\n").await;
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors Go daemon_test.go's suspend-token cases via lockrecovery-style
    // coverage in sleepwake tests; here the token shape itself.
    #[test]
    fn suspend_token_shape() {
        assert!(valid_suspend_token("lid-session-123"));
        assert!(valid_suspend_token("a.b_c-d"));
        assert!(!valid_suspend_token(""));
        assert!(!valid_suspend_token("bad/token"));
        assert!(!valid_suspend_token(&"x".repeat(97)));
    }

    #[test]
    fn suspend_request_lifecycle_and_tombstone() {
        let daemon = Daemon::new();
        assert!(daemon.cancel_suspend_request("bad/").is_err());
        daemon.cancel_suspend_request("tok-1").expect("tombstone");
        // A pre-cancelled token refuses to start, with Go's wording.
        match daemon.start_suspend_request("tok-1") {
            Ok(_) => panic!("pre-cancelled token started"),
            Err(err) => assert_eq!(err, "context canceled"),
        }
        let (_rx, request) = daemon
            .start_suspend_request("tok-1")
            .expect("start after tombstone consumed");
        assert!(
            daemon.start_suspend_request("tok-1").is_err(),
            "double start must fail"
        );
        daemon.cancel_suspend_request("tok-1").expect("cancel live");
        daemon.finish_suspend_request("tok-1", &request);
        let (_rx2, _req2) = daemon
            .start_suspend_request("tok-1")
            .expect("restart after finish");
    }
}
