//! The coordinated login1 suspend transaction (Go `sleepwake.go`):
//! a block + delay inhibitor pair over one logind connection, the
//! PrepareForSleep edges, session activation tracking, the wake output
//! re-assert, and the qylock unlock-guard release watcher. The hard block
//! is held at all times except while logind has been shown the session is
//! compositor-secure and a delay lock is in hand; every failure path
//! restores it before anything can sleep unlocked.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch, Notify};
use zbus::zvariant::OwnedValue;

use crate::daemon::Daemon;
use crate::lifecycle::actions;

pub const LOGIN1_BUS: &str = "org.freedesktop.login1";
pub const LOGIN1_PATH: &str = "/org/freedesktop/login1";
pub const LOGIN1_INTERFACE: &str = "org.freedesktop.login1.Manager";
pub const LOGIN1_SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";
pub const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// Some hybrid-GPU panels ignore an early DPMS-on while the display link
/// retrains; the wake hold re-asserts output power across that window.
pub const WAKE_HOLD: Duration = Duration::from_secs(15);
pub const WAKE_STEP: Duration = Duration::from_secs(1);
pub const WAKE_ACTION_WAIT: Duration = Duration::from_millis(750);

pub const SLEEP_GUARD_RETRY: Duration = Duration::from_secs(2);
pub const LOGIN1_CALL_WAIT: Duration = Duration::from_secs(2);
pub const SLEEP_RECONNECT_STEP: Duration = Duration::from_millis(100);
/// How long after a restart the reconnect loop stays at the fast step
/// before the exponential backoff takes over (Go `sleepReconnectFastWindow`).
pub const SLEEP_RECONNECT_FAST_WINDOW: Duration = Duration::from_secs(2);
/// The longest the exponential backoff waits between attempts.
pub const SLEEP_RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A repeated failure is re-logged at most this often.
pub const SLEEP_RECONNECT_LOG_EVERY: Duration = Duration::from_secs(5 * 60);

/// Attempts spacing after a lost guard: the fast step for the first
/// seconds (a restarting logind is back inside one), then doubling to
/// the cap so a wedged login1 is not hammered. Mirrors Go
/// `sleepReconnectBackoff`.
pub struct SleepReconnectBackoff {
    since: Instant,
    wait: Duration,
}

impl SleepReconnectBackoff {
    pub fn new(now: Instant) -> SleepReconnectBackoff {
        SleepReconnectBackoff {
            since: now,
            wait: Duration::ZERO,
        }
    }

    pub fn restart(&mut self, now: Instant) {
        self.since = now;
        self.wait = Duration::ZERO;
    }

    pub fn next(&mut self, now: Instant) -> Duration {
        if now.duration_since(self.since) < SLEEP_RECONNECT_FAST_WINDOW {
            return SLEEP_RECONNECT_STEP;
        }
        if self.wait < SLEEP_RECONNECT_STEP {
            self.wait = SLEEP_RECONNECT_STEP;
        }
        self.wait = (self.wait * 2).min(SLEEP_RECONNECT_MAX);
        self.wait
    }
}

/// What woke a backoff wait: the timer, login1 coming back, or quit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectWake {
    Due,
    Signalled,
    Quit,
}

pub const BLOCK_RELEASE_WAIT: Duration = Duration::from_secs(2);
pub const BLOCK_RELEASE_POLL: Duration = Duration::from_millis(25);

pub const QYLOCK_GUARD_FALLBACK: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SleepGuardError {
    OwnerRestart,
    SignalLost,
    SessionRemoved,
    Quit,
}

impl std::fmt::Display for SleepGuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SleepGuardError::OwnerRestart => write!(f, "login1 D-Bus owner changed"),
            SleepGuardError::SignalLost => write!(f, "login1 signal stream ended"),
            SleepGuardError::SessionRemoved => write!(f, "login1 session removed"),
            SleepGuardError::Quit => write!(f, "daemon quit"),
        }
    }
}

/// One login1 sleep inhibitor (block or delay). `acquire` is bounded by
/// the caller's timeout, as Go's context deadline bounds it.
pub trait SleepInhibitor: Send + Sync {
    fn acquire(&self, timeout: Duration) -> Result<(), String>;
    fn release(&self);
    fn held(&self) -> bool;
}

/// A delay inhibitor additionally knows logind's live delay allowance.
pub trait SleepDelay: SleepInhibitor {
    fn limit(&self) -> Duration;
}

/// Runs `body` on a side thread, giving up after `timeout`. The side
/// thread is abandoned on timeout (a wedged bus call holds nothing but
/// its own reply slot), which is what keeps a hung login1 from wedging
/// the suspend transaction.
pub fn call_with_timeout<T, F>(timeout: Duration, body: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(body());
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => Err("login1 call timed out".to_string()),
    }
}

pub struct Login1Inhibitor {
    conn: zbus::blocking::Connection,
    mode: String,
    why: String,
    name: String,
    fd: Mutex<Option<File>>,
}

impl Login1Inhibitor {
    pub fn new(
        conn: zbus::blocking::Connection,
        mode: &str,
        name: &str,
        why: &str,
    ) -> Login1Inhibitor {
        Login1Inhibitor {
            conn,
            mode: mode.to_string(),
            why: why.to_string(),
            name: name.to_string(),
            fd: Mutex::new(None),
        }
    }

    fn blocking_acquire(&self) -> Result<File, String> {
        let proxy =
            zbus::blocking::Proxy::new(&self.conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
                .map_err(|err| err.to_string())?;
        let (what, who, why, mode) = (
            "sleep",
            self.name.as_str(),
            self.why.as_str(),
            self.mode.as_str(),
        );
        let message = proxy
            .call_method("Inhibit", &(what, who, why, mode))
            .map_err(|err| err.to_string())?;
        let owned = message
            .body()
            .deserialize::<zbus::zvariant::OwnedFd>()
            .map_err(|err| err.to_string())?;
        let fd: zbus::zvariant::Fd = owned.into();
        let std_fd: std::os::fd::OwnedFd = fd
            .try_into()
            .map_err(|err: zbus::zvariant::Error| err.to_string())?;
        Ok(File::from(std_fd))
    }
}

impl SleepInhibitor for Login1Inhibitor {
    fn acquire(&self, timeout: Duration) -> Result<(), String> {
        {
            let slot = self
                .fd
                .lock()
                .map_err(|_| "inhibitor lock poisoned".to_string())?;
            if slot.is_some() {
                return Ok(());
            }
        }
        let conn = self.conn.clone();
        let mode = self.mode.clone();
        let why = self.why.clone();
        let name = self.name.clone();
        let file = call_with_timeout(timeout, move || {
            let this = Login1Inhibitor {
                conn,
                mode,
                why,
                name,
                fd: Mutex::new(None),
            };
            this.blocking_acquire()
        })?;
        let mut slot = self
            .fd
            .lock()
            .map_err(|_| "inhibitor lock poisoned".to_string())?;
        if slot.is_none() {
            *slot = Some(file);
        }
        Ok(())
    }

    fn release(&self) {
        if let Ok(mut slot) = self.fd.lock() {
            *slot = None;
        }
    }

    fn held(&self) -> bool {
        self.fd.lock().map(|slot| slot.is_some()).unwrap_or(false)
    }
}

pub struct Login1SleepDelay {
    inner: Login1Inhibitor,
    max_delay: Mutex<Duration>,
}

impl SleepInhibitor for Login1SleepDelay {
    fn acquire(&self, timeout: Duration) -> Result<(), String> {
        self.inner.acquire(timeout)?;
        // Best effort, like Go: a failed read leaves the previous limit.
        // The read runs on a plain thread: zbus blocking cannot start
        // its runtime on a tokio worker, and protect() runs in one.
        let read_timeout = if timeout.is_zero() {
            Duration::from_secs(2)
        } else {
            timeout
        };
        let conn = self.inner.conn.clone();
        let read = call_with_timeout(read_timeout, move || {
            let proxy =
                zbus::blocking::Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
                    .map_err(|err| err.to_string())?;
            proxy
                .get_property::<u64>("InhibitDelayMaxUSec")
                .map_err(|err| err.to_string())
        });
        if let Ok(usec) = read {
            if let Ok(mut slot) = self.max_delay.lock() {
                *slot = Duration::from_micros(usec);
            }
        }
        Ok(())
    }

    fn release(&self) {
        self.inner.release();
    }

    fn held(&self) -> bool {
        self.inner.held()
    }
}

impl SleepDelay for Login1SleepDelay {
    fn limit(&self) -> Duration {
        self.max_delay.lock().map(|slot| *slot).unwrap_or_default()
    }
}

/// Leaves 20% of logind's live delay allowance for D-Bus, scheduling, and
/// inhibitor release, capped at twelve seconds of user-visible waiting.
pub fn lock_budget(limit: Duration) -> Duration {
    if limit.is_zero() {
        return actions::LOCK_WAIT;
    }
    let mut headroom = limit / 5;
    if headroom < Duration::from_secs(1) {
        headroom = Duration::from_secs(1);
    }
    if headroom > limit / 2 {
        headroom = limit / 2;
    }
    let budget = limit - headroom;
    budget.min(Duration::from_secs(12))
}

struct ActiveState {
    active: bool,
    session_bound: bool,
    inactive_secured: bool,
    sleeping: bool,
    last_wake_offset: i64,
}

pub type LockFn = Arc<dyn Fn(Instant) -> Result<(), String> + Send + Sync>;
pub type UnitFn = Arc<dyn Fn() + Send + Sync>;
pub type WakeFn = Arc<dyn Fn(Arc<AtomicBool>) + Send + Sync>;
pub type CheckFn = Arc<dyn Fn() -> Result<bool, String> + Send + Sync>;

pub struct SleepCycle {
    pub delay: Arc<dyn SleepDelay>,
    pub block: Arc<dyn SleepInhibitor>,
    pub lock: LockFn,
    pub lock_confirmed: Option<UnitFn>,
    pub unlock_prepared: Option<UnitFn>,
    pub wake: Option<WakeFn>,
    pub lighting: Option<WakeFn>,
    pub suspend: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    pub sleeping_check: Option<CheckFn>,
    pub active_check: Option<CheckFn>,
    pub block_cleared: Option<CheckFn>,
    pub suspend_offset: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
    pub now: Arc<dyn Fn() -> Instant + Send + Sync>,
    pub logf: Arc<dyn Fn(&str) + Send + Sync>,
    pub retry_protect: Arc<Notify>,
    pub guard_kick: Option<UnitFn>,
    pub resume_kick: Option<UnitFn>,
    pub disconnected: Option<watch::Receiver<bool>>,
    pub session_id: String,
    pub session_path: String,
    pub login1_call_wait: Duration,
    pub block_release_wait: Duration,
    pub block_release_poll: Duration,
    active_state: Mutex<ActiveState>,
    suspend_mu: Mutex<()>,
    wake_token: Mutex<Option<Arc<AtomicBool>>>,
}

impl SleepCycle {
    pub fn new(block: Arc<dyn SleepInhibitor>, delay: Arc<dyn SleepDelay>) -> SleepCycle {
        SleepCycle {
            delay,
            block,
            lock: Arc::new(actions::ensure_session_locked),
            lock_confirmed: None,
            unlock_prepared: None,
            wake: None,
            lighting: None,
            suspend: None,
            sleeping_check: None,
            active_check: None,
            block_cleared: None,
            suspend_offset: None,
            now: Arc::new(Instant::now),
            logf: Arc::new(|line: &str| eprintln!("{line}")),
            retry_protect: Arc::new(Notify::new()),
            guard_kick: None,
            resume_kick: None,
            disconnected: None,
            session_id: String::new(),
            session_path: String::new(),
            login1_call_wait: LOGIN1_CALL_WAIT,
            block_release_wait: BLOCK_RELEASE_WAIT,
            block_release_poll: BLOCK_RELEASE_POLL,
            active_state: Mutex::new(ActiveState {
                active: false,
                session_bound: false,
                inactive_secured: false,
                sleeping: false,
                last_wake_offset: 0,
            }),
            suspend_mu: Mutex::new(()),
            wake_token: Mutex::new(None),
        }
    }

    pub fn session_active(&self) -> bool {
        match self.active_state.lock() {
            Ok(state) => !state.session_bound || state.active,
            Err(_) => true,
        }
    }

    pub fn set_session_active(&self, active: bool) {
        {
            let mut state = match self.active_state.lock() {
                Ok(state) => state,
                Err(_) => return,
            };
            let changed = !state.session_bound || state.active != active;
            state.session_bound = true;
            state.active = active;
            if active || changed {
                state.inactive_secured = false;
            }
        }
        if !active {
            self.stop_wake();
        }
    }

    pub fn inactive_session_secured(&self) -> bool {
        match self.active_state.lock() {
            Ok(state) => state.session_bound && !state.active && state.inactive_secured,
            Err(_) => false,
        }
    }

    pub fn set_sleeping(&self, sleeping: bool) {
        if let Ok(mut state) = self.active_state.lock() {
            state.sleeping = sleeping;
        }
    }

    pub fn sleep_in_progress(&self) -> bool {
        self.active_state
            .lock()
            .map(|state| state.sleeping)
            .unwrap_or(false)
    }

    pub fn mark_wake_offset(&self) {
        let Some(offset_fn) = self.suspend_offset.as_ref() else {
            return;
        };
        if let Ok(mut state) = self.active_state.lock() {
            state.last_wake_offset = offset_fn();
        }
    }

    pub fn suspend_since_last_wake(&self) -> bool {
        let Some(offset_fn) = self.suspend_offset.as_ref() else {
            return false;
        };
        let current = offset_fn();
        let previous = self
            .active_state
            .lock()
            .map(|state| state.last_wake_offset)
            .unwrap_or(0);
        current - previous > 20_000_000
    }

