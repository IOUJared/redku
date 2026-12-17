//! Lockscreen page for the GPUI Hub, mirroring
//! `ryoku/hub/quickshell/pages/LockscreenPage.qml`.
//!
//! The QML page is three concerns in one scroll: the qylock skin gallery
//! (`redku-hub lock list|set`, live preview via `redku-qylock-lock`), the
//! collapsible "Sign-in, Fingerprint & Security key" settings card
//! (keyring mode via `redku keyring`, fingerprint sensor + PAM targets via
//! fprintd files and `redku-host auth fingerprint`, passkeys via
//! `redku security-key`), and the enrolled-print/passkey lists. There are
//! no `lock.*` daemon settings keys on this page (the clock-format flag
//! the backend's greeter path reads lives in shell.json and is edited on
//! the General page), so nothing here patches `settings.*`.
//!
//! Slice deviations from the QML page, following the other GPUI pages:
//! state loads synchronously in `new` and most actions run to completion
//! inside their click handler (the sibling pages' established model).
//! Enroll/verify stream into the modal (stage ring, log tail, headline)
//! like QML, and the fingerprint confirms auto-disarm after 3s. The
//! collapsible settings card stacks its sections vertically
//! instead of QML's two inner columns. Skin tiles are list rows with
//! explicit APPLY SKIN / PREVIEW buttons instead of the masonry grid with
//! GIF heroes and tile-click apply; the preview path from the backend is
//! shown as text and PREVIEW still launches the real lock. The rail
//! search filter (`hub.query`) is not available to GPUI pages, so skins
//! are unfiltered. Security-key enrollment
//! spawns the same terminal command as QML but without the 2.5s poll
//! loop; use RETRY SECURITY KEY after finishing setup. `greeterPending`
//! is set when `lock set` succeeds instead of only while the QML process
//! still runs (its Exit handler clears it before the prompt resolves).

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, img, prelude::*, px, rgba, Bounds, ClickEvent, Context, Div, ElementId, Entity,
    FontWeight, KeyDownEvent, ObjectFit, PathBuilder, Pixels, Point, Render, ScrollHandle,
    Stateful, Subscription, Window,
};
use serde_json::{json, Map, Value};

use crate::backend;
use crate::text_field::TextField;
use redku_i18n::t;

// Palette shared with main.rs.
const ACCENT: u32 = 0x7aa2f7ff;
const ON_ACCENT: u32 = 0x10131aff;
const BG: u32 = 0x1a1d24ff;
const PANEL: u32 = 0x21252fff;
const LINE: u32 = 0x2a2e3aff;
const FIELD_BORDER: u32 = 0x3b4252ff;
const TRACK: u32 = 0x2e3444ff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const FAINT: u32 = 0x565f89ff;
const ERR: u32 = 0xe06c75ff;

const LOCK_LAUNCHER: &str = "redku-qylock-lock";

// ---------------------------------------------------------------------------
// Small process/file helpers. The backend module only runs `redku-hub`;
// the QML page shells out to `redku`, `redku-host`, fprintd tools and
// plain files, so those run here directly.
// ---------------------------------------------------------------------------

fn run_capture(program: &str, args: &[&str]) -> (i32, String, String) {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

fn run_capture_vec(program: &str, args: &[String]) -> (i32, String, String) {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

/// Runs a command with stdin fed (keyring passwords never travel via argv,
/// QML `ksetProc` with `stdinEnabled`).
fn run_capture_stdin(program: &str, args: &[&str], stdin_data: &str) -> (i32, String, String) {
    use std::io::Write;
    let spawned = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(err) => return (1, String::new(), err.to_string()),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_data.as_bytes());
    }
    match child.wait_with_output() {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

fn spawn_detached(program: &str, args: &[&str]) -> Result<(), String> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("{program}: {err}"))
}

fn user_name() -> String {
    std::env::var("USER")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "traveler".to_string())
}

fn home_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

/// QML hardcodes `$HOME/.config/qylock` for the fingerprint toggle and
/// the finger-name map.
fn home_qylock_dir() -> std::path::PathBuf {
    home_dir().join(".config").join("qylock")
}

/// QML resolves the auth-retry toggle under `${XDG_CONFIG_HOME:-$HOME/.config}`.
fn xdg_qylock_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("qylock")
}

fn read_qylock_trim(dir: &std::path::Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name))
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

fn write_qylock_file(dir: &std::path::Path, name: &str, content: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    std::fs::write(dir.join(name), format!("{content}\n")).map_err(|err| err.to_string())
}

fn field_text(field: &Entity<TextField>, cx: &mut Context<LockscreenPage>) -> String {
    field.read(cx).text.clone()
}

fn set_field_text(field: &Entity<TextField>, cx: &mut Context<LockscreenPage>, text: &str) {
    field.update(cx, |field, _cx| field.text = text.to_string());
}

fn make_field(
    cx: &mut Context<LockscreenPage>,
    placeholder: &str,
    initial: &str,
) -> Entity<TextField> {
    let field = cx.new(|cx| TextField::new(cx, placeholder));
    if !initial.is_empty() {
        field.update(cx, |field, _cx| field.text = initial.to_string());
    }
    field
}

fn make_password_field(
    cx: &mut Context<LockscreenPage>,
    placeholder: &str,
    initial: &str,
) -> Entity<TextField> {
    let field = cx.new(|cx| TextField::new_password(cx, placeholder));
    if !initial.is_empty() {
        field.update(cx, |field, _cx| field.text = initial.to_string());
    }
    field
}

// ---------------------------------------------------------------------------
// Pure parsers mirroring the QML handlers (unit-tested below).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
struct FingerList {
    device: String,
    device_name: String,
    fingers: Vec<String>,
    ready: bool,
    daemon: bool,
}

/// Port of `fparseList`: device path + sensor name out of `fprintd-list`
/// text, enrolled finger names from `- #N:` lines, and the ready/daemon
/// gates (a reader exists only when a device is actually reported).
fn parse_fingerprint_list(text: &str) -> FingerList {
    let mut out = FingerList::default();
    if let Some(idx) = text.find("Using device") {
        if let Some(token) = text[idx + "Using device".len()..].split_whitespace().next() {
            out.device = token.to_string();
        }
    }
    // "… on <name> (press|swipe):" — QML's /on (.+?) \((?:press|swipe)\):/.
    if let Some(idx) = text.find(" on ") {
        let rest = &text[idx + 4..];
        if let Some(end) = rest.find(" (") {
            let tail = &rest[end + 2..];
            if tail.starts_with("press") || tail.starts_with("swipe") {
                out.device_name = rest[..end].trim().to_string();
            }
        }
    }
    for line in text.lines() {
        let s = line.trim();
        if s.starts_with("- #") {
            if let Some(idx) = s.find(':') {
                out.fingers.push(s[idx + 1..].trim().to_string());
            }
        }
    }
    let n_devices: i64 = text
        .split("found")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|token| token.parse().ok())
        .unwrap_or(0);
    out.ready = text.contains("Using device") || text.contains("Device at") || n_devices > 0;
    out.daemon = out.ready && !text.trim().is_empty() && !text.contains("no devices");
    out
}

/// The finger key out of a completed enroll's output, normalised from
/// fprintd's spaced form back to the hyphenated D-Bus name (QML onExited).
fn enroll_finger_name(output: &str) -> Option<String> {
    let idx = output.find("Enrolling")?;
    let rest = output[idx + "Enrolling".len()..].trim_start();
    let rest = rest.trim_start_matches('"');
    let end = rest.find(['"', '.', '\n']).unwrap_or(rest.len());
    let candidate = rest[..end].trim();
    if candidate.is_empty() || !candidate.to_lowercase().contains("finger") {
        return None;
    }
    Some(
        candidate
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase(),
    )
}

/// The status tokens one output chunk carries (QML fpump's
/// /(?:Enroll result|Verify result):\s*([a-z0-9-]+)/gi), in order.
fn parse_result_tokens(chunk: &str) -> Vec<String> {
    let lower = chunk.to_lowercase();
    let mut out = Vec::new();
    let mut rest = lower.as_str();
    loop {
        let next_enroll = rest.find("enroll result:");
        let next_verify = rest.find("verify result:");
        let (idx, prefix_len) = match (next_enroll, next_verify) {
            (Some(a), Some(b)) => {
                if a <= b {
                    (a, "enroll result:".len())
                } else {
                    (b, "verify result:".len())
                }
            }
            (Some(a), None) => (a, "enroll result:".len()),
            (None, Some(b)) => (b, "verify result:".len()),
            (None, None) => break,
        };
        let after = &rest[idx + prefix_len..];
        let token: String = after
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if !token.is_empty() {
            out.push(token);
        }
        rest = &rest[idx + prefix_len..];
    }
    out
}

/// QML fappendTerm: trim, drop "Using device" lines, join with newline.
fn append_term_text(term: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return term.to_string();
    }
    let kept: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.to_lowercase().starts_with("using device"))
        .collect();
    if kept.is_empty() {
        return term.to_string();
    }
    format!("{term}{}\n", kept.join("\n"))
}

/// QML ftail: the last two log lines, padded with blanks.
fn term_tail(term: &str) -> [String; 2] {
    let lines: Vec<&str> = term.trim().lines().collect();
    let mut out = [String::new(), String::new()];
    if lines.len() >= 2 {
        out[0] = lines[lines.len() - 2].to_string();
        out[1] = lines[lines.len() - 1].to_string();
    } else if lines.len() == 1 {
        out[1] = lines[0].to_string();
    }
    out
}

/// The busctl num-enroll-stages reply (`i 12`), or 0 when unreadable
/// (QML fstagesProc's /i\s+(\d+)/).
fn parse_stages_total(output: &str) -> u32 {
    let tokens: Vec<&str> = output.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if *token == "i" {
            if let Some(next) = tokens.get(index + 1) {
                return next.parse().unwrap_or(0);
            }
        }
    }
    0
}

/// QML fheadline(mode, status): the modal's guidance line.
fn fp_headline(mode: &str, status: &str) -> String {
    let retry = [
        ("retry-scan", "Scan didn't read cleanly — touch again"),
        (
            "swipe-too-short",
            "Too short — hold your finger on the sensor",
        ),
        ("too-fast", "Too fast — slow down and press again"),
        ("finger-not-centered", "Center your finger on the sensor"),
        ("remove-and-retry", "Lift your finger, then touch again"),
    ];
    let prefix = if mode == "enroll" {
        "enroll-"
    } else {
        "verify-"
    };
    let s = status.strip_prefix(prefix).unwrap_or(status);
    if mode == "enroll" {
        match s {
            "" => return "Touch the sensor".to_string(),
            "stage-passed" => return "Stage captured — lift and touch again".to_string(),
            "completed" => return "Enrolled".to_string(),
            "data-full" => return "Sensor storage is full".to_string(),
            "duplicate" => return "That print is already on the sensor".to_string(),
            "failed" => return "The sensor gave up — try again".to_string(),
            _ => {}
        }
    } else {
        match s {
            "" => return "Touch the sensor".to_string(),
            "match" => return "Match".to_string(),
            "no-match" => return "No match".to_string(),
            "failed" | "unknown-error" => return "Verification failed — try again".to_string(),
            _ => {}
        }
    }
    if s == "disconnected" {
        return "Sensor disconnected".to_string();
    }
    for (key, label) in retry {
        if s == key {
            return label.to_string();
        }
    }
    "Touch the sensor".to_string()
}

/// Messages from the streaming fprintd process thread to the poll tick.
enum FpMsg {
    Line(u64, String),
    Exited(u64, i32, String, String),
}

/// Spawns the fprintd CLI with piped streams; reader threads forward
/// lines as they arrive and accumulate the full output, the supervisor
/// thread reports the exit once both pipes hit EOF.
fn spawn_fp_process(gen: u64, mut child: Child, tx: mpsc::Sender<FpMsg>) {
    fn read_stream<R: Read>(stream: R, gen: u64, tx: mpsc::Sender<FpMsg>) -> String {
        let mut acc = String::new();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    acc.push_str(&line);
                    let _ = tx.send(FpMsg::Line(gen, line.clone()));
                }
            }
        }
        acc
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let tx_out = tx.clone();
    let out_handle =
        stdout.map(|stream| std::thread::spawn(move || read_stream(stream, gen, tx_out)));
    let tx_err = tx.clone();
    let err_handle =
        stderr.map(|stream| std::thread::spawn(move || read_stream(stream, gen, tx_err)));
    std::thread::spawn(move || {
        let status = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
        let out_text = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        let err_text = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        let _ = tx.send(FpMsg::Exited(gen, status, out_text, err_text));
    });
}

