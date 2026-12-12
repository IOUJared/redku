//! The run-state publisher: an in-flight `redku update` publishes its
//! progress to a run-state file the Hub's Updates page watches
//! (`$XDG_RUNTIME_DIR/redku-update.json`), mirroring
//! `ryoku/cli/internal/updater/runstate.go`. Every write is atomic
//! (temp + rename) and best-effort. Only a run that has begun writes the
//! file; narration outside a run prints and nothing more.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::sys;
use crate::updater::pieces::{Piece, PieceView};
use crate::updater::watch::{WatchState, Watchdog};

pub(crate) const ERR_STOPPED: &str = "stopped by request";

const RUN_LOG_CAP: usize = 12;

pub(crate) const STEP_PENDING: &str = "pending";
pub(crate) const STEP_RUNNING: &str = "running";
pub(crate) const STEP_DONE: &str = "ok";
pub(crate) const STEP_FAILED: &str = "failed";
pub(crate) const STEP_SKIPPED: &str = "skipped";

/// One ordered stage of the run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStep {
    pub key: String,
    pub label: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub began: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub took: i64,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

/// A question the run is blocked on. Kind "secret" is the password the
/// Hub collects for sudo; its answer travels over a FIFO (gui.go),
/// never through this file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    pub title: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// The JSON document the GUI reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunState {
    pub phase: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub pid: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ui: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub started: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub beat: i64,
    pub step: String,
    pub label: String,
    pub progress: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<RunStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pieces: Vec<Piece>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pieces_step: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub pieces_typical: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub first_build: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub activity: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchState>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snapshot: String,
    pub snapshots_supported: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snapshot_reason: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptSpec>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The console surface the publisher narrates into. The console slice