    pub fn stop_wake(&self) {
        if let Ok(mut slot) = self.wake_token.lock() {
            if let Some(token) = slot.take() {
                token.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn start_wake(&self) {
        let token = Arc::new(AtomicBool::new(false));
        {
            let mut slot = match self.wake_token.lock() {
                Ok(slot) => slot,
                Err(_) => return,
            };
            if let Some(old) = slot.replace(token.clone()) {
                old.store(true, Ordering::SeqCst);
            }
        }
        if let Some(wake) = self.wake.as_ref() {
            let wake = wake.clone();
            let token = token.clone();
            std::thread::spawn(move || wake(token));
        }
        if let Some(lighting) = self.lighting.as_ref() {
            let lighting = lighting.clone();
            std::thread::spawn(move || lighting(token));
        }
    }

    fn confirm_session_active(&self) -> Result<(), String> {
        if !self.session_active() {
            return Err("graphical session is not active".to_string());
        }
        let Some(check) = self.active_check.as_ref() else {
            return Ok(());
        };
        let active = check().map_err(|err| format!("read graphical session state: {err}"))?;
        if !active {
            self.set_session_active(false);
            return Err("graphical session is not active".to_string());
        }
        Ok(())
    }

    fn acquire_inhibitor(&self, inhibitor: &dyn SleepInhibitor) -> Result<(), String> {
        inhibitor.acquire(self.login1_call_wait)
    }

    pub fn protected(&self) -> bool {
        self.block.held() && self.delay.held()
    }

    pub fn ready(&self) -> bool {
        if self.session_active() {
            self.protected()
        } else {
            self.delay.held() && !self.block.held() && self.inactive_session_secured()
        }
    }

    fn secure_lock(&self, deadline: Instant) -> Result<(), String> {
        let result = (self.lock)(deadline);
        if result.is_ok() {
            if let Some(confirmed) = self.lock_confirmed.as_ref() {
                confirmed();
            }
        }
        if let Some(kick) = self.guard_kick.as_ref() {
            kick();
        }
        result
    }

    /// Takes the hard block first. An inactive session releases it only
    /// after qylock is compositor-secure, so a fast-user-switch race
    /// cannot leave logind with only a finite delay inhibitor.
    pub fn protect(&self) -> bool {
        let _guard = match self.suspend_mu.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        self.protect_locked()
    }

    fn protect_locked(&self) -> bool {
        loop {
            let active = self.session_active();
            if let Err(err) = self.acquire_inhibitor(&*self.block) {
                (self.logf)(&format!(
                    "redku-shell: sleep block inhibitor unavailable: {err}"
                ));
                return false;
            }
            if let Err(err) = self.acquire_inhibitor(&*self.delay) {
                (self.logf)(&format!(
                    "redku-shell: sleep delay inhibitor unavailable: {err}"
                ));
                return false;
            }
            if self.session_active() != active {
                continue;
            }
            if active {
                return self.protected();
            }
            let deadline = (self.now)() + lock_budget(self.delay.limit());
            if let Err(err) = self.secure_lock(deadline) {
                (self.logf)(&format!(
                    "redku-shell: inactive session lock is not compositor-secure; retaining sleep block: {err}"
                ));
                return false;
            }
            let mut retry = false;
            {
                let mut state = match self.active_state.lock() {
                    Ok(state) => state,
                    Err(_) => return false,
                };
                if !state.session_bound || state.active {
                    retry = true;
                } else {
                    state.inactive_secured = true;
                }
            }
            if retry {
                continue;
            }
            self.block.release();
            return self.ready();
        }
    }

    pub fn request_protection_retry(&self) {
        self.retry_protect.notify_one();
    }

    pub fn handle(&self, sleeping: bool) -> bool {
        let _guard = match self.suspend_mu.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        let result = self.handle_locked(sleeping);
        if let Some(kick) = self.guard_kick.as_ref() {
            kick();
        }
        result
    }

    fn handle_locked(&self, sleeping: bool) -> bool {
        if sleeping {
            self.stop_wake();
            self.set_sleeping(true);
            let deadline = (self.now)() + lock_budget(self.delay.limit());
            if let Err(err) = self.secure_lock(deadline) {
                // A delay inhibitor has a finite ceiling: recover the hard
                // block too, so failed re-verification cannot authorize
                // insecure sleep.
                match self.acquire_inhibitor(&*self.block) {
                    Err(block_err) => (self.logf)(&format!(
                        "redku-shell: suspend lock was not compositor-secure and sleep block recovery failed: {err} (block: {block_err})"
                    )),
                    Ok(()) => (self.logf)(&format!(
                        "redku-shell: suspend lock was not compositor-secure; retaining delay and block inhibitors: {err}"
                    )),
                }
                return false;
            }
            self.delay.release();
            (self.logf)("redku-shell: suspend lock is compositor-secure");
            return true;
        }
        self.set_sleeping(false);
        self.mark_wake_offset();
        if let Some(kick) = self.resume_kick.as_ref() {
            kick();
        }
        // Display recovery belongs to the foreground compositor; this
        // daemon reacquires its inhibitors here.
        if self.session_active() {
            self.start_wake();
        } else {
            self.stop_wake();
        }
        self.protect_locked()
    }

    /// Restores the hard block before qylock invalidates its secure
    /// marker, so an authenticated unlock never races an uncoordinated
    /// login1 sleep. Serialized with protect/handle via `suspend_mu`.
    pub fn prepare_unlock(&self) -> Result<(), String> {
        let _guard = self
            .suspend_mu
            .lock()
            .map_err(|_| "sleep transaction mutex poisoned".to_string())?;
        self.confirm_session_active()
            .map_err(|err| format!("refuse unlock outside the active graphical session: {err}"))?;
        self.acquire_inhibitor(&*self.block)
            .map_err(|err| format!("restore sleep block before unlock: {err}"))?;
        if self.sleep_in_progress() {
            return Err("system sleep is already in progress".to_string());
        }
        if let Some(check) = self.sleeping_check.as_ref() {
            let sleeping =
                check().map_err(|err| format!("check login1 sleep phase before unlock: {err}"))?;
            if sleeping {
                return Err("system sleep is already in progress".to_string());
            }
        }
        self.confirm_session_active()
            .map_err(|err| format!("session became inactive before unlock: {err}"))?;
        if let Some(prepared) = self.unlock_prepared.as_ref() {
            prepared();
        }
        if let Err(err) = actions::clear_current_lock_proof() {
            if let Some(confirmed) = self.lock_confirmed.as_ref() {
                confirmed();
            }
            return Err(err);
        }
        if let Ok(mut state) = self.active_state.lock() {
            state.inactive_secured = false;
        }
        Ok(())
    }

    pub fn request_suspend(&self) -> Result<(), String> {
        let (_tx, rx) = watch::channel(false);
        self.request_suspend_context(rx)
    }

    /// Releases the always-held block only after qylock is
    /// compositor-secure and a delay lock is in hand, and only calls
    /// Suspend once login1's inhibitor list stops naming this process.
    /// Cancellation may arrive while locking; the session stays locked
    /// but login1 is never called.
    pub fn request_suspend_context(
        &self,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let _guard = self
            .suspend_mu
            .lock()
            .map_err(|_| "sleep transaction mutex poisoned".to_string())?;
        let cancelled = |rx: &watch::Receiver<bool>| *rx.borrow();
        if cancelled(&cancel_rx) {
            return Err("context canceled".to_string());
        }
        if !self.session_active() {
            return Err("graphical session is not active".to_string());
        }
        if !self.protected() {
            return Err("sleep guard is not ready".to_string());
        }
        let deadline = (self.now)() + lock_budget(self.delay.limit());
        self.secure_lock(deadline)
            .map_err(|err| format!("session lock is not compositor-secure: {err}"))?;
        if cancelled(&cancel_rx) {
            return Err("context canceled".to_string());
        }
        if !self.protected() {
            return Err("sleep protection was lost while locking".to_string());
        }
        self.confirm_session_active()?;
        if cancelled(&cancel_rx) {
            return Err("context canceled".to_string());
        }
        self.block.release();
        let cleared = self.await_block_cleared(&cancel_rx);
        if cancelled(&cancel_rx) {
            self.restore_protection_locked();
            return Err("context canceled".to_string());
        }
        if !cleared {
            self.restore_protection_locked();
            return Err(
                "request suspend: login1 still reports the released block inhibitor".to_string(),
            );
        }
        let suspend_fn = match self.suspend.as_ref() {
            Some(suspend) => suspend.clone(),
            None => {
                self.restore_protection_locked();
                return Err("request suspend: no login1 connection".to_string());
            }
        };
        if let Err(err) = suspend_fn() {
            if !self.protect_locked() {
                (self.logf)(
                    "redku-shell: suspend failed and sleep protection could not be restored",
                );
                self.request_protection_retry();
            }
            return Err(format!("request suspend: {err}"));
        }
        // The cancel watch receiver is only borrowed from here on.
        let _ = &mut cancel_rx;
        Ok(())
    }

    fn restore_protection_locked(&self) {
        if !self.protect_locked() {
            (self.logf)("redku-shell: aborted suspend and sleep protection could not be restored");
            self.request_protection_retry();
        }
    }

    /// Polls login1's inhibitor list until this process's released block
    /// disappears. A missing check (tests, a login1 without the property)
    /// counts as cleared so the call never wedges; a list that cannot be
    /// read likewise must not stall the suspend.
    fn await_block_cleared(&self, cancel_rx: &watch::Receiver<bool>) -> bool {
        let Some(check) = self.block_cleared.as_ref() else {
            return true;
        };
        let deadline = Instant::now() + self.block_release_wait;
        loop {
            let cleared = match check() {
                Ok(cleared) => cleared,
                Err(err) => {
                    if *cancel_rx.borrow() {
                        return false;
                    }
                    (self.logf)(&format!("redku-shell: reading login1 inhibitors: {err}"));
                    true
                }
            };
            if cleared {
                return true;
            }
            if *cancel_rx.borrow() || Instant::now() >= deadline {
                return false;
            }
            let remaining = deadline - Instant::now();
            std::thread::sleep(self.block_release_poll.min(remaining));
        }
    }
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

extern "C" {
    fn clock_gettime(clk: i32, ts: *mut Timespec) -> i32;
}

const CLOCK_MONOTONIC: i32 = 1;
const CLOCK_BOOTTIME: i32 = 7;

/// BOOTTIME minus MONOTONIC in nanoseconds: jumps by the suspend duration
/// across a sleep the signal stream missed.
pub fn system_suspend_offset_nanos() -> i64 {
    let mut boot = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut mono = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one kernel timespec through the pointer.
    let rc1 = unsafe { clock_gettime(CLOCK_BOOTTIME, &mut boot) };
    let rc2 = unsafe { clock_gettime(CLOCK_MONOTONIC, &mut mono) };
    if rc1 != 0 || rc2 != 0 {
        return 0;
    }
    (boot.tv_sec - mono.tv_sec) * 1_000_000_000 + (boot.tv_nsec - mono.tv_nsec)
}

pub fn graphical_login1_user_session(session_type: &str, session_class: &str) -> bool {
    session_type == "wayland" && (session_class == "user" || session_class == "user-early")
}

/// (id, uid, user, seat, path) as logind serializes ListSessions rows.
pub type Login1SessionRow = (String, u32, String, String, zbus::zvariant::OwnedObjectPath);
/// (what, who, why, mode, uid, pid) as logind serializes inhibitor rows.
pub type Login1InhibitorRow = (String, String, String, String, u32, u32);

async fn session_property(
    conn: &zbus::Connection,
    path: &str,
    name: &str,
) -> Result<OwnedValue, String> {
    let proxy = zbus::Proxy::new(conn, LOGIN1_BUS, path, LOGIN1_SESSION_INTERFACE)
        .await
        .map_err(|err| err.to_string())?;
    proxy
        .get_property(name)
        .await
        .map_err(|err| err.to_string())
}

async fn inspect_login1_session(
    conn: &zbus::Connection,
    path: &str,
) -> Result<(bool, bool), String> {
    let type_value = session_property(conn, path, "Type").await?;
    let session_type: String = match type_value.downcast_ref::<&str>() {
        Ok(value) => value.to_string(),
        Err(_) => return Ok((false, false)),
    };
    let class_value = session_property(conn, path, "Class").await?;
    let session_class: String = match class_value.downcast_ref::<&str>() {
        Ok(value) => value.to_string(),
        Err(_) => return Ok((false, false)),
    };
    if !graphical_login1_user_session(&session_type, &session_class) {
        return Ok((false, false));
    }
    let active_value = session_property(conn, path, "Active").await?;
    let active: bool = active_value
        .downcast_ref::<bool>()
        .map_err(|err| format!("login1 Active property has unexpected type: {err}"))?;
    Ok((true, active))
}

/// Finds this user's graphical login1 session: the env-selected one when
/// XDG_SESSION_ID is set (validated), else the active session, else the
/// first inactive graphical one.
pub async fn own_graphical_login1_session(
    conn: &zbus::Connection,
) -> Result<(String, String, bool), String> {
    let manager = zbus::Proxy::new(conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
        .await
        .map_err(|err| err.to_string())?;
    let message = manager
        .call_method("ListSessions", &())
        .await
        .map_err(|err| err.to_string())?;
    let sessions: Vec<Login1SessionRow> = message
        .body()
        .deserialize()
        .map_err(|err| err.to_string())?;
    let uid = actions::current_uid();
    let env_id = std::env::var("XDG_SESSION_ID").unwrap_or_default();
    if !env_id.is_empty() {
        if !actions::valid_session_id(&env_id) {
            return Err(format!("invalid XDG_SESSION_ID {env_id:?}"));
        }
        for session in &sessions {
            if session.0 != env_id {
                continue;
            }
            if session.1 != uid {
                return Err(format!(
                    "XDG_SESSION_ID {} belongs to uid {}",
                    session.0, session.1
                ));
            }
            let (graphical, active) = inspect_login1_session(conn, &session.4.to_string())
                .await
                .map_err(|err| format!("inspect XDG_SESSION_ID {}: {err}", session.0))?;
            if !graphical {
                return Err(format!(
                    "XDG_SESSION_ID {} is not a graphical user session",
                    session.0
                ));
            }
            return Ok((session.0.clone(), session.4.to_string(), active));
        }
        return Err(format!(
            "XDG_SESSION_ID {env_id} is not a live login1 session"
        ));
    }
    let mut inactive: Option<&Login1SessionRow> = None;
    for session in &sessions {
        if session.1 != uid || !actions::valid_session_id(&session.0) {
            continue;
        }
        let (graphical, active) = match inspect_login1_session(conn, &session.4.to_string()).await {
            Ok(result) => result,
            Err(_) => continue,
        };
        if !graphical {
            continue;
        }
        if active {
            return Ok((session.0.clone(), session.4.to_string(), true));
        }
        if inactive.is_none() {
            inactive = Some(session);
        }
    }
    if let Some(session) = inactive {
        return Ok((session.0.clone(), session.4.to_string(), false));
    }
    Err(format!("no login1 graphical session for uid {uid}"))
}

/// The `Active` bit of a session PropertiesChanged signal, when present.
pub fn session_active_change(
    signal_name: &str,
    signal_path: &str,
    iface: &str,
    changed: &HashMap<String, OwnedValue>,
    session_path: &str,
) -> Option<bool> {
    if signal_name != "PropertiesChanged"
        || signal_path != session_path
        || iface != LOGIN1_SESSION_INTERFACE
    {
        return None;
    }
    let value = changed.get("Active")?;
    value.downcast_ref::<bool>().ok()
}

pub fn login1_owner_changed(name: &str, old_owner: &str, new_owner: &str) -> bool {
    name == LOGIN1_BUS && old_owner != new_owner
}

/// One login1 signal, normalized for the signal loop. Production
/// forwarding tasks translate D-Bus messages into these; tests inject
/// them directly (Go injects raw `*dbus.Signal` values).
#[derive(Debug, Clone, PartialEq)]
pub enum SleepSignal {
    PrepareForSleep(bool),
    SessionRemoved(String),
    SessionActive(bool),
    OwnerChanged,
    StreamEnded,
}

/// Serializes retries with PrepareForSleep edges: an acquire can never
/// overtake a later true edge and reintroduce a delay FD the same edge
/// just released.
pub async fn run_sleep_signals(
    cycle: Arc<SleepCycle>,
    mut sigs: mpsc::Receiver<SleepSignal>,
    mut quit: watch::Receiver<bool>,
    initial_protected: bool,
    retry_after: Duration,
) -> Result<(), SleepGuardError> {
    let mut retry_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
    let schedule = |slot: &mut Option<std::pin::Pin<Box<tokio::time::Sleep>>>| {
        if slot.is_none() {
            *slot = Some(Box::pin(tokio::time::sleep(retry_after)));
        }
    };
    if !initial_protected {
        schedule(&mut retry_sleep);
    }
    loop {
        if *quit.borrow() {
            return Ok(());
        }
        if let Some(disconnected) = cycle.disconnected.as_ref() {
            if *disconnected.borrow() {
                return Err(SleepGuardError::SignalLost);
            }
        }
        tokio::select! {
            changed = quit.changed() => {
                if changed.is_err() || *quit.borrow() {
                    return Ok(());
                }
            }
            _ = cycle.retry_protect.notified() => {
                schedule(&mut retry_sleep);
            }
            _ = async {
                match retry_sleep.as_mut() {
                    Some(sleep) => sleep.await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if !cycle.protect() {
                    retry_sleep = Some(Box::pin(tokio::time::sleep(retry_after)));
                    continue;
                }
                (cycle.logf)("redku-shell: sleep protection restored");
                if let Some(kick) = cycle.guard_kick.as_ref() {
                    kick();
                }
                retry_sleep = None;
            }
            sig = sigs.recv() => {
                let Some(sig) = sig else {
                    return Err(SleepGuardError::SignalLost);
                };
                match sig {
                    SleepSignal::StreamEnded => return Err(SleepGuardError::SignalLost),
                    SleepSignal::OwnerChanged => {
                        cycle.delay.release();
                        cycle.block.release();
                        return Err(SleepGuardError::OwnerRestart);
                    }
                    SleepSignal::SessionRemoved(id) => {
                        if id == cycle.session_id {
                            return Err(SleepGuardError::SessionRemoved);
                        }
                    }
                    SleepSignal::SessionActive(active) => {
                        cycle.set_session_active(active);
                        if cycle.protect() {
                            retry_sleep = None;
                            if active {
                                if let Some(kick) = cycle.guard_kick.as_ref() {
                                    kick();
                                }
                            }
                        } else {
                            schedule(&mut retry_sleep);
                        }
                    }
                    SleepSignal::PrepareForSleep(true) => {
                        retry_sleep = None;
                        cycle.handle(true);
                    }
                    SleepSignal::PrepareForSleep(false) => {
                        if cycle.handle(false) {
                            retry_sleep = None;
                        } else {
                            schedule(&mut retry_sleep);
                        }
                    }
                }
            }
        }
    }
}

pub struct ConnectedSleepGuard {
    pub cycle: Arc<SleepCycle>,
    rx: Option<mpsc::Receiver<SleepSignal>>,
    async_conn: zbus::Connection,
}

impl ConnectedSleepGuard {
    pub fn release(&self) {
        self.cycle.stop_wake();
        self.cycle.delay.release();
        self.cycle.block.release();
        // Dropping our connection clone closes the signal streams; the
        // bus connection itself is shared with the daemon's other users.
        let _ = &self.async_conn;
    }

    fn take_rx(&mut self) -> Option<mpsc::Receiver<SleepSignal>> {
        self.rx.take()
    }
}

/// Creates the blocking system-bus connection on a plain OS thread.
/// zbus blocking drives its own runtime, which cannot start inside a
/// tokio worker — and the sleep-guard supervisor is a tokio task.
fn blocking_system_connection() -> Result<zbus::blocking::Connection, String> {
    std::thread::spawn(zbus::blocking::Connection::system)
        .join()
        .map_err(|_| "system bus connection thread panicked".to_string())?
        .map_err(|err| format!("connect to the system bus: {err}"))
}

/// One system-bus connection pair shared by every guard attempt: the
/// login1 wake signals are subscribed once at dial time, so a backoff
/// wait wakes the moment logind is back instead of at the next retry,
/// and a failed attempt does not churn connections. Dropped (and
/// redialed) when the guard reports the bus itself lost.
pub struct SleepBus {
    conn: zbus::Connection,
    blocking_conn: zbus::blocking::Connection,
    wake: std::sync::Arc<tokio::sync::Notify>,
    _wake_task: tokio::task::AbortHandle,
}

impl SleepBus {
    pub async fn dial() -> Result<SleepBus, String> {
        let conn = zbus::Connection::system()
            .await
            .map_err(|err| format!("connect to the system bus: {err}"))?;
        let blocking_conn = blocking_system_connection()?;
        let wake = std::sync::Arc::new(tokio::sync::Notify::new());
        let _wake_task = spawn_reconnect_wake_forwarder(&conn, wake.clone());
        Ok(SleepBus {
            conn,
            blocking_conn,
            wake,
            _wake_task,
        })
    }

    fn wake(&self) -> std::sync::Arc<tokio::sync::Notify> {
        self.wake.clone()
    }
}

/// Subscribes the login1-back signals on the shared connection and
/// notifies on each. Runs until the bus is dropped.
fn spawn_reconnect_wake_forwarder(
    conn: &zbus::Connection,
    wake: std::sync::Arc<tokio::sync::Notify>,
) -> tokio::task::AbortHandle {
    use zbus::export::futures_core::stream::Stream as _;
    let conn = conn.clone();
    tokio::spawn(async move {
        let manager = zbus::Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE).await;
        let dbus_proxy =
            zbus::Proxy::new(&conn, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")
                .await;
        let mut sleep_stream = match manager.as_ref() {
            Ok(proxy) => proxy
                .receive_signal("PrepareForSleep")
                .await
                .ok()
                .map(Box::pin),
            Err(_) => None,
        };
        let mut new_stream = match manager.as_ref() {
            Ok(proxy) => proxy
                .receive_signal("SessionNew")
                .await
                .ok()
                .map(Box::pin),
            Err(_) => None,
        };
        let mut removed_stream = match manager.as_ref() {
            Ok(proxy) => proxy
                .receive_signal("SessionRemoved")
                .await
                .ok()
                .map(Box::pin),
            Err(_) => None,
        };
        let mut owner_stream = match dbus_proxy.as_ref() {
            Ok(proxy) => proxy
                .receive_signal("NameOwnerChanged")
                .await
                .ok()
                .map(Box::pin),
            Err(_) => None,
        };
        loop {
            tokio::select! {
                msg = async { match sleep_stream.as_mut() { Some(s) => std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await, None => std::future::pending().await } } => {
                    let Some(_) = msg else { sleep_stream = None; continue };
                    wake.notify_waiters();
                }
                msg = async { match new_stream.as_mut() { Some(s) => std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await, None => std::future::pending().await } } => {
                    let Some(_) = msg else { new_stream = None; continue };
                    wake.notify_waiters();
                }
                msg = async { match removed_stream.as_mut() { Some(s) => std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await, None => std::future::pending().await } } => {
                    let Some(_) = msg else { removed_stream = None; continue };
                    wake.notify_waiters();
                }
                msg = async { match owner_stream.as_mut() { Some(s) => std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await, None => std::future::pending().await } } => {
                    let Some(msg) = msg else { owner_stream = None; continue };
                    if let Ok((name, old, new)) = msg.body().deserialize::<(String, String, String)>() {
                        if login1_owner_changed(&name, &old, &new) {
                            wake.notify_waiters();
                        }
                    }
                }
            }
        }
    })
    .abort_handle()
}

/// Connects one protected login1 guard on the shared bus: validates
/// the graphical session, installs signal forwarding, and builds the
/// cycle on a blocking connection for the inhibitor/check closures.
pub async fn connect_sleep_guard(
    daemon: &Daemon,
    bus: &SleepBus,
) -> Result<ConnectedSleepGuard, String> {
    let conn = bus.conn.clone();
    let blocking_conn = bus.blocking_conn.clone();

    let (session_id, session_path, session_active) = own_graphical_login1_session(&conn)
        .await
        .map_err(|err| format!("identify this graphical session: {err}"))?;
    let current = std::env::var("XDG_SESSION_ID").unwrap_or_default();
    if current.is_empty() {
        std::env::set_var("XDG_SESSION_ID", &session_id);
    } else if current != session_id {
        return Err(format!(
            "selected graphical session {session_id} does not match XDG_SESSION_ID {current}"
        ));
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
    spawn_signal_forwarders(&conn, &session_path, &session_id, tx);

    let weak = daemon.arc().map(|arc| Arc::downgrade(&arc));
    let weak_for = |weak: &Option<Weak<Daemon>>| weak.clone();
    let block_conn = blocking_conn.clone();
    let block: Arc<dyn SleepInhibitor> = Arc::new(Login1Inhibitor::new(
        block_conn,
        "block",
        "redku-shell",
        "route suspend through a compositor-secure session lock",
    ));
    let delay_conn = blocking_conn.clone();
    let delay: Arc<dyn SleepDelay> = Arc::new(Login1SleepDelay {
        inner: Login1Inhibitor::new(
            delay_conn,
            "delay",
            "redku-shell",
            "finish securing the session lock before suspend",
        ),
        max_delay: Mutex::new(Duration::ZERO),
    });

    let check_conn = blocking_conn.clone();
    let check_path = session_path.clone();
    let active_check: CheckFn = Arc::new(move || {
        call_with_timeout(LOGIN1_CALL_WAIT, {
            let conn = check_conn.clone();
            let path = check_path.clone();
            move || {
                let proxy = zbus::blocking::Proxy::new(
                    &conn,
                    LOGIN1_BUS,
                    path.as_str(),
                    LOGIN1_SESSION_INTERFACE,
                )
                .map_err(|err| err.to_string())?;
                proxy
                    .get_property::<bool>("Active")
                    .map_err(|err| err.to_string())
            }
        })
    });
    let sleep_conn = blocking_conn.clone();
    let sleeping_check: CheckFn = Arc::new(move || {
        call_with_timeout(LOGIN1_CALL_WAIT, {
            let conn = sleep_conn.clone();
            move || {
                let proxy =
                    zbus::blocking::Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
                        .map_err(|err| err.to_string())?;
                proxy
                    .get_property::<bool>("PreparingForSleep")
                    .map_err(|err| err.to_string())
            }
        })
    });
    let suspend_conn = blocking_conn.clone();
    let suspend: Arc<dyn Fn() -> Result<(), String> + Send + Sync> = Arc::new(move || {
        call_with_timeout(LOGIN1_CALL_WAIT, {
            let conn = suspend_conn.clone();
            move || {
                let proxy =
                    zbus::blocking::Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
                        .map_err(|err| err.to_string())?;
                proxy
                    .call_method("Suspend", &false)
                    .map_err(|err| err.to_string())?;
                Ok(())
            }
        })
    });
    let cleared_conn = blocking_conn.clone();
    let block_cleared: CheckFn = Arc::new(move || {
        call_with_timeout(LOGIN1_CALL_WAIT, {
            let conn = cleared_conn.clone();
            move || {
                let proxy =
                    zbus::blocking::Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
                        .map_err(|err| err.to_string())?;
                let message = proxy
                    .call_method("ListInhibitors", &())
                    .map_err(|err| err.to_string())?;
                let rows: Vec<Login1InhibitorRow> = message
                    .body()
                    .deserialize()
                    .map_err(|err| err.to_string())?;
                let pid = std::process::id();
                for row in &rows {
                    if row.0 == "sleep" && row.3 == "block" && row.5 == pid {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        })
    });

    let weak_lock = weak_for(&weak);
    let lock_confirmed: UnitFn = Arc::new(move || {
        if let Some(daemon) = weak_lock.as_ref().and_then(|w| w.upgrade()) {
            daemon.confirm_lock_recovery();
        }
    });
    let weak_unlock = weak_for(&weak);
    let unlock_prepared: UnitFn = Arc::new(move || {
        if let Some(daemon) = weak_unlock.as_ref().and_then(|w| w.upgrade()) {
            daemon.stop_lock_recovery();
        }
    });
    let weak_wake = weak_for(&weak);
    let wake: WakeFn = Arc::new(move |cancelled: Arc<AtomicBool>| {
        if let Some(daemon) = weak_wake.as_ref().and_then(|w| w.upgrade()) {
            let dir = super::idle_output_state_dir();
            hold_awake(
                &daemon,
                &|| cancelled.load(Ordering::SeqCst),
                &WakeConfig::default(),
                &dir,
            );
        }
    });
    let weak_kick = weak_for(&weak);
    let guard_kick: UnitFn = Arc::new(move || {
        if let Some(daemon) = weak_kick.as_ref().and_then(|w| w.upgrade()) {
            daemon.kick_qylock_guard_watcher();
        }
    });
    let weak_resume = weak_for(&weak);
    let resume_kick: UnitFn = Arc::new(move || {
        if let Some(daemon) = weak_resume.as_ref().and_then(|w| w.upgrade()) {
            daemon.kick_sun_mode();
        }
        // The automatic weather place may be stale after travel/sleep.
        crate::media::weather::weather_network_changed();
    });

    let mut cycle = SleepCycle::new(block, delay);
    cycle.lock = Arc::new(actions::ensure_session_locked);
    cycle.lock_confirmed = Some(lock_confirmed);
    cycle.unlock_prepared = Some(unlock_prepared);
    cycle.wake = Some(wake);
    cycle.lighting = Some(Arc::new(|cancelled: Arc<AtomicBool>| {
        apply_wake_lighting(&|| cancelled.load(Ordering::SeqCst));
    }));
    cycle.guard_kick = Some(guard_kick);
    cycle.resume_kick = Some(resume_kick);
    cycle.suspend = Some(suspend);
    cycle.active_check = Some(active_check);
    cycle.sleeping_check = Some(sleeping_check);
    cycle.block_cleared = Some(block_cleared);
    cycle.suspend_offset = Some(Arc::new(system_suspend_offset_nanos));
    cycle.session_id = session_id;
    cycle.session_path = session_path;
    let cycle = Arc::new(cycle);
    cycle.set_session_active(session_active);
    cycle.mark_wake_offset();
    Ok(ConnectedSleepGuard {
        cycle,
        rx: Some(rx),
        async_conn: conn,
    })
}

fn spawn_signal_forwarders(
    conn: &zbus::Connection,
    session_path: &str,
    session_id: &str,
    tx: mpsc::Sender<SleepSignal>,
) {
    use zbus::export::futures_core::stream::Stream as _;
    // PrepareForSleep + SessionRemoved on the manager.
    {
        let conn = conn.clone();
        let tx = tx.clone();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            let proxy =
                match zbus::Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE).await {
                    Ok(proxy) => proxy,
                    Err(_) => return,
                };
            let mut sleep_stream = match proxy.receive_signal("PrepareForSleep").await {
                Ok(stream) => Box::pin(stream),
                Err(_) => return,
            };
            let mut removed_stream = match proxy.receive_signal("SessionRemoved").await {
                Ok(stream) => Box::pin(stream),
                Err(_) => return,
            };
            loop {
                tokio::select! {
                    msg = std::future::poll_fn(|cx| sleep_stream.as_mut().poll_next(cx)) => {
                        let Some(msg) = msg else {
                            let _ = tx.send(SleepSignal::StreamEnded).await;
                            return;
                        };
                        if let Ok((sleeping,)) = msg.body().deserialize::<(bool,)>() {
                            if tx.send(SleepSignal::PrepareForSleep(sleeping)).await.is_err() {
                                return;
                            }
                        }
                    }
                    msg = std::future::poll_fn(|cx| removed_stream.as_mut().poll_next(cx)) => {
                        let Some(msg) = msg else {
                            let _ = tx.send(SleepSignal::StreamEnded).await;
                            return;
                        };
                        if let Ok((id, _path)) = msg.body().deserialize::<(String, zbus::zvariant::OwnedObjectPath)>() {
                            if id == session_id && tx.send(SleepSignal::SessionRemoved(id)).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });
    }
    // Session PropertiesChanged (Active).
    {
        let conn = conn.clone();
        let tx = tx.clone();
        let session_path = session_path.to_string();
        tokio::spawn(async move {
            let proxy = match zbus::Proxy::new(
                &conn,
                LOGIN1_BUS,
                session_path.as_str(),
                PROPERTIES_INTERFACE,
            )
            .await
            {
                Ok(proxy) => proxy,
                Err(_) => return,
            };
            let mut stream = match proxy.receive_signal("PropertiesChanged").await {
                Ok(stream) => Box::pin(stream),
                Err(_) => return,
            };
            loop {
                let Some(msg) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
                else {
                    let _ = tx.send(SleepSignal::StreamEnded).await;
                    return;
                };
                let parsed: Result<(String, HashMap<String, OwnedValue>, Vec<String>), _> =
                    msg.body().deserialize();
                if let Ok((iface, changed, _invalidated)) = parsed {
                    if let Some(active) = session_active_change(
                        "PropertiesChanged",
                        &session_path,
                        &iface,
                        &changed,
                        &session_path,
                    ) {
                        if tx.send(SleepSignal::SessionActive(active)).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    // login1 owner changes on the bus daemon.
    {
        let conn = conn.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let proxy = match zbus::Proxy::new(
                &conn,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
            )
            .await
            {
                Ok(proxy) => proxy,
                Err(_) => return,
            };
            let mut stream = match proxy.receive_signal("NameOwnerChanged").await {
                Ok(stream) => Box::pin(stream),
                Err(_) => return,
            };
            loop {
                let Some(msg) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
                else {
                    let _ = tx.send(SleepSignal::StreamEnded).await;
                    return;
                };
                if let Ok((name, old, new)) = msg.body().deserialize::<(String, String, String)>() {
                    if login1_owner_changed(&name, &old, &new)
                        && tx.send(SleepSignal::OwnerChanged).await.is_err()
                    {
                        return;
                    }
                }
            }
        });
    }
}

/// Keeps one protected login1 connection published to IPC. A broken
/// signal stream reconnects in-process so the shell's crash budget is
/// never consumed and an old hard block overlaps its replacement.
/// Waits out one backoff step, waking early when login1 signals it is
/// back (a new session, a sleep boundary, its owner returning) or when
/// the daemon quits.
async fn wait_sleep_reconnect(
    bus: Option<&SleepBus>,
    wait: Duration,
    daemon: &Daemon,
) -> ReconnectWake {
    let mut quit_rx = daemon.quit_receiver();
    let wake = async {
        match bus {
            Some(bus) => bus.wake().notified().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::time::sleep(wait) => ReconnectWake::Due,
        _ = wake => ReconnectWake::Signalled,
        changed = quit_rx.changed() => {
            if changed.is_err() || *quit_rx.borrow() {
                ReconnectWake::Quit
            } else {
                ReconnectWake::Due
            }
        }
    }
}

pub async fn supervise_sleep_wake(daemon: Arc<Daemon>) {
    let mut stale: Option<ConnectedSleepGuard> = None;
    let mut bus: Option<SleepBus> = None;
    let mut backoff = SleepReconnectBackoff::new(Instant::now());
    let mut last_failure: Option<(String, Instant)> = None;
    loop {
        if daemon.is_quit() {
            daemon.set_sleep_cycle(None);
            if let Some(guard) = stale.take() {
                guard.release();
            }
            return;
        }
        if bus.is_none() {
            match SleepBus::dial().await {
                Ok(dialed) => bus = Some(dialed),
                Err(err) => {
                    let now = Instant::now();
                    let changed = last_failure
                        .as_ref()
                        .map(|(text, at)| text != &err || at.elapsed() >= SLEEP_RECONNECT_LOG_EVERY)
                        .unwrap_or(true);
                    if changed {
                        eprintln!("redku-shell: sleep guard reconnect pending: {err}");
                        last_failure = Some((err, now));
                    }
                    match wait_sleep_reconnect(bus.as_ref(), backoff.next(now), &daemon).await {
                        ReconnectWake::Quit => {
                            daemon.set_sleep_cycle(None);
                            if let Some(guard) = stale.take() {
                                guard.release();
                            }
                            return;
                        }
                        ReconnectWake::Signalled => backoff.restart(Instant::now()),
                        ReconnectWake::Due => {}
                    }
                    continue;
                }
            }
        }
        let bus_ref = bus.as_ref().expect("dialed above");
        let attempt: Result<ConnectedSleepGuard, String> = async {
            let guard = connect_sleep_guard(&daemon, bus_ref).await?;
            let cycle = guard.cycle.clone();
            // Refresh the session phase, then take protection before
            // publishing, replaying a missed wake when the replaced
            // guard saw one.
            let active = match cycle.active_check.as_ref() {
                Some(check) => {
                    check().map_err(|err| format!("refresh graphical session activity: {err}"))?
                }
                None => cycle.session_active(),
            };
            cycle.set_session_active(active);
            if !cycle.protect() {
                return Err("acquire live login1 sleep protection".to_string());
            }
            let sleeping = match cycle.sleeping_check.as_ref() {
                Some(check) => {
                    check().map_err(|err| format!("refresh login1 sleep phase: {err}"))?
                }
                None => false,
            };
            if sleeping {
                if !cycle.handle(true) {
                    return Err("restore protection for in-progress sleep".to_string());
                }
            } else if let Some(old) = stale.as_ref() {
                if (old.cycle.sleep_in_progress() || old.cycle.suspend_since_last_wake())
                    && !cycle.handle(false)
                {
                    return Err("replay wake recovery after lost login1 signal".to_string());
                }
            }
            Ok(guard)
        }
        .await;

        let mut guard = match attempt {
            Ok(guard) => {
                backoff.restart(Instant::now());
                last_failure = None;
                guard
            }
            Err(err) => {
                let now = Instant::now();
                let changed = last_failure
                    .as_ref()
                    .map(|(text, at)| text != &err || at.elapsed() >= SLEEP_RECONNECT_LOG_EVERY)
                    .unwrap_or(true);
                if changed {
                    eprintln!("redku-shell: sleep guard reconnect pending: {err}");
                    last_failure = Some((err, now));
                }
                match wait_sleep_reconnect(bus.as_ref(), backoff.next(now), &daemon).await {
                    ReconnectWake::Quit => {
                        daemon.set_sleep_cycle(None);
                        if let Some(stale_guard) = stale.take() {
                            stale_guard.release();
                        }
                        return;
                    }
                    ReconnectWake::Signalled => backoff.restart(Instant::now()),
                    ReconnectWake::Due => {}
                }
                continue;
            }
        };

        daemon.set_sleep_cycle(Some(guard.cycle.clone()));
        if let Some(old) = stale.take() {
            old.release();
        }
        let rx = guard.take_rx().expect("signal receiver");
        let outcome = run_sleep_signals(
            guard.cycle.clone(),
            rx,
            daemon.quit_receiver(),
            true,
            SLEEP_GUARD_RETRY,
        )
        .await;
        daemon.set_sleep_cycle(None);
        match outcome {
            Ok(()) => {
                guard.release();
                return;
            }
            Err(SleepGuardError::SessionRemoved) => {
                guard.release();
                return;
            }
            Err(SleepGuardError::Quit) => {
                guard.release();
                return;
            }
            Err(SleepGuardError::OwnerRestart) => {
                eprintln!("redku-shell: sleep guard reconnecting: {outcome:?}");
                // The old FDs died with logind; its phase and clock
                // baseline still identify a missed resume on the
                // replacement. The shared bus died with it: redial.
                backoff.restart(Instant::now());
                bus = None;
                stale = Some(guard);
            }
            Err(SleepGuardError::SignalLost) => {
                eprintln!("redku-shell: sleep guard reconnecting: {outcome:?}");
                // A lost signal stream does not invalidate the inhibitor
                // FDs: keep the old hard block until its replacement is
                // fully protected. The stream loss marks the bus too.
                backoff.restart(Instant::now());
                bus = None;
                stale = Some(guard);
            }
        }
    }
}

/// Starts the sleep-guard supervisor and the unlock-guard watcher.
pub fn start_sleep_wake(daemon: &Daemon) {
    if let Some(arc) = daemon.arc() {
        let supervisor = arc.clone();
        tokio::spawn(async move {
            supervise_sleep_wake(supervisor).await;
        });
    }
    spawn_guard_watcher(daemon);
}

// --- wake output hold --------------------------------------------------------

#[derive(Clone, Copy)]
pub struct WakeConfig {
    pub hold: Duration,
    pub step: Duration,
    pub action_wait: Duration,
}

impl Default for WakeConfig {
    fn default() -> WakeConfig {
        WakeConfig {
            hold: WAKE_HOLD,
            step: WAKE_STEP,
            action_wait: WAKE_ACTION_WAIT,
        }
    }
}

pub fn output_state_paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("lock"), dir.join("generation"))
}

/// Runs `body` with the generation path under the shared output-state
/// flock (redku-idle's lock and token).
pub fn with_output_state_lock<T, F>(dir: &Path, body: F) -> Result<T, String>
where
    F: FnOnce(&Path) -> Result<T, String>,
{
    let (lock_path, generation_path) = output_state_paths(dir);
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|err| err.to_string())?
    };
    actions::flock_exclusive(&file)?;
    let result = body(&generation_path);
    actions::flock_unlock(&file);
    result
}

pub fn read_output_generation(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).trim().to_string(),
        Err(_) => String::new(),
    }
}

/// Re-asserts `output.power on` across the wake window. A newer
/// idle-off generation replaces the token under the same lock; every
/// stale retry is cancelled before it can run. Each provider attempt is
/// bounded by `action_wait` so a hung provider cannot wedge the retries.
pub fn hold_awake(
    daemon: &Daemon,
    cancelled: &dyn Fn() -> bool,
    cfg: &WakeConfig,
    state_dir: &Path,
) {
    let generation =
        match with_output_state_lock(state_dir, |path| Ok(read_output_generation(path))) {
            Ok(generation) => generation,
            Err(err) => {
                eprintln!("redku-shell: open output transition state: {err}");
                return;
            }
        };
    let deadline = Instant::now() + cfg.hold;
    let mut succeeded = false;
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) if !remaining.is_zero() => remaining,
            _ => break,
        };
        let mut superseded = false;
        let attempt: Result<(), String> = with_output_state_lock(state_dir, |path| {
            if read_output_generation(path) != generation {
                superseded = true;
                return Ok(());
            }
            let wait = remaining.min(cfg.action_wait);
            let wmc = daemon.wmc.clone();
            let result = call_with_timeout(wait, move || {
                wmc.act(redku_wm_protocol::ACTION_OUTPUT_POWER, &["on"])
                    .map_err(|err| err.to_string())
            });
            if result.is_ok() {
                succeeded = true;
            }
            result
        });
        if superseded || cancelled() || daemon.is_quit() {
            return;
        }
        if let Err(err) = &attempt {
            eprintln!("redku-shell: wake output power: {err}");
        }
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) if !remaining.is_zero() => remaining,
            _ => break,
        };
        let pause_end = Instant::now() + cfg.step.min(remaining);
        while Instant::now() < pause_end {
            if cancelled() || daemon.is_quit() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5).min(pause_end - Instant::now()));
        }
    }
    if !succeeded {
        return;
    }
    if let Err(err) = with_output_state_lock(state_dir, |path| {
        if read_output_generation(path) == generation {
            match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.to_string()),
            }
        } else {
            Ok(())
        }
    }) {
        eprintln!("redku-shell: finish output transition: {err}");
    }
}

pub fn apply_wake_lighting(cancelled: &dyn Fn() -> bool) {
    if actions::find_on_path("redku-hub").is_none() {
        return;
    }
    let mut child = match std::process::Command::new("redku-hub")
        .args(["lighting", "apply"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return,
    };
    loop {
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() && !cancelled() {
                    eprintln!("redku-shell: restore lighting after wake: exit status {status}");
                }
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return,
        }
    }
}

// --- qylock unlock guard -----------------------------------------------------

pub const SYSTEMD_USER_BUS: &str = "org.freedesktop.systemd1";
pub const SYSTEMD_USER_PATH: &str = "/org/freedesktop/systemd1";
pub const SYSTEMD_USER_IFACE: &str = "org.freedesktop.systemd1.Manager";
pub const SYSTEMD_UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SystemdUserErrorKind {
    None,
    UnitAbsent,
    Unavailable,
    Other,
}

/// Classifies a systemd-user D-Bus error (`error_name` from the bus
/// error; `closed` for a closed connection).
pub fn classify_systemd_user_error(error_name: Option<&str>, closed: bool) -> SystemdUserErrorKind {
    if closed {
        return SystemdUserErrorKind::Unavailable;
    }
    match error_name {
        None => SystemdUserErrorKind::Other,
        Some("org.freedesktop.systemd1.NoSuchUnit") => SystemdUserErrorKind::UnitAbsent,
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.Disconnected"
            | "org.freedesktop.DBus.Error.NoReply",
        ) => SystemdUserErrorKind::Unavailable,
        Some(_) => SystemdUserErrorKind::Other,
    }
}

/// The transient-unit name redku-host knows (`.service` stripped).
pub fn qylock_guard_transient_name(unit: &str) -> String {
    unit.strip_suffix(".service").unwrap_or(unit).to_string()
}

pub fn qylock_guard_host_active(unit: &str) -> bool {
    std::process::Command::new("redku-host")
        .args(["transient", "is-active", &qylock_guard_transient_name(unit)])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn stop_qylock_guard_host(unit: &str) -> Result<(), String> {
    let status = std::process::Command::new("redku-host")
        .args(["transient", "stop", &qylock_guard_transient_name(unit)])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|err| err.to_string())?;
    match status.code() {
        Some(0) | Some(3) | Some(4) => Ok(()),
        Some(code) => Err(format!("exit status {code}")),
        None => Err("exit status signal".to_string()),
    }
}

static SYSTEMD_USER_UNAVAILABLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn dbus_error_name(err: &zbus::Error) -> Option<String> {
    match err {
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        _ => {
            // Stringify as a last resort and look for a known name.
            let text = err.to_string();
            for name in [
                "org.freedesktop.systemd1.NoSuchUnit",
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "org.freedesktop.DBus.Error.NameHasNoOwner",
                "org.freedesktop.DBus.Error.Disconnected",
                "org.freedesktop.DBus.Error.NoReply",
                "org.freedesktop.DBus.Error.AccessDenied",
            ] {
                if text.contains(name) {
                    return Some(name.to_string());
                }
            }
            None
        }
    }
}

fn run_on_runtime<F>(body: F) -> Result<bool, SystemdUserErrorKind>
where
    F: std::future::Future<Output = Result<bool, SystemdUserErrorKind>> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let result = match runtime {
            Ok(runtime) => runtime.block_on(body),
            Err(_) => Err(SystemdUserErrorKind::Unavailable),
        };
        let _ = tx.send(result);
    });
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(result) => result,
        Err(_) => Err(SystemdUserErrorKind::Unavailable),
    }
}