fn friendly_name(names: &Map<String, Value>, finger: &str) -> String {
    names
        .get(finger)
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| finger.replace('-', " "))
}

/// `credentialIds` entries are objects (`{id, label?}`) in QML; tolerate
/// bare strings/numbers the same way the row template would read `.id`.
fn credential_id(entry: &Value) -> String {
    match entry {
        Value::Object(_) => entry
            .get("id")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn credential_label(entry: &Value) -> String {
    if let Some(label) = entry.get("label").and_then(|v| v.as_str()) {
        if !label.is_empty() {
            return label.to_string();
        }
    }
    format!("Security key {}", credential_id(entry))
}

// ---------------------------------------------------------------------------
// Shared hand-rolled widgets, styled after main.rs / page_global.rs.
// ---------------------------------------------------------------------------

/// The fingerprint stage ring (QML FpRing): a full track plus either
/// the progress sweep or, while the total is unknown/spinning, a
/// rotating quarter sweep. Angles run clockwise from the top.
fn fp_ring(spin: bool, frac: f32, spin_deg: f32) -> gpui::AnyElement {
    fn point_at(center: Point<Pixels>, r: f32, deg: f32) -> Point<Pixels> {
        let rad = deg.to_radians();
        Point {
            x: center.x + px(r * rad.sin()),
            y: center.y - px(r * rad.cos()),
        }
    }
    canvas(
        move |_bounds, _window, _cx| (spin, frac, spin_deg),
        move |bounds: Bounds<Pixels>, state: (bool, f32, f32), window: &mut Window, _cx| {
            let (spin, frac, spin_deg) = state;
            let center = Point {
                x: bounds.origin.x + bounds.size.width / 2.0,
                y: bounds.origin.y + bounds.size.height / 2.0,
            };
            let r = (bounds.size.width.min(bounds.size.height) / 2.0 - px(4.)).max(px(2.));
            let radius = Point { x: r, y: r };
            let full = |window: &mut Window| {
                for start in [0.0f32, 180.0] {
                    let mut builder = PathBuilder::stroke(px(3.));
                    builder.move_to(point_at(center, f32::from(r), start));
                    builder.arc_to(
                        radius,
                        px(0.),
                        false,
                        true,
                        point_at(center, f32::from(r), start + 180.0),
                    );
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, rgba(LINE));
                    }
                }
            };
            full(window);
            if spin {
                let mut builder = PathBuilder::stroke(px(3.));
                builder.move_to(point_at(center, f32::from(r), spin_deg));
                builder.arc_to(
                    radius,
                    px(0.),
                    false,
                    true,
                    point_at(center, f32::from(r), spin_deg + 90.0),
                );
                if let Ok(path) = builder.build() {
                    window.paint_path(path, rgba(TEXT));
                }
            } else if frac > 0.0 {
                let sweep = (frac * 360.0).max(2.0);
                let mut builder = PathBuilder::stroke(px(3.));
                builder.move_to(point_at(center, f32::from(r), 0.0));
                builder.arc_to(
                    radius,
                    px(0.),
                    sweep > 180.0,
                    true,
                    point_at(center, f32::from(r), sweep),
                );
                if let Ok(path) = builder.build() {
                    window.paint_path(path, rgba(TEXT));
                }
            }
        },
    )
    .w(px(108.))
    .h(px(108.))
    .into_any()
}

fn section_header(title: &str) -> gpui::AnyElement {
    div()
        .pt_2()
        .pb_1()
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgba(ACCENT))
        .child(title.to_string())
        .into_any()
}

fn error_line(text: &str) -> gpui::AnyElement {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgba(ERR))
        .child(text.to_string())
        .into_any()
}

fn small_button(
    id: String,
    label: &str,
    primary: bool,
    dimmed: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    let button = div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(if primary { ACCENT } else { FIELD_BORDER }))
        .bg(rgba(if primary { ACCENT } else { BG }))
        .text_color(rgba(if primary { ON_ACCENT } else { TEXT }))
        .on_click(on_click)
        .child(label.to_string());
    if dimmed {
        button.opacity(0.45).into_any()
    } else {
        button.into_any()
    }
}

fn toggle_control(
    id: String,
    on: bool,
    dimmed: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    let track = div()
        .id(id)
        .w(px(52.))
        .h(px(28.))
        .rounded_full()
        .cursor_pointer()
        .flex()
        .items_center()
        .px_1()
        .bg(rgba(if on { ACCENT } else { TRACK }))
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .on_click(on_click);
    let track = if on {
        track.justify_end()
    } else {
        track.justify_start()
    };
    let track = track.child(div().size(px(20.)).rounded_full().bg(rgba(0xffffffff)));
    if dimmed {
        track.opacity(0.45).into_any()
    } else {
        track.into_any()
    }
}

/// Label + consequence on the left, control pinned right (the QML
/// settings rows' grammar).
fn toggle_row(
    label: &str,
    desc: &str,
    on: bool,
    dimmed: bool,
    id: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    let mut left = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_color(rgba(TEXT)).child(label.to_string()));
    if !desc.is_empty() {
        left = left.child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(desc.to_string()),
        );
    }
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_4()
        .px_3()
        .py_2()
        .child(left)
        .child(toggle_control(id, on, dimmed, on_click))
        .into_any()
}

/// A selectable chip: accent fill when selected.
fn chip_button(id: impl Into<ElementId>, label: &str, selected: bool, busy: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(if selected { ACCENT } else { FIELD_BORDER }))
        .bg(rgba(if selected { ACCENT } else { BG }))
        .text_color(rgba(if selected { ON_ACCENT } else { DIM }))
        .child(if busy {
            format!("{label}…")
        } else {
            label.to_string()
        })
}

// ---------------------------------------------------------------------------
// Skin model (`redku-hub lock list`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Skin {
    slug: String,
    name: String,
    theme: String,
    preview: String,
    summary: String,
    blurb: String,
    tags: Vec<String>,
    #[allow(dead_code)] // mirrors the backend row; the page tracks the active slug separately
    active: bool,
}

/// Gallery column count by page width (QML `cols`).
fn cols_for_width(width: f32) -> usize {
    if width >= 1320.0 {
        4
    } else if width >= 980.0 {
        3
    } else if width >= 640.0 {
        2
    } else {
        1
    }
}

/// Greedy masonry grouping (QML buildColumns): each tile drops into
/// the shortest column, height estimated from blurb length.
fn build_columns(skins: &[Skin], cols: usize) -> Vec<Vec<Skin>> {
    let cols = cols.max(1);
    let mut columns: Vec<Vec<Skin>> = vec![Vec::new(); cols];
    let mut heights = vec![0u32; cols];
    for skin in skins {
        let est = 300 + (skin.blurb.len() as u32).div_ceil(30) * 16;
        let mut min = 0usize;
        for j in 1..cols {
            if heights[j] < heights[min] {
                min = j;
            }
        }
        columns[min].push(skin.clone());
        heights[min] += est + 16;
    }
    columns
}

/// The gallery filter haystack (QML `shown`): name, theme, slug,
/// summary, blurb and tags all match the query.
fn skin_matches_query(skin: &Skin, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {} {} {}",
        skin.name,
        skin.theme,
        skin.slug,
        skin.summary,
        skin.blurb,
        skin.tags.join(" ")
    )
    .to_lowercase();
    hay.contains(&q)
}

/// The backend preview value as a filesystem path (`file://` URLs and
/// plain paths both occur).
fn skin_preview_path(preview: &str) -> Option<std::path::PathBuf> {
    let raw = preview.trim();
    if raw.is_empty() {
        return None;
    }
    let path = raw.strip_prefix("file://").unwrap_or(raw);
    let path = path.replace("%20", " ");
    Some(std::path::PathBuf::from(path))
}

/// Messages from the streaming `lock set` process.
enum SkinMsg {
    Line(String),
    Exited(i32, String),
}

/// Runs `redku-hub lock set <slug>` with piped stdout lines forwarded
/// and stderr accumulated for the exit report.
fn spawn_lock_set(tx: mpsc::Sender<SkinMsg>, slug: &str) {
    let spawned = Command::new(backend::hub_bin())
        .args(["lock", "set", slug])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(_) => {
            let _ = tx.send(SkinMsg::Exited(1, "could not start lock set".to_string()));
            return;
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let tx_out = tx.clone();
    let out_handle = stdout.map(|stream| {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let _ = tx_out.send(SkinMsg::Line(line.clone()));
                    }
                }
            }
        })
    });
    let err_handle = stderr.map(|stream| {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut acc = String::new();
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
            acc
        })
    });
    std::thread::spawn(move || {
        let status = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
        if let Some(handle) = out_handle {
            let _ = handle.join();
        }
        let err_text = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        let _ = tx.send(SkinMsg::Exited(status, err_text));
    });
}

/// Records a container's painted bounds each frame (the page_gpu
/// BoundsRecorder pattern), for the gallery column count.
struct WidthRecorder {
    inner: gpui::Stateful<gpui::Div>,
    cell: std::rc::Rc<std::cell::RefCell<f32>>,
}

