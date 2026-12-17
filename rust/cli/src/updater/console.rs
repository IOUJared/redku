//! The update console: the one thing `redku update` prints. Everything
//! the run's helpers and children write goes to the raw log (capture);
//! the terminal gets a header, one settled line per step, a live line
//! for the step in flight, a progress bar, and a closing card. Mirrors
//! `ryoku/cli/internal/updater/console.go`.
//!
//! Three modes: live (a terminal: animated, redrawn in place), plain
//! (stdout is a pipe, or the Hub drives the run: plain lines, no
//! escapes), and verbose (raw passthrough; only step headers and the
//! closing card are ours).

use std::fs::File;
use std::io::{self, Write as _};
use std::os::unix::io::AsRawFd as _;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::sys;
use crate::updater::capture::{capture_flush, start_capture, Capture};
use crate::updater::pieces::{Piece, PieceView};
use crate::updater::runstate::{self, RunStep};
use crate::updater::upgradelog;
use crate::updater::watch::{clip, WatchState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteKind {
    Info,
    Ok,
    Warn,
    Err,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConMode {
    Verbose,
    Plain,
    Live,
}

#[derive(Debug, Clone)]
struct ConNote {
    kind: NoteKind,
    text: String,
}

#[derive(Debug, Clone)]
struct ConStep {
    key: String,
    label: String,
    state: String,
    began: Option<Instant>,
    took: Duration,
    meta: String,
    printed: bool,
    open: bool,
    pieces: usize,
    piece_label: String,
}

enum ConsoleWriter {
    Stdout(io::Stdout),
    File(Arc<File>),
    Crlf(Arc<File>),
}

impl ConsoleWriter {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            ConsoleWriter::Stdout(out) => out.write_all(bytes),
            ConsoleWriter::File(file) => file.write_all(bytes),
            ConsoleWriter::Crlf(file) => {
                let replaced: Vec<u8> = replace_newlines(bytes);
                file.write_all(&replaced)
            }
        }
    }
}