pub fn qylock_guard_unit_active(unit: &str) -> bool {
    if SYSTEMD_USER_UNAVAILABLE.load(Ordering::SeqCst) {
        return qylock_guard_host_active(unit);
    }
    let unit_owned = unit.to_string();
    let result = run_on_runtime(async move {
        let conn = zbus::Connection::session()
            .await
            .map_err(|_| SystemdUserErrorKind::Unavailable)?;
        let manager = zbus::Proxy::new(
            &conn,
            SYSTEMD_USER_BUS,
            SYSTEMD_USER_PATH,
            SYSTEMD_USER_IFACE,
        )
        .await
        .map_err(|_| SystemdUserErrorKind::Other)?;
        let message = manager
            .call_method("GetUnit", &(unit_owned.as_str(),))
            .await
            .map_err(|err| classify_systemd_user_error(dbus_error_name(&err).as_deref(), false))?;
        let path: zbus::zvariant::OwnedObjectPath = message
            .body()
            .deserialize()
            .map_err(|_| SystemdUserErrorKind::Other)?;
        let unit_proxy =
            zbus::Proxy::new(&conn, SYSTEMD_USER_BUS, path.as_str(), SYSTEMD_UNIT_IFACE)
                .await
                .map_err(|_| SystemdUserErrorKind::Other)?;
        let state: String = unit_proxy
            .get_property::<String>("ActiveState")
            .await
            .map_err(|err| classify_systemd_user_error(dbus_error_name(&err).as_deref(), false))?;
        Ok(matches!(
            state.as_str(),
            "active" | "reloading" | "activating"
        ))
    });
    match result {
        Ok(active) => active,
        Err(SystemdUserErrorKind::UnitAbsent) => false,
        Err(SystemdUserErrorKind::Unavailable) => {
            SYSTEMD_USER_UNAVAILABLE.store(true, Ordering::SeqCst);
            qylock_guard_host_active(unit)
        }
        Err(_) => qylock_guard_host_active(unit),
    }
}