impl gpui::Element for WidthRecorder {
    type RequestLayoutState = <gpui::Stateful<gpui::Div> as gpui::Element>::RequestLayoutState;
    type PrepaintState = <gpui::Stateful<gpui::Div> as gpui::Element>::PrepaintState;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        *self.cell.borrow_mut() = f32::from(bounds.size.width);
        self.inner
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.inner.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

fn skin_from_value(value: &Value) -> Option<Skin> {
    let slug = value.get("slug")?.as_str()?.to_string();
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&slug)
        .to_string();
    Some(Skin {
        slug,
        name,
        theme: value
            .get("theme")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        preview: value
            .get("preview")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        summary: value
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        blurb: value
            .get("blurb")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        tags: value
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        active: value
            .get("active")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

// ---------------------------------------------------------------------------
// Page state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct KeyringState {
    mode: String, // unlock-on-login | never-ask | ask
    daemon_alive: bool,
    notes: Vec<String>,
    default_format: String, // encrypted | plaintext | absent
}

pub struct LockscreenPage {
    // skins gallery
    skins: Vec<Skin>,
    active: String,
    load_failed: bool,
    pending_slug: String,
    greeter_pending: bool,
    error: String,
    // settings card collapse (QML `settOpen`, closed by default)
    sett_open: bool,
    // keyring (sign-in keyring unlock mode)
    keyring: KeyringState,
    keyring_error: String,
    keyring_pending: String,
    keyring_convert_for: String,
    keyring_confirm_reset: bool,
    keyring_pw_field: Entity<TextField>,
    // fingerprint
    fp_enabled: bool,
    fp_device: String,
    fp_device_name: String,
    fp_fingers: Vec<String>,
    fp_daemon: bool,
    fp_ready: bool,
    fp_names: Map<String, Value>,
    fp_error: String,
    fp_result: String,
    fp_user: String,
    fp_new_finger: String,
    fp_naming: bool,
    name_field: Entity<TextField>,
    fp_remove_all_armed: bool,
    fp_delete_armed_for: String,
    fp_armed_at: Option<Instant>,
    // enroll/verify modal (QML foverlay/fpending/fterm/fstages*)
    fp_pending: String,
    fp_overlay: bool,
    fp_overlay_mode: String,
    fp_term: String,
    fp_status: String,
    fp_stages_passed: u32,
    fp_stages_total: u32,
    fp_gen: u64,
    fp_tx: mpsc::Sender<FpMsg>,
    fp_rx: std::sync::Arc<std::sync::Mutex<mpsc::Receiver<FpMsg>>>,
    fp_pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
    fp_verify_close_at: Option<Instant>,
    fp_stages_tries: u32,
    fp_stages_next_at: Option<Instant>,
    fp_spin_start: Option<Instant>,
    // fingerprint PAM integration (redku-host seam)
    pam_module_ok: bool,
    pam_reason: String,
    pam_sudo_on: bool,
    pam_sddm_on: bool,
    pam_polkit_on: bool,
    pam_pending: String,
    // password-prompt retry toggle
    auth_retry_on: bool,
    // security key (pam_u2f)
    sk_supported: bool,
    sk_device_present: bool,
    sk_device_name: String,
    sk_enrolled: bool,
    sk_credentials: i64,
    sk_credential_ids: Vec<Value>,
    sk_sudo_on: bool,
    sk_polkit_on: bool,
    sk_login_on: bool,
    sk_lock_on: bool,
    sk_lock_supported: bool,
    sk_lock_reason: String,
    sk_lock_pin: bool,
    sk_auth_mode: String, // either | mfa
    sk_touch_required: bool,
    sk_pin_verification: bool,
    sk_user_verification: bool,
    sk_error: String,
    sk_pending: String,
    sk_pending_target: String,
    sk_enroll_polls: u32,
    sk_enroll_next_at: Option<Instant>,
    // skin apply stream (QML actProc)
    skin_tx: mpsc::Sender<SkinMsg>,
    skin_rx: std::sync::Arc<std::sync::Mutex<mpsc::Receiver<SkinMsg>>>,
    // gallery filter (QML rail query; page-local until the GPUI hub
    // grows a rail search) + measured width for the column count
    skin_query: Entity<TextField>,
    _skin_query_sub: Subscription,
    gallery_width: std::rc::Rc<std::cell::RefCell<f32>>,

    scroll: ScrollHandle,
}

impl LockscreenPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (fp_tx, fp_rx) = mpsc::channel::<FpMsg>();
        let (skin_tx, skin_rx) = mpsc::channel::<SkinMsg>();
        let skin_query = make_field(cx, t("Filter\u{2026}"), "");
        let skin_query_sub = cx.observe(&skin_query, |_this, _entity, cx| {
            cx.notify();
        });
        let mut page = LockscreenPage {
            skins: Vec::new(),
            active: String::new(),
            load_failed: false,
            pending_slug: String::new(),
            greeter_pending: false,
            error: String::new(),
            sett_open: false,
            keyring: KeyringState::default(),
            keyring_error: String::new(),
            keyring_pending: String::new(),
            keyring_convert_for: String::new(),
            keyring_confirm_reset: false,
            keyring_pw_field: make_password_field(cx, t("Current keyring password"), ""),
            fp_enabled: true,
            fp_device: String::new(),
            fp_device_name: String::new(),
            fp_fingers: Vec::new(),
            fp_daemon: false,
            fp_ready: false,
            fp_names: Map::new(),
            fp_error: String::new(),
            fp_result: String::new(),
            fp_user: user_name(),
            fp_new_finger: String::new(),
            fp_naming: false,
            name_field: make_field(cx, t("e.g. right index"), ""),
            fp_remove_all_armed: false,
            fp_delete_armed_for: String::new(),
            fp_armed_at: None,
            fp_pending: String::new(),
            fp_overlay: false,
            fp_overlay_mode: String::new(),
            fp_term: String::new(),
            fp_status: String::new(),
            fp_stages_passed: 0,
            fp_stages_total: 0,
            fp_gen: 0,
            fp_tx,
            fp_rx: std::sync::Arc::new(std::sync::Mutex::new(fp_rx)),
            fp_pid: std::sync::Arc::new(std::sync::Mutex::new(None)),
            fp_verify_close_at: None,
            fp_stages_tries: 0,
            fp_stages_next_at: None,
            fp_spin_start: None,
            pam_module_ok: false,
            pam_reason: String::new(),
            pam_sudo_on: false,
            pam_sddm_on: false,
            pam_polkit_on: false,
            pam_pending: String::new(),
            auth_retry_on: false,
            sk_supported: false,
            sk_device_present: false,
            sk_device_name: String::new(),
            sk_enrolled: false,
            sk_credentials: 0,
            sk_credential_ids: Vec::new(),
            sk_sudo_on: false,
            sk_polkit_on: false,
            sk_login_on: false,
            sk_lock_on: false,
            sk_lock_supported: false,
            sk_lock_reason: String::new(),
            sk_lock_pin: false,
            sk_auth_mode: "either".to_string(),
            sk_touch_required: true,
            sk_pin_verification: false,
            sk_user_verification: false,
            sk_error: String::new(),
            sk_pending: String::new(),
            sk_pending_target: String::new(),
            sk_enroll_polls: 0,
            sk_enroll_next_at: None,
            skin_tx,
            skin_rx: std::sync::Arc::new(std::sync::Mutex::new(skin_rx)),
            skin_query,
            _skin_query_sub: skin_query_sub,
            gallery_width: std::rc::Rc::new(std::cell::RefCell::new(0.0)),
            scroll: ScrollHandle::new(),
        };
        // QML Component.onCompleted: reload(); kreload(); freload();
        // fpamReload(); skreload(); aretryReadProc.
        page.reload_skins();
        page.reload_keyring();
        page.reload_fingerprint();
        page.reload_security_key();
        page.auth_retry_on = read_qylock_trim(&xdg_qylock_dir(), "auth-retry") == "on";
        // The enroll/verify stream pump + timers (QML fpump, stagesRetry,
        // verifyClose, confirmReset all ride this one tick).
        crate::live::poll_ticks_gated(cx, Duration::from_millis(120), "lockscreen", |this, cx| {
            this.fp_poll_tick(cx);
        });
        page
    }

    // --- skins --------------------------------------------------------------

    fn reload_skins(&mut self) {
        match backend::run_json(&["lock", "list"]) {
            Ok(response) => {
                if response
                    .get("error")
                    .and_then(|v| v.as_str())
                    .is_some_and(|e| !e.is_empty())
                {
                    self.skins = Vec::new();
                    self.load_failed = true;
                    return;
                }
                self.skins = response
                    .get("skins")
                    .and_then(|v| v.as_array())
                    .map(|items| items.iter().filter_map(skin_from_value).collect())
                    .unwrap_or_default();
                self.active = response
                    .get("active")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.load_failed = false;
            }
            Err(_) => {
                // Non-zero exit / unreadable output is a listing FAILURE,
                // distinct from a valid empty list (QML listProc.onExited).
                self.skins = Vec::new();
                self.load_failed = true;
            }
        }
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        self.greeter_pending = false;
        self.reload_skins();
        cx.notify();
    }

    fn apply_skin(&mut self, cx: &mut Context<Self>, slug: String) {
        if slug == self.active || !self.pending_slug.is_empty() {
            return;
        }
        self.error = String::new();
        self.pending_slug = slug.clone();
        self.greeter_pending = false;
        // Streams `lock set`: the admin-prompt line raises
        // greeter_pending while the sign-in prompt runs; the exit
        // clears it and reloads (QML actProc).
        spawn_lock_set(self.skin_tx.clone(), &slug);
        cx.notify();
    }

    fn preview_skin(&mut self, cx: &mut Context<Self>, slug: String) {
        // QML: Spawn.runApp([lockLauncher, slug], {label: "lockscreen-preview"})
        // — the stable launcher enters the generation lease, then forwards
        // the named preview skin to the real lock client.
        if let Err(err) = spawn_detached(LOCK_LAUNCHER, &[&slug]) {
            self.error = format!("Couldn't start the preview: {err}");
            cx.notify();
        }
    }

    // --- keyring ------------------------------------------------------------