fn replace_newlines(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    for &b in bytes {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

struct ConsoleInner {
    mode: ConMode,
    w: ConsoleWriter,
    tty_fd: i32,
    color: bool,
    started: Instant,
    lane: String,
    release: String,
    footer: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    steps: Vec<ConStep>,
    cur: i32,
    notes: Vec<ConNote>,
    hidden: usize,
    seen: std::collections::HashSet<String>,
    latest: String,
    watch: WatchState,
    tail: Vec<String>,
    frame: usize,
    live: usize,
    paused: bool,
    held: bool,
    closed: bool,
    failed: bool,
}

pub struct Console {
    inner: Mutex<ConsoleInner>,
    cap: Mutex<Option<Capture>>,
    stop_tx: Mutex<Option<mpsc::Sender<()>>>,
    animate_thread: Mutex<Option<JoinHandle<()>>>,
}

// noteCap bounds what one step leaves on screen; the rest is in the log.
const NOTE_CAP: usize = 6;
const SPIN_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const PIECE_BAR_MIN_INNER: i32 = 56;
const PIECE_BAR_CELLS: usize = 14;
const PIECE_BAR_BLANK: &str = "              ";

/// Starts the console for an update and registers it as the runstate
/// console. `lane` and `release` head the view; `footer`, called at the
/// end, names what the box now runs.
pub fn open_console(
    verbose: bool,
    lane: &str,
    release: &str,
    footer: Option<Arc<dyn Fn() -> String + Send + Sync>>,
) -> Arc<Console> {
    let console = Arc::new(Console {
        inner: Mutex::new(ConsoleInner {
            mode: ConMode::Verbose,
            w: ConsoleWriter::Stdout(io::stdout()),
            tty_fd: 1,
            color: sys::stdout_is_tty() && no_color_unset(),
            started: Instant::now(),
            lane: lane.to_string(),
            release: release.to_string(),
            footer,
            steps: Vec::new(),
            cur: -1,
            notes: Vec::new(),
            hidden: 0,
            seen: std::collections::HashSet::new(),
            latest: String::new(),
            watch: WatchState::default(),
            tail: Vec::new(),
            frame: 0,
            live: 0,
            paused: false,
            held: false,
            closed: false,
            failed: false,
        }),
        cap: Mutex::new(None),
        stop_tx: Mutex::new(None),
        animate_thread: Mutex::new(None),
    });
    runstate::set_console(console.clone());

    if verbose || !upgradelog::update_log_is_open() {
        return console;
    }
    let Some(log_file) = upgradelog::reopen_update_log() else {
        return console;
    };
    let captured_console = console.clone();
    let on_line: Arc<dyn Fn(String) + Send + Sync> =
        Arc::new(move |line: String| captured_console.captured(&line));
    let Some(capture) = start_capture(log_file, on_line) else {
        return console;
    };
    let term_file = capture.term_file();
    let tty = term_file
        .as_ref()
        .map(|f| is_terminal_fd(f.as_raw_fd()))
        .unwrap_or(false);
    {
        let mut inner = console.lock();
        if let Some(term) = &term_file {
            inner.tty_fd = term.as_raw_fd();
            inner.w = ConsoleWriter::File(term.clone());
        }
        inner.color = tty && no_color_unset();
        let live = tty
            && runstate::update_ui() != "hub"
            && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true);
        if live {
            inner.mode = ConMode::Live;
            if let Some(term) = &term_file {
                inner.w = ConsoleWriter::Crlf(term.clone());
            }
            let _ = inner.w.write_all(b"\x1b[?25l");
        } else {
            inner.mode = ConMode::Plain;
        }
    }
    *console.cap.lock().unwrap_or_else(|e| e.into_inner()) = Some(capture);
    if console.lock().mode == ConMode::Live {
        console.start_animate();
    }
    console
}

fn no_color_unset() -> bool {
    std::env::var("NO_COLOR")
        .map(|v| v.is_empty())
        .unwrap_or(true)
}

fn is_terminal_fd(fd: i32) -> bool {
    // SAFETY: fd is a live descriptor; termios is a valid slot.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(fd, libc::TCGETS, &mut termios) };
    rc == 0
}

fn terminal_width(fd: i32) -> i32 {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: ws is a valid winsize slot sized for the ioctl.
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col > 0 {
        i32::from(ws.ws_col)
    } else {
        80
    }
}

impl Console {
    /// Whether this console runs in verbose (raw passthrough) mode.
    pub fn is_verbose(&self) -> bool {
        self.lock().mode == ConMode::Verbose
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ConsoleInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_animate(self: &Arc<Self>) {
        let (tx, rx) = mpsc::channel::<()>();
        *self.stop_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        // SAFETY: the Console outlives the thread through the console
        // global slot and the capture closure's Arc; the thread holds
        // its own Arc clone regardless.
        let console = self.clone();
        let handle = std::thread::spawn(move || loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let frac = runstate::progress().current_fraction();
            let view = runstate::progress().current_pieces();
            let mut inner = console.lock();
            if !inner.paused && !inner.closed {
                inner.frame += 1;
                console.draw_live(&mut inner, frac, &view);
            }
        });
        *self
            .animate_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }
}

impl ConsoleInner {
    fn width(&self) -> i32 {
        terminal_width(self.tty_fd)
    }

    // inner is the content width the view lays out to: the terminal less
    // a two column margin, never wider than reads comfortably... (Go:
    // width-4 clamped to [30, 76]).
    fn inner_width(&self) -> i32 {
        (self.width() - 4).clamp(30, 76)
    }

    fn rgb(&self, r: i32, g: i32, b: i32, s: &str) -> String {
        if !self.color {
            return s.to_string();
        }
        format!("\x1b[38;2;{r};{g};{b}m{s}\x1b[0m")
    }

    fn sgr(&self, code: &str, s: &str) -> String {
        if !self.color {
            return s.to_string();
        }
        format!("\x1b[{code}m{s}\x1b[0m")
    }

    fn brand(&self, s: &str) -> String {
        self.rgb(242, 86, 35, s)
    }

    fn green(&self, s: &str) -> String {
        self.rgb(152, 195, 121, s)
    }

    fn amber(&self, s: &str) -> String {
        self.rgb(229, 181, 103, s)
    }

    fn red(&self, s: &str) -> String {
        self.rgb(224, 108, 117, s)
    }

    fn dim(&self, s: &str) -> String {
        self.sgr("2", s)
    }

    fn bold(&self, s: &str) -> String {
        self.sgr("1", s)
    }

    // ramp colours s cell by cell along Redku's vermilion-to-amber ramp.
    fn ramp(&self, s: &str, from: i32, span: i32) -> String {
        if !self.color {
            return s.to_string();
        }
        let mut out = String::new();
        for (i, ch) in s.chars().enumerate() {
            let i = i as i32;
            let mut t = 0.0f64;
            if span > 1 {
                t = (from + i) as f64 / (span - 1) as f64;
            }
            if t > 1.0 {
                t = 1.0;
            }
            out.push_str(&format!(
                "\x1b[38;2;{};{};{}m{}",
                242 + (t * (229.0 - 242.0)) as i32,
                86 + (t * (181.0 - 86.0)) as i32,
                35 + (t * (103.0 - 35.0)) as i32,
                ch
            ));
        }
        out.push_str("\x1b[0m");
        out
    }

    fn write_str(&mut self, s: &str) {
        let _ = self.w.write_all(s.as_bytes());
    }

    fn writeln_str(&mut self, s: &str) {
        let _ = self.w.write_all(s.as_bytes());
        let _ = self.w.write_all(b"\n");
    }

    // clearLive erases the animated lines so a permanent one can print
    // above them. The caller holds the lock.
    fn clear_live(&mut self) {
        if self.live == 0 {
            return;
        }
        self.write_str("\r");
        if self.live > 1 {
            self.write_str(&format!("\x1b[{}A", self.live - 1));
        }
        self.write_str("\x1b[J");
        self.live = 0;
    }

    // println prints one permanent line above the live region.
    fn println_line(&mut self, line: &str) {
        if self.mode == ConMode::Live {
            self.clear_live();
        }
        self.writeln_str(line);
    }
}

fn pad(n: i32) -> String {
    if n < 1 {
        " ".to_string()
    } else {
        " ".repeat(n as usize)
    }
}

fn rune_count(s: &str) -> usize {
    s.chars().count()
}

// span lays out left and right across width: right flush to the edge,
// left clipped so the two never touch. Both are plain text; paint
// applies after.
fn span(left: &str, right: &str, width: i32) -> (String, String, usize) {
    let lw = width - rune_count(right) as i32 - 2;
    let left = clip(left, lw.max(0) as usize);
    let gap = width - rune_count(&left) as i32 - rune_count(right) as i32;
    (left, right.to_string(), gap.max(0) as usize)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PieceLineLayout {
    branch: String,
    glyph: String,
    label: String,
    right: String,
    gap: usize,
}

impl PieceLineLayout {
    #[allow(dead_code)] // the layout tests read the rendered line
    fn text(&self) -> String {
        format!(
            "     {} {}  {}{}{}",
            self.branch,
            self.glyph,
            self.label,
            pad(self.gap as i32),
            self.right
        )
    }
}

// layoutPieceLine keeps the status at the right edge and gives the label
// whatever remains.
fn layout_piece_line(
    branch: &str,
    glyph: &str,
    label: &str,
    right: &str,
    width: i32,
) -> PieceLineLayout {
    let prefix_text = format!("     {branch} {glyph}  ");
    let prefix = rune_count(&prefix_text);
    let room = width - prefix as i32 - rune_count(right) as i32 - 2;
    let label_owned = label.to_string();
    let label = if room <= 0 {
        String::new()
    } else if rune_count(&label_owned) as i32 > room {
        if room == 1 {
            "…".to_string()
        } else {
            clip(&label_owned, room as usize)
        }
    } else {
        label_owned
    };
    let (left, right_owned, gap) = span(&format!("{prefix_text}{label}"), right, width);
    let label = left.strip_prefix(&prefix_text).unwrap_or(&left).to_string();
    PieceLineLayout {
        branch: branch.to_string(),
        glyph: glyph.to_string(),
        label,
        right: right_owned,
        gap,
    }
}

fn closing_piece_line(
    state: &str,
    count: usize,
    label: &str,
    right: &str,
    width: i32,
) -> PieceLineLayout {
    let mut glyph = "✓";
    let mut text = redku_i18n::tf("%d pieces built", &[&count]);
    match state {
        runstate::STEP_SKIPPED => glyph = "–",
        runstate::STEP_FAILED => {
            glyph = "✗";
            text = redku_i18n::tf("stopped while building %s", &[&label]);
        }
        _ => {}
    }
    layout_piece_line("╰─", glyph, &text, right, width)
}

// human renders a duration the way a person reads one: 0.8s, 42s, 3m 05s.
fn human(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else if secs < 60.0 {
        format!("{}s", d.as_secs())
    } else if secs < 3600.0 {
        format!("{}m {:02}s", d.as_secs() / 60, d.as_secs() % 60)
    } else {
        format!("{}h {:02}m", d.as_secs() / 3600, (d.as_secs() % 3600) / 60)
    }
}

fn tilde_path(p: &str) -> String {
    let home = sys::home();
    if !home.is_empty() && p.starts_with(&format!("{home}/")) {
        format!("~{}", &p[home.len()..])
    } else {
        p.to_string()
    }
}

// wrap breaks s into lines of at most n runes on word boundaries; a word
// longer than n stands on its own line.
fn wrap_lines(s: &str, n: i32) -> Vec<String> {
    let n = n.max(10) as usize;
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in s.split_whitespace() {
        if line.is_empty() {
            line = word.to_string();
        } else if rune_count(&line) + 1 + rune_count(word) <= n {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(line);
            line = word.to_string();
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

impl Console {
    // drawLive redraws the work in flight and the overall bar.
    fn draw_live(&self, inner: &mut ConsoleInner, frac: f64, view: &PieceView) {
        if inner.mode != ConMode::Live || inner.held {
            return;
        }
        let in_w = inner.inner_width();
        let overall = format!(
            "  {}  {}{}",
            inner.bar(frac, in_w - 18),
            inner.bold(&format!("{:3}%", (frac * 100.0 + 0.5) as i32)),
            inner.dim(&format!("  ·  {}", human(inner.started.elapsed())))
        );
        if inner.cur >= 0 && inner.steps[inner.cur as usize].open {
            let cur_key = inner.steps[inner.cur as usize].key.clone();
            if view.step == cur_key
                && view.running >= 0
                && (view.running as usize) < view.pieces.len()
            {
                let piece = &view.pieces[view.running as usize];
                let elapsed = if piece.began > 0 {
                    Duration::from_millis(now_ms_fast().saturating_sub(piece.began) as u64)
                } else {
                    Duration::ZERO
                };
                let mut gauge = piece.frac;
                if gauge <= 0.0 && piece.typical > 0 {
                    gauge = (elapsed.as_secs_f64()
                        / Duration::from_millis(piece.typical.max(0) as u64).as_secs_f64())
                    .min(0.95);
                }
                let show_progress = piece.frac > 0.0 || piece.typical > 0;
                let mut times = human(elapsed);
                if piece.typical > 0 {
                    times += &format!(
                        " / ~{}",
                        human(Duration::from_millis(piece.typical.max(0) as u64))
                    );
                }
                let (right, painted_right) = if show_progress {
                    let percent = format!("{:3}%", (gauge * 100.0 + 0.5) as i32);
                    let mut right = format!("{percent}  {times}");
                    let mut painted =
                        format!("{}{}{}", inner.bold(&percent), "  ", inner.dim(&times));
                    if in_w >= PIECE_BAR_MIN_INNER {
                        right = format!("{PIECE_BAR_BLANK}  {right}");
                        painted =
                            format!("{}  {}", inner.bar(gauge, PIECE_BAR_CELLS as i32), painted);
                    }
                    (right, painted)
                } else {
                    (times.clone(), inner.dim(&times))
                };
                let spin = SPIN_FRAMES[inner.frame % SPIN_FRAMES.len()];
                let line = layout_piece_line("├─", &spin.to_string(), &piece.label, &right, in_w);
                let piece_line = format!(
                    "     {}{}  {}{}{}",
                    inner.dim(&format!("{} ", line.branch)),
                    inner.brand(&line.glyph),
                    inner.bold(&line.label),
                    pad(line.gap as i32),
                    painted_right
                );
                let mut detail = piece.detail.clone();
                if detail.is_empty() {
                    detail = piece.note.clone();
                }
                if detail.is_empty() {
                    detail = redku_i18n::t("starting…").to_string();
                }
                let clip_n = (in_w - 13).max(0) as usize;
                let lines = vec![
                    piece_line,
                    format!(
                        "     {}",
                        inner.dim(&format!("│       {}", clip(&detail, clip_n)))
                    ),
                    String::new(),
                    overall,
                ];
                inner.redraw(&lines);
                return;
            }
            // The permanent header stands for the step even in the short
            // gap between one compiler finishing and the next starting.
            inner.redraw(&[String::new(), String::new(), overall]);
            return;
        }

        let (label, took) = if inner.cur >= 0 {
            let step = &inner.steps[inner.cur as usize];
            let elapsed = step.began.map(|b| b.elapsed()).unwrap_or(Duration::ZERO);
            (step.label.clone(), human(elapsed))
        } else {
            (redku_i18n::t("Starting").to_string(), String::new())
        };
        let (l, r, gap) = span(&label, &took, in_w - 4);
        let spin = SPIN_FRAMES[inner.frame % SPIN_FRAMES.len()];
        let mut lines = vec![format!(
            "  {}  {}{}{}",
            inner.brand(&spin.to_string()),
            inner.bold(&l),
            pad(gap as i32),
            inner.dim(&r)
        )];

        let mut detail = inner.latest.clone();
        let mut tone = 0;
        match inner.watch.state.as_str() {
            "stalled" => {
                detail = redku_i18n::tf(
                    "no progress for %s · %s · Ctrl-C stops the update",
                    &[
                        &human(Duration::from_secs(inner.watch.quiet.max(0) as u64)),
                        &inner.watch.current,
                    ],
                );
                tone = 2;
            }
            "quiet" => {
                if !inner.watch.current.is_empty() {
                    detail = redku_i18n::tf(
                        "%s · quiet %s",
                        &[
                            &inner.watch.current,
                            &human(Duration::from_secs(inner.watch.quiet.max(0) as u64)),
                        ],
                    );
                }
                tone = 1;
            }
            _ => {}
        }
        if !detail.is_empty() {
            let clip_n = (in_w - 7).max(0) as usize;
            let d = clip(&detail, clip_n);
            let d = if tone == 2 {
                inner.amber(&d)
            } else {
                inner.dim(&d)
            };
            lines.push(format!("     {}{}", inner.dim("╰─ "), d));
        } else {
            lines.push(String::new());
        }
        lines.push(overall);
        inner.redraw(&lines);
    }

    fn header(&self, inner: &mut ConsoleInner) {
        let in_w = inner.inner_width();
        let word = "R E D K U";
        let right = inner.lane.clone();
        let gap = in_w
            - rune_count(word) as i32
            - rune_count(redku_i18n::t("update")) as i32
            - 4
            - rune_count(&right) as i32;
        inner.writeln_str("");
        let head_line = format!(
            "  {}  {}  {}{}{}",
            inner.bold(&inner.ramp(word, 0, rune_count(word) as i32)),
            inner.dim("·"),
            redku_i18n::t("update"),
            pad(gap),
            inner.dim(&right)
        );
        inner.writeln_str(&head_line);
        let third = in_w / 3;
        let rule = format!(
            "  {}{}",
            inner.ramp(&"─".repeat(third.max(0) as usize), 0, third),
            inner.dim(&"─".repeat((in_w - third).max(0) as usize))
        );
        inner.writeln_str(&rule);
        if !inner.release.is_empty() {
            let release = inner.release.clone();
            let painted = inner.dim(&release);
            inner.writeln_str(&format!("  {painted}"));
        }
        inner.writeln_str("");
    }

    fn index_of(inner: &ConsoleInner, key: &str) -> i32 {
        inner
            .steps
            .iter()
            .position(|s| s.key == key)
            .map(|i| i as i32)
            .unwrap_or(-1)
    }

    fn settle_through(&self, inner: &mut ConsoleInner, idx: usize) {
        let upto = idx.min(inner.steps.len());
        for i in 0..upto {
            if inner.steps[i].printed {
                continue;
            }
            if inner.steps[i].state == runstate::STEP_RUNNING
                || inner.steps[i].state == runstate::STEP_PENDING
            {
                if let Some(began) = inner.steps[i].began {
                    inner.steps[i].took = began.elapsed();
                }
                inner.steps[i].state = runstate::STEP_DONE.to_string();
            }
            let own = i as i32 == inner.cur;
            self.print_step(inner, i, own);
            if own {
                self.print_notes(inner);
            }
        }
    }

    fn print_step(&self, inner: &mut ConsoleInner, idx: usize, own: bool) {
        inner.steps[idx].printed = true;
        if inner.mode == ConMode::Plain {
            match inner.steps[idx].state.as_str() {
                runstate::STEP_SKIPPED => {
                    let label = inner.steps[idx].label.clone();
                    inner.writeln_str(&format!("    {}: {}", label, redku_i18n::t("skipped")));
                }
                runstate::STEP_FAILED => {
                    let label = inner.steps[idx].label.clone();
                    inner.writeln_str(&format!("    {}: {}", label, redku_i18n::t("failed")));
                }
                _ => {}
            }
            return;
        }
        let step = inner.steps[idx].clone();
        if step.open {
            let warn = own
                && inner
                    .notes
                    .iter()
                    .any(|n| matches!(n.kind, NoteKind::Warn | NoteKind::Err));
            if own {
                self.print_open_notes(inner);
            }
            let mut right = String::new();
            if step.took > Duration::ZERO {
                right = human(step.took);
            }
            if step.state == runstate::STEP_SKIPPED {
                right = redku_i18n::t("skipped").to_string();
            }
            let label = if step.piece_label.is_empty() {
                step.label.clone()
            } else {
                step.piece_label.clone()
            };
            let line = closing_piece_line(
                &step.state,
                step.pieces,
                &label,
                &right,
                inner.inner_width(),
            );
            let glyph = match step.state.as_str() {
                runstate::STEP_SKIPPED => inner.dim(&line.glyph),
                runstate::STEP_FAILED => inner.red(&line.glyph),
                _ => {
                    if warn {
                        inner.amber("!")
                    } else {
                        inner.green(&line.glyph)
                    }
                }
            };
            let text = if step.state == runstate::STEP_SKIPPED {
                inner.dim(&line.label)
            } else {
                line.label.clone()
            };
            let painted_branch = inner.dim(&format!("{} ", line.branch));
            let painted_right = inner.dim(&line.right);
            inner.println_line(&format!(
                "     {}{}  {}{}{}",
                painted_branch,
                glyph,
                text,
                pad(line.gap as i32),
                painted_right
            ));
            return;
        }
        let glyph = match step.state.as_str() {
            runstate::STEP_SKIPPED => inner.dim("–"),
            runstate::STEP_FAILED => inner.red("✗"),
            _ => {
                if own
                    && inner
                        .notes
                        .iter()
                        .any(|n| matches!(n.kind, NoteKind::Warn | NoteKind::Err))
                {
                    inner.amber("!")
                } else {
                    inner.green("✓")
                }
            }
        };
        let mut right = step.meta.clone();
        if step.took > Duration::ZERO {
            if !right.is_empty() {
                right.push_str("   ");
            }
            right.push_str(&human(step.took));
        }
        if step.state == runstate::STEP_SKIPPED {
            right = redku_i18n::t("skipped").to_string();
        }
        let (l, r, gap) = span(&step.label, &right, inner.inner_width() - 4);
        let label = if step.state == runstate::STEP_SKIPPED {
            inner.dim(&l)
        } else {
            l
        };
        let painted_right = inner.dim(&r);
        inner.println_line(&format!(
            "  {}  {}{}{}",
            glyph,
            label,
            pad(gap as i32),
            painted_right
        ));
    }

    fn print_notes(&self, inner: &mut ConsoleInner) {
        self.print_notes_tree(inner, true);
    }

    fn print_open_notes(&self, inner: &mut ConsoleInner) {
        self.print_notes_tree(inner, false);
    }

    fn print_notes_tree(&self, inner: &mut ConsoleInner, close_last: bool) {
        let notes = std::mem::take(&mut inner.notes);
        let hidden = std::mem::take(&mut inner.hidden);
        if inner.mode == ConMode::Plain {
            return; // plain mode printed each note as it came
        }
        let n = notes.len();
        let extra = if hidden > 0 {
            redku_i18n::tf("+%d more in the log", &[&hidden])
        } else {
            String::new()
        };
        let in_w = inner.inner_width();
        for (i, note) in notes.iter().enumerate() {
            let branch = if close_last && i == n - 1 && extra.is_empty() {
                "╰─ "
            } else {
                "├─ "
            };
            let mut text = clip(&note.text, (in_w - 9).max(0) as usize);
            text = match note.kind {
                NoteKind::Warn => format!("{} {}", inner.amber("!"), text),
                NoteKind::Err => format!("{} {}", inner.red("✗"), text),
                NoteKind::Ok => format!("{} {}", inner.green("✓"), inner.dim(&text)),
                NoteKind::Info => inner.dim(&text),
            };
            let painted_branch = inner.dim(branch);
            inner.println_line(&format!("     {}{}", painted_branch, text));
        }
        if !extra.is_empty() {
            let branch = if !close_last { "├─ " } else { "╰─ " };
            let painted = inner.dim(&format!("{branch}{extra}"));
            inner.println_line(&format!("     {painted}"));
        }
    }
}

impl ConsoleInner {
    // redraw replaces the complete animated region.
    fn redraw(&mut self, lines: &[String]) {
        self.clear_live();
        // autowrap off for the redraw: a line that ever outgrows the
        // terminal is cut at its edge instead of pushing the region a
        // row taller than the count the next clear walks back over.
        let joined = lines.join("\n");
        self.write_str(&format!("\x1b[?7l{joined}\x1b[?7h"));
        self.live = lines.len();
    }

    // bar draws a cells-wide gauge: the done part a vermilion-to-amber
    // ramp ending in a half cell, the rest a faint rule.
    fn bar(&self, frac: f64, cells: i32) -> String {
        let cells = cells.max(10);
        let frac = frac.clamp(0.0, 1.0);
        let full = (frac * cells as f64) as usize;
        let (head, rest) = if full < cells as usize {
            ("╸", cells as usize - full - 1)
        } else {
            ("", 0)
        };
        format!(
            "{}{}",
            self.ramp(&format!("{}{}", "━".repeat(full), head), 0, cells),
            self.dim(&"─".repeat(rest))
        )
    }
}

fn now_ms_fast() -> i64 {
    runstate::now_ms()
}

impl Console {
    // enter starts the step key, settling the one before it on screen.
    fn enter(&self, key: &str) {
        let mut inner = self.lock();
        let idx = Self::index_of(&inner, key);
        if idx < 0 {
            return;
        }
        let idx = idx as usize;
        self.settle_through(&mut inner, idx);
        inner.cur = idx as i32;
        inner.steps[idx].state = runstate::STEP_RUNNING.to_string();
        inner.steps[idx].began = Some(Instant::now());
        inner.steps[idx].printed = false;
        inner.latest = String::new();
        inner.watch = WatchState::default();
        match inner.mode {
            ConMode::Plain => {
                let label = inner.steps[idx].label.clone();
                inner.writeln_str(&format!("==> {label}"));
            }
            ConMode::Verbose => {
                inner.writeln_str("");
                let label = inner.steps[idx].label.clone();
                let line = format!("{}{}", inner.brand("==> "), inner.bold(&label));
                inner.writeln_str(&line);
            }
            ConMode::Live => {}
        }
    }

    // piecesOpen replaces the running step spinner with one permanent
    // source-build header.
    fn pieces_open(&self, view: &PieceView) {
        let mut inner = self.lock();
        if inner.mode == ConMode::Verbose {
            return;
        }
        let idx = Self::index_of(&inner, &view.step);
        if idx < 0 {
            return;
        }
        let idx = idx as usize;
        if inner.steps[idx].open {
            return;
        }
        inner.steps[idx].open = true;
        if inner.mode != ConMode::Live {
            return;
        }
        let right = if view.first {
            redku_i18n::t("building from source").to_string()
        } else {
            redku_i18n::tf(
                "%d pieces · usually %s",
                &[
                    &view.pieces.len(),
                    &human(Duration::from_millis(view.typical.max(0) as u64)),
                ],
            )
        };
        let label = inner.steps[idx].label.clone();
        let (l, r, gap) = span(&label, &right, inner.inner_width() - 4);
        let line = format!(
            "  {}  {}{}{}",
            inner.brand("◆"),
            inner.bold(&l),
            pad(gap as i32),
            inner.dim(&r)
        );
        inner.println_line(&line);
        if view.first {
            let explainer = crate::updater::pieces::first_build_explainer();
            for line in wrap_lines(&explainer, inner.inner_width() - 9) {
                let text = format!("     {}", inner.dim(&format!("│  {line}")));
                inner.println_line(&text);
            }
        }
    }

    // pieceSettled makes completed compiler work permanent above the
    // live region.
    fn piece_settled(&self, piece: &Piece) {
        let mut inner = self.lock();
        if inner.mode == ConMode::Verbose {
            return;
        }
        if inner.mode == ConMode::Plain {
            inner.writeln_str(&format!(
                "    {}: {}",
                piece.label,
                human(Duration::from_millis(piece.took.max(0) as u64))
            ));
            return;
        }
        if inner.cur < 0 {
            return;
        }
        let cur = inner.cur as usize;
        if !inner.steps[cur].open {
            return;
        }
        if piece.state == runstate::STEP_DONE {
            inner.steps[cur].pieces += 1;
        }
        inner.steps[cur].piece_label = piece.label.clone();
        let right = human(Duration::from_millis(piece.took.max(0) as u64));
        let glyph = match piece.state.as_str() {
            runstate::STEP_SKIPPED => inner.dim("–"),
            runstate::STEP_FAILED => inner.red("✗"),
            _ => inner.green("✓"),
        };
        let line = layout_piece_line("├─", "✓", &piece.label, &right, inner.inner_width());
        let label = if piece.state == runstate::STEP_SKIPPED {
            inner.dim(&line.label)
        } else {
            line.label.clone()
        };
        let painted_branch = inner.dim(&format!("{} ", line.branch));
        let painted_right = inner.dim(&line.right);
        inner.println_line(&format!(
            "     {}{}  {}{}{}",
            painted_branch,
            glyph,
            label,
            pad(line.gap as i32),
            painted_right
        ));
    }

    fn skip(&self, key: &str) {
        let mut inner = self.lock();
        if let Some(i) = inner.steps.iter().position(|s| s.key == key) {
            inner.steps[i].state = runstate::STEP_SKIPPED.to_string();
        }
    }

    fn snapshot(&self, id: &str) {
        if id.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if let Some(i) = inner.steps.iter().position(|s| s.key == "snapshot") {
            inner.steps[i].meta = format!("#{id}");
        }
    }

    // note keeps a line under the running step (deduplicated, capped).
    fn note(&self, kind: NoteKind, text: &str) {
        let mut inner = self.lock();
        match inner.mode {
            ConMode::Verbose => {
                let line = format!("{} {text}", inner.brand("▸"));
                inner.writeln_str(&line);
            }
            ConMode::Plain => {
                if inner.seen.insert(text.to_string()) {
                    let prefix = match kind {
                        NoteKind::Warn => "    ! ",
                        NoteKind::Err => "    x ",
                        _ => "    ",
                    };
                    inner.writeln_str(&format!("{prefix}{text}"));
                }
            }
            ConMode::Live => {
                if inner.seen.contains(text) {
                    return;
                }
                inner.seen.insert(text.to_string());
                if inner.cur < 0 {
                    let line = format!("  {}{}", inner.dim("· "), inner.dim(text));
                    inner.println_line(&line);
                    return;
                }
                inner.latest = text.to_string();
                if inner.notes.len() >= NOTE_CAP {
                    inner.hidden += 1;
                    return;
                }
                inner.notes.push(ConNote {
                    kind,
                    text: text.to_string(),
                });
            }
        }
    }

    fn loose(&self, line: &str) {
        let verbose = self.lock().mode == ConMode::Verbose;
        if verbose {
            println!("{} {line}", sys::brand("▸"));
            return;
        }
        self.note(NoteKind::Info, line);
    }

    fn activity(&self, line: &str) {
        let mut inner = self.lock();
        inner.latest = line.to_string();
        if inner.mode == ConMode::Verbose {
            let text = format!("▸ {line}");
            let painted = inner.dim(&text);
            inner.writeln_str(&painted);
        }
    }

    fn watch_update(&self, state: WatchState) {
        self.lock().watch = state;
    }

    // captured is one line the run's output gained, from the capture tail.
    fn captured(&self, line: &str) {
        if line.starts_with("▸ ") {
            return;
        }
        let marker = line.starts_with("::piece:: ");
        runstate::progress().observe(line);
        if marker {
            return;
        }
        let key = {
            let mut inner = self.lock();
            inner.tail.push(line.to_string());
            if inner.tail.len() > 8 {
                let excess = inner.tail.len() - 8;
                inner.tail.drain(..excess);
            }
            let key = if inner.cur >= 0 {
                inner.steps[inner.cur as usize].key.clone()
            } else {
                String::new()
            };
            inner.latest = line.to_string();
            key
        };
        if let Some((kind, text)) = classify_captured(&key, line) {
            self.note(kind, &text);
        }
    }

    // hold stops the animation for the rest of the run: something we did
    // not draw may be waiting on the terminal.
    pub fn hold(&self) {
        let mut inner = self.lock();
        if inner.mode == ConMode::Live && !inner.held {
            inner.clear_live();
            inner.held = true;
            let line = format!(
                "  {}  {}",
                inner.amber("!"),
                redku_i18n::t("sudo may ask for your password again below")
            );
            inner.writeln_str(&line);
        }
    }

    // ask puts a yes/no question on the terminal and returns the typed
    // answer.
    pub fn ask(&self, question: &str) -> String {
        let verbose = self.lock().mode == ConMode::Verbose;
        if verbose {
            print!("{question} ");
            let _ = io::stdout().flush();
            return read_answer();
        }
        {
            let mut inner = self.lock();
            inner.paused = true;
            inner.clear_live();
            let painted = inner.brand("?");
            inner.write_str(&format!("\x1b[?25h  {}  {question} ", painted));
        }
        let answer = read_answer();
        {
            let mut inner = self.lock();
            if inner.mode == ConMode::Live {
                inner.write_str("\x1b[?25l");
            }
            inner.paused = false;
        }
        answer
    }

    fn finish(&self) {
        self.flush_capture();
        let mut inner = self.lock();
        let count = inner.steps.len();
        self.settle_through(&mut inner, count);
        inner.clear_live();
        let total = human(inner.started.elapsed());
        let what = inner
            .footer
            .as_ref()
            .map(|footer| footer())
            .unwrap_or_default();
        if inner.mode == ConMode::Plain {
            inner.write_str(&format!(
                "Update complete in {total}. {what}\nLog: {}\n",
                upgradelog::update_log_path()
            ));
            return;
        }
        let in_w = inner.inner_width();
        inner.writeln_str("");
        let rule = inner.dim(&"─".repeat(in_w.max(0) as usize));
        inner.writeln_str(&format!("  {rule}"));
        let (l, r, gap) = span(redku_i18n::t("Redku is up to date"), &total, in_w - 4);
        let (painted_glyph, painted_label, painted_right) =
            (inner.green("✓"), inner.bold(&l), inner.dim(&r));
        inner.writeln_str(&format!(
            "  {}  {}{}{}",
            painted_glyph,
            painted_label,
            pad(gap as i32),
            painted_right
        ));
        if !what.is_empty() {
            let clipped = clip(&what, (in_w - 5).max(0) as usize);
            let painted = inner.brand(&clipped);
            inner.writeln_str(&format!("     {painted}"));
        }
        let painted = inner.dim(&format!("{}  ", redku_i18n::t("log")));
        inner.writeln_str(&format!(
            "     {}{}",
            painted,
            tilde_path(&upgradelog::update_log_path())
        ));
        inner.writeln_str("");
    }

    fn fail(&self, err: &str, snap: &str) {
        self.flush_capture();
        let mut inner = self.lock();
        inner.failed = true;
        let mut where_label = String::new();
        if inner.cur >= 0 {
            let idx = inner.cur as usize;
            where_label = inner.steps[idx].label.clone();
            self.settle_through(&mut inner, idx);
            if !inner.steps[idx].printed {
                if inner.steps[idx].began.is_some() {
                    inner.steps[idx].took = inner.steps[idx].began.unwrap().elapsed();
                }
                inner.steps[idx].state = runstate::STEP_FAILED.to_string();
                self.print_step(&mut inner, idx, true);
                self.print_notes(&mut inner);
            }
        }
        inner.clear_live();
        let stopped = err == runstate::ERR_STOPPED;
        if inner.mode == ConMode::Plain {
            if stopped {
                inner.write_str(&format!(
                    "Update stopped.\nLog: {}\n",
                    upgradelog::update_log_path()
                ));
            } else {
                inner.write_str(&format!(
                    "Update failed: {err}\nLog: {}\n",
                    upgradelog::update_log_path()
                ));
            }
            return;
        }
        let in_w = inner.inner_width();
        let total = human(inner.started.elapsed());
        inner.writeln_str("");
        let rule = inner.dim(&"─".repeat(in_w.max(0) as usize));
        inner.writeln_str(&format!("  {rule}"));
        let (mut title, glyph) = if stopped {
            (
                redku_i18n::t("Update stopped").to_string(),
                inner.amber("■"),
            )
        } else if !where_label.is_empty() {
            (
                redku_i18n::tf("Update failed while %s", &[&lower_first(&where_label)]),
                inner.red("✗"),
            )
        } else {
            (redku_i18n::t("Update failed").to_string(), inner.red("✗"))
        };
        let (l, r, gap) = span(&title, &total, in_w - 4);
        title = l;
        let painted_title = inner.bold(&title);
        let painted_right = inner.dim(&r);
        inner.writeln_str(&format!(
            "  {}  {}{}{}",
            glyph,
            painted_title,
            pad(gap as i32),
            painted_right
        ));
        if !stopped {
            for line in sys::wrap(err, in_w - 5, "").lines() {
                inner.writeln_str(&format!("     {line}"));
            }
            if !inner.tail.is_empty() && inner.mode == ConMode::Live {
                inner.writeln_str("");
                let label = redku_i18n::t("last output");
                let painted_label = inner.dim(label);
                inner.writeln_str(&format!("     {painted_label}"));
                let tail = inner.tail.clone();
                for ln in &tail {
                    let clipped = clip(ln, (in_w - 7).max(0) as usize);
                    let painted = inner.dim(&format!("│ {clipped}"));
                    inner.writeln_str(&format!("     {painted}"));
                }
            }
        }
        inner.writeln_str("");
        let painted_log = inner.dim(&format!("{}   ", redku_i18n::t("log")));
        inner.writeln_str(&format!(
            "     {}{}",
            painted_log,
            tilde_path(&upgradelog::update_log_path())
        ));
        if !snap.is_empty() {
            let painted_undo = inner.dim(&format!("{}  ", redku_i18n::t("undo")));
            let painted_cmd = inner.brand(&format!("redku rollback {snap}"));
            inner.writeln_str(&format!("     {}{}", painted_undo, painted_cmd));
        }
        inner.writeln_str("");
    }

    // handoff ends this process's share of the view before the exec into
    // the freshly installed binary.
    pub fn handoff(&self) {
        self.flush_capture();
        {
            let mut inner = self.lock();
            let mut last: i32 = -1;
            for (i, step) in inner.steps.iter().enumerate() {
                if step.state != runstate::STEP_PENDING {
                    last = i as i32;
                }
            }
            self.settle_through(&mut inner, (last + 1).max(0) as usize);
        }
        self.close();
    }

    /// Whether the closing failure card is on screen.
    pub fn reported(&self) -> bool {
        self.lock().failed
    }

    /// Stops the animation and returns the terminal. Safe to call twice.
    pub fn close(&self) {
        {
            let mut inner = self.lock();
            if inner.closed {
                return;
            }
            inner.closed = true;
            if inner.mode == ConMode::Live {
                inner.clear_live();
                inner.write_str("\x1b[?25h");
            }
        }
        let stop = self
            .stop_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(stop); // closing the sender ends the animation loop
        if let Some(handle) = self
            .animate_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
        let capture = self.cap.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut capture) = capture {
            capture.release();
        }
    }

    fn flush_capture(&self) {
        let cap = self.cap.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(capture) = cap.as_ref() {
            capture_flush(capture);
        }
    }
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn read_answer() -> String {
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    line.trim().to_lowercase()
}

/// Asks a yes/no question on the registered console, or plainly on
/// stdout when there is none.
#[allow(dead_code)] // called by the update slice's prompts
pub(crate) fn ask_console(question: &str) -> String {
    match runstate::con() {
        Some(console) => console.ask(question),
        None => {
            print!("{question} ");
            let _ = io::stdout().flush();
            read_answer()
        }
    }
}

// classifyCaptured picks out the captured lines worth a note. Pure.
pub(crate) fn classify_captured(step: &str, line: &str) -> Option<(NoteKind, String)> {
    if step == "doctor" {
        if let Some(rest) = line.strip_prefix("! ") {
            return Some((NoteKind::Warn, rest.to_string()));
        }
        if let Some(rest) = line.strip_prefix("✗ ") {
            return Some((NoteKind::Err, rest.to_string()));
        }
        if line == "✓ all checks passed" {
            return Some((
                NoteKind::Ok,
                line.strip_prefix("✓ ").unwrap_or(line).to_string(),
            ));
        }
        if line.starts_with("✓ ") && line.ends_with("(fixed)") {
            return Some((
                NoteKind::Ok,
                line.strip_prefix("✓ ").unwrap_or(line).to_string(),
            ));
        }
        return None;
    }
    let low = line.to_lowercase();
    if low.starts_with("error:") {
        return Some((NoteKind::Err, line["error:".len()..].trim().to_string()));
    }
    if low.starts_with("warning:") {
        if low.contains(" is newer than ") {
            return None;
        }
        return Some((NoteKind::Warn, line["warning:".len()..].trim().to_string()));
    }
    if low.starts_with("note:") {
        return Some((NoteKind::Info, line["note:".len()..].trim().to_string()));
    }
    if low.contains(".pacnew") || low.contains(".pacsave") {
        return Some((NoteKind::Warn, line.to_string()));
    }
    let detail = crate::updater::upgradelog::pacman_detail(line);
    if !detail.is_empty() {
        return Some((NoteKind::Err, detail));
    }
    None
}

impl runstate::Console for Console {
    fn begin(&self, shown: &[RunStep], resumed: bool, started_ms: i64) {
        let mut inner = self.lock();
        inner.steps = shown
            .iter()
            .map(|s| ConStep {
                key: s.key.clone(),
                label: s.label.clone(),
                state: s.state.clone(),
                began: None,
                took: Duration::from_millis(s.took.max(0) as u64),
                meta: String::new(),
                printed: resumed && s.state != runstate::STEP_PENDING,
                open: false,
                pieces: 0,
                piece_label: String::new(),
            })
            .collect();
        if started_ms > 0 {
            inner.started = instant_from_unix_ms(started_ms);
        }
        if resumed {
            return;
        }
        match inner.mode {
            ConMode::Live | ConMode::Verbose => self.header(&mut inner),
            ConMode::Plain => {
                let lane = inner.lane.clone();
                inner.writeln_str(&format!("Redku update · {lane}"));
            }
        }
    }

    fn enter(&self, key: &str) {
        self.enter(key);
    }

    fn skip(&self, key: &str) {
        self.skip(key);
    }

    fn note(&self, kind: NoteKind, line: &str) {
        self.note(kind, line);
    }

    fn activity(&self, line: &str) {
        self.activity(line);
    }

    fn loose(&self, line: &str) {
        self.loose(line);
    }

    fn piece_settled(&self, piece: Piece) {
        self.piece_settled(&piece);
    }

    fn pieces_open(&self, view: PieceView) {
        self.pieces_open(&view);
    }

    fn watch_update(&self, state: WatchState) {
        self.watch_update(state);
    }

    fn finish(&self) {
        self.finish();
    }

    fn fail(&self, err: &str, snapshot: &str) {
        self.fail(err, snapshot);
    }

    fn snapshot(&self, id: &str) {
        self.snapshot(id);
    }

    fn close(&self) {
        self.close();
    }

    fn reported(&self) -> bool {
        self.reported()
    }

    fn hold(&self) {
        self.hold();
    }
}

fn instant_from_unix_ms(ms: i64) -> Instant {
    let now = Instant::now();
    let delta = runstate::now_ms() - ms;
    if delta <= 0 {
        now
    } else {
        now.checked_sub(Duration::from_millis(delta as u64))
            .unwrap_or(now)
    }
}

/// An update failure the console already showed in full; main exits
/// non-zero without repeating it.
#[derive(Debug, Clone)]
pub struct ReportedError {
    pub message: String,
}

impl std::fmt::Display for ReportedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl ReportedError {
    pub fn reported(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::sys::testenv::temp_dir;
    use crate::updater::watch::Watchdog;

    // What the run prints reaches the curated view only in the few shapes
    // a person must see; the rest stays in the log.
    #[test]
    fn classify_captured_keeps_signal_only() {
        // (kind, text) expected; None = no note
        let cases = [
            (
                "packages",
                "error: failed to commit transaction (conflicting files)",
                Some((NoteKind::Err, "failed to commit transaction (conflicting files)")),
            ),
            (
                "packages",
                "warning: /etc/foo.conf installed as /etc/foo.conf.pacnew",
                Some((NoteKind::Warn, "/etc/foo.conf installed as /etc/foo.conf.pacnew")),
            ),
            (
                "packages",
                "warning: zstd: local (1.5.7-3) is newer than cachyos-v3 (1.5.7-2)",
                None,
            ),
            (
                "snapshot",
                "note: snapper not installed; skipping pre-update snapshot",
                Some((
                    NoteKind::Info,
                    "snapper not installed; skipping pre-update snapshot",
                )),
            ),
            (
                "deploy",
                "CMake Warning at /usr/lib/cmake/Qt6/QtPublicDependencyHelpers.cmake:339 (message):",
                None,
            ),
            ("deploy", "installed /home/u/.local/bin/redku-shell", None),
            ("packages", "core is up to date", None),
            // pacman's --noconfirm conflict, verbatim from a CachyOS run:
            // both shapes normalize to the same pair, so one note.
            (
                "packages",
                ":: limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict. Remove limine-entry-tool? [y/N] error: unresolvable package conflicts detected",
                Some((
                    NoteKind::Err,
                    "limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict",
                )),
            ),
            (
                "packages",
                ":: limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict",
                Some((
                    NoteKind::Err,
                    "limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict",
                )),
            ),
            (
                "packages",
                ":: rust-1:1.99.0-1 and rustup-1.29.1-1 are in conflict (cargo). Remove rustup? [y/N] error: unresolvable package conflicts detected",
                Some((
                    NoteKind::Err,
                    "rust-1:1.99.0-1 and rustup-1.29.1-1 are in conflict",
                )),
            ),
            (
                "packages",
                ":: unable to satisfy dependency 'qt6-base=6.12.0' required by quickshell",
                Some((
                    NoteKind::Err,
                    "unable to satisfy dependency 'qt6-base=6.12.0' required by quickshell",
                )),
            ),
            ("packages", ":: Synchronizing package databases...", None),
            ("packages", ":: Proceed with installation? [Y/n]", None),
            ("doctor", "! orphaned packages", Some((NoteKind::Warn, "orphaned packages"))),
            (
                "doctor",
                "✓ stale pacman lock (fixed)",
                Some((NoteKind::Ok, "stale pacman lock (fixed)")),
            ),
            (
                "doctor",
                "✓ all checks passed",
                Some((NoteKind::Ok, "all checks passed")),
            ),
            ("doctor", "✓ swap is out of snapshots", None),
            ("deploy", "! not a doctor finding", None),
            // a doctor finding about .pacnew files is one warning, not two
            (
                "doctor",
                "! pending config (.pacnew)",
                Some((NoteKind::Warn, "pending config (.pacnew)")),
            ),
            (
                "doctor",
                "2 pending config update(s) (.pacnew) need review",
                None,
            ),
        ];
        for (step, line, want) in cases {
            let got = classify_captured(step, line);
            match want {
                None => assert!(
                    got.is_none(),
                    "classifyCaptured({step:?}, {line:?}) = {got:?}, want none"
                ),
                Some((kind, text)) => {
                    let (got_kind, got_text) = got.unwrap_or_else(|| {
                        panic!("classifyCaptured({step:?}, {line:?}) = none, want ({kind:?}, {text:?})")
                    });
                    assert_eq!(got_kind, kind, "kind for {line:?}");
                    assert_eq!(got_text, text, "text for {line:?}");
                }
            }
        }
    }

    #[test]
    fn piece_line_layout_keeps_status_visible() {
        let label = "Redku.Blobs, the frame renderer";
        let right = "━━━━━━╸──────  62%  8s / ~12s";
        for width in [100, 50] {
            let line = layout_piece_line("├─", "⠹", label, right, width);
            let got = line.text();
            assert!(
                got.chars().count() <= width as usize,
                "width {width} line is {} columns: {got:?}",
                got.chars().count()
            );
            assert!(
                got.ends_with(right),
                "width {width} lost right side: {got:?}"
            );
            if width == 50 {
                assert!(
                    line.label.contains('…'),
                    "width 50 did not clip label: {got:?}"
                );
            }
            if width == 100 {
                assert_eq!(line.label, label, "width 100 clipped label: {got:?}");
            }
        }
    }

    #[test]
    fn closing_piece_line_text() {
        let ok = closing_piece_line(runstate::STEP_DONE, 4, "", "12s", 100).text();
        assert!(ok.contains("╰─ ✓  4 pieces built"), "ok close = {ok:?}");
        assert!(ok.ends_with("12s"), "ok close = {ok:?}");
        let failed = closing_piece_line(runstate::STEP_FAILED, 3, "Redku.Blobs", "8s", 50).text();
        assert!(
            failed.contains("╰─ ✗  stopped while building Redku.Blobs"),
            "failed close = {failed:?}"
        );
        assert!(
            failed.chars().count() <= 50,
            "failed close is {} columns: {failed:?}",
            failed.chars().count()
        );
    }

    // The watchdog names the work a child is doing, not the wrapper
    // around it, and flags a package manager in the tree. The fake
    // package manager is a shell under the name pacman blocked on a read
    // from a pipe the test holds open.
    #[test]
    fn watchdog_names_the_work_in_its_tree() {
        let dir = temp_dir("watchdog-pacman");
        let pacman = dir.join("pacman");
        if std::os::unix::fs::symlink("/bin/sh", &pacman).is_err() {
            return;
        }
        let mut child = match std::process::Command::new("sh")
            .args(["-c", &format!("{} -c 'read _' 5", pacman.display())])
            .stdin(std::process::Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return,
        };
        let stdin = child.stdin.take();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut watchdog = Watchdog::new(std::process::id() as i32);
        let mut state = WatchState::default();
        while std::time::Instant::now() < deadline {
            state = watchdog.sample(runstate::now_ms());
            if state.pkg {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            state.pkg,
            "sample = {state:?}, want the pacman child flagged"
        );
        assert!(
            state.current.starts_with("pacman "),
            "sample = {state:?}, want the pacman child named"
        );
        assert_eq!(
            state.state, "working",
            "fresh activity read as {}",
            state.state
        );
    }

    // Under capture a child's stdout and stderr land in the log and reach
    // the tail line by line, and release gives the descriptors back.
    #[test]
    fn capture_routes_child_output_to_the_log() {
        let dir = temp_dir("capture-route");
        let log_path = dir.join("update-log.txt");
        let before = std::fs::read_link("/proc/self/fd/1").unwrap_or_default();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&log_path)
            .unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let on_line: Arc<dyn Fn(String) + Send + Sync> =
            Arc::new(move |line: String| recorded.lock().unwrap().push(line));
        let Some(mut capture) = start_capture(log, on_line) else {
            return; // descriptors cannot be redirected here
        };
        let run = std::process::Command::new("sh")
            .args([
                "-c",
                "printf 'out line\\r\\n'; printf 'err \\033[1mline\\033[0m\\n' >&2",
            ])
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .status();
        capture.release();
        let after = std::fs::read_link("/proc/self/fd/1").unwrap_or_default();
        run.expect("child sh failed to run");
        let body = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            body.contains("out line") && body.contains("err"),
            "log = {body:?}, want both streams"
        );
        let seen = seen.lock().unwrap().clone();
        let joined = seen.join("|");
        assert!(
            joined.contains("out line") && joined.contains("err line"),
            "tail = {seen:?}, want each line once, escapes stripped"
        );
        assert_eq!(after, before, "fd 1 after release should be restored");
    }
}