pub fn stop_qylock_guard_unit(unit: &str) -> Result<(), String> {
    if SYSTEMD_USER_UNAVAILABLE.load(Ordering::SeqCst) {
        return stop_qylock_guard_host(unit);
    }
    let unit_owned = unit.to_string();
    let result = run_on_runtime(async move {
        let conn = zbus::Connection::session()
            .await
            .map_err(|_| SystemdUserErrorKind::Unavailable)?;
        let manager = zbus::Proxy::new(
            &conn,
            SYSTEMD_USER_BUS,
            SYSTEMD_USER_PATH,
            SYSTEMD_USER_IFACE,
        )
        .await
        .map_err(|_| SystemdUserErrorKind::Other)?;
        manager
            .call_method("StopUnit", &(unit_owned.as_str(), "replace"))
            .await
            .map_err(|err| classify_systemd_user_error(dbus_error_name(&err).as_deref(), false))?;
        Ok(true)
    });
    match result {
        Ok(_) => Ok(()),
        Err(SystemdUserErrorKind::UnitAbsent) => Ok(()),
        Err(SystemdUserErrorKind::Unavailable) => {
            SYSTEMD_USER_UNAVAILABLE.store(true, Ordering::SeqCst);
            stop_qylock_guard_host(unit)
        }
        Err(_) => stop_qylock_guard_host(unit),
    }
}