    #[allow(clippy::field_reassign_with_default)] // built field-by-field from the status JSON below
    fn reload_keyring(&mut self) {
        let (code, out, _err) = run_capture("redku", &["keyring", "status", "--json"]);
        if code != 0 {
            self.keyring_error = "Couldn't read the keyring status.".to_string();
            return;
        }
        match serde_json::from_str::<Value>(&out) {
            Ok(o) => {
                let mut state = KeyringState::default();
                state.mode = o
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                state.daemon_alive = o
                    .get("daemon_alive")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                state.notes = o
                    .get("notes")
                    .and_then(|v| v.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(def) = o
                    .get("keyrings")
                    .and_then(|v| v.as_array())
                    .and_then(|items| {
                        items.iter().find(|item| {
                            item.get("role").and_then(|v| v.as_str()) == Some("default")
                        })
                    })
                {
                    // QML also reads the default keyring's name; nothing on
                    // the page renders it, so only the format is kept.
                    state.default_format = def
                        .get("format")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                }
                self.keyring = state;
                self.keyring_error = String::new();
                // never-ask on paper, encrypted on disk: open the
                // convert/reset row without waiting for a click.
                if self.keyring.mode == "never-ask"
                    && self.keyring.default_format == "encrypted"
                    && self.keyring_pending.is_empty()
                {
                    self.keyring_convert_for = "never-ask".to_string();
                }
            }
            Err(_) => {
                self.keyring_error = "Couldn't read the keyring status.".to_string();
            }
        }
    }

    fn keyring_never_ask_blocked(&self) -> bool {
        self.keyring.default_format == "encrypted"
    }

    /// QML `kchoose`: never-ask on an encrypted keyring reveals the
    /// convert/reset row instead of failing; tested before the
    /// already-selected guard on purpose.
    fn kchoose(&mut self, cx: &mut Context<Self>, mode: &str) {
        if !self.keyring_pending.is_empty() {
            return;
        }
        self.keyring_error = String::new();
        self.keyring_confirm_reset = false;
        if mode == "never-ask" && self.keyring_never_ask_blocked() {
            self.keyring_convert_for = "never-ask".to_string();
            cx.notify();
            return;
        }
        self.keyring_convert_for = String::new();
        if mode == self.keyring.mode {
            return;
        }
        self.keyring_pending = mode.to_string();
        let (code, _out, err) = run_capture("redku", &["keyring", "set", mode]);
        self.keyring_pending = String::new();
        if code != 0 {
            self.keyring_error = if err.is_empty() {
                format!("exit {code}")
            } else {
                err
            };
        } else {
            self.keyring_convert_for = String::new();
            self.keyring_confirm_reset = false;
        }
        self.reload_keyring();
        cx.notify();
    }

    fn kconvert(&mut self, cx: &mut Context<Self>) {
        let pw = field_text(&self.keyring_pw_field, cx);
        if pw.is_empty() || !self.keyring_pending.is_empty() {
            return;
        }
        self.keyring_error = String::new();
        self.keyring_pending = self.keyring_convert_for.clone();
        let target = self.keyring_convert_for.clone();
        let (code, _out, err) = run_capture_stdin(
            "redku",
            &["keyring", "set", &target, "--convert", "--password-stdin"],
            &format!("{pw}\n"),
        );
        self.keyring_pending = String::new();
        if code != 0 {
            self.keyring_error = if err.is_empty() {
                format!("exit {code}")
            } else {
                err
            };
        } else {
            self.keyring_convert_for = String::new();
            self.keyring_confirm_reset = false;
        }
        self.reload_keyring();
        cx.notify();
    }

    fn kreset(&mut self, cx: &mut Context<Self>) {
        if !self.keyring_pending.is_empty() {
            return;
        }
        self.keyring_error = String::new();
        self.keyring_pending = self.keyring_convert_for.clone();
        let target = self.keyring_convert_for.clone();
        let (code, _out, err) = run_capture("redku", &["keyring", "set", &target, "--reset"]);
        self.keyring_pending = String::new();
        if code != 0 {
            self.keyring_error = if err.is_empty() {
                format!("exit {code}")
            } else {
                err
            };
        } else {
            self.keyring_convert_for = String::new();
            self.keyring_confirm_reset = false;
        }
        self.reload_keyring();
        cx.notify();
    }

    fn keyring_status_line(&self) -> String {
        let mut parts = Vec::new();
        match self.keyring.default_format.as_str() {
            "encrypted" => parts.push("your keyring is password-protected".to_string()),
            "plaintext" => parts.push("your keyring is unlocked, no password".to_string()),
            "absent" => parts.push("no keyring created yet".to_string()),
            _ => {}
        }
        parts.push(
            if self.keyring.daemon_alive {
                "keyring agent running"
            } else {
                "keyring agent not running"
            }
            .to_string(),
        );
        parts.join("  ·  ")
    }

    // --- fingerprint ----------------------------------------------------------

    fn reload_fingerprint_names(&mut self) {
        let dir = home_qylock_dir();
        let text = std::fs::read_to_string(dir.join("fingerprints.json"))
            .unwrap_or_else(|_| "{}".to_string());
        self.fp_names = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
    }

    fn write_fingerprint_names(&self) {
        let dir = home_qylock_dir();
        let _ = std::fs::create_dir_all(&dir);
        let text = serde_json::to_string(&Value::Object(self.fp_names.clone()))
            .unwrap_or_else(|_| "{}".to_string());
        let _ = std::fs::write(dir.join("fingerprints.json"), text);
    }

    fn reload_fingerprint(&mut self) {
        // ~/.config/qylock/fingerprint toggle (default on when absent).
        let fp_text = read_qylock_trim(&home_qylock_dir(), "fingerprint");
        self.fp_enabled = !matches!(fp_text.to_lowercase().as_str(), "off" | "0" | "false");
        self.auth_retry_on = read_qylock_trim(&xdg_qylock_dir(), "auth-retry") == "on";

        let (code, out, _err) = run_capture("fprintd-list", &[&self.fp_user.clone()]);
        if code != 0 && out.trim().is_empty() {
            self.fp_daemon = false;
            self.fp_ready = false;
            self.fp_fingers = Vec::new();
            self.fp_error = "The fingerprint service is not running.".to_string();
        } else {
            self.fp_error = String::new();
            let parsed = parse_fingerprint_list(&out);
            self.fp_device = parsed.device;
            self.fp_device_name = parsed.device_name;
            self.fp_fingers = parsed.fingers;
            self.fp_ready = parsed.ready;
            self.fp_daemon = parsed.daemon;
        }
        self.reload_fingerprint_names();
        // Prune labels for fingers that no longer exist (QML fparseList).
        if self.fp_daemon {
            let before = self.fp_names.len();
            self.fp_names
                .retain(|finger, _| self.fp_fingers.iter().any(|f| f == finger));
            if self.fp_names.len() != before {
                self.write_fingerprint_names();
            }
        }
        self.reload_pam();
    }

    fn reload_pam(&mut self) {
        let (code, out, _err) = run_capture("redku-host", &["auth", "fingerprint", "status"]);
        if code != 0 {
            self.pam_module_ok = false;
            self.pam_reason = String::new();
            self.pam_sudo_on = false;
            self.pam_sddm_on = false;
            self.pam_polkit_on = false;
            return;
        }
        match serde_json::from_str::<Value>(&out) {
            Ok(o) => {
                self.pam_module_ok = o
                    .get("supported")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                self.pam_reason = o
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let target_on = |key: &str| {
                    o.get("targets")
                        .and_then(|t| t.get(key))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                };
                self.pam_sudo_on = target_on("sudo");
                self.pam_sddm_on = target_on("sddm");
                self.pam_polkit_on = target_on("polkit-1");
            }
            Err(_) => {
                self.pam_module_ok = false;
                self.pam_reason =
                    "Fingerprint authentication status could not be read.".to_string();
            }
        }
    }

    fn fpam_toggle(&mut self, cx: &mut Context<Self>, target: &str, on: bool) {
        if !self.pam_pending.is_empty() {
            return;
        }
        self.fp_error = String::new();
        self.pam_pending = target.to_string();
        let (code, _out, err) = run_capture(
            "redku-host",
            &[
                "auth",
                "fingerprint",
                "set",
                target,
                if on { "on" } else { "off" },
            ],
        );
        self.pam_pending = String::new();
        if code != 0 {
            let what = match target {
                "sudo" => "sudo",
                "sddm" => "the sign-in screen",
                _ => "admin prompts",
            };
            self.fp_error = if err.is_empty() {
                format!("Couldn't update {what} (cancelled?)")
            } else {
                format!("Couldn't update {what}: {err}")
            };
        }
        self.reload_pam();
        cx.notify();
    }

    fn set_fp_enabled(&mut self, cx: &mut Context<Self>, on: bool) {
        self.fp_enabled = on;
        if let Err(err) = write_qylock_file(
            &home_qylock_dir(),
            "fingerprint",
            if on { "on" } else { "off" },
        ) {
            self.fp_error = err;
        }
        self.reload_fingerprint();
        cx.notify();
    }

    fn set_auth_retry(&mut self, cx: &mut Context<Self>, on: bool) {
        self.auth_retry_on = on;
        if let Err(err) = write_qylock_file(
            &xdg_qylock_dir(),
            "auth-retry",
            if on { "on" } else { "off" },
        ) {
            self.fp_error = err;
        }
        self.auth_retry_on = read_qylock_trim(&xdg_qylock_dir(), "auth-retry") == "on";
        cx.notify();
    }

    /// Opens the enroll/verify modal and streams the fprintd CLI into
    /// it (QML fopenOverlay/fstartEnroll/fstartVerify).
    fn open_fp_overlay(
        &mut self,
        cx: &mut Context<Self>,
        mode: &str,
        program: &str,
        args: &[&str],
    ) {
        self.fp_error = String::new();
        self.fp_result = String::new();
        self.fp_gen += 1;
        let gen = self.fp_gen;
        self.fp_stages_passed = 0;
        self.fp_stages_total = 0;
        self.fp_term = String::new();
        self.fp_status = String::new();
        self.fp_pending = mode.to_string();
        self.fp_overlay_mode = mode.to_string();
        self.fp_naming = false;
        self.fp_new_finger = String::new();
        set_field_text(&self.name_field, cx, "");
        self.fp_verify_close_at = None;
        self.fp_spin_start = Some(Instant::now());
        self.fp_overlay = true;
        match Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => {
                if let Ok(mut slot) = self.fp_pid.lock() {
                    *slot = Some(child.id());
                }
                spawn_fp_process(gen, child, self.fp_tx.clone());
            }
            Err(err) => {
                self.fp_result = err.to_string();
                self.fp_pending = String::new();
            }
        }
        if mode == "enroll" {
            self.fp_stages_tries = 0;
            self.fp_stages_next_at = Some(Instant::now());
        }
        cx.notify();
    }

    /// Abort/close (QML fcloseOverlay): SIGTERM a running scan, drop
    /// the modal state, refresh the finger list.
    fn close_fp_overlay(&mut self, cx: &mut Context<Self>) {
        self.fp_verify_close_at = None;
        if self.fp_pending == "enroll" || self.fp_pending == "verify" {
            let pid = self.fp_pid.lock().ok().and_then(|slot| *slot);
            if let Some(pid) = pid {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        self.fp_gen += 1;
        self.fp_pending = String::new();
        self.fp_overlay = false;
        self.fp_overlay_mode = String::new();
        self.fp_status = String::new();
        self.fp_result = String::new();
        self.fp_term = String::new();
        self.fp_stages_passed = 0;
        self.fp_stages_total = 0;
        self.fp_stages_next_at = None;
        self.fp_spin_start = None;
        self.fp_naming = false;
        self.fp_new_finger = String::new();
        set_field_text(&self.name_field, cx, "");
        self.reload_fingerprint();
        cx.notify();
    }

    fn on_fp_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.fp_overlay && event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.close_fp_overlay(cx);
        }
    }