/// registers its implementation; until then the publisher's calls are
/// no-ops, exactly as Go's nil `con` behaves through its guards.
pub(crate) trait Console: Send + Sync {
    fn begin(&self, _shown: &[RunStep], _resumed: bool, _started_ms: i64) {}
    fn enter(&self, _key: &str) {}
    fn skip(&self, _key: &str) {}
    fn note(&self, _kind: crate::updater::console::NoteKind, _line: &str) {}
    fn activity(&self, _line: &str) {}
    fn loose(&self, _line: &str) {}
    fn piece_settled(&self, _piece: Piece) {}
    fn pieces_open(&self, _view: PieceView) {}
    fn watch_update(&self, _state: WatchState) {}
    fn ask(&self, question: &str) -> String {
        print!("{question} ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        line.trim().to_lowercase()
    }
    fn finish(&self) {}
    fn fail(&self, _err: &str, _snapshot: &str) {}
    fn snapshot(&self, _id: &str) {}
}

static CONSOLE: Mutex<Option<Arc<dyn Console>>> = Mutex::new(None);

#[allow(dead_code)] // registered by the console slice
pub(crate) fn set_console(console: Arc<dyn Console>) {
    *CONSOLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(console);
}

pub(crate) fn con() -> Option<Arc<dyn Console>> {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The singleton run-state publisher for the update in this process.
pub fn progress() -> &'static Publisher {
    static PROGRESS: OnceLock<Publisher> = OnceLock::new();
    PROGRESS.get_or_init(Publisher::new)
}

#[derive(Default)]
pub(crate) struct PublisherInner {
    pub active: bool,
    pub phase: String,
    pub pid: i64,
    pub ui: String,
    pub started: i64,
    pub steps: Vec<RunStep>,
    pub log: Vec<String>,
    pub snapshot: String,
    pub snapshots_supported: bool,
    pub snapshot_reason: String,
    pub err_msg: String,
    pub prompt: Option<PromptSpec>,
    pub activity: String,
    pub activity_at: i64,
    pub sub: f64,
    pub pieces: Vec<Piece>,
    pub pieces_step: String,
    pub pieces_typical: i64,
    pub pieces_settled: bool,
    pub first_build: bool,
    pub piece_frac: f64,
    pub piece_history: Vec<crate::updater::pieces::PieceHistoryEntry>,
    pub piece_order: Vec<String>,
    pub piece_notes: std::collections::HashMap<String, Vec<String>>,
    pub watch: Option<WatchState>,
    pub last_write: Option<Instant>,
}

pub struct Publisher {
    pub(crate) inner: Arc<Mutex<PublisherInner>>,
    stop_beat: Mutex<Option<mpsc::Sender<()>>>,
}

impl Default for Publisher {
    fn default() -> Publisher {
        Publisher::new()
    }
}

impl Publisher {
    pub fn new() -> Publisher {
        Publisher {
            inner: Arc::new(Mutex::new(PublisherInner::default())),
            stop_beat: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PublisherInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sets the ordered step list for this run (all pending) and marks
    /// the run running, adopting a same-pid stage1 document when there
    /// is one. Returns whether the run was resumed.
    pub fn begin(&self, steps: &[RunStep]) -> bool {
        let mut resumed = false;
        let shown: Vec<RunStep>;
        let started_ms: i64;
        {
            let mut inner = self.lock();
            crate::updater::pieces::reset_pieces_locked(&mut inner);
            inner.pid = std::process::id() as i64;
            inner.ui = update_ui();
            inner.steps = steps.to_vec();
            for step in inner.steps.iter_mut() {
                step.state = STEP_PENDING.to_string();
            }
            inner.log = Vec::new();
            let (supported, reason) = snapshot_capability();
            inner.snapshots_supported = supported;
            inner.snapshot_reason = reason;
            inner.started = now_ms();
            if let Some(prev) = read_state() {
                if prev.pid == inner.pid && prev.phase == "running" {
                    resumed = true;
                    if prev.started > 0 {
                        inner.started = prev.started;
                    }
                    inner.log = prev.log.clone();
                    inner.snapshot = prev.snapshot.clone();
                    for step in inner.steps.iter_mut() {
                        for old in &prev.steps {
                            if old.key != step.key {
                                continue;
                            }
                            step.began = old.began;
                            step.took = old.took;
                            match old.state.as_str() {
                                STEP_DONE | STEP_SKIPPED => step.state = old.state.clone(),
                                STEP_RUNNING => {
                                    // stage1 only execs once its step succeeded
                                    step.state = STEP_DONE.to_string();
                                    if old.began > 0 {
                                        step.took = now_ms() - old.began;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            inner.active = true;
            inner.phase = "running".to_string();
            inner.prompt = None;
            inner.err_msg = String::new();
            write_locked(&mut inner);
            shown = inner.steps.clone();
            started_ms = inner.started;
        }
        self.start_heartbeat();
        if let Some(con) = con() {
            con.begin(&shown, resumed, started_ms);
        }
        resumed
    }

    fn start_heartbeat(&self) {
        let mut slot = self.stop_beat.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel::<()>();
        *slot = Some(tx);
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            let mut watchdog = Watchdog::new(std::process::id() as i32);
            loop {
                match rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                let activity_at = inner.lock().unwrap_or_else(|e| e.into_inner()).activity_at;
                let ws = watchdog.sample(activity_at);
                {
                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.watch = Some(ws.clone());
                    if guard.active
                        && (guard.phase == "running"
                            || guard.phase == "prompt"
                            || guard.phase == "auth")
                    {
                        write_locked(&mut guard);
                    }
                }
                if let Some(con) = con() {
                    con.watch_update(ws);
                }
            }
        });
    }

    fn stop_heartbeat(&self) {
        let mut slot = self.stop_beat.lock().unwrap_or_else(|e| e.into_inner());
        *slot = None; // dropping the sender ends the heartbeat loop
    }

    pub(crate) fn index_of(inner: &PublisherInner, key: &str) -> Option<usize> {
        inner.steps.iter().position(|s| s.key == key)
    }

    // settle closes step i and any piece it still owns.
    pub(crate) fn settle(
        &self,
        inner: &mut PublisherInner,
        i: usize,
        state: &str,
    ) -> Option<Piece> {
        if inner.steps[i].state == STEP_RUNNING && inner.steps[i].began > 0 {
            inner.steps[i].took = now_ms() - inner.steps[i].began;
        }
        inner.steps[i].state = state.to_string();
        let step_key = inner.steps[i].key.clone();
        crate::updater::pieces::settle_pieces_for_step_locked(inner, &step_key, state)
    }

    /// Marks the step with `key` running and every earlier still-open
    /// step done, then publishes.
    pub fn at(&self, key: &str) {
        let mut settled: Option<Piece> = None;
        {
            let mut inner = self.lock();
            let Some(idx) = Self::index_of(&inner, key) else {
                return;
            };
            for i in 0..idx {
                if inner.steps[i].state == STEP_PENDING || inner.steps[i].state == STEP_RUNNING {
                    settled = self.settle(&mut inner, i, STEP_DONE).or(settled);
                }
            }
            inner.steps[idx].state = STEP_RUNNING.to_string();
            inner.steps[idx].began = now_ms();
            inner.activity = String::new();
            inner.activity_at = 0;
            inner.sub = 0.0;
            write_locked(&mut inner);
        }
        if let Some(con) = con() {
            if let Some(piece) = settled {
                con.piece_settled(piece);
            }
            con.enter(key);
        }
    }

    /// Forces the named steps done (stage2 after the exec handoff).
    pub fn mark_done(&self, keys: &[&str]) {
        let mut settled: Option<Piece> = None;
        {
            let mut inner = self.lock();
            for key in keys {
                if let Some(i) = Self::index_of(&inner, key) {
                    settled = self.settle(&mut inner, i, STEP_DONE).or(settled);
                }
            }
        }
        if let Some(con) = con() {
            if let Some(piece) = settled {
                con.piece_settled(piece);
            }
        }
    }

    /// Marks a step skipped (e.g. the AUR step on a box with no yay).
    pub fn skip(&self, key: &str) {
        let mut settled: Option<Piece> = None;
        {
            let mut inner = self.lock();
            if let Some(i) = Self::index_of(&inner, key) {
                if inner.steps[i].state == STEP_RUNNING {
                    settled = self.settle(&mut inner, i, STEP_SKIPPED);
                } else {
                    inner.steps[i].state = STEP_SKIPPED.to_string();
                }
            }
        }
        if let Some(con) = con() {
            if let Some(piece) = settled {
                con.piece_settled(piece);
            }
            con.skip(key);
        }
    }

    /// A narrative line worth keeping on screen.
    pub fn logf(&self, line: String) {
        self.narrate(true, &line);
    }

    /// Narrative too low to keep: shows as the running step's live line.
    pub fn detailf(&self, line: String) {
        self.narrate(false, &line);
    }

    fn narrate(&self, keep: bool, line: &str) {
        crate::updater::upgradelog::log_narrative(line);
        {
            let mut inner = self.lock();
            if !inner.active {
                drop(inner);
                match con() {
                    Some(con) => con.loose(line),
                    None => println!("{} {line}", sys::brand("▸")),
                }
                return;
            }
            if keep {
                inner.log.push(line.to_string());
                if inner.log.len() > RUN_LOG_CAP {
                    let excess = inner.log.len() - RUN_LOG_CAP;
                    inner.log.drain(..excess);
                }
            }
            inner.activity = line.to_string();
            inner.activity_at = now_ms();
            write_locked(&mut inner);
        }
        match con() {
            Some(con) => {
                if keep {
                    con.note(crate::updater::console::NoteKind::Info, line);
                } else {
                    con.activity(line);
                }
            }
            None => {
                if keep {
                    println!("{} {line}", sys::brand("▸"));
                }
            }
        }
    }

    /// Takes one line the running work printed (via the console's capture).
    pub fn observe(&self, line: &str) {
        let mut settled: Option<Piece> = None;
        let mut opened_view: Option<(PieceView, bool)> = None;
        {
            let mut inner = self.lock();
            if !inner.active {
                return;
            }
            let notice = crate::updater::pieces::handle_piece_marker_locked(&mut inner, line);
            if notice.marker {
                if notice.changed {
                    write_locked(&mut inner);
                }
                if notice.has_settled {
                    settled = Some(notice.settled.clone());
                }
                if notice.opened {
                    opened_view = Some((notice.view.clone(), notice.first));
                }
                drop(inner);
                if let Some(con) = con() {
                    if let Some(piece) = settled {
                        con.piece_settled(piece);
                    }
                    if let Some((view, first)) = opened_view {
                        con.pieces_open(view);
                        if first {
                            crate::updater::upgradelog::log_narrative(
                                &crate::updater::pieces::first_build_explainer(),
                            );
                        }
                    }
                }
                return;
            }
            inner.activity = line.to_string();
            inner.activity_at = now_ms();
            if crate::updater::pieces::running_piece_index_locked(&inner) >= 0 {
                crate::updater::pieces::observe_piece_output_locked(&mut inner, line);
            } else if let Some((x_str, y_str)) = fraction_parts(line) {
                // Go's observe uses strconv.Atoi and ignores its error.
                let x = x_str.parse::<i64>().unwrap_or(0);
                let y = y_str.parse::<i64>().unwrap_or(0);
                if y > 0 && x <= y {
                    inner.sub = x as f64 / y as f64;
                }
            }
            if inner
                .last_write
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
            {
                write_locked(&mut inner);
            }
        }
    }

    /// The run's completion fraction, for a reader outside the publisher.
    pub fn current_fraction(&self) -> f64 {
        let mut inner = self.lock();
        fraction(&mut inner)
    }

    pub fn set_snapshot(&self, id: &str) {
        {
            let mut inner = self.lock();
            inner.snapshot = id.to_string();
        }
        if let Some(con) = con() {
            con.snapshot(id);
        }
    }

    /// Marks every open step done and publishes a terminal "done" state.
    pub fn finish(&self) {
        let mut settled: Option<Piece> = None;
        {
            let mut inner = self.lock();
            self.stop_heartbeat();
            for i in 0..inner.steps.len() {
                if !matches!(
                    inner.steps[i].state.as_str(),
                    STEP_SKIPPED | STEP_FAILED | STEP_DONE
                ) {
                    settled = self.settle(&mut inner, i, STEP_DONE).or(settled);
                }
            }
            inner.phase = "done".to_string();
            inner.prompt = None;
            inner.activity = String::new();
            write_locked(&mut inner);
        }
        if let Some(con) = con() {
            if let Some(piece) = settled {
                con.piece_settled(piece);
            }
            con.finish();
        }
    }

    /// Marks the running step failed and publishes an "error" state.
    pub fn fail(&self, err: &str) {
        if crate::updater::abort::is_stopping() && err != ERR_STOPPED {
            return;
        }
        let mut settled: Option<Piece> = None;
        let snap: String;
        {
            let mut inner = self.lock();
            self.stop_heartbeat();
            for i in 0..inner.steps.len() {
                if inner.steps[i].state == STEP_RUNNING {
                    settled = self.settle(&mut inner, i, STEP_FAILED).or(settled);
                }
            }
            inner.phase = "error".to_string();
            inner.prompt = None;
            inner.err_msg = err.to_string();
            snap = inner.snapshot.clone();
            write_locked(&mut inner);
        }
        if let Some(con) = con() {
            if let Some(piece) = settled {
                con.piece_settled(piece);
            }
            con.fail(err, &snap);
        }
    }

    /// Clears the run state so the Hub returns to its idle view.
    pub fn idle(&self) {
        {
            let mut inner = self.lock();
            self.stop_heartbeat();
            inner.active = false;
        }
        write_state(&RunState {
            phase: "idle".to_string(),
            ..RunState::default()
        });
    }

    /// Publishes a question the Hub renders and the run blocks on.
    pub fn ask(&self, spec: PromptSpec) {
        let mut inner = self.lock();
        inner.phase = if spec.kind == "secret" {
            "auth".to_string()
        } else {
            "prompt".to_string()
        };
        inner.prompt = Some(spec);
        write_locked(&mut inner);
    }

    /// Returns the page to the running view.
    pub fn resume(&self) {
        let mut inner = self.lock();
        inner.phase = "running".to_string();
        inner.prompt = None;
        write_locked(&mut inner);
    }

    #[allow(dead_code)] // the omit-fields test drives it; update slice too
    pub(crate) fn write(&self) {
        let mut inner = self.lock();
        write_locked(&mut inner);
    }
}

/// Serializes the current state; the caller holds the lock (via the
/// publisher's methods). Mirrors Go's `publisher.write`.
pub(crate) fn write_locked(inner: &mut PublisherInner) {
    if !inner.active {
        return;
    }
    let mut state = RunState {
        phase: inner.phase.clone(),
        pid: inner.pid,
        ui: inner.ui.clone(),
        started: inner.started,
        beat: now_ms(),
        steps: inner.steps.clone(),
        pieces: inner.pieces.clone(),
        pieces_step: inner.pieces_step.clone(),
        pieces_typical: inner.pieces_typical,
        first_build: inner.first_build,
        log: inner.log.clone(),
        snapshot: inner.snapshot.clone(),
        error: inner.err_msg.clone(),
        snapshots_supported: inner.snapshots_supported,
        snapshot_reason: inner.snapshot_reason.clone(),
        activity: inner.activity.clone(),
        activity_at: inner.activity_at,
        prompt: inner.prompt.clone(),
        log_path: crate::updater::upgradelog::update_log_path(),
        progress: fraction(inner),
        ..RunState::default()
    };
    if inner.phase == "running" {
        state.watch = inner.watch.clone();
    }
    for step in &inner.steps {
        if step.state == STEP_RUNNING || (inner.phase == "error" && step.state == STEP_FAILED) {
            state.step = step.key.clone();
            state.label = step.label.clone();
        }
    }
    if inner.phase == "done" {
        state.progress = 1.0;
    }
    write_state(&state);
    inner.last_write = Some(Instant::now());
}

/// The run's completion: settled steps count whole, and the running step
/// contributes either its piece estimate or its captured fraction.
pub(crate) fn fraction(inner: &mut PublisherInner) -> f64 {
    if inner.steps.is_empty() {
        return 0.0;
    }
    // The piece estimate mutates the high-water mark, so it is taken
    // before the immutable walk below (Go calls it the same way, once).
    let piece_estimate = if inner
        .steps
        .iter()
        .any(|s| s.state == STEP_RUNNING && s.key == inner.pieces_step)
        && !inner.pieces.is_empty()
    {
        crate::updater::pieces::piece_step_fraction(inner)
    } else {
        0.0
    };
    let mut done = 0.0f64;
    for step in &inner.steps {
        match step.state.as_str() {
            STEP_DONE | STEP_SKIPPED | STEP_FAILED => done += 1.0,
            STEP_RUNNING => {
                if step.key == inner.pieces_step && !inner.pieces.is_empty() {
                    done += piece_estimate;
                } else if inner.sub > 0.0 {
                    done += 0.1 + 0.85 * inner.sub;
                } else {
                    done += 0.5;
                }
            }
            _ => {}
        }
    }
    done / inner.steps.len() as f64
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The run-state directory: `$XDG_RUNTIME_DIR`, else `/tmp`.
pub(crate) fn runtime_dir() -> String {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.is_empty() => d,
        _ => "/tmp".to_string(),
    }
}

pub(crate) fn run_state_path() -> String {
    PathBuf::from(runtime_dir())
        .join("redku-update.json")
        .to_string_lossy()
        .into_owned()
}

/// Writes the run-state atomically (temp + rename), best-effort.
pub fn write_state(state: &RunState) {
    let Ok(body) = serde_json::to_string(state) else {
        return;
    };
    let path = run_state_path();
    let tmp = format!("{path}.tmp");
    if sys::write_file(&tmp, &body, 0o644).is_err() {
        return;
    }
    let _ = fs::rename(&tmp, &path);
}

/// Decodes the current run-state; None when there is none.
pub fn read_state() -> Option<RunState> {
    let body = fs::read_to_string(run_state_path()).ok()?;
    serde_json::from_str(&body).ok()
}

/// Who drives this run: "hub" when the Hub launched it, else "terminal".
pub fn update_ui() -> String {
    if std::env::var("REDKU_UPDATE_UI")
        .map(|v| v == "hub")
        .unwrap_or(false)
    {
        "hub".to_string()
    } else {
        "terminal".to_string()
    }
}

/// The back-channel a choice prompt is answered on.
pub(crate) fn answer_path() -> String {
    PathBuf::from(runtime_dir())
        .join("redku-update-answer")
        .to_string_lossy()
        .into_owned()
}

/// Publishes a "prompt" phase the Hub renders as a question with option
/// buttons. Any prior answer is cleared first.
pub fn publish_prompt(id: &str, title: &str, detail: &str, options: Vec<String>) {
    let _ = fs::remove_file(answer_path());
    progress().ask(PromptSpec {
        id: id.to_string(),
        kind: String::new(),
        title: title.to_string(),
        detail: detail.to_string(),
        options,
        error: String::new(),
    });
}

/// Blocks until the back-channel carries a choice or the timeout
/// elapses, then clears it. Returns the chosen label, or None on
/// timeout (the caller treats that as a decline).
pub fn await_answer(timeout_ms: i64) -> Option<String> {
    let deadline = now_ms() + timeout_ms;
    while now_ms() < deadline {
        if let Ok(body) = fs::read_to_string(answer_path()) {
            let choice = body.trim().to_string();
            let _ = fs::remove_file(answer_path());
            if !choice.is_empty() {
                return Some(choice);
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    None
}

/// Whether snapshots are supported on this host, mirroring the host
/// library's `Snapshots()` the Go updater asks: a known package manager
/// and no snapshot preview boot in progress.
pub fn snapshot_capability() -> (bool, String) {
    // The env override the host binary itself honours wins first, exactly
    // as Go's in-process host PackageManager() reads it before probing.
    let manager_ok = match std::env::var("REDKU_HOST_PKGMGR") {
        Ok(manager) if !manager.trim().is_empty() => {
            matches!(manager.trim(), "pacman" | "xbps" | "dnf")
        }
        _ => match sys::run_out("redku-host", &["pkgmgr"]) {
            Ok(out) => matches!(out.trim(), "pacman" | "xbps" | "dnf"),
            Err(_) => false,
        },
    };
    if !manager_ok {
        return (
            false,
            redku_i18n::t(
                "Snapshots are not available on this host, so updates cannot be rolled back.",
            )
            .to_string(),
        );
    }
    if let Some(preview) = snapshot_preview() {
        return (
            false,
            redku_i18n::tf(
                "This boot runs %s read-only and keeps its changes in RAM. Run `sudo redku boot-menu restore` to make it the system, or reboot to go back.",
                &[&snapshot_label(&preview)],
            ),
        );
    }
    (true, String::new())
}

/// The subvolume this boot looks at (`rd.redku.preview`), or None for an
/// ordinary boot.
pub fn snapshot_preview() -> Option<String> {
    let cmdline = fs::read_to_string("/proc/cmdline").ok()?;
    for field in cmdline.split_whitespace() {
        if let Some(value) = field.strip_prefix("rd.redku.preview=") {
            return Some(value.to_string());
        }
    }
    None
}

/// Turns snapper's `.snapshots/<n>/snapshot` into "snapshot <n>".
pub fn snapshot_label(path: &str) -> String {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.len() == 3 && parts[0] == ".snapshots" && parts[2] == "snapshot" {
        redku_i18n::tf("snapshot %s", &[&parts[1]])
    } else {
        path.to_string()
    }
}

/// Reads "(3/12)" or "[145/350]" off a live line: the leading fraction's
/// digit groups. Mirrors Go's `fracRe`
/// (`^[\(\[]\s*(\d+)\s*/\s*(\d+)\s*[\)\]]`).
pub(crate) fn fraction_parts(line: &str) -> Option<(&str, &str)> {
    fn digits(s: &str) -> Option<(&str, &str)> {
        let mut end = 0;
        for (i, c) in s.char_indices() {
            if c.is_ascii_digit() {
                end = i + c.len_utf8();
            } else {
                break;
            }
        }
        if end == 0 {
            None
        } else {
            Some((&s[..end], &s[end..]))
        }
    }
    let mut rest = line.strip_prefix(['(', '['])?;
    rest = rest.trim_start();
    let (x_str, rest) = digits(rest)?;
    let rest = rest.trim_start().strip_prefix('/')?;
    let rest = rest.trim_start();
    let (y_str, rest) = digits(rest)?;
    let rest = rest.trim_start();
    if !rest.starts_with([')', ']']) {
        return None;
    }
    Some((x_str, y_str))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    fn update_steps() -> Vec<RunStep> {
        [
            ("snapshot", "Taking a snapshot"),
            ("system", "Updating the system packages"),
            ("aur", "Updating AUR packages"),
            ("flatpak", "Updating Flatpak apps"),
            ("apply", "Applying the new configuration"),
            ("reload", "Reloading the desktop"),
            ("doctor", "Healing the system"),
            ("finalize", "Finishing up"),
        ]
        .iter()
        .map(|(key, label)| RunStep {
            key: key.to_string(),
            label: redku_i18n::t(label).to_string(),
            ..RunStep::default()
        })
        .collect()
    }

    fn runtime_fixture() -> (Publisher, EnvGuard, std::sync::MutexGuard<'static, ()>) {
        let lock = env_lock();
        let runtime = temp_dir("runstate-runtime");
        let guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &runtime.to_string_lossy())]);
        (Publisher::new(), guard, lock)
    }

    fn read_run_state() -> RunState {
        read_state().expect("run-state file should exist")
    }

    // The step publisher drives a determinate multi-step run: begin lists
    // the stages, at advances (marking earlier ones done), and progress
    // tracks the step states.
    #[test]
    fn progress_steps_advance() {
        let (publisher, _guard, _lock) = runtime_fixture();
        let steps = update_steps();
        publisher.begin(&steps);

        let state = read_run_state();
        assert_eq!(state.pid, std::process::id() as i64);
        assert_eq!(state.phase, "running");
        assert_eq!(state.steps.len(), steps.len());
        for step in &state.steps {
            assert_eq!(step.state, STEP_PENDING, "step {}", step.key);
        }

        publisher.at("system");
        let state = read_run_state();
        assert_eq!(state.step, "system");
        assert!(!state.label.is_empty());
        assert_eq!(state.steps[0].state, STEP_DONE, "snapshot marked done");
        assert_eq!(state.steps[1].state, STEP_RUNNING, "system running");
        assert!(
            state.progress > 0.0 && state.progress < 1.0,
            "progress {} want strictly between 0 and 1",
            state.progress
        );
        publisher.idle();
    }

    #[test]
    fn progress_publishes_void_snapshot_support() {
        let lock = env_lock();
        let runtime = temp_dir("runstate-void");
        let _guard = EnvGuard::set(&[
            ("XDG_RUNTIME_DIR", &runtime.to_string_lossy()),
            ("REDKU_HOST_PKGMGR", "xbps"),
        ]);
        let _lock = lock;
        let publisher = Publisher::new();
        publisher.begin(&update_steps());
        let state = read_run_state();
        assert!(
            state.snapshots_supported,
            "XBPS run-state reports snapshots unsupported"
        );
        assert_eq!(state.snapshot_reason, "");
        publisher.idle();
    }

    // A logged line lands in the rolling ring, capped, and republishes.
    #[test]
    fn progress_log_ring() {
        let (publisher, _guard, _lock) = runtime_fixture();
        publisher.begin(&update_steps());
        for i in 0..(RUN_LOG_CAP + 5) {
            publisher.logf(format!("line {i}"));
        }
        let state = read_run_state();
        assert_eq!(state.log.len(), RUN_LOG_CAP);
        assert_eq!(state.log[state.log.len() - 1], "line 16");
        publisher.idle();
    }

    // fail records the failed step, the reason, and preserves the
    // pre-update snapshot for one-click rollback.
    #[test]
    fn progress_fail_carries_snapshot_and_error() {
        let (publisher, _guard, _lock) = runtime_fixture();
        publisher.begin(&update_steps());
        publisher.set_snapshot("42");
        publisher.at("system");
        publisher.fail("pacman blew up");

        let state = read_run_state();
        assert_eq!(state.phase, "error");
        assert_eq!(state.error, "pacman blew up");
        assert_eq!(state.snapshot, "42");
        assert_eq!(state.steps[1].state, STEP_FAILED);
        publisher.idle();
    }

    // finish marks a terminal done state with full progress; idle clears it.
    #[test]
    fn progress_finish_then_idle() {
        let (publisher, _guard, _lock) = runtime_fixture();
        publisher.begin(&update_steps());
        publisher.at("deploy");
        publisher.finish();
        let state = read_run_state();
        assert_eq!(state.phase, "done");
        assert_eq!(state.progress, 1.0);
        publisher.idle();
        assert_eq!(read_run_state().phase, "idle");
    }

    // Narration outside a run must never write the run-state.
    #[test]
    fn narration_outside_a_run_leaves_run_state_alone() {
        let lock = env_lock();
        let runtime = temp_dir("runstate-narrate");
        let _guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &runtime.to_string_lossy())]);
        let _lock = lock;
        let publisher = Publisher::new();
        publisher
            .logf("Removed redku-desktop-hyprland: the package no longer ships it".to_string());
        publisher.detailf("Fetching origin/main".to_string());
        publisher.observe("(1/3) upgrading redku");
        assert!(
            std::fs::metadata(run_state_path())
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "narration outside a run wrote the run-state"
        );
    }

    // begin picks up a running document published under the same pid.
    #[test]
    fn stage2_adopts_the_run_stage1_published() {
        let (publisher, _guard, _lock) = runtime_fixture();
        let pid = std::process::id() as i64;
        write_state(&RunState {
            phase: "running".to_string(),
            pid,
            started: 1000,
            log: vec!["Updating 3 Redku package(s)".to_string()],
            steps: vec![
                RunStep {
                    key: "snapshot".to_string(),
                    state: STEP_DONE.to_string(),
                    began: 1000,
                    took: 800,
                    ..RunStep::default()
                },
                RunStep {
                    key: "system".to_string(),
                    state: STEP_RUNNING.to_string(),
                    began: 2000,
                    ..RunStep::default()
                },
            ],
            ..RunState::default()
        });
        let resumed = publisher.begin(&update_steps());
        let state = read_run_state();
        publisher.idle();
        assert!(resumed, "begin did not resume the run stage1 published");
        assert_eq!(state.started, 1000);
        assert_eq!(state.log.len(), 1);
        assert_eq!(state.steps[0].state, STEP_DONE);
        assert_eq!(state.steps[0].took, 800);
        assert_eq!(state.steps[1].state, STEP_DONE);

        // another process's run is never adopted
        let runtime2 = temp_dir("runstate-other-pid");
        std::env::set_var("XDG_RUNTIME_DIR", runtime2.to_string_lossy().as_ref());
        write_state(&RunState {
            phase: "running".to_string(),
            pid: pid + 1,
            ..RunState::default()
        });
        let other = Publisher::new();
        assert!(
            !other.begin(&update_steps()),
            "begin resumed a run published by a different pid"
        );
        other.idle();
    }

    #[test]
    fn stage2_keeps_fresh_start_when_legacy_run_has_none() {
        let (_publisher, _guard, _lock) = runtime_fixture();
        let pid = std::process::id() as i64;
        write_state(&RunState {
            phase: "running".to_string(),
            pid,
            steps: vec![RunStep {
                key: "packages".to_string(),
                state: STEP_RUNNING.to_string(),
                ..RunStep::default()
            }],
            ..RunState::default()
        });

        let before = now_ms();
        let publisher = Publisher::new();
        let resumed = publisher.begin(&update_steps());
        let state = read_run_state();
        publisher.idle();

        assert!(resumed, "begin did not resume the legacy stage1 run");
        assert!(
            state.started >= before && state.started <= now_ms(),
            "resumed legacy run started={}, want a fresh current timestamp",
            state.started
        );
        assert_ne!(state.started, 0);
    }
}