/// The guard-unit operations the release watcher needs, injectable for
/// tests (Go's package-var seams).
type GuardStopFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;

pub struct GuardOps {
    pub active: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub stop: Arc<GuardStopFn>,
    pub pid: Arc<dyn Fn() -> i32 + Send + Sync>,
}

pub fn production_guard_ops() -> Arc<GuardOps> {
    Arc::new(GuardOps {
        active: Arc::new(qylock_guard_unit_active),
        stop: Arc::new(stop_qylock_guard_unit),
        pid: Arc::new(actions::lock_process_pid),
    })
}

/// One release check: only a ready, session-active daemon releases its
/// own session's guard, and only once no locker process remains.
pub fn guard_release_check(daemon: &Daemon, ops: &GuardOps) {
    let Some(cycle) = daemon.current_sleep_cycle() else {
        return;
    };
    if !cycle.ready() || !cycle.session_active() {
        return;
    }
    let session = actions::lock_session_id();
    if session.is_empty() {
        return;
    }
    let unit = format!("redku-qylock-unlock-guard-{session}.service");
    if (ops.active)(&unit) && (ops.pid)() == 0 {
        if let Err(err) = (ops.stop)(&unit) {
            eprintln!("redku-shell: release qylock unlock sleep guard: {err}");
        }
    }
}

/// The unlock-guard watcher loop. Go polls the guard pid with a pidfd and
/// falls back to a five-minute timer; this port runs the (equivalent,
/// kick-roused) slow-reconciliation loop directly.
pub async fn release_guard_when_ready(daemon: Arc<Daemon>, ops: Arc<GuardOps>, fallback: Duration) {
    let mut quit = daemon.quit_receiver();
    loop {
        if daemon.is_quit() {
            return;
        }
        guard_release_check(&daemon, &ops);
        tokio::select! {
            changed = quit.changed() => {
                if changed.is_err() || *quit.borrow() {
                    return;
                }
            }
            _ = daemon.guard_kick().notified() => {}
            _ = tokio::time::sleep(fallback) => {}
        }
    }
}