    /// One pump tick: drain stream lines, fire the stage-total fetch,
    /// the verify auto-close, and the 3s confirm disarm.
    fn fp_poll_tick(&mut self, cx: &mut Context<Self>) {
        let msgs: Vec<FpMsg> = {
            let rx = self.fp_rx.lock().unwrap();
            let mut out = Vec::new();
            while let Ok(msg) = rx.try_recv() {
                out.push(msg);
            }
            out
        };
        for msg in msgs {
            match msg {
                FpMsg::Line(gen, line) => {
                    if gen != self.fp_gen {
                        continue;
                    }
                    for token in parse_result_tokens(&line) {
                        if token == "enroll-stage-passed" {
                            self.fp_stages_passed += 1;
                        }
                        self.fp_status = token;
                    }
                    self.fp_term = append_term_text(&self.fp_term, &line);
                    cx.notify();
                }
                FpMsg::Exited(gen, code, out, err) => {
                    if gen == self.fp_gen {
                        self.fp_handle_exited(cx, code, &out, &err);
                    }
                }
            }
        }
        // stagesRetry: fetch num-enroll-stages, up to 4 tries total.
        if self.fp_pending == "enroll"
            && self.fp_stages_total == 0
            && self.fp_stages_tries < 4
            && self
                .fp_stages_next_at
                .is_some_and(|at| Instant::now() >= at)
        {
            self.fp_stages_tries += 1;
            self.fp_stages_next_at = Some(Instant::now() + Duration::from_millis(1500));
            let gen = self.fp_gen;
            backend::spawn_work(
                cx,
                || {
                    let (_code, out, _err) = run_capture(
                        "busctl",
                        &[
                            "call",
                            "net.reactivated.Fprint",
                            "/net/reactivated/Fprint/Device/0",
                            "org.freedesktop.DBus.Properties",
                            "Get",
                            "ss",
                            "net.reactivated.Fprint.Device",
                            "num-enroll-stages",
                        ],
                    );
                    parse_stages_total(&out)
                },
                move |this, cx, total| {
                    if gen == this.fp_gen && total > 0 {
                        this.fp_stages_total = total;
                        this.fp_stages_next_at = None;
                    }
                    cx.notify();
                },
            );
        }
        // verifyClose: a match closes the modal after 1.4s.
        if self
            .fp_verify_close_at
            .is_some_and(|at| Instant::now() >= at)
        {
            self.close_fp_overlay(cx);
            return;
        }
        // confirmReset: destructive confirms disarm after 3s.
        if self
            .fp_armed_at
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(3))
            && (self.fp_remove_all_armed || !self.fp_delete_armed_for.is_empty())
        {
            self.fp_remove_all_armed = false;
            self.fp_delete_armed_for = String::new();
            self.fp_armed_at = None;
            cx.notify();
        }
        // Skin apply stream (actProc): admin-prompt raises the
        // greeter flag until the process exits; the skin only becomes
        // active on the reload after a successful exit.
        let skin_msgs: Vec<SkinMsg> = {
            let rx = self.skin_rx.lock().unwrap();
            let mut out = Vec::new();
            while let Ok(msg) = rx.try_recv() {
                out.push(msg);
            }
            out
        };
        for msg in skin_msgs {
            match msg {
                SkinMsg::Line(line) => {
                    if line.trim() == "admin-prompt" && !self.pending_slug.is_empty() {
                        self.greeter_pending = true;
                        cx.notify();
                    }
                }
                SkinMsg::Exited(code, err_text) => {
                    if code != 0 {
                        let err = err_text.trim();
                        self.error = format!(
                            "Couldn't switch skin: {}",
                            if err.is_empty() {
                                format!("exit {code}")
                            } else {
                                err.to_string()
                            }
                        );
                    }
                    self.pending_slug = String::new();
                    self.greeter_pending = false;
                    self.reload_skins();
                    cx.notify();
                }
            }
        }
        // skEnrollRefresh: poll enrollment every 2.5s, up to 24 polls.
        if self
            .sk_enroll_next_at
            .is_some_and(|at| Instant::now() >= at)
        {
            self.sk_enroll_polls += 1;
            backend::spawn_work(
                cx,
                || run_capture("redku", &["security-key", "status", "--json"]),
                |this, cx, (code, out, _err)| {
                    this.apply_sk_status(code, &out);
                    if this.sk_enrolled || this.sk_enroll_polls >= 24 {
                        this.sk_enroll_next_at = None;
                    } else {
                        this.sk_enroll_next_at = Some(Instant::now() + Duration::from_millis(2500));
                    }
                    cx.notify();
                },
            );
        }
        // Keep the stage ring spinning while a scan runs.
        if self.fp_overlay && !self.fp_pending.is_empty() {
            cx.notify();
        }
    }

    fn fp_handle_exited(&mut self, cx: &mut Context<Self>, code: i32, out: &str, err: &str) {
        let combined = format!("{out}\n{err}");
        let mode = self.fp_overlay_mode.clone();
        if mode == "enroll" {
            let marker = if code == 0 { "DONE" } else { "EXIT" };
            self.fp_term = append_term_text(
                &self.fp_term,
                &format!(
                    "\n--- {marker}{} ---\n",
                    if code == 0 {
                        String::new()
                    } else {
                        format!(" {code}")
                    }
                ),
            );
            self.fp_pending = String::new();
            self.fp_stages_next_at = None;
            let lower = combined.to_lowercase();
            if lower.contains("enroll-completed") {
                if let Some(finger) = enroll_finger_name(&combined) {
                    self.fp_new_finger = finger.clone();
                    set_field_text(&self.name_field, cx, &finger.replace('-', " "));
                    self.fp_naming = true;
                    self.fp_result = "Enrollment complete. Name this fingerprint.".to_string();
                    cx.notify();
                    return;
                }
                self.fp_result = "Fingerprint enrolled.".to_string();
            } else if lower.contains("enroll-data-full") {
                self.fp_result = "Sensor storage is full.".to_string();
            } else if [
                "enroll-duplicate",
                "enroll-failed",
                "enroll-disconnected",
                "enroll-unknown-error",
            ]
            .iter()
            .any(|token| lower.contains(token))
            {
                self.fp_result = "Enrollment did not finish — try again.".to_string();
            } else if code != 0 {
                self.fp_result = "Enrollment stopped.".to_string();
            }
            self.reload_fingerprint();
        } else if mode == "verify" {
            let marker = if code == 0 { "MATCH" } else { "NO MATCH" };
            self.fp_term = append_term_text(&self.fp_term, &format!("\n--- {marker} ---\n"));
            self.fp_pending = String::new();
            let lower = combined.to_lowercase();
            // Exit 0 with a no-match print still means no match.
            if !lower.contains("verify-no-match") && (code == 0 || lower.contains("verify-match")) {
                self.fp_status = "verify-match".to_string();
                self.fp_result = "Fingerprint verified.".to_string();
                self.fp_verify_close_at = Some(Instant::now() + Duration::from_millis(1400));
            } else {
                self.fp_status = "verify-no-match".to_string();
                self.fp_result = "No match.".to_string();
            }
        }
        cx.notify();
    }

    fn enroll_finger(&mut self, cx: &mut Context<Self>) {
        if !self.fp_pending.is_empty() || !self.fp_daemon || !self.fp_ready {
            return;
        }
        self.open_fp_overlay(cx, "enroll", "fprintd-enroll", &[]);
    }

    fn verify_finger(&mut self, cx: &mut Context<Self>, finger: String) {
        if !self.fp_pending.is_empty() || !self.fp_daemon || !self.fp_ready {
            return;
        }
        if finger.is_empty() {
            self.open_fp_overlay(cx, "verify", "fprintd-verify", &[]);
        } else {
            self.open_fp_overlay(cx, "verify", "fprintd-verify", &["-f", &finger]);
        }
    }

    fn delete_finger(&mut self, cx: &mut Context<Self>, finger: String) {
        self.fp_error = String::new();
        let mut args: Vec<String> = vec!["fprintd-delete".to_string(), self.fp_user.clone()];
        if !finger.is_empty() {
            args.push("-f".to_string());
            args.push(finger.clone());
        }
        let (code, _out, err) = run_capture_vec(&args[0], &args[1..]);
        if code != 0 {
            self.fp_error = if err.is_empty() {
                format!("Couldn't remove the fingerprint (exit {code})")
            } else {
                err
            };
        } else {
            if finger.is_empty() {
                self.fp_names = Map::new();
            } else {
                self.fp_names.remove(&finger);
            }
            self.write_fingerprint_names();
        }
        self.fp_remove_all_armed = false;
        self.fp_delete_armed_for = String::new();
        self.fp_armed_at = None;
        self.reload_fingerprint();
        cx.notify();
    }

    fn save_finger_name(&mut self, cx: &mut Context<Self>) {
        let draft = field_text(&self.name_field, cx);
        if !self.fp_new_finger.is_empty() && !draft.trim().is_empty() {
            self.fp_names
                .insert(self.fp_new_finger.clone(), json!(draft.trim()));
            self.write_fingerprint_names();
        }
        self.close_fp_overlay(cx);
    }

    fn skip_finger_name(&mut self, cx: &mut Context<Self>) {
        if !self.fp_new_finger.is_empty() {
            self.fp_names.insert(
                self.fp_new_finger.clone(),
                json!(self.fp_new_finger.replace('-', " ")),
            );
            self.write_fingerprint_names();
        }
        self.close_fp_overlay(cx);
    }

    fn fingerprint_status_line(&self) -> String {
        if !self.fp_daemon {
            return "fingerprint service is not running".to_string();
        }
        if !self.fp_ready {
            return "no fingerprint device found".to_string();
        }
        let sensor = if self.fp_device_name.is_empty() {
            if self.fp_device.is_empty() {
                "sensor".to_string()
            } else {
                self.fp_device.clone()
            }
        } else {
            self.fp_device_name.clone()
        };
        let fingers = if self.fp_fingers.is_empty() {
            "no fingers enrolled yet".to_string()
        } else if self.fp_fingers.len() == 1 {
            "1 finger enrolled".to_string()
        } else {
            format!("{} fingers enrolled", self.fp_fingers.len())
        };
        format!("{sensor}  ·  {fingers}")
    }

    // --- security key -----------------------------------------------------------

    fn reload_security_key(&mut self) {
        let (code, out, _err) = run_capture("redku", &["security-key", "status", "--json"]);
        self.apply_sk_status(code, &out);
    }

    fn apply_sk_status(&mut self, code: i32, out: &str) {
        if code != 0 {
            self.sk_error = "Couldn't read the security-key status.".to_string();
            return;
        }
        match serde_json::from_str::<Value>(out) {
            Ok(o) => {
                let bool_of = |key: &str| o.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
                self.sk_supported = bool_of("supported");
                self.sk_device_present = bool_of("devicePresent");
                self.sk_device_name = o
                    .get("deviceName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.sk_enrolled = bool_of("enrolled");
                self.sk_credentials = o.get("credentials").and_then(|v| v.as_i64()).unwrap_or(0);
                self.sk_credential_ids = o
                    .get("credentialIds")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                self.sk_sudo_on = bool_of("sudo");
                self.sk_polkit_on = bool_of("polkit");
                self.sk_login_on = bool_of("login");
                self.sk_lock_on = bool_of("lock");
                self.sk_lock_supported = bool_of("lockSupported");
                self.sk_lock_reason = o
                    .get("lockReason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.sk_lock_pin = bool_of("lockPin");
                let mode = o
                    .get("authMode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("either");
                self.sk_auth_mode = if mode.is_empty() {
                    "either".to_string()
                } else {
                    mode.to_string()
                };
                self.sk_touch_required = o
                    .get("touchRequired")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                self.sk_pin_verification = bool_of("pinVerification");
                self.sk_user_verification = bool_of("userVerification");
                self.sk_error = String::new();
            }
            Err(_) => {
                self.sk_error = "Couldn't read the security-key status.".to_string();
            }
        }
    }

    fn sk_run(&mut self, cx: &mut Context<Self>, pending: &str, target: &str, args: &[&str]) {
        if !self.sk_pending.is_empty() {
            return;
        }
        self.sk_error = String::new();
        self.sk_pending = pending.to_string();
        self.sk_pending_target = target.to_string();
        let (code, out, err) = run_capture("redku", args);
        self.sk_pending = String::new();
        self.sk_pending_target = String::new();
        if code != 0 {
            let detail = if !err.is_empty() {
                err
            } else if !out.trim().is_empty() {
                out.trim().to_string()
            } else {
                format!("exit {code}")
            };
            self.sk_error = detail;
        }
        self.reload_security_key();
        cx.notify();
    }

    fn sk_toggle(&mut self, cx: &mut Context<Self>, target: &str, on: bool) {
        // `redku security-key set <sudo|polkit|login|lock> on|off`
        let args: Vec<String> = vec![
            "security-key".to_string(),
            "set".to_string(),
            target.to_string(),
            if on {
                "on".to_string()
            } else {
                "off".to_string()
            },
        ];
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.sk_run(cx, "toggle", target, &refs);
    }

    fn sk_set_mode(&mut self, cx: &mut Context<Self>, mode: &str) {
        // `redku security-key set mode <either|mfa>`
        self.sk_run(cx, "mode", mode, &["security-key", "set", "mode", mode]);
    }

    fn sk_set_flag(&mut self, cx: &mut Context<Self>, name: &str, on: bool) {
        // `redku security-key set <touch-required|pin-verification|user-verification> on|off`
        let state = if on { "on" } else { "off" };
        self.sk_run(cx, "flag", name, &["security-key", "set", name, state]);
    }

    fn sk_remove(&mut self, cx: &mut Context<Self>, id: String) {
        // `redku security-key remove <id>`
        self.sk_run(cx, "remove", &id.clone(), &["security-key", "remove", &id]);
    }

    fn sk_enroll(&mut self, cx: &mut Context<Self>) {
        if !self.sk_pending.is_empty() {
            return;
        }
        // QML Spawn.runApp terminal wrapper, verbatim shape. The
        // 2.5s poll below (skEnrollRefresh) watches enrollment land.
        self.sk_error =
            "Finish security-key setup in the terminal window, then return here.".to_string();
        let script = "exec \"${TERMINAL:-kitty}\" --class=dev.ryoku.passkey -e sh -c 'redku security-key enroll; printf \"\\n── press enter to close ──\\n\"; read _'";
        if let Err(err) = spawn_detached("sh", &["-c", script]) {
            self.sk_error = err;
        }
        self.sk_enroll_polls = 0;
        self.sk_enroll_next_at = Some(Instant::now() + Duration::from_millis(2500));
        cx.notify();
    }

    fn sk_mode_line(&self) -> String {
        let mut parts = vec![if self.sk_auth_mode == "mfa" {
            "security key + password"
        } else {
            "security key or password"
        }
        .to_string()];
        parts.push(
            if self.sk_touch_required {
                "touch required"
            } else {
                "no touch requirement"
            }
            .to_string(),
        );
        if self.sk_pin_verification {
            parts.push("PIN required".to_string());
        }
        if self.sk_user_verification {
            parts.push("user verification required".to_string());
        }
        parts.join("  ·  ")
    }

    fn sk_lock_line(&self) -> String {
        if !self.sk_lock_supported {
            return format!("Unavailable: {}", self.sk_lock_reason);
        }
        if self.sk_lock_pin {
            let asks = if self.sk_touch_required {
                "PIN, then touch"
            } else {
                "PIN"
            };
            format!("Use your security key on the lock screen  ·  asks for {asks}. The PIN needs a lock skin that shows key prompts, such as Orbital")
        } else {
            let asks = if self.sk_touch_required {
                "touch"
            } else {
                "key present"
            };
            format!("Use your security key on the lock screen  ·  asks for {asks} (follows the behavior below)")
        }
    }

    fn sk_status_line(&self) -> String {
        if !self.sk_supported {
            return "security-key support is unavailable".to_string();
        }
        let device = if self.sk_device_present {
            if self.sk_device_name.is_empty() {
                "security key detected".to_string()
            } else {
                self.sk_device_name.clone()
            }
        } else {
            "no security key detected".to_string()
        };
        let enrolled = if self.sk_enrolled {
            if self.sk_credentials == 1 {
                "1 key enrolled".to_string()
            } else {
                format!("{} keys enrolled", self.sk_credentials)
            }
        } else {
            "not enrolled yet".to_string()
        };
        format!("{device}  ·  {enrolled}")
    }

    // --- render pieces -----------------------------------------------------------

    fn dim_text(&self, text: &str) -> gpui::AnyElement {
        div()
            .text_size(px(12.))
            .text_color(rgba(DIM))
            .child(text.to_string())
            .into_any()
    }

    fn render_keyring_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(t("KEYRING")));
        let modes: [(&str, &str); 3] = [
            ("unlock-on-login", "Unlock at sign-in"),
            ("never-ask", "Never ask"),
            ("ask", "Ask each time"),
        ];
        let mut chips = div().flex().flex_row().flex_wrap().gap_2();
        for (i, (mode, label)) in modes.iter().enumerate() {
            let selected = self.keyring.mode == *mode;
            let busy = self.keyring_pending == *mode;
            let dimmed = !self.keyring_pending.is_empty() && !busy;
            let mode_owned = mode.to_string();
            let chip = chip_button(format!("lock-keyring-chip-{i}"), label, selected, busy)
                .on_click(cx.listener(move |this, _ev, _w, cx| this.kchoose(cx, &mode_owned)));
            chips = chips.child(if dimmed { chip.opacity(0.4) } else { chip });
        }
        card = card.child(chips);
        card = card.child(self.dim_text(&self.keyring_status_line()));
        if !self.keyring.notes.is_empty() && self.keyring_convert_for.is_empty() {
            card = card.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(self.keyring.notes.join("\n")),
            );
        }
        if !self.keyring_convert_for.is_empty() {
            let pw_empty = field_text(&self.keyring_pw_field, cx).is_empty();
            let convert = small_button(
                "lock-keyring-convert".to_string(),
                "CONVERT",
                true,
                pw_empty || !self.keyring_pending.is_empty(),
                cx.listener(|this, _ev, _w, cx| this.kconvert(cx)),
            );
            let reset_label = if self.keyring_confirm_reset {
                "CONFIRM - START FRESH"
            } else {
                "START FRESH (KEEPS A BACKUP)"
            };
            let reset = small_button(
                "lock-keyring-reset".to_string(),
                reset_label,
                false,
                !self.keyring_pending.is_empty(),
                cx.listener(move |this, _ev, _w, cx| {
                    if this.keyring_confirm_reset {
                        this.kreset(cx);
                    } else {
                        this.keyring_confirm_reset = true;
                        cx.notify();
                    }
                }),
            );
            card = card
                .child(self.dim_text("That keyring is locked with a password. Enter it to switch it to no-password, or start fresh (your old keyring is backed up, never deleted)."))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(240.)).child(self.keyring_pw_field.clone()))
                        .child(convert)
                        .child(reset),
                );
        }
        if !self.keyring_error.is_empty() {
            card = card.child(error_line(&self.keyring_error.clone()));
        }
        card.into_any()
    }

    fn render_fingerprint_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut card = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(section_header(t("FINGERPRINT")))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.))
                        .text_color(rgba(FAINT))
                        .child(self.fingerprint_status_line()),
                ),
        );

        // sensor identity row
        let sensor_title = if self.fp_device_name.is_empty() {
            if self.fp_ready {
                "Fingerprint sensor".to_string()
            } else {
                "No fingerprint sensor".to_string()
            }
        } else {
            self.fp_device_name.clone()
        };
        let sensor_desc = if !self.fp_daemon {
            "The fingerprint service is not running. Enroll anyway and it will start on demand."
        } else if !self.fp_ready {
            "No sensor found. Check the USB connection, then retry."
        } else if self.fp_fingers.is_empty() {
            "Ready. Enroll a finger to unlock with a touch."
        } else if self.fp_enabled {
            "Listening at the lock screen"
        } else {
            "Listening at the lock screen · currently switched off"
        };
        let mut sensor_row = div().flex().flex_row().items_center().gap_3().child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(if self.fp_ready { TEXT } else { DIM }))
                        .child(sensor_title),
                )
                .child(self.dim_text(sensor_desc)),
        );
        if !self.fp_daemon || !self.fp_ready {
            sensor_row = sensor_row.child(small_button(
                "lock-fp-retry".to_string(),
                "RETRY",
                false,
                false,
                cx.listener(|this, _ev, _w, cx| {
                    this.reload_fingerprint();
                    cx.notify();
                }),
            ));
        }
        card = card.child(sensor_row);

        // unlock-with-fingerprint toggle (file-backed preference)
        let fp_desc = if !self.fp_enabled {
            "Password only".to_string()
        } else if self.fp_ready {
            "The lock screen listens for a touch before asking your password".to_string()
        } else {
            "On, but no fingerprint sensor is connected".to_string()
        };
        card = card.child(toggle_row(
            "Unlock with fingerprint",
            &fp_desc,
            self.fp_enabled,
            false,
            "lock-fp-toggle".to_string(),
            cx.listener(|this, _ev, _w, cx| {
                let next = !this.fp_enabled;
                this.set_fp_enabled(cx, next);
            }),
        ));

        // PAM integration via the host seam
        if !self.pam_module_ok {
            let reason = if self.pam_reason.is_empty() {
                "Fingerprint authentication integration is unavailable.".to_string()
            } else {
                self.pam_reason.clone()
            };
            card = card.child(self.dim_text(&reason));
        } else {
            let pam_rows: [(&str, &str, &str, bool); 3] = [
                (
                    "sudo",
                    "Sudo",
                    "Touch instead of typing for admin commands",
                    self.pam_sudo_on,
                ),
                (
                    "sddm",
                    "Sign-in screen",
                    "Fingerprint at the greeter too (SDDM)",
                    self.pam_sddm_on,
                ),
                (
                    "polkit-1",
                    "Admin prompts",
                    "Touch for the pop-up admin question (polkit)",
                    self.pam_polkit_on,
                ),
            ];
            for (target, label, desc, on) in pam_rows {
                let target_owned = target.to_string();
                let current = on;
                let pending = self.pam_pending == target;
                card = card.child(toggle_row(
                    label,
                    desc,
                    current,
                    pending,
                    format!("lock-pam-toggle-{target}"),
                    cx.listener(move |this, _ev, _w, cx| {
                        this.fpam_toggle(cx, &target_owned, !current);
                    }),
                ));
            }
        }

        // password-prompt retry (file under XDG config qylock/)
        let retry_desc = if self.auth_retry_on {
            "An empty Enter, a click or moving the mouse restarts a prompt that is stuck waiting. Applies from the next lock"
        } else {
            "Off: the lock keeps the prompt exactly as the sign-in stack opened it"
        };
        card = card
            .child(section_header(t("PASSWORD PROMPT")))
            .child(toggle_row(
                "Retry a waiting password prompt",
                retry_desc,
                self.auth_retry_on,
                false,
                "lock-auth-retry-toggle".to_string(),
                cx.listener(|this, _ev, _w, cx| {
                    let next = !this.auth_retry_on;
                    this.set_auth_retry(cx, next);
                }),
            ));

        // enrolled prints
        card = card.child(section_header(t("PRINTS")));
        if self.fp_fingers.is_empty() {
            card = card
                .child(self.dim_text("No prints yet. Enroll one below and it will show up here."));
        }
        for (i, finger) in self.fp_fingers.iter().enumerate() {
            let armed = self.fp_delete_armed_for == *finger;
            let verify_finger = finger.clone();
            let delete_finger = finger.clone();
            let row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .child(
                    div()
                        .w(px(180.))
                        .text_color(rgba(TEXT))
                        .child(friendly_name(&self.fp_names, finger)),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.))
                        .text_color(rgba(FAINT))
                        .child(finger.clone()),
                )
                .child(small_button(
                    format!("lock-fp-verify-{i}"),
                    "VERIFY",
                    false,
                    !self.fp_daemon || !self.fp_ready,
                    cx.listener(move |this, _ev, _w, cx| {
                        this.verify_finger(cx, verify_finger.clone())
                    }),
                ))
                .child(small_button(
                    format!("lock-fp-delete-{i}"),
                    if armed { "SURE?" } else { "✕" },
                    false,
                    false,
                    cx.listener(move |this, _ev, _w, cx| {
                        if this.fp_delete_armed_for == delete_finger {
                            this.delete_finger(cx, delete_finger.clone());
                        } else {
                            this.fp_remove_all_armed = false;
                            this.fp_delete_armed_for = delete_finger.clone();
                            this.fp_armed_at = Some(Instant::now());
                            cx.notify();
                        }
                    }),
                ));
            card = card.child(row);
        }
        let enroll_armed = self.fp_daemon && self.fp_ready;
        card = card.child(small_button(
            "lock-fp-enroll".to_string(),
            "ENROLL FINGERPRINT",
            true,
            !enroll_armed,
            cx.listener(|this, _ev, _w, cx| this.enroll_finger(cx)),
        ));
        let verify_all = small_button(
            "lock-fp-verify-all".to_string(),
            "VERIFY",
            false,
            !enroll_armed || self.fp_fingers.is_empty(),
            cx.listener(|this, _ev, _w, cx| this.verify_finger(cx, String::new())),
        );
        let remove_all_label = if self.fp_remove_all_armed {
            "CONFIRM · REMOVE ALL"
        } else {
            "REMOVE ALL"
        };
        let remove_all = small_button(
            "lock-fp-remove-all".to_string(),
            remove_all_label,
            false,
            self.fp_fingers.is_empty(),
            cx.listener(move |this, _ev, _w, cx| {
                if this.fp_remove_all_armed {
                    this.delete_finger(cx, String::new());
                } else {
                    this.fp_delete_armed_for = String::new();
                    this.fp_remove_all_armed = true;
                    this.fp_armed_at = Some(Instant::now());
                    cx.notify();
                }
            }),
        );
        card = card.child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(verify_all)
                .child(remove_all),
        );

        if !self.fp_result.is_empty() {
            card = card.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(self.fp_result.clone()),
            );
        }
        if !self.fp_error.is_empty() {
            card = card.child(error_line(&self.fp_error.clone()));
        }
        card.into_any()
    }

    /// The enroll/verify modal (QML fplate): stage ring, headline,
    /// two-line log tail, footer with abort/save/skip. The ring is a
    /// canvas arc: full track, progress sweep while the stage total
    /// is known, a rotating 90-degree sweep while it is not.
    fn render_fp_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let busy = self.fp_pending == "enroll" || self.fp_pending == "verify";
        let naming = self.fp_naming;
        let mode = self.fp_overlay_mode.clone();
        let headline = fp_headline(&mode, &self.fp_status);
        let subline = if mode == "enroll" {
            if self.fp_status.is_empty() {
                "Each pass fills the ring — keep touching until it closes".to_string()
            } else if !self.fp_device_name.is_empty() {
                self.fp_device_name.clone()
            } else {
                String::new()
            }
        } else if self.fp_pending == "verify" && !self.fp_fingers.is_empty() {
            if self.fp_fingers.len() == 1 {
                "Comparing against one enrolled finger".to_string()
            } else {
                format!(
                    "Comparing against {} enrolled fingers",
                    self.fp_fingers.len()
                )
            }
        } else {
            String::new()
        };
        let completed = mode == "enroll" && self.fp_status == "enroll-completed";
        let match_win = self.fp_status == "verify-match";
        let spin = (mode == "enroll" && self.fp_stages_total == 0 && self.fp_pending == "enroll")
            || (mode == "verify" && self.fp_pending == "verify");
        let frac = if self.fp_stages_total > 0 {
            (self.fp_stages_passed as f32 / self.fp_stages_total as f32).min(1.0)
        } else {
            0.0
        };
        let spin_deg = self
            .fp_spin_start
            .map(|start| (start.elapsed().as_millis() % 1100) as f32 * 360.0 / 1100.0)
            .unwrap_or(0.0);

        let ring = fp_ring(spin, frac, spin_deg);
        let center_glyph: gpui::AnyElement = if mode == "verify" && self.fp_pending != "verify" {
            div()
                .text_size(px(40.))
                .text_color(rgba(TEXT))
                .child(if match_win { "\u{2713}" } else { "\u{2715}" })
                .into_any()
        } else if completed {
            div()
                .text_size(px(40.))
                .text_color(rgba(TEXT))
                .child(t("\u{2713}"))
                .into_any()
        } else if mode == "enroll" && self.fp_stages_total > 0 {
            div()
                .text_size(px(16.))
                .font_family("monospace")
                .text_color(rgba(TEXT))
                .child(format!(
                    "{}/{}",
                    self.fp_stages_passed, self.fp_stages_total
                ))
                .into_any()
        } else {
            div().into_any()
        };
        let ring_block = div()
            .relative()
            .w(px(108.))
            .h(px(108.))
            .flex()
            .items_center()
            .justify_center()
            .child(
                if completed || (mode == "verify" && self.fp_pending != "verify") {
                    div().into_any()
                } else {
                    ring
                },
            )
            .child(center_glyph);

        let mut body = div().flex().flex_col().items_center().gap_2().flex_1();
        if naming {
            body = body
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("Enrolled. Name it so the list stays readable.")),
                )
                .child(div().w_full().child(self.name_field.clone()));
        } else {
            body = body
                .child(ring_block)
                .child(
                    div()
                        .w(px(300.))
                        .text_center()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(headline),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(subline),
                );
        }

        let tail = term_tail(&self.fp_term);
        let draft_empty = field_text(&self.name_field, cx).trim().is_empty();
        let footer_word = if busy {
            if self.fp_pending == "enroll" {
                "Enrolling".to_string()
            } else {
                "Verifying".to_string()
            }
        } else {
            self.fp_result.clone()
        };
        let mut actions = div().flex().flex_row().gap_2().items_center();
        if naming {
            actions = actions
                .child(small_button(
                    "lock-fp-name-skip".to_string(),
                    "SKIP",
                    false,
                    !draft_empty,
                    cx.listener(|this, _ev, _w, cx| this.skip_finger_name(cx)),
                ))
                .child(small_button(
                    "lock-fp-name-save".to_string(),
                    "SAVE",
                    true,
                    draft_empty,
                    cx.listener(|this, _ev, _w, cx| this.save_finger_name(cx)),
                ));
        } else {
            actions = actions.child(small_button(
                "lock-fp-overlay-close".to_string(),
                if busy { "ABORT" } else { "CLOSE" },
                false,
                false,
                cx.listener(|this, _ev, _w, cx| this.close_fp_overlay(cx)),
            ));
        }

        let eyebrow = if naming {
            "NAME THIS PRINT"
        } else if mode == "enroll" {
            "ENROLLMENT"
        } else {
            "VERIFY"
        };
        div()
            .absolute()
            .inset_0()
            .bg(rgba(0x000000a6))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| {
                    // Outside click dismisses only when nothing runs and
                    // no naming step is showing (QML scrim gate).
                    let busy = this.fp_pending == "enroll" || this.fp_pending == "verify";
                    if !busy && !this.fp_naming {
                        this.close_fp_overlay(cx);
                    }
                }),
            )
            .child(
                div()
                    .id("lock-fp-plate")
                    .w(px(420.))
                    .h(px(368.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_md()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(FIELD_BORDER))
                    .on_mouse_down(gpui::MouseButton::Left, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(FAINT))
                                    .child(eyebrow.to_string()),
                            )
                            .child(small_button(
                                "lock-fp-close".to_string(),
                                "\u{2715}",
                                false,
                                false,
                                cx.listener(|this, _ev, _w, cx| this.close_fp_overlay(cx)),
                            )),
                    )
                    .child(body)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().h(px(1.)).bg(rgba(LINE)))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_family("monospace")
                                    .text_color(rgba(FAINT))
                                    .truncate()
                                    .child(tail[0].clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_family("monospace")
                                    .text_color(rgba(FAINT))
                                    .truncate()
                                    .child(if tail[1].is_empty() {
                                        " ".to_string()
                                    } else {
                                        tail[1].clone()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(if busy {
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(rgba(ACCENT))
                                    .into_any()
                            } else {
                                div().into_any()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(11.))
                                    .font_family("monospace")
                                    .text_color(rgba(DIM))
                                    .truncate()
                                    .child(footer_word),
                            )
                            .child(actions),
                    ),
            )
            .into_any()
    }

    fn render_security_key_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(section_header(t("SECURITY KEY / PASSKEY")))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.))
                            .text_color(rgba(FAINT))
                            .child(self.sk_status_line()),
                    ),
            )
            .child(self.dim_text(
                "Choose where enrolled passkeys are accepted and how they authenticate.",
            ));

        if self.sk_supported {
            // PAM target toggles: sudo / polkit / login / lock.
            let lock_line = self.sk_lock_line();
            let lock_desc: &str = &lock_line;
            let targets: [(&str, &str, String, bool, bool); 4] = [
                (
                    "sudo",
                    "Sudo",
                    "Use your security key for terminal admin commands".to_string(),
                    self.sk_sudo_on,
                    false,
                ),
                (
                    "polkit",
                    "Admin prompts",
                    "Use your security key for graphical admin prompts".to_string(),
                    self.sk_polkit_on,
                    false,
                ),
                (
                    "login",
                    "Sign-in screen",
                    "Use your security key at the SDDM greeter".to_string(),
                    self.sk_login_on,
                    false,
                ),
                (
                    "lock",
                    "Lock screen",
                    lock_desc.to_string(),
                    self.sk_lock_on,
                    !(self.sk_lock_supported
                        || (self.sk_pending == "toggle" && self.sk_pending_target == "lock")),
                ),
            ];
            card = card.child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(t("Use passkey for")),
            );
            for (target, label, desc, on, dimmed_extra) in targets {
                let target_owned = target.to_string();
                let current = on;
                let pending = self.sk_pending == "toggle" && self.sk_pending_target == target;
                card = card.child(toggle_row(
                    label,
                    &desc,
                    current,
                    dimmed_extra || pending || !self.sk_pending.is_empty(),
                    format!("lock-sk-toggle-{target}"),
                    cx.listener(move |this, _ev, _w, cx| {
                        this.sk_toggle(cx, &target_owned, !current);
                    }),
                ));
            }

            // behavior: either / mfa segmented chips
            card = card.child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(t("Security key behavior")),
            );
            let either_selected = self.sk_auth_mode != "mfa";
            let mfa_selected = self.sk_auth_mode == "mfa";
            let either_busy = self.sk_pending == "mode" && self.sk_pending_target == "either";
            let mfa_busy = self.sk_pending == "mode" && self.sk_pending_target == "mfa";
            card = card
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            chip_button(
                                "lock-sk-mode-either",
                                "Security key or password",
                                either_selected,
                                either_busy,
                            )
                            .on_click(
                                cx.listener(|this, _ev, _w, cx| this.sk_set_mode(cx, "either")),
                            ),
                        )
                        .child(
                            chip_button(
                                "lock-sk-mode-mfa",
                                "Security key + password",
                                mfa_selected,
                                mfa_busy,
                            )
                            .on_click(cx.listener(|this, _ev, _w, cx| this.sk_set_mode(cx, "mfa"))),
                        ),
                )
                .child(self.dim_text(&self.sk_mode_line()));

            let flags: [(&str, &str, &str, bool); 3] = [
                (
                    "touch-required",
                    "Touch requirement",
                    "Require touching the key during authentication",
                    self.sk_touch_required,
                ),
                (
                    "pin-verification",
                    "PIN verification",
                    "Require the authenticator PIN when the key supports it",
                    self.sk_pin_verification,
                ),
                (
                    "user-verification",
                    "User verification",
                    "Require the key's built-in user verification when available",
                    self.sk_user_verification,
                ),
            ];
            for (name, label, desc, on) in flags {
                let name_owned = name.to_string();
                let current = on;
                let pending = self.sk_pending == "flag" && self.sk_pending_target == name;
                card = card.child(toggle_row(
                    label,
                    desc,
                    current,
                    pending || !self.sk_pending.is_empty(),
                    format!("lock-sk-flag-{name}"),
                    cx.listener(move |this, _ev, _w, cx| {
                        this.sk_set_flag(cx, &name_owned, !current);
                    }),
                ));
            }

            card = card
                .child(self.dim_text("Real key setup that needs a PIN works best from a terminal right now. The Hub can show status and policy, but the underlying enrollment tool still prompts on stdin."))
                .child(self.dim_text("The security key covers sudo, admin prompts, the sign-in screen and the lock screen. On the lock screen it works beside your password, which always stays available."));
        } else {
            card = card.child(
                self.dim_text("Install pam-u2f to enroll a FIDO2 or U2F security key here."),
            );
        }

        if self.sk_supported && !self.sk_device_present {
            card = card
                .child(
                    self.dim_text("Insert your YubiKey or other security key, then retry setup."),
                )
                .child(small_button(
                    "lock-sk-retry".to_string(),
                    "RETRY SECURITY KEY",
                    false,
                    !self.sk_pending.is_empty(),
                    cx.listener(|this, _ev, _w, cx| {
                        this.reload_security_key();
                        cx.notify();
                    }),
                ));
        }
        if self.sk_supported && self.sk_device_present && !self.sk_enrolled {
            card = card.child(self.dim_text(
                "No passkeys yet. Set up the inserted security key below and it will show up here.",
            ));
        }
        if self.sk_supported && self.sk_device_present && self.sk_enrolled {
            card = card.child(self.dim_text(
                "Use Add security key to enroll another key, or remove an old one below.",
            ));
        }

        card = card.child(section_header(t("PASSKEYS")));
        for (i, entry) in self.sk_credential_ids.iter().enumerate() {
            let id = credential_id(entry);
            let remove_id = id.clone();
            let removing = self.sk_pending == "remove" && self.sk_pending_target == id;
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .w(px(180.))
                            .text_color(rgba(TEXT))
                            .child(credential_label(entry)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.))
                            .text_color(rgba(FAINT))
                            .child(format!("Credential {id}")),
                    )
                    .child(small_button(
                        format!("lock-sk-remove-{i}"),
                        if removing { "REMOVING…" } else { "REMOVE" },
                        false,
                        !self.sk_pending.is_empty(),
                        cx.listener(move |this, _ev, _w, cx| this.sk_remove(cx, remove_id.clone())),
                    )),
            );
        }

        let enroll_label = if self.sk_enrolled {
            "ADD SECURITY KEY"
        } else {
            "SET UP SECURITY KEY"
        };
        card = card.child(small_button(
            "lock-sk-enroll".to_string(),
            enroll_label,
            true,
            !self.sk_pending.is_empty() || !self.sk_supported || !self.sk_device_present,
            cx.listener(|this, _ev, _w, cx| this.sk_enroll(cx)),
        ));
        if !self.sk_error.is_empty() {
            card = card.child(error_line(&self.sk_error.clone()));
        }
        card.into_any()
    }

    fn render_settings_card(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(PANEL));
        let summary = if self.sett_open {
            String::new()
        } else {
            format!(
                "{}  ·  {}",
                self.keyring_status_line(),
                self.fingerprint_status_line()
            )
        };
        let chevron = if self.sett_open { "▾" } else { "▸" };
        card = card.child(
            div()
                .id("lock-sett-head")
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(|this, _ev, _w, cx| {
                    this.sett_open = !this.sett_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(t("Sign-in, Fingerprint & Security key")),
                )
                .child(div().text_color(rgba(DIM)).child(chevron.to_string()))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.))
                        .text_color(rgba(DIM))
                        .child(summary),
                ),
        );
        if self.sett_open {
            // QML's two inner columns: keyring + fingerprint left
            // (about 56%), security key right.
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .gap_4()
                    .items_start()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(self.render_keyring_section(cx))
                            .child(div().h(px(1.)).bg(rgba(LINE)))
                            .child(self.render_fingerprint_section(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(self.render_security_key_section(cx)),
                    ),
            );
        }
        card.into_any()
    }

    fn render_skin_tile(
        &self,
        index: usize,
        skin: &Skin,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let active = skin.slug == self.active;
        let busy = self.pending_slug == skin.slug && !self.greeter_pending;
        let ordinal = self
            .skins
            .iter()
            .position(|row| row.slug == skin.slug)
            .map(|pos| pos + 1)
            .unwrap_or(index + 1);
        let slug_apply = skin.slug.clone();
        let slug_preview = skin.slug.clone();

        // 16:9 preview hero with the animated skin thumbnail.
        let mut hero = div()
            .relative()
            .w_full()
            .aspect_ratio(16.0 / 9.0)
            .rounded_md()
            .border_1()
            .border_color(rgba(if active { ACCENT } else { LINE }))
            .overflow_hidden()
            .bg(rgba(if active { PANEL } else { BG }));
        match skin_preview_path(&skin.preview) {
            Some(path) => {
                hero = hero.child(
                    img(path)
                        .id(("lock-gif", ordinal as u64))
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Cover),
                );
            }
            None => {
                hero = hero.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.))
                        .text_color(rgba(FAINT))
                        .child(t("no preview")),
                );
            }
        }
        if busy {
            hero = hero.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000099))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(t("Applying\u{2026}")),
            );
        }
        hero = hero.child(
            div()
                .id(("lock-skin-preview", ordinal as u64))
                .absolute()
                .left(px(8.))
                .bottom(px(8.))
                .px_2()
                .py_0()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(rgba(FIELD_BORDER))
                .bg(rgba(PANEL))
                .text_size(px(11.))
                .text_color(rgba(TEXT))
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.preview_skin(cx, slug_preview.clone());
                }))
                .child(t("\u{25b6} Preview")),
        );

        let mut body = div()
            .id(("lock-skin-tile", ordinal as u64))
            .relative()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(if active { ACCENT } else { LINE }))
            .bg(rgba(if active { PANEL } else { BG }))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                this.apply_skin(cx, slug_apply.clone());
            }))
            .child(hero);

        let mut head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.))
                    .font_family("monospace")
                    .text_color(rgba(if active { ACCENT } else { FAINT }))
                    .child(format!("{ordinal:02}")),
            )
            .child(
                div()
                    .flex_1()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(skin.name.clone()),
            );
        if busy || active {
            head = head.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(div().size(px(6.)).rounded_full().bg(rgba(ACCENT)))
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(if busy { TEXT } else { ACCENT }))
                            .child(if busy { "APPLYING" } else { "ACTIVE" }),
                    ),
            );
        }
        body = body.child(head);
        if !skin.tags.is_empty() {
            body = body.child(
                div()
                    .text_size(px(10.))
                    .text_color(rgba(FAINT))
                    .child(skin.tags.join("  \u{00b7}  ").to_uppercase()),
            );
        }
        if !skin.summary.is_empty() {
            body = body.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(skin.summary.clone()),
            );
        }
        if !skin.blurb.is_empty() {
            body = body.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(skin.blurb.clone()),
            );
        }
        body.into_any()
    }

    fn render_gallery(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut gallery = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(section_header(t("LOCK SKINS")))
                .child(div().flex_1())
                .child(div().w(px(220.)).child(self.skin_query.clone())),
        );
        if self.load_failed {
            gallery = gallery
                .child(self.dim_text("Couldn't read the lock skins list. Try again."))
                .child(small_button(
                    "lock-skins-try-again".to_string(),
                    "TRY AGAIN",
                    false,
                    false,
                    cx.listener(|this, _ev, _w, cx| this.rescan(cx)),
                ));
            return gallery.into_any();
        }
        if self.skins.is_empty() {
            gallery = gallery.child(self.dim_text(
                "No lock skins installed yet. Put a qylock theme in ~/.local/share/qylock/themes, then rescan.",
            ));
            return gallery.into_any();
        }
        let query = field_text(&self.skin_query, cx);
        let shown: Vec<Skin> = self
            .skins
            .iter()
            .filter(|skin| skin_matches_query(skin, &query))
            .cloned()
            .collect();
        if shown.is_empty() {
            gallery = gallery.child(self.dim_text("No skins match your search."));
            return gallery.into_any();
        }
        let measured = *self.gallery_width.borrow();
        let cols = if measured > 0.0 {
            cols_for_width(measured)
        } else {
            3
        };
        let grouped = build_columns(&shown, cols);
        let mut masonry = div()
            .id("lock-masonry")
            .flex()
            .flex_row()
            .gap_3()
            .items_start();
        for column in &grouped {
            let mut col = div().flex_1().min_w_0().flex().flex_col().gap_3();
            for skin in column {
                let index = self
                    .skins
                    .iter()
                    .position(|row| row.slug == skin.slug)
                    .unwrap_or(0);
                col = col.child(self.render_skin_tile(index, skin, cx));
            }
            masonry = masonry.child(col);
        }
        gallery = gallery.child(WidthRecorder {
            inner: masonry,
            cell: self.gallery_width.clone(),
        });
        gallery.into_any()
    }
}

impl Render for LockscreenPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut content = div().flex().flex_col().gap_3();
        // head: title + RESCAN, caveat, error, greeter line (QML head block)
        content = content.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(t("Lockscreen")),
                )
                .child(small_button(
                    "lock-rescan".to_string(),
                    "RESCAN",
                    false,
                    false,
                    cx.listener(|this, _ev, _w, cx| this.rescan(cx)),
                )),
        );
        content = content.child(self.dim_text(
            "Pick the skin your lock and sign-in screens wear. It only swaps the look, never your login; applying reskins the sign-in screen too, so you will be asked for your password.",
        ));
        if !self.error.is_empty() {
            content = content.child(error_line(&self.error.clone()));
        }
        if self.greeter_pending {
            content = content.child(self.dim_text(
                "Your lock screen has switched. Enter your password to reskin the sign-in screen too.",
            ));
        }
        content = content
            .child(self.render_settings_card(cx))
            .child(self.render_gallery(cx));

        let mut root = div()
            .id("lockscreen-root")
            .relative()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_fp_key(event, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .child(
                div()
                    .id("lockscreen-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_5()
                    .py_4()
                    .child(content),
            );
        if self.fp_overlay {
            root = root.child(self.render_fp_overlay(cx));
        }
        root
    }
}

// ---------------------------------------------------------------------------
// Tests: pure QML-parity parsers only (no daemons, no GPUI runtime).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fprintd_list_parses_like_qml() {
        let text = "found 1 devices\nUsing device /net/reactivated/Fprint/Device/0\nDevice at /net/reactivated/Fprint/Device/0 on Synaptics Sensors (press):\n - #0: right-index-finger\n - #1: left-thumb\n";
        let parsed = parse_fingerprint_list(text);
        assert_eq!(parsed.device, "/net/reactivated/Fprint/Device/0");
        assert_eq!(parsed.device_name, "Synaptics Sensors");
        assert_eq!(parsed.fingers, vec!["right-index-finger", "left-thumb"]);
        assert!(parsed.ready);
        assert!(parsed.daemon);
    }

    #[test]
    fn fprintd_list_empty_is_not_ready() {
        let parsed = parse_fingerprint_list("found 0 devices\n");
        assert!(!parsed.ready);
        assert!(!parsed.daemon);
        assert!(parsed.fingers.is_empty());
        let none = parse_fingerprint_list("");
        assert!(!none.ready && !none.daemon);
    }

    #[test]
    fn enroll_finger_name_normalizes_spaced_form() {
        assert_eq!(
            enroll_finger_name(
                "Enrolling \"right index finger\".\nEnroll result: enroll-completed"
            ),
            Some("right-index-finger".to_string())
        );
        assert_eq!(enroll_finger_name("no finger here"), None);
        assert_eq!(enroll_finger_name("Enrolling \"something\"."), None);
    }

    #[test]
    fn friendly_and_credential_helpers() {
        let mut names = Map::new();
        names.insert("right-index-finger".to_string(), json!("Right index"));
        assert_eq!(friendly_name(&names, "right-index-finger"), "Right index");
        assert_eq!(friendly_name(&names, "left-thumb"), "left thumb");

        assert_eq!(
            credential_id(&json!({"id": "cred-1", "label": "YubiKey"})),
            "cred-1"
        );
        assert_eq!(
            credential_label(&json!({"id": "cred-1", "label": "YubiKey"})),
            "YubiKey"
        );
        assert_eq!(credential_id(&json!({"id": 7})), "7");
        assert_eq!(credential_label(&json!({"id": 7})), "Security key 7");
        assert_eq!(credential_id(&json!("bare")), "bare");
    }

    #[test]
    fn skin_parsing_mirrors_qml_mapping() {
        let skin = skin_from_value(&json!({
            "slug": "clockwork/orbital",
            "name": "Orbital",
            "theme": "Clockwork",
            "preview": "file:///tmp/orbital.gif",
            "summary": "s",
            "blurb": "b",
            "tags": ["Clockwork"],
            "active": true,
            "installed": true
        }))
        .expect("skin");
        assert_eq!(skin.slug, "clockwork/orbital");
        assert_eq!(skin.name, "Orbital");
        assert!(skin.active);
        // name falls back to the slug when absent (QML mapping).
        let fallback = skin_from_value(&json!({"slug": "x/y"})).expect("skin");
        assert_eq!(fallback.name, "x/y");
        assert!(skin_from_value(&json!({"name": "no slug"})).is_none());
    }
    #[test]
    fn result_tokens_parse_like_fpump() {
        assert_eq!(
            parse_result_tokens("Enroll result: enroll-stage-passed"),
            vec!["enroll-stage-passed".to_string()]
        );
        assert_eq!(
            parse_result_tokens("Verify result: verify-no-match\nEnroll result: enroll-completed"),
            vec![
                "verify-no-match".to_string(),
                "enroll-completed".to_string()
            ]
        );
        assert!(parse_result_tokens("Using device /x").is_empty());
        assert!(parse_result_tokens("Enroll result:").is_empty());
    }

    #[test]
    fn term_append_and_tail_mirror_qml() {
        let mut term = append_term_text(
            "",
            "Using device /net/reactivated/Fprint/Device/0\nEnroll result: enroll-stage-passed\n",
        );
        assert_eq!(term, "Enroll result: enroll-stage-passed\n");
        term = append_term_text(&term, "  \nsecond line  \n");
        assert_eq!(
            term_tail(&term),
            [
                "Enroll result: enroll-stage-passed".to_string(),
                "second line".to_string()
            ]
        );
        assert_eq!(term_tail(""), [String::new(), String::new()]);
        assert_eq!(term_tail("only"), [String::new(), "only".to_string()]);
    }

    #[test]
    fn stages_total_and_headlines_mirror_qml() {
        assert_eq!(parse_stages_total("v i 12\n"), 12);
        assert_eq!(parse_stages_total("garbage"), 0);
        assert_eq!(fp_headline("enroll", ""), "Touch the sensor");
        assert_eq!(
            fp_headline("enroll", "enroll-stage-passed"),
            "Stage captured — lift and touch again"
        );
        assert_eq!(fp_headline("enroll", "enroll-completed"), "Enrolled");
        assert_eq!(fp_headline("verify", "verify-match"), "Match");
        assert_eq!(
            fp_headline("verify", "verify-unknown-error"),
            "Verification failed — try again"
        );
        assert_eq!(
            fp_headline("enroll", "enroll-retry-scan"),
            "Scan didn't read cleanly — touch again"
        );
        assert_eq!(
            fp_headline("verify", "verify-disconnected"),
            "Sensor disconnected"
        );
    }
    #[test]
    fn gallery_cols_and_masonry_mirror_qml() {
        assert_eq!(cols_for_width(1400.0), 4);
        assert_eq!(cols_for_width(1320.0), 4);
        assert_eq!(cols_for_width(1000.0), 3);
        assert_eq!(cols_for_width(700.0), 2);
        assert_eq!(cols_for_width(300.0), 1);
        let mk = |slug: &str, blurb_len: usize| Skin {
            slug: slug.to_string(),
            name: slug.to_string(),
            blurb: "x".repeat(blurb_len),
            ..Skin::default()
        };
        let skins = vec![mk("a", 0), mk("b", 300), mk("c", 0), mk("d", 0)];
        let cols = build_columns(&skins, 2);
        assert_eq!(cols.len(), 2);
        // b's tall estimate balances d into column 1 beside it.
        let slugs =
            |col: &Vec<Skin>| -> Vec<String> { col.iter().map(|s| s.slug.clone()).collect() };
        assert_eq!(slugs(&cols[0]), vec!["a".to_string(), "c".to_string()]);
        assert_eq!(slugs(&cols[1]), vec!["b".to_string(), "d".to_string()]);
        assert_eq!(build_columns(&skins, 1).len(), 1);
    }

    #[test]
    fn skin_query_and_preview_path_mirror_qml() {
        let skin = Skin {
            slug: "clockwork/orbital".to_string(),
            name: "Orbital".to_string(),
            theme: "Clockwork".to_string(),
            summary: "rings".to_string(),
            blurb: "spacey".to_string(),
            tags: vec!["minimal".to_string()],
            ..Skin::default()
        };
        assert!(skin_matches_query(&skin, ""));
        assert!(skin_matches_query(&skin, "ORBital"));
        assert!(skin_matches_query(&skin, "minimal"));
        assert!(skin_matches_query(&skin, "spacey"));
        assert!(!skin_matches_query(&skin, "neon"));
        assert_eq!(
            skin_preview_path("file:///tmp/my%20orbital.gif"),
            Some(std::path::PathBuf::from("/tmp/my orbital.gif"))
        );
        assert_eq!(
            skin_preview_path("/tmp/plain.gif"),
            Some(std::path::PathBuf::from("/tmp/plain.gif"))
        );
        assert_eq!(skin_preview_path(""), None);
    }
}