pub fn spawn_guard_watcher(daemon: &Daemon) {
    if let Some(arc) = daemon.arc() {
        let ops = production_guard_ops();
        tokio::spawn(async move {
            release_guard_when_ready(arc, ops, QYLOCK_GUARD_FALLBACK).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[tokio::test]
    async fn blocking_system_connection_works_inside_runtime() {
        // Regression: zbus blocking cannot start its runtime on a tokio
        // worker thread (the supervisor task calls this helper). The
        // result may be Err where no system bus exists; panicking is
        // the failure.
        let _ = blocking_system_connection();
    }

    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        crate::settings::test_support::env_lock()
    }

    struct FakeState {
        held: bool,
        attempts: u32,
    }

    struct FakeInhibitor {
        name: String,
        state: Mutex<FakeState>,
        events: Option<mpsc::Sender<String>>,
        fail_for: u32,
        max: Duration,
        wait_gate: Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
    }

    impl FakeInhibitor {
        fn new(name: &str, held: bool, max: Duration) -> FakeInhibitor {
            FakeInhibitor {
                name: name.to_string(),
                state: Mutex::new(FakeState { held, attempts: 0 }),
                events: None,
                fail_for: 0,
                max,
                wait_gate: None,
            }
        }

        fn with_events(mut self, tx: mpsc::Sender<String>) -> FakeInhibitor {
            self.events = Some(tx);
            self
        }

        fn attempt_count(&self) -> u32 {
            self.state.lock().unwrap().attempts
        }

        fn set_held(&self, held: bool) {
            self.state.lock().unwrap().held = held;
        }
    }

    impl SleepInhibitor for FakeInhibitor {
        fn acquire(&self, timeout: Duration) -> Result<(), String> {
            let attempt = {
                let mut state = self.state.lock().unwrap();
                if state.held {
                    return Ok(());
                }
                state.attempts += 1;
                state.attempts
            };
            if let Some(tx) = self.events.as_ref() {
                let _ = tx.send(format!("{}.acquire", self.name));
            }
            if let Some(gate) = self.wait_gate.as_ref() {
                let (lock, cvar) = &**gate;
                let guard = lock.lock().unwrap();
                let (opened, _) = cvar.wait_timeout(guard, timeout).unwrap();
                if !*opened {
                    return Err("timed out waiting for login1".to_string());
                }
            }
            if attempt <= self.fail_for {
                return Err("sleep operation still finishing".to_string());
            }
            self.state.lock().unwrap().held = true;
            Ok(())
        }

        fn release(&self) {
            let was_held = {
                let mut state = self.state.lock().unwrap();
                let was = state.held;
                state.held = false;
                was
            };
            if was_held {
                if let Some(tx) = self.events.as_ref() {
                    let _ = tx.send(format!("{}.release", self.name));
                }
            }
        }

        fn held(&self) -> bool {
            self.state.lock().unwrap().held
        }
    }

    impl SleepDelay for FakeInhibitor {
        fn limit(&self) -> Duration {
            self.max
        }
    }

    fn cycle_with(block: FakeInhibitor, delay: FakeInhibitor) -> SleepCycle {
        let block_dyn: Arc<dyn SleepInhibitor> = Arc::new(block);
        let delay_dyn: Arc<dyn SleepDelay> = Arc::new(delay);
        let mut cycle = SleepCycle::new(block_dyn, delay_dyn);
        cycle.logf = Arc::new(|_| {});
        cycle
    }

    fn next_event(rx: &mpsc::Receiver<String>) -> String {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("expected event")
    }

    #[test]
    fn graphical_login1_user_session_cases() {
        // Mirrors sleepwake_test.go's TestGraphicalLogin1UserSessionExcludesNonUserSurfaces.
        let cases: &[(&str, &str, bool)] = &[
            ("wayland", "user", true),
            ("x11", "user-early", false),
            ("tty", "user", false),
            ("wayland", "greeter", false),
            ("wayland", "lock-screen", false),
            ("wayland", "background", false),
        ];
        for (ty, class, want) in cases {
            assert_eq!(
                graphical_login1_user_session(ty, class),
                *want,
                "{ty} {class}"
            );
        }
    }

    #[test]
    fn lock_budget_cases() {
        let cases: &[(u64, u64)] = &[(0, 3), (2, 1), (5, 4), (15, 12), (60, 12)];
        for (limit, want) in cases {
            assert_eq!(
                lock_budget(Duration::from_secs(*limit)),
                Duration::from_secs(*want),
                "limit {limit}"
            );
        }
    }

    #[test]
    fn suspend_offset_detects_missed_wake_and_resets() {
        let offset = Arc::new(Mutex::new(3_000_000_000i64));
        let offset2 = offset.clone();
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", false, Duration::ZERO),
            FakeInhibitor::new("delay", false, Duration::ZERO),
        );
        cycle.suspend_offset = Some(Arc::new(move || *offset2.lock().unwrap()));
        cycle.mark_wake_offset();
        assert!(!cycle.suspend_since_last_wake());
        *offset.lock().unwrap() += 1_000_000_000;
        assert!(cycle.suspend_since_last_wake());
        cycle.mark_wake_offset();
        assert!(!cycle.suspend_since_last_wake());
    }

    #[test]
    fn sleep_edge_releases_delay_only_after_secure_lock() {
        let (tx, rx) = mpsc::channel::<String>();
        let delay =
            FakeInhibitor::new("delay", true, Duration::from_secs(15)).with_events(tx.clone());
        let mut cycle = cycle_with(FakeInhibitor::new("block", true, Duration::ZERO), delay);
        let base = Instant::now();
        cycle.now = Arc::new(move || base);
        let deadline_seen: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let seen2 = deadline_seen.clone();
        let tx2 = tx.clone();
        cycle.lock = Arc::new(move |deadline: Instant| {
            *seen2.lock().unwrap() = Some(deadline);
            let _ = tx2.send("lock".to_string());
            Ok(())
        });
        cycle.wake = Some(Arc::new(|_| {}));
        cycle.lighting = Some(Arc::new(|_| {}));
        assert!(cycle.handle(true), "secure sleep edge was rejected");
        assert_eq!(next_event(&rx), "lock");
        assert_eq!(next_event(&rx), "delay.release");
        assert_eq!(
            *deadline_seen.lock().unwrap(),
            Some(base + Duration::from_secs(12))
        );
        assert!(!cycle.delay.held());
    }

    #[test]
    fn sleep_edge_retains_delay_when_lock_not_secure() {
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        let logged = Arc::new(Mutex::new(false));
        let logged2 = logged.clone();
        cycle.logf = Arc::new(move |_| {
            *logged2.lock().unwrap() = true;
        });
        cycle.lock = Arc::new(|_| Err("not secure".to_string()));
        cycle.wake = Some(Arc::new(|_| {}));
        cycle.lighting = Some(Arc::new(|_| {}));
        assert!(!cycle.handle(true));
        assert!(cycle.delay.held());
        assert!(*logged.lock().unwrap());
    }

    #[test]
    fn suspend_transaction_rejects_lock_failure() {
        let (tx, rx) = mpsc::channel::<String>();
        let block = FakeInhibitor::new("block", true, Duration::ZERO).with_events(tx.clone());
        let mut cycle = cycle_with(
            block,
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        let tx2 = tx.clone();
        cycle.lock = Arc::new(move |_| {
            let _ = tx2.send("lock".to_string());
            Err("qylock crashed".to_string())
        });
        let tx3 = tx.clone();
        cycle.suspend = Some(Arc::new(move || {
            let _ = tx3.send("suspend".to_string());
            Ok(())
        }));
        assert!(cycle.request_suspend().is_err());
        assert_eq!(next_event(&rx), "lock");
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "unexpected event after lock failure"
        );
        assert!(cycle.block.held() && cycle.delay.held());
    }

    #[test]
    fn cancelled_lid_transaction_never_calls_login1() {
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        let gate2 = gate.clone();
        cycle.lock = Arc::new(move |_| {
            let _ = started_tx.send(());
            let (lock, cvar) = &*gate2;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
            Ok(())
        });
        let suspend_calls = Arc::new(Mutex::new(0u32));
        let sc2 = suspend_calls.clone();
        cycle.suspend = Some(Arc::new(move || {
            *sc2.lock().unwrap() += 1;
            Ok(())
        }));
        let cycle = Arc::new(cycle);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let cycle_thread = cycle.clone();
        let handle = std::thread::spawn(move || cycle_thread.request_suspend_context(cancel_rx));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("lock started");
        let _ = cancel_tx.send(true);
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        let result = handle.join().expect("transaction thread");
        assert_eq!(result, Err("context canceled".to_string()));
        assert_eq!(*suspend_calls.lock().unwrap(), 0);
        assert!(cycle.block.held());
    }

    #[test]
    fn suspend_transaction_drops_block_after_secure_lock() {
        let (tx, rx) = mpsc::channel::<String>();
        let block = FakeInhibitor::new("block", true, Duration::ZERO).with_events(tx.clone());
        let mut cycle = cycle_with(
            block,
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        let tx2 = tx.clone();
        cycle.lock = Arc::new(move |_| {
            let _ = tx2.send("lock".to_string());
            Ok(())
        });
        let tx3 = tx.clone();
        cycle.suspend = Some(Arc::new(move || {
            let _ = tx3.send("suspend".to_string());
            Ok(())
        }));
        assert!(cycle.request_suspend().is_ok());
        for want in ["lock", "block.release", "suspend"] {
            assert_eq!(next_event(&rx), want);
        }
        assert!(!cycle.block.held());
    }

    #[test]
    fn suspend_waits_for_login1_to_see_the_release() {
        let (tx, rx) = mpsc::channel::<String>();
        let block = FakeInhibitor::new("block", true, Duration::ZERO).with_events(tx.clone());
        let mut cycle = cycle_with(
            block,
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.block_release_poll = Duration::from_millis(2);
        cycle.lock = Arc::new(|_| Ok(()));
        let seen = Arc::new(Mutex::new(0u32));
        let seen2 = seen.clone();
        let tx2 = tx.clone();
        cycle.block_cleared = Some(Arc::new(move || {
            let mut n = seen2.lock().unwrap();
            *n += 1;
            let _ = tx2.send("check".to_string());
            Ok(*n >= 3)
        }));
        let tx3 = tx.clone();
        cycle.suspend = Some(Arc::new(move || {
            let _ = tx3.send("suspend".to_string());
            Ok(())
        }));
        assert!(cycle.request_suspend().is_ok());
        for want in ["block.release", "check", "check", "check", "suspend"] {
            assert_eq!(next_event(&rx), want);
        }
    }

    #[test]
    fn suspend_aborts_when_release_never_seen() {
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.block_release_wait = Duration::from_millis(60);
        cycle.block_release_poll = Duration::from_millis(5);
        cycle.lock = Arc::new(|_| Ok(()));
        cycle.block_cleared = Some(Arc::new(|| Ok(false)));
        let suspend_calls = Arc::new(Mutex::new(0u32));
        let sc2 = suspend_calls.clone();
        cycle.suspend = Some(Arc::new(move || {
            *sc2.lock().unwrap() += 1;
            Ok(())
        }));
        assert!(cycle.request_suspend().is_err());
        assert_eq!(*suspend_calls.lock().unwrap(), 0);
        assert!(
            cycle.block.held(),
            "the aborted transaction left the sleep block down"
        );
    }

    #[test]
    fn suspend_transaction_restores_block_when_login1_rejects() {
        let (tx, rx) = mpsc::channel::<String>();
        let block = FakeInhibitor::new("block", true, Duration::ZERO).with_events(tx.clone());
        let mut cycle = cycle_with(
            block,
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        let tx2 = tx.clone();
        cycle.lock = Arc::new(move |_| {
            let _ = tx2.send("lock".to_string());
            Ok(())
        });
        cycle.suspend = Some(Arc::new(|| Err("operation inhibited".to_string())));
        assert!(cycle.request_suspend().is_err());
        for want in ["lock", "block.release", "block.acquire"] {
            assert_eq!(next_event(&rx), want);
        }
        assert!(cycle.block.held());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejected_suspend_retries_failed_block_restore() {
        let block = Arc::new(FakeInhibitor {
            name: "block".to_string(),
            state: Mutex::new(FakeState {
                held: true,
                attempts: 0,
            }),
            events: None,
            fail_for: 1,
            max: Duration::ZERO,
            wait_gate: None,
        });
        let block_dyn: Arc<dyn SleepInhibitor> = block.clone();
        let delay_dyn: Arc<dyn SleepDelay> =
            Arc::new(FakeInhibitor::new("delay", true, Duration::from_secs(15)));
        let mut cycle = SleepCycle::new(block_dyn, delay_dyn);
        cycle.logf = Arc::new(|_| {});
        cycle.lock = Arc::new(|_| Ok(()));
        cycle.suspend = Some(Arc::new(|| Err("operation inhibited".to_string())));
        let cycle = Arc::new(cycle);
        let (sig_tx, sig_rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        let (_quit_tx, quit_rx) = watch::channel(false);
        let loop_handle = tokio::spawn(run_sleep_signals(
            cycle.clone(),
            sig_rx,
            quit_rx,
            true,
            Duration::from_millis(5),
        ));
        let cycle_thread = cycle.clone();
        let request = std::thread::spawn(move || cycle_thread.request_suspend());
        assert!(request.join().expect("request thread").is_err());
        let deadline = Instant::now() + Duration::from_millis(500);
        while !cycle.protected() {
            assert!(
                Instant::now() < deadline,
                "sleep block remained down after rejected suspend; attempts={}",
                block.attempt_count()
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            block.attempt_count() >= 2,
            "attempts={}",
            block.attempt_count()
        );
        drop(sig_tx);
        let _ = loop_handle.await;
    }

    #[test]
    fn suspend_request_rejected_between_failed_protection_and_retry() {
        let mut delay = FakeInhibitor::new("delay", false, Duration::from_secs(15));
        delay.fail_for = 1;
        let mut cycle = cycle_with(FakeInhibitor::new("block", false, Duration::ZERO), delay);
        let counters = Arc::new(Mutex::new((0u32, 0u32)));
        let c2 = counters.clone();
        cycle.lock = Arc::new(move |_| {
            c2.lock().unwrap().0 += 1;
            Ok(())
        });
        let c3 = counters.clone();
        cycle.suspend = Some(Arc::new(move || {
            c3.lock().unwrap().1 += 1;
            Ok(())
        }));
        assert!(
            !cycle.protect(),
            "protection unexpectedly succeeded during the injected delay race"
        );
        assert!(cycle.block.held() && !cycle.delay.held());
        assert!(cycle.request_suspend().is_err());
        assert_eq!(*counters.lock().unwrap(), (0, 0));
    }

    #[test]
    fn wake_recovery_starts_before_bounded_acquire_returns() {
        let (tx, rx) = mpsc::channel::<String>();
        let mut block = FakeInhibitor::new("block", false, Duration::ZERO).with_events(tx.clone());
        block.wait_gate = Some(Arc::new((Mutex::new(false), std::sync::Condvar::new())));
        let mut cycle = cycle_with(
            block,
            FakeInhibitor::new("delay", false, Duration::from_secs(15)),
        );
        cycle.login1_call_wait = Duration::from_millis(25);
        cycle.lock = Arc::new(|_| Ok(()));
        let txw = tx.clone();
        cycle.wake = Some(Arc::new(move |_| {
            let _ = txw.send("wake".to_string());
        }));
        let txl = tx.clone();
        cycle.lighting = Some(Arc::new(move |_| {
            let _ = txl.send("lighting".to_string());
        }));
        let start = Instant::now();
        assert!(
            !cycle.handle(false),
            "protection unexpectedly succeeded while login1 was wedged"
        );
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "bounded acquire took {:?}",
            start.elapsed()
        );
        let mut got = std::collections::HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !(got.contains("wake") && got.contains("lighting")) {
            let remaining = deadline - Instant::now();
            let event = rx.recv_timeout(remaining).expect("wake jobs did not start");
            got.insert(event);
        }
    }

    #[test]
    fn new_sleep_edge_cancels_wake_generation() {
        let (wake_started, wake_started_rx) = mpsc::channel::<()>();
        let (wake_cancelled, wake_cancelled_rx) = mpsc::channel::<()>();
        let (light_started, light_started_rx) = mpsc::channel::<()>();
        let (light_cancelled, light_cancelled_rx) = mpsc::channel::<()>();
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.lock = Arc::new(|_| Ok(()));
        cycle.wake = Some(Arc::new(move |cancelled: Arc<AtomicBool>| {
            let _ = wake_started.send(());
            while !cancelled.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = wake_cancelled.send(());
        }));
        cycle.lighting = Some(Arc::new(move |cancelled: Arc<AtomicBool>| {
            let _ = light_started.send(());
            while !cancelled.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = light_cancelled.send(());
        }));
        assert!(cycle.handle(false));
        wake_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("wake started");
        light_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("lighting started");
        assert!(cycle.handle(true));
        wake_cancelled_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("output recovery continued into the next sleep generation");
        light_cancelled_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("lighting continued into the next sleep generation");
    }

    #[tokio::test]
    async fn sleep_signals_retry_protection_after_resume_race() {
        let (events_tx, events_rx) = mpsc::channel::<String>();
        let block =
            FakeInhibitor::new("block", false, Duration::ZERO).with_events(events_tx.clone());
        let block_dyn: Arc<dyn SleepInhibitor> = Arc::new(block);
        let mut delay = FakeInhibitor::new("delay", false, Duration::from_secs(15))
            .with_events(events_tx.clone());
        delay.fail_for = 1;
        let delay_dyn: Arc<dyn SleepDelay> = Arc::new(delay);
        let mut cycle = SleepCycle::new(block_dyn, delay_dyn);
        cycle.logf = Arc::new(|_| {});
        cycle.lock = Arc::new(|_| Ok(()));
        let txw = events_tx.clone();
        cycle.wake = Some(Arc::new(move |_| {
            let _ = txw.send("wake".to_string());
        }));
        let txl = events_tx.clone();
        cycle.lighting = Some(Arc::new(move |_| {
            let _ = txl.send("lighting".to_string());
        }));
        let cycle = Arc::new(cycle);
        let (sig_tx, sig_rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        let (quit_tx, quit_rx) = watch::channel(false);
        let handle = tokio::spawn(run_sleep_signals(
            cycle.clone(),
            sig_rx,
            quit_rx,
            true,
            Duration::from_millis(5),
        ));
        sig_tx
            .send(SleepSignal::PrepareForSleep(false))
            .await
            .unwrap();
        let mut got: HashMap<String, usize> = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let recovered = cycle.delay.held()
                && cycle.protected()
                && got.get("wake").copied().unwrap_or(0) >= 1
                && got.get("lighting").copied().unwrap_or(0) >= 1;
            if recovered {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "resume recovery events = {got:?}"
            );
            match events_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(event) => {
                    *got.entry(event).or_insert(0) += 1;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        }
        let _ = quit_tx.send(true);
        let _ = handle.await;
    }

    #[test]
    fn inactive_session_secures_lock_before_releasing_global_block() {
        let block = FakeInhibitor::new("block", true, Duration::ZERO);
        let delay = FakeInhibitor::new("delay", true, Duration::from_secs(15));
        let block_dyn: Arc<dyn SleepInhibitor> = Arc::new(block);
        let delay_dyn: Arc<dyn SleepDelay> = Arc::new(delay);
        let mut cycle = SleepCycle::new(block_dyn, delay_dyn);
        cycle.logf = Arc::new(|_| {});
        let counters = Arc::new(Mutex::new((0u32, 0u32)));
        let c2 = counters.clone();
        cycle.lock = Arc::new(move |_| {
            c2.lock().unwrap().0 += 1;
            Ok(())
        });
        let c3 = counters.clone();
        cycle.suspend = Some(Arc::new(move || {
            c3.lock().unwrap().1 += 1;
            Ok(())
        }));
        cycle.set_session_active(false);
        assert!(!cycle.ready());
        assert!(cycle.protect());
        assert!(
            !cycle.block.held(),
            "inactive session retained the global sleep block"
        );
        assert!(cycle.delay.held());
        assert!(cycle.request_suspend().is_err());
        assert_eq!(*counters.lock().unwrap(), (1, 0));
    }

    #[test]
    fn inactive_session_retains_global_block_when_lock_fails() {
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.lock = Arc::new(|_| Err("qylock crashed".to_string()));
        cycle.set_session_active(false);
        assert!(!cycle.protect());
        assert!(cycle.block.held());
        assert!(!cycle.ready());
    }

    #[test]
    fn unlock_rejected_during_sleep_or_inactive_session() {
        let mut sleeping_cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::ZERO),
        );
        sleeping_cycle.sleeping_check = Some(Arc::new(|| Ok(true)));
        assert!(sleeping_cycle.prepare_unlock().is_err());

        let block = Arc::new(FakeInhibitor::new("block", false, Duration::ZERO));
        let block_dyn: Arc<dyn SleepInhibitor> = block.clone();
        let delay_dyn: Arc<dyn SleepDelay> =
            Arc::new(FakeInhibitor::new("delay", true, Duration::ZERO));
        let mut inactive_cycle = SleepCycle::new(block_dyn, delay_dyn);
        inactive_cycle.logf = Arc::new(|_| {});
        inactive_cycle.set_session_active(false);
        assert!(inactive_cycle.prepare_unlock().is_err());
        assert_eq!(
            block.attempt_count(),
            0,
            "inactive unlock acquired a global block it could not release"
        );
    }

    #[test]
    fn sleep_and_resume_kick_watchers() {
        let kicks = Arc::new(Mutex::new((0u32, 0u32)));
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.lock = Arc::new(|_| Ok(()));
        cycle.wake = Some(Arc::new(|_| {}));
        cycle.lighting = Some(Arc::new(|_| {}));
        let k2 = kicks.clone();
        cycle.guard_kick = Some(Arc::new(move || {
            k2.lock().unwrap().0 += 1;
        }));
        let k3 = kicks.clone();
        cycle.resume_kick = Some(Arc::new(move || {
            k3.lock().unwrap().1 += 1;
        }));
        cycle.set_session_active(true);
        assert!(cycle.handle(true));
        let after_sleep = kicks.lock().unwrap().0;
        assert!(
            after_sleep > 0,
            "sleep edge did not kick the fallback guard watcher"
        );
        assert_eq!(kicks.lock().unwrap().1, 0);
        assert!(cycle.handle(false));
        assert!(kicks.lock().unwrap().0 > after_sleep);
        assert_eq!(kicks.lock().unwrap().1, 1);
    }

    #[test]
    fn resume_clears_sleep_phase_before_unlock() {
        let _guard = env_guard();
        let dir = std::env::temp_dir().join(format!("redku-resume-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        std::env::set_var("XDG_SESSION_ID", "resume-test");
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.lock = Arc::new(|_| Ok(()));
        cycle.wake = Some(Arc::new(|_| {}));
        cycle.lighting = Some(Arc::new(|_| {}));
        cycle.sleeping_check = Some(Arc::new(|| Ok(false)));
        assert!(cycle.handle(true));
        assert!(cycle.sleep_in_progress());
        assert!(cycle.handle(false));
        assert!(!cycle.sleep_in_progress());
        assert!(
            cycle.prepare_unlock().is_ok(),
            "secure lock could not unlock after resume"
        );
        std::env::remove_var("XDG_SESSION_ID");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inactive_protection_cannot_release_block_across_unlock_invalidation() {
        let _guard = env_guard();
        let dir = std::env::temp_dir().join(format!("redku-race-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        std::env::set_var("XDG_SESSION_ID", "race-test");
        let marker = dir.join("qylock.race-test.locked");
        std::fs::write(&marker, b"generation\n").unwrap();
        let (final_tx, final_rx) = mpsc::channel::<()>();
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let checks = Arc::new(Mutex::new(0u32));
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        let marker2 = marker.clone();
        cycle.lock = Arc::new(move |_| {
            if marker2.exists() {
                Ok(())
            } else {
                Err("unlock generation was invalidated".to_string())
            }
        });
        let checks2 = checks.clone();
        let gate2 = gate.clone();
        cycle.active_check = Some(Arc::new(move || {
            let mut n = checks2.lock().unwrap();
            *n += 1;
            let call = *n;
            drop(n);
            if call == 2 {
                let _ = final_tx.send(());
                let (lock, cvar) = &*gate2;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = cvar.wait(open).unwrap();
                }
            }
            Ok(true)
        }));
        cycle.sleeping_check = Some(Arc::new(|| Ok(false)));
        let cycle = Arc::new(cycle);
        let unlock_cycle = cycle.clone();
        let unlock_handle = std::thread::spawn(move || unlock_cycle.prepare_unlock());
        final_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("final active check");
        cycle.set_session_active(false);
        let protect_cycle = cycle.clone();
        let protect_handle = std::thread::spawn(move || protect_cycle.protect());
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        assert!(unlock_handle.join().expect("unlock thread").is_ok());
        assert!(
            !protect_handle.join().expect("protect thread"),
            "inactive protection accepted the invalidated generation"
        );
        assert!(cycle.block.held());
        assert!(!marker.exists());
        std::env::remove_var("XDG_SESSION_ID");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn login1_owner_loss_invalidates_readiness() {
        let cycle = Arc::new(cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::ZERO),
        ));
        let (tx, rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        tx.send(SleepSignal::OwnerChanged).await.unwrap();
        drop(tx);
        let (_quit_tx, quit_rx) = watch::channel(false);
        let result =
            run_sleep_signals(cycle.clone(), rx, quit_rx, true, Duration::from_secs(1)).await;
        assert_eq!(result, Err(SleepGuardError::OwnerRestart));
        assert!(!cycle.block.held() && !cycle.delay.held() && !cycle.ready());
    }

    #[tokio::test]
    async fn removed_login1_session_stops_sleep_lock_retries() {
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::ZERO),
        );
        cycle.session_id = "old-session".to_string();
        let cycle = Arc::new(cycle);
        let (tx, rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        tx.send(SleepSignal::SessionRemoved("other-session".to_string()))
            .await
            .unwrap();
        tx.send(SleepSignal::SessionRemoved("old-session".to_string()))
            .await
            .unwrap();
        drop(tx);
        let (_quit_tx, quit_rx) = watch::channel(false);
        let result = run_sleep_signals(cycle, rx, quit_rx, true, Duration::from_secs(1)).await;
        assert_eq!(result, Err(SleepGuardError::SessionRemoved));
    }

    #[tokio::test]
    async fn closed_signal_stream_retains_hard_block() {
        let cycle = Arc::new(cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::ZERO),
        ));
        let daemon = Daemon::new_shared();
        daemon.set_sleep_cycle(Some(cycle.clone()));
        let (tx, rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        drop(tx);
        let (_quit_tx, quit_rx) = watch::channel(false);
        let result =
            run_sleep_signals(cycle.clone(), rx, quit_rx, true, Duration::from_secs(1)).await;
        daemon.set_sleep_cycle(None);
        assert_eq!(result, Err(SleepGuardError::SignalLost));
        assert!(daemon.current_sleep_cycle().is_none());
        assert!(cycle.block.held() && cycle.delay.held());
    }

    #[tokio::test]
    async fn connection_loss_retains_hard_block() {
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::ZERO),
        );
        let (_tx, rx) = watch::channel(true);
        cycle.disconnected = Some(rx);
        let cycle = Arc::new(cycle);
        let (_sig_tx, sig_rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        let (_quit_tx, quit_rx) = watch::channel(false);
        let result =
            run_sleep_signals(cycle.clone(), sig_rx, quit_rx, true, Duration::from_secs(1)).await;
        assert_eq!(result, Err(SleepGuardError::SignalLost));
        assert!(cycle.block.held() && cycle.delay.held());
    }

    #[tokio::test]
    async fn session_activation_reacquires_global_block() {
        let mut cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::from_secs(15)),
        );
        cycle.lock = Arc::new(|_| Ok(()));
        cycle.wake = Some(Arc::new(|_| {}));
        cycle.lighting = Some(Arc::new(|_| {}));
        cycle.session_path = "/org/freedesktop/login1/session/test".to_string();
        cycle.set_session_active(false);
        assert!(cycle.protect());
        let cycle = Arc::new(cycle);
        let (sig_tx, sig_rx) = tokio::sync::mpsc::channel::<SleepSignal>(16);
        let (quit_tx, quit_rx) = watch::channel(false);
        let handle = tokio::spawn(run_sleep_signals(
            cycle.clone(),
            sig_rx,
            quit_rx,
            true,
            Duration::from_millis(5),
        ));
        sig_tx.send(SleepSignal::SessionActive(true)).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cycle.protected() {
            assert!(
                Instant::now() < deadline,
                "newly active session did not reacquire the global sleep block"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        sig_tx
            .send(SleepSignal::SessionActive(false))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while cycle.block.held() {
            assert!(
                Instant::now() < deadline,
                "inactive transition retained the global sleep block"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(cycle.delay.held());
        let _ = quit_tx.send(true);
        let _ = handle.await;
    }

    #[test]
    fn classify_systemd_user_error_cases() {
        use SystemdUserErrorKind as Kind;
        let cases: &[(Option<&str>, bool, Kind)] = &[
            (None, false, Kind::Other),
            (
                Some("org.freedesktop.systemd1.NoSuchUnit"),
                false,
                Kind::UnitAbsent,
            ),
            (
                Some("org.freedesktop.DBus.Error.ServiceUnknown"),
                false,
                Kind::Unavailable,
            ),
            (
                Some("org.freedesktop.DBus.Error.NameHasNoOwner"),
                false,
                Kind::Unavailable,
            ),
            (None, true, Kind::Unavailable),
            (
                Some("org.freedesktop.DBus.Error.AccessDenied"),
                false,
                Kind::Other,
            ),
            (Some("org.example.Other"), false, Kind::Other),
        ];
        for (name, closed, want) in cases {
            assert_eq!(classify_systemd_user_error(*name, *closed), *want);
        }
        // Go's plain-error case (no bus name, not closed) is Other; the
        // success case is handled by the caller never classifying Ok.
    }

    #[test]
    fn qylock_guard_transient_name_matches_prepare_script() {
        assert_eq!(
            qylock_guard_transient_name("redku-qylock-unlock-guard-session-c.service"),
            "redku-qylock-unlock-guard-session-c"
        );
    }

    fn guard_daemon(
        _session: &str,
        active: bool,
    ) -> (
        Arc<Daemon>,
        Arc<SleepCycle>,
        Arc<FakeInhibitor>,
        Arc<FakeInhibitor>,
    ) {
        let block = Arc::new(FakeInhibitor::new("block", active, Duration::ZERO));
        let delay = Arc::new(FakeInhibitor::new("delay", active, Duration::ZERO));
        let block_dyn: Arc<dyn SleepInhibitor> = block.clone();
        let delay_dyn: Arc<dyn SleepDelay> = delay.clone();
        let mut cycle = SleepCycle::new(block_dyn, delay_dyn);
        cycle.logf = Arc::new(|_| {});
        cycle.set_session_active(true);
        let cycle = Arc::new(cycle);
        let daemon = Daemon::new_shared();
        daemon.set_sleep_cycle(Some(cycle.clone()));
        (daemon, cycle, block, delay)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn unlock_guard_idle_has_no_process_scan() {
        let _guard = env_guard();
        std::env::set_var("XDG_SESSION_ID", "session-c");
        let (daemon, _cycle, _b, _d) = guard_daemon("session-c", true);
        let (asked_tx, asked_rx) = mpsc::channel::<()>();
        let (scanned_tx, scanned_rx) = mpsc::channel::<()>();
        let ops = Arc::new(GuardOps {
            active: Arc::new(move |_unit: &str| {
                let _ = asked_tx.send(());
                false
            }),
            stop: Arc::new(|_unit: &str| {
                panic!("released a guard that was never there");
            }),
            pid: Arc::new(move || {
                let _ = scanned_tx.send(());
                0
            }),
        });
        let handle = tokio::spawn(release_guard_when_ready(
            daemon.clone(),
            ops,
            Duration::from_secs(60),
        ));
        asked_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("watcher did not inspect the guard at startup");
        assert_eq!(
            scanned_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "idle session scanned processes without an active guard"
        );
        daemon.signal_quit();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        std::env::remove_var("XDG_SESSION_ID");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn unlock_guard_retries_after_cycle_becomes_ready() {
        let _guard = env_guard();
        std::env::set_var("XDG_SESSION_ID", "session-ready");
        let (daemon, cycle, block_fake, delay_fake) = guard_daemon("session-ready", false);
        let (stopped_tx, stopped_rx) = mpsc::channel::<()>();
        let ops = Arc::new(GuardOps {
            active: Arc::new(|_unit: &str| true),
            stop: Arc::new(move |_unit: &str| {
                let _ = stopped_tx.send(());
                Ok(())
            }),
            pid: Arc::new(|| 0),
        });
        let handle = tokio::spawn(release_guard_when_ready(
            daemon.clone(),
            ops,
            Duration::from_millis(20),
        ));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            stopped_rx.recv_timeout(Duration::from_millis(10)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "released the guard before sleep protection was ready"
        );
        let _ = &cycle;
        block_fake.set_held(true);
        delay_fake.set_held(true);
        stopped_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("did not retry guard release after the cycle became ready");
        daemon.signal_quit();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        std::env::remove_var("XDG_SESSION_ID");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn unlock_guard_kick_rouses_idle_watcher() {
        let _guard = env_guard();
        std::env::set_var("XDG_SESSION_ID", "session-kick");
        let (daemon, _cycle, _b, _d) = guard_daemon("session-kick", true);
        let (checks_tx, checks_rx) = mpsc::channel::<()>();
        let ops = Arc::new(GuardOps {
            active: Arc::new(move |_unit: &str| {
                let _ = checks_tx.send(());
                false
            }),
            stop: Arc::new(|_unit: &str| {
                panic!("released a guard that was never there");
            }),
            pid: Arc::new(|| 0),
        });
        let handle = tokio::spawn(release_guard_when_ready(
            daemon.clone(),
            ops,
            Duration::from_secs(60),
        ));
        checks_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("watcher did not inspect the guard at startup");
        daemon.kick_qylock_guard_watcher();
        checks_rx
            .recv_timeout(Duration::from_millis(300))
            .expect("guard kick did not rouse the idle watcher");
        daemon.signal_quit();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        std::env::remove_var("XDG_SESSION_ID");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn unlock_guard_released_only_by_ready_owning_session() {
        let _guard = env_guard();
        std::env::set_var("XDG_SESSION_ID", "session-b");
        let daemon = Daemon::new_shared();
        let cycle = cycle_with(
            FakeInhibitor::new("block", true, Duration::ZERO),
            FakeInhibitor::new("delay", true, Duration::ZERO),
        );
        cycle.set_session_active(false);
        daemon.set_sleep_cycle(Some(Arc::new(cycle)));
        let state = Arc::new(Mutex::new((true, std::process::id() as i32)));
        let (stopped_tx, stopped_rx) = mpsc::channel::<String>();
        let state_a = state.clone();
        let state_s = state.clone();
        let state_p = state.clone();
        let ops = Arc::new(GuardOps {
            active: Arc::new(move |_unit: &str| state_a.lock().unwrap().0),
            stop: Arc::new(move |unit: &str| {
                state_s.lock().unwrap().0 = false;
                let _ = stopped_tx.send(unit.to_string());
                Ok(())
            }),
            pid: Arc::new(move || state_p.lock().unwrap().1),
        });
        let handle = tokio::spawn(release_guard_when_ready(
            daemon.clone(),
            ops,
            Duration::from_millis(20),
        ));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            stopped_rx.recv_timeout(Duration::from_millis(10)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "inactive daemon released another session's fallback guard"
        );
        if let Some(cycle) = daemon.current_sleep_cycle() {
            cycle.set_session_active(true);
        }
        daemon.kick_qylock_guard_watcher();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            stopped_rx.recv_timeout(Duration::from_millis(10)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "active daemon released the guard before qylock exited"
        );
        state.lock().unwrap().1 = 0;
        daemon.kick_qylock_guard_watcher();
        let unit = stopped_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("ready active daemon did not release the fallback guard after qylock exited");
        assert_eq!(unit, "redku-qylock-unlock-guard-session-b.service");
        state.lock().unwrap().0 = true;
        daemon.kick_qylock_guard_watcher();
        stopped_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("unlock fallback watcher stopped after its first guard");
        daemon.signal_quit();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        std::env::remove_var("XDG_SESSION_ID");
    }

    // --- holdAwake (PATH-stub fake providers) ---

    fn install_fake_provider(tag: &str, script: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("redku-wake-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let provider = dir.join("redku-wm-testwm");
        std::fs::write(&provider, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{old_path}", dir.display()));
        (dir, old_path)
    }

    fn restore_path(old_path: &str) {
        std::env::set_var("PATH", old_path);
    }

    fn wake_daemon() -> Arc<Daemon> {
        let mut daemon = Daemon::new();
        daemon.wmc = Arc::new(redku_wm::Client::open_named("testwm"));
        let daemon = Arc::new(daemon);
        Daemon::set_self_ref_from(&daemon);
        daemon
    }

    fn provider_script(log: &Path, supports: &str) -> String {
        format!(
            "#!/usr/bin/env bash\nif [[ \"$1\" == caps ]]; then printf '%s' '{{\"name\":\"testwm\",\"supports\":[{supports}],\"workspaceModel\":\"fixed\",\"foreignApis\":[],\"settingDomains\":[]}}'; exit 0; fi\nprintf '%s\\n' \"$*\" >>\"{}\"\nexit 0\n",
            log.display()
        )
    }

    #[test]
    fn hold_awake_reasserts_output_power() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let log = state_dir.join("acts.log");
        let (_bin, old_path) =
            install_fake_provider("reassert", &provider_script(&log, "\"outputPower\""));
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_millis(250),
            step: Duration::from_millis(50),
            action_wait: Duration::from_millis(750),
        };
        hold_awake(&daemon, &|| false, &cfg, &state_dir);
        restore_path(&old_path);
        let body = std::fs::read_to_string(&log).expect("no act log (guard never fired)");
        let lines: Vec<&str> = body.trim().lines().collect();
        assert!(lines.len() >= 2, "guard asserted {} time(s)", lines.len());
        for line in lines {
            assert_eq!(line, "act output.power on");
        }
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn hold_awake_acts_before_first_step() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-step-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let log = state_dir.join("acts.log");
        let (_bin, old_path) =
            install_fake_provider("step", &provider_script(&log, "\"outputPower\""));
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_secs(5),
            step: Duration::from_secs(5),
            action_wait: Duration::from_millis(750),
        };
        let held = daemon.clone();
        let dir2 = state_dir.clone();
        let handle = std::thread::spawn(move || {
            hold_awake(&held, &|| false, &cfg, &dir2);
        });
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut seen = false;
        while Instant::now() < deadline {
            if log.exists() {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        daemon.signal_quit();
        let _ = handle.join();
        restore_path(&old_path);
        assert!(
            seen,
            "wake guard waited for the retry interval instead of acting immediately"
        );
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn hold_awake_continues_after_transient_error() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-flaky-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let log = state_dir.join("acts.log");
        let count = state_dir.join("count");
        let script = format!(
            "#!/usr/bin/env bash\nif [[ \"$1\" == caps ]]; then printf '%s' '{{\"name\":\"testwm\",\"supports\":[\"outputPower\"],\"workspaceModel\":\"fixed\",\"foreignApis\":[],\"settingDomains\":[]}}'; exit 0; fi\nn=0; [[ -r \"{}\" ]] && n=$(<\"{}\"); n=$((n+1)); printf '%s' \"$n\" > \"{}\"; printf '%s\\n' \"$*\" >> \"{}\"\n(( n > 1 ))\n",
            count.display(),
            count.display(),
            count.display(),
            log.display()
        );
        let (_bin, old_path) = install_fake_provider("flaky", &script);
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_millis(120),
            step: Duration::from_millis(25),
            action_wait: Duration::from_millis(750),
        };
        hold_awake(&daemon, &|| false, &cfg, &state_dir);
        restore_path(&old_path);
        let body = std::fs::read_to_string(&log).expect("act log");
        let calls = body.trim().lines().count();
        assert!(
            calls >= 2,
            "wake guard stopped after the first provider error: {calls} call(s)"
        );
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn hold_awake_times_out_hung_provider_and_retries() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-hung-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let count = state_dir.join("count");
        let script = format!(
            "#!/usr/bin/env bash\nif [[ \"$1\" == caps ]]; then printf '%s' '{{\"name\":\"testwm\",\"supports\":[\"outputPower\"],\"workspaceModel\":\"fixed\",\"foreignApis\":[],\"settingDomains\":[]}}'; exit 0; fi\nn=0; [[ -r \"{0}\" ]] && n=$(<\"{0}\"); n=$((n+1)); tmp=\"{0}.tmp.$$\"; printf '%s' \"$n\" >\"$tmp\"; mv -f \"$tmp\" \"{0}\"\nif (( n == 1 )); then exec sleep 10; fi\nexit 0\n",
            count.display()
        );
        let (_bin, old_path) = install_fake_provider("hung", &script);
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_millis(180),
            step: Duration::from_millis(20),
            action_wait: Duration::from_millis(30),
        };
        let start = Instant::now();
        hold_awake(&daemon, &|| false, &cfg, &state_dir);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "hung provider blocked retries for {:?}",
            start.elapsed()
        );
        restore_path(&old_path);
        let body = std::fs::read_to_string(&count).expect("count file");
        let n: u32 = body.trim().parse().expect("count");
        assert!(
            n >= 2,
            "provider attempts = {n}, want a retry after timeout"
        );
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn hold_awake_stops_without_capability() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-nocap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let log = state_dir.join("acts.log");
        let (_bin, old_path) = install_fake_provider("nocap", &provider_script(&log, ""));
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_millis(150),
            step: Duration::from_millis(50),
            action_wait: Duration::from_millis(750),
        };
        hold_awake(&daemon, &|| false, &cfg, &state_dir);
        restore_path(&old_path);
        assert!(
            !log.exists(),
            "guard fired act calls on a provider without outputPower"
        );
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn hold_awake_honours_quit() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let log = state_dir.join("acts.log");
        let (_bin, old_path) =
            install_fake_provider("quit", &provider_script(&log, "\"outputPower\""));
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_secs(3600),
            step: Duration::from_millis(20),
            action_wait: Duration::from_millis(750),
        };
        let held = daemon.clone();
        let dir2 = state_dir.clone();
        let handle = std::thread::spawn(move || hold_awake(&held, &|| false, &cfg, &dir2));
        std::thread::sleep(Duration::from_millis(120));
        daemon.signal_quit();
        let joined = handle.join();
        restore_path(&old_path);
        assert!(joined.is_ok(), "holdAwake ignored the quit signal");
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn hold_awake_stops_before_overriding_newer_output_off() {
        let _guard = env_guard();
        let state_dir =
            std::env::temp_dir().join(format!("redku-wake-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let log = state_dir.join("acts.log");
        let (_bin, old_path) =
            install_fake_provider("newer", &provider_script(&log, "\"outputPower\""));
        let daemon = wake_daemon();
        let cfg = WakeConfig {
            hold: Duration::from_secs(1),
            step: Duration::from_millis(40),
            action_wait: Duration::from_millis(750),
        };
        let held = daemon.clone();
        let dir2 = state_dir.clone();
        let handle = std::thread::spawn(move || hold_awake(&held, &|| false, &cfg, &dir2));
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if log.exists()
                && std::fs::read_to_string(&log)
                    .map(|b| !b.is_empty())
                    .unwrap_or(false)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "wake retrain never issued its initial output-on"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        with_output_state_lock(&state_dir, |path| {
            std::fs::write(path, b"newer-off\n").map_err(|err| err.to_string())
        })
        .expect("write newer generation");
        let body_at_off = std::fs::read_to_string(&log).unwrap();
        let joined = handle.join();
        restore_path(&old_path);
        assert!(
            joined.is_ok(),
            "wake retrain ignored the newer output-off generation"
        );
        let body_after = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            body_after, body_at_off,
            "wake retrain issued output-on after a newer output-off edge"
        );
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn reconnect_backoff_schedule() {
        // Mirrors Go's sleepReconnectBackoff test: the fast step inside
        // the window, then doubling from the floor to the cap.
        let t0 = Instant::now();
        let mut backoff = SleepReconnectBackoff::new(t0);
        for i in 0..20 {
            assert_eq!(
                backoff.next(t0 + Duration::from_millis(i * 100)),
                SLEEP_RECONNECT_STEP,
                "fast attempt {i}"
            );
        }
        let mut want_ms = 200u64;
        loop {
            let got = backoff.next(t0 + Duration::from_secs(3));
            assert_eq!(
                got,
                Duration::from_millis(want_ms.min(30_000)),
                "{want_ms}ms step"
            );
            if want_ms >= 30_000 {
                break;
            }
            want_ms *= 2;
            if want_ms > 30_000 {
                want_ms = 30_000;
            }
        }
        // Restart returns to the fast step.
        let t1 = t0 + Duration::from_secs(3600);
        backoff.restart(t1);
        assert_eq!(backoff.next(t1), SLEEP_RECONNECT_STEP);
    }
}
