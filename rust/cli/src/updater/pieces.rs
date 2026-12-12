//! Build pieces: the deploy step's per-component progress, parsed from
//! `::piece::` markers in the run's output, with a blended duration
//! history, mirroring `ryoku/cli/internal/updater/pieces.go`. The
//! methods here extend the runstate publisher, as in Go.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::sys;
use crate::updater::runstate::{
    now_ms, Publisher, PublisherInner, STEP_DONE, STEP_FAILED, STEP_PENDING, STEP_RUNNING,
    STEP_SKIPPED,
};

/// One build piece's state in the run-state document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Piece {
    #[serde(rename = "key")]
    pub key: String,
    #[serde(rename = "label")]
    pub label: String,
    #[serde(rename = "state")]
    pub state: String,
    #[serde(rename = "began", default, skip_serializing_if = "is_zero_i64")]
    pub began: i64,
    #[serde(rename = "took", default, skip_serializing_if = "is_zero_i64")]
    pub took: i64,
    #[serde(rename = "progress", default, skip_serializing_if = "is_zero_f64")]
    pub frac: f64,
    #[serde(rename = "detail", default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(rename = "note", default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(rename = "typical", default, skip_serializing_if = "is_zero_i64")]
    pub typical: i64,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

/// A copy of the build-piece state safe for the console to retain.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PieceView {
    pub step: String,
    pub pieces: Vec<Piece>,
    pub running: i32,
    pub typical: i64,
    pub first: bool,
}

fn piece_label(key: &str, carried: &str) -> String {
    let label = match key {
        "shell" => "redku-shell, the desktop daemon",
        "wm" => "compositor providers",
        "hub" => "redku-hub, the settings backend",
        "cli" => "the redku command",
        "blobs" => "Ryoku.Blobs, the frame renderer",
        "picker" => "Redku.Ryogami, the wallpaper picker",
        "hypr-plugins" => "Hyprland compositor plugins",
        "modules" => "shell and Hub modules",
        "config" => "configuration files",
        "desktop" => "restarting the desktop",
        _ => return carried.to_string(),
    };
    redku_i18n::t(label).to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PieceHistoryEntry {
    #[serde(rename = "key")]
    pub key: String,
    #[serde(rename = "label")]
    pub label: String,
    #[serde(rename = "took")]
    pub took: i64,
    #[serde(rename = "runs")]
    pub runs: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PieceHistoryFile {
    #[serde(rename = "pieces")]
    pieces: Vec<PieceHistoryEntry>,
    #[serde(rename = "updated")]
    updated: String,
}

fn piece_history_path() -> String {
    PathBuf::from(sys::state_dir())
        .join("deploy-pieces.json")
        .to_string_lossy()
        .into_owned()
}

// History is a hint, never a prerequisite for an update. A missing, old
// or malformed file therefore reads exactly like a first build.
pub(crate) fn load_piece_history() -> Vec<PieceHistoryEntry> {
    let Ok(body) = fs::read_to_string(piece_history_path()) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<PieceHistoryFile>(&body) else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for entry in file.pieces {
        if entry.key.is_empty()
            || entry.took < 0
            || entry.runs < 0
            || !seen.insert(entry.key.clone())
        {
            continue;
        }
        out.push(entry);
    }
    out
}

pub(crate) fn write_piece_history(entries: Vec<PieceHistoryEntry>) {
    let file = PieceHistoryFile {
        pieces: entries,
        updated: sys::now_rfc3339_utc(),
    };
    let Ok(body) = serde_json::to_string(&file) else {
        return;
    };
    let path = piece_history_path();
    if let Some(parent) = std::path::Path::new(&path).parent() {
        if sys::make_dir_all_0755(parent).is_err() {
            return;
        }
    }
    let tmp = format!("{path}.tmp");
    if sys::write_file(&tmp, &body, 0o644).is_err() {
        return;
    }
    let _ = fs::rename(&tmp, &path);
}

pub(crate) fn reset_pieces_locked(inner: &mut PublisherInner) {
    inner.pieces = Vec::new();
    inner.pieces_step = String::new();
    inner.pieces_typical = 0;
    inner.pieces_settled = false;
    inner.first_build = false;
    inner.piece_frac = 0.0;
    inner.piece_history = Vec::new();
    inner.piece_order = Vec::new();
    inner.piece_notes = HashMap::new();
}

pub(crate) fn running_step_locked(inner: &PublisherInner) -> String {
    inner
        .steps
        .iter()
        .find(|s| s.state == STEP_RUNNING)
        .map(|s| s.key.clone())
        .unwrap_or_default()
}

impl Publisher {
    /// A snapshot of the current pieces for the console.
    #[allow(dead_code)] // consumed by the console slice
    pub(crate) fn current_pieces(&self) -> PieceView {
        let inner = self.lock_inner();
        current_pieces_locked(&inner)
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, PublisherInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) fn current_pieces_locked(inner: &PublisherInner) -> PieceView {
    let mut running = -1;
    for (i, piece) in inner.pieces.iter().enumerate() {
        if piece.state == STEP_RUNNING {
            running = i as i32;
            break;
        }
    }
    PieceView {
        step: inner.pieces_step.clone(),
        pieces: inner.pieces.clone(),
        running,
        typical: inner.pieces_typical,
        first: inner.first_build,
    }
}

#[derive(Debug, Default)]
pub(crate) struct PieceNotice {
    pub marker: bool,
    pub changed: bool,
    pub opened: bool,
    pub first: bool,
    pub has_settled: bool,
    pub view: PieceView,
    pub settled: Piece,
}

pub(crate) fn handle_piece_marker_locked(inner: &mut PublisherInner, line: &str) -> PieceNotice {
    let Some(body) = line.strip_prefix("::piece:: ") else {
        return PieceNotice::default();
    };
    let mut notice = PieceNotice {
        marker: true,
        ..PieceNotice::default()
    };
    if let Some(rest) = body.strip_prefix("begin ") {
        let Some(space) = rest.find(' ') else {
            return notice;
        };
        if space == 0 || space == rest.len() - 1 {
            return notice;
        }
        let key = &rest[..space];
        let label = rest[space + 1..].trim();
        if !valid_piece_key(key) || label.is_empty() {
            return notice;
        }
        return begin_piece_locked(inner, key, label);
    }
    if let Some(rest) = body.strip_prefix("end ") {
        let Some((key, status)) = rest.split_once(' ') else {
            return notice;
        };
        let status = status.trim();
        if status.is_empty() || status.contains([' ', '\t']) || !valid_piece_key(key) {
            return notice;
        }
        let state = match status {
            STEP_DONE => STEP_DONE,
            STEP_SKIPPED => STEP_SKIPPED,
            STEP_FAILED => STEP_FAILED,
            _ => return notice,
        };
        if let Some(settled) = settle_named_piece_locked(inner, key, state) {
            notice.changed = true;
            notice.has_settled = true;
            notice.settled = settled;
        }
        return notice;
    }
    if body == "note" || body.starts_with("note ") {
        let text = body.strip_prefix("note").unwrap_or(body).trim();
        if !text.is_empty() && note_running_piece_locked(inner, text) {
            notice.changed = true;
        }
        return notice;
    }
    notice
}

fn valid_piece_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn begin_piece_locked(inner: &mut PublisherInner, key: &str, carried: &str) -> PieceNotice {
    let mut notice = PieceNotice {
        marker: true,
        ..PieceNotice::default()
    };
    let step = running_step_locked(inner);
    if step.is_empty() {
        return notice;
    }
    if !inner.pieces_step.is_empty() && inner.pieces_step != step {
        reset_pieces_locked(inner);
    }
    if inner.pieces_step.is_empty() {
        inner.pieces_step = step.clone();
        inner.piece_history = load_piece_history();
        inner.first_build = inner.piece_history.is_empty();
        inner.piece_notes = HashMap::new();
        let history = inner.piece_history.clone();
        for entry in &history {
            inner.pieces.push(Piece {
                key: entry.key.clone(),
                label: piece_label(&entry.key, &entry.label),
                state: STEP_PENDING.to_string(),
                typical: entry.took,
                ..Piece::default()
            });
            inner.pieces_typical += entry.took;
        }
        notice.opened = true;
        notice.first = inner.first_build;
    }
    if let Some(settled) = settle_running_piece_locked(inner, STEP_DONE) {
        notice.has_settled = true;
        notice.settled = settled;
    }
    let idx = match piece_index_locked(inner, key) {
        Some(i) => i,
        None => {
            inner.pieces.push(Piece {
                key: key.to_string(),
                state: STEP_PENDING.to_string(),
                ..Piece::default()
            });
            inner.pieces.len() - 1
        }
    };
    let label = piece_label(key, carried);
    {
        let piece = &mut inner.pieces[idx];
        piece.label = label;
        piece.state = STEP_RUNNING.to_string();
        piece.began = now_ms();
        piece.took = 0;
        piece.frac = 0.0;
        piece.detail = String::new();
        piece.note = String::new();
    }
    inner.piece_notes.remove(key);
    if !inner.piece_order.iter().any(|k| k == key) {
        inner.piece_order.push(key.to_string());
    }
    notice.changed = true;
    if notice.opened {
        notice.view = current_pieces_locked(inner);
    }
    notice
}

pub(crate) fn piece_index_locked(inner: &PublisherInner, key: &str) -> Option<usize> {
    inner.pieces.iter().position(|p| p.key == key)
}

pub(crate) fn running_piece_index_locked(inner: &PublisherInner) -> i32 {
    inner
        .pieces
        .iter()
        .position(|p| p.state == STEP_RUNNING)
        .map(|i| i as i32)
        .unwrap_or(-1)
}

fn settle_named_piece_locked(inner: &mut PublisherInner, key: &str, state: &str) -> Option<Piece> {
    let i = running_piece_index_locked(inner);
    if i < 0 || inner.pieces[i as usize].key != key {
        return None;
    }
    Some(settle_piece_locked(inner, i as usize, state))
}

fn settle_running_piece_locked(inner: &mut PublisherInner, state: &str) -> Option<Piece> {
    let i = running_piece_index_locked(inner);
    if i < 0 {
        return None;
    }
    Some(settle_piece_locked(inner, i as usize, state))
}

fn settle_piece_locked(inner: &mut PublisherInner, i: usize, state: &str) -> Piece {
    {
        let piece = &mut inner.pieces[i];
        if piece.began > 0 {
            piece.took = (now_ms() - piece.began).max(0);
        }
        piece.state = state.to_string();
    }
    inner.pieces[i].clone()
}

fn note_running_piece_locked(inner: &mut PublisherInner, text: &str) -> bool {
    let i = running_piece_index_locked(inner);
    if i < 0 {
        return false;
    }
    let key = inner.pieces[i as usize].key.clone();
    let notes = inner.piece_notes.entry(key).or_default();
    if notes.iter().any(|n| n == text) || notes.len() >= 2 {
        return false;
    }
    notes.push(text.to_string());
    let joined = notes.join(" · ");
    inner.pieces[i as usize].note = joined;
    true
}

pub(crate) fn observe_piece_output_locked(inner: &mut PublisherInner, line: &str) {
    let i = running_piece_index_locked(inner);
    if i < 0 {
        return;
    }
    let i = i as usize;
    inner.pieces[i].detail = line.trim().to_string();
    if let Some((x_str, y_str)) = crate::updater::runstate::fraction_parts(line) {
        if let (Some(x), Some(y)) = (parse_fraction_part(x_str), parse_fraction_part(y_str)) {
            if y > 0 && x <= y {
                let frac = x as f64 / y as f64;
                if frac > inner.pieces[i].frac {
                    inner.pieces[i].frac = frac;
                }
            }
        }
    }
}

pub(crate) fn settle_pieces_for_step_locked(
    inner: &mut PublisherInner,
    step: &str,
    state: &str,
) -> Option<Piece> {
    if inner.pieces_step.is_empty() || inner.pieces_step != step || inner.pieces_settled {
        return None;
    }
    inner.pieces_settled = true;
    let piece_state = match state {
        STEP_FAILED => STEP_FAILED,
        STEP_SKIPPED => STEP_SKIPPED,
        _ => STEP_DONE,
    };
    let settled = settle_running_piece_locked(inner, piece_state);
    inner.pieces.retain(|pc| pc.state != STEP_PENDING);
    update_piece_history_locked(inner);
    settled
}

fn update_piece_history_locked(inner: &mut PublisherInner) {
    let old: HashMap<String, PieceHistoryEntry> = inner
        .piece_history
        .iter()
        .map(|e| (e.key.clone(), e.clone()))
        .collect();
    let by_key: HashMap<String, Piece> = inner
        .pieces
        .iter()
        .map(|pc| (pc.key.clone(), pc.clone()))
        .collect();
    let mut out: Vec<PieceHistoryEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for key in &inner.piece_order.clone() {
        let Some(piece) = by_key.get(key) else {
            continue;
        };
        let had = old.get(key);
        let mut entry = had.cloned().unwrap_or_default();
        if piece.state == STEP_DONE {
            if had.is_none() || entry.runs == 0 {
                entry.took = piece.took;
            } else {
                entry.took = (0.6 * entry.took as f64 + 0.4 * piece.took as f64).round() as i64;
            }
            entry.key = piece.key.clone();
            entry.label = piece.label.clone();
            entry.runs += 1;
        } else if had.is_none() {
            continue;
        }
        out.push(entry);
        seen.insert(key.clone());
    }
    for entry in &inner.piece_history.clone() {
        if !seen.contains(&entry.key) {
            out.push(entry.clone());
        }
    }
    write_piece_history(out.clone());
    inner.piece_history = out;
}

// parseFractionPart: digits only, wrapping like Go's int arithmetic.
pub(crate) fn parse_fraction_part(s: &str) -> Option<i64> {
    let mut n: i64 = 0;
    for c in s.chars() {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.wrapping_mul(10).wrapping_add(c as i64 - '0' as i64);
    }
    Some(n)
}

// pieceStepFraction estimates just the running step's share. Its
// remembered high-water mark prevents a new compiler's first line from
// moving the run backwards.
pub(crate) fn piece_step_fraction(inner: &mut PublisherInner) -> f64 {
    if inner.pieces.is_empty() {
        return 0.0;
    }
    let frac = if inner.pieces_typical > 0 {
        let median = median_piece_typical(&inner.pieces);
        let mut progressed = 0.0f64;
        for piece in &inner.pieces {
            let mut typical = piece.typical;
            if typical <= 0 {
                typical = median;
            }
            if typical <= 0 {
                continue;
            }
            match piece.state.as_str() {
                STEP_DONE | STEP_SKIPPED | STEP_FAILED => {
                    progressed += typical as f64;
                }
                STEP_RUNNING => {
                    let mut share = piece.frac;
                    if piece.began > 0 {
                        let elapsed = ((now_ms() - piece.began).max(0) as f64) / typical as f64;
                        share = share.max(elapsed.min(0.95));
                    }
                    progressed += typical as f64 * share;
                }
                _ => {}
            }
        }
        progressed / inner.pieces_typical as f64
    } else {
        let mut settled = 0i64;
        let mut running_share = 0.0f64;
        for piece in &inner.pieces {
            match piece.state.as_str() {
                STEP_DONE | STEP_SKIPPED | STEP_FAILED => settled += 1,
                STEP_RUNNING => {
                    running_share = piece.frac;
                    if running_share == 0.0 {
                        running_share = 0.5;
                    }
                }
                _ => {}
            }
        }
        let remaining_guess = (12 - settled).max(2);
        (settled as f64 + running_share) / (settled + 1 + remaining_guess) as f64
    };
    let frac = frac.clamp(0.02, 0.97);
    inner.piece_frac = inner.piece_frac.max(frac).min(0.97);
    inner.piece_frac
}

fn median_piece_typical(pieces: &[Piece]) -> i64 {
    let mut known: Vec<i64> = pieces
        .iter()
        .map(|p| p.typical)
        .filter(|t| *t > 0)
        .collect();
    if known.is_empty() {
        return 0;
    }
    known.sort();
    let mid = known.len() / 2;
    if known.len() % 2 == 1 {
        known[mid]
    } else {
        (known[mid - 1] + known[mid]) / 2
    }
}

// firstBuildExplainer is what a box hears the first time it builds from
// source: the console prints it under the open header, the log keeps it.
pub(crate) fn first_build_explainer() -> String {
    redku_i18n::t(
        "First build on this box: every piece compiles from scratch, which takes a few minutes. Later updates reuse the build caches and take a fraction of that.",
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use crate::updater::runstate::{RunState, RunStep, STEP_RUNNING};

    fn piece_publisher() -> Publisher {
        let publisher = Publisher::new();
        {
            let mut inner = publisher.lock_inner();
            inner.active = true;
            inner.phase = "running".to_string();
            inner.steps = vec![RunStep {
                key: "deploy".to_string(),
                label: "Deploying the desktop".to_string(),
                state: STEP_RUNNING.to_string(),
                began: now_ms(),
                ..RunStep::default()
            }];
            inner.last_write = Some(std::time::Instant::now());
        }
        publisher
    }

    fn seed_piece_history(entries: Vec<PieceHistoryEntry>) {
        write_piece_history(entries.clone());
        assert_eq!(load_piece_history(), entries);
    }

    fn history_entry(key: &str, label: &str, took: i64, runs: i64) -> PieceHistoryEntry {
        PieceHistoryEntry {
            key: key.to_string(),
            label: label.to_string(),
            took,
            runs,
        }
    }

    #[test]
    fn piece_labels_translate_fixed_keys_and_carry_dynamic_apps() {
        assert_eq!(
            piece_label("shell", "carried"),
            redku_i18n::t("redku-shell, the desktop daemon")
        );
        assert_eq!(
            piece_label("app-extra", "a third-party app"),
            "a third-party app"
        );
    }

    #[test]
    fn piece_markers_begin_end_and_note() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[(
            "XDG_STATE_HOME",
            &temp_dir("pieces-state").to_string_lossy(),
        )]);
        seed_piece_history(vec![history_entry("shell", "old shell", 1200, 2)]);
        let publisher = piece_publisher();
        {
            let mut inner = publisher.lock_inner();
            inner.activity = "before marker".to_string();
        }

        publisher.observe("::piece:: begin shell carried shell label");
        let view = publisher.current_pieces();
        assert_eq!(view.step, "deploy");
        assert_eq!(view.running, 0);
        assert_eq!(view.pieces.len(), 1);
        assert_eq!(
            view.pieces[0].label,
            redku_i18n::t("redku-shell, the desktop daemon")
        );
        assert_eq!(view.pieces[0].state, STEP_RUNNING);
        assert_eq!(publisher.lock_inner().activity, "before marker");

        publisher.observe("::piece:: note compiled against Hyprland headers");
        assert_eq!(
            publisher.current_pieces().pieces[0].note,
            "compiled against Hyprland headers"
        );
        publisher.observe("[2/4] Building shell");
        let piece = publisher.current_pieces().pieces[0].clone();
        assert_eq!(piece.frac, 0.5);
        assert_eq!(piece.detail, "[2/4] Building shell");
        let activity = publisher.lock_inner().activity.clone();

        publisher.observe("::piece:: end shell ok");
        let view = publisher.current_pieces();
        assert_eq!(view.pieces[0].state, STEP_DONE);
        assert_eq!(view.running, -1);
        assert_eq!(publisher.lock_inner().activity, activity);
    }

    #[test]
    fn piece_begin_implicitly_ends_running_piece() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[(
            "XDG_STATE_HOME",
            &temp_dir("pieces-state2").to_string_lossy(),
        )]);
        let publisher = piece_publisher();
        publisher.observe("::piece:: begin shell shell");
        publisher.observe("::piece:: begin wm providers");
        let view = publisher.current_pieces();
        assert_eq!(view.pieces.len(), 2);
        assert_eq!(view.running, 1);
        assert_eq!(view.pieces[0].state, STEP_DONE);
        assert_eq!(view.pieces[1].state, STEP_RUNNING);
    }

    #[test]
    fn piece_implicit_settle_at_step_end() {
        for (step_state, want) in [(STEP_DONE, STEP_DONE), (STEP_FAILED, STEP_FAILED)] {
            let _lock = env_lock();
            let _guard = EnvGuard::set(&[(
                "XDG_STATE_HOME",
                &temp_dir("pieces-state3").to_string_lossy(),
            )]);
            seed_piece_history(vec![
                history_entry("shell", "shell", 1000, 1),
                history_entry("wm", "providers", 500, 1),
            ]);
            let publisher = piece_publisher();
            publisher.observe("::piece:: begin shell shell");
            let settled = {
                let mut inner = publisher.lock_inner();
                publisher.settle(&mut inner, 0, step_state)
            };
            let settled = settled.expect("settle returns the piece");
            assert_eq!(settled.state, want);
            let view = publisher.current_pieces();
            assert_eq!(view.pieces.len(), 1);
            assert_eq!(view.pieces[0].state, want);
        }
    }

    #[test]
    fn piece_markers_never_become_activity() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[(
            "XDG_STATE_HOME",
            &temp_dir("pieces-state4").to_string_lossy(),
        )]);
        seed_piece_history(vec![history_entry("shell", "shell", 1000, 1)]);
        let publisher = piece_publisher();
        {
            let mut inner = publisher.lock_inner();
            inner.activity = "compiler output".to_string();
        }
        for marker in [
            "::piece:: begin shell shell",
            "::piece:: note a useful fact",
            "::piece:: end shell skipped",
            "::piece:: malformed marker",
        ] {
            publisher.observe(marker);
            assert_ne!(
                publisher.lock_inner().activity,
                marker,
                "marker reached activity"
            );
        }
    }

    #[test]
    fn piece_progress_never_decreases() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[(
            "XDG_STATE_HOME",
            &temp_dir("pieces-state5").to_string_lossy(),
        )]);
        seed_piece_history(vec![history_entry("blobs", "blobs", 1000, 1)]);
        let publisher = piece_publisher();
        publisher.observe("::piece:: begin blobs blobs");
        publisher.observe("[8/10] compiling");
        publisher.observe("[2/10] another compiler phase");
        assert_eq!(publisher.current_pieces().pieces[0].frac, 0.8);
    }

    #[test]
    fn piece_history_round_trip_and_blend() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[(
            "XDG_STATE_HOME",
            &temp_dir("pieces-state6").to_string_lossy(),
        )]);
        let initial = vec![
            history_entry("shell", "shell", 1000, 3),
            history_entry("wm", "providers", 400, 1),
        ];
        write_piece_history(initial.clone());
        assert_eq!(load_piece_history(), initial);

        let publisher = Publisher::new();
        {
            let mut inner = publisher.lock_inner();
            inner.pieces = vec![Piece {
                key: "shell".to_string(),
                label: "shell".to_string(),
                state: STEP_DONE.to_string(),
                took: 2001,
                ..Piece::default()
            }];
            inner.piece_history = initial.clone();
            inner.piece_order = vec!["shell".to_string()];
        }
        {
            let mut inner = publisher.lock_inner();
            update_piece_history_locked(&mut inner);
        }
        let got = load_piece_history();
        let want_took = (0.6f64 * 1000.0 + 0.4 * 2001.0).round() as i64;
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].took, want_took);
        assert_eq!(got[0].runs, 4);
        assert_eq!(got[1], initial[1]);
    }

    #[test]
    fn failed_piece_leaves_history_untouched() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[(
            "XDG_STATE_HOME",
            &temp_dir("pieces-state7").to_string_lossy(),
        )]);
        let initial = vec![history_entry("shell", "shell", 1000, 3)];
        write_piece_history(initial.clone());
        let publisher = Publisher::new();
        {
            let mut inner = publisher.lock_inner();
            inner.pieces = vec![Piece {
                key: "shell".to_string(),
                label: "new label".to_string(),
                state: STEP_FAILED.to_string(),
                took: 9000,
                ..Piece::default()
            }];
            inner.piece_history = initial.clone();
            inner.piece_order = vec!["shell".to_string()];
        }
        {
            let mut inner = publisher.lock_inner();
            update_piece_history_locked(&mut inner);
        }
        assert_eq!(load_piece_history(), initial);
    }

    #[test]
    fn piece_step_fraction_monotonic_and_bounded() {
        let cases: Vec<(Vec<Piece>, i64)> = vec![
            (
                vec![
                    Piece {
                        key: "shell".into(),
                        state: STEP_DONE.into(),
                        typical: 1000,
                        ..Piece::default()
                    },
                    Piece {
                        key: "wm".into(),
                        state: STEP_RUNNING.into(),
                        began: now_ms(),
                        frac: 0.8,
                        typical: 1000,
                        ..Piece::default()
                    },
                    Piece {
                        key: "hub".into(),
                        state: STEP_PENDING.into(),
                        typical: 1000,
                        ..Piece::default()
                    },
                ],
                3000,
            ),
            (
                vec![
                    Piece {
                        key: "shell".into(),
                        state: STEP_DONE.into(),
                        ..Piece::default()
                    },
                    Piece {
                        key: "wm".into(),
                        state: STEP_RUNNING.into(),
                        began: now_ms(),
                        frac: 0.8,
                        ..Piece::default()
                    },
                ],
                0,
            ),
        ];
        for (pieces, typical) in cases {
            let publisher = Publisher::new();
            {
                let mut inner = publisher.lock_inner();
                inner.steps = vec![RunStep {
                    key: "deploy".to_string(),
                    state: STEP_RUNNING.to_string(),
                    ..RunStep::default()
                }];
                inner.pieces_step = "deploy".to_string();
                inner.pieces = pieces;
                inner.pieces_typical = typical;
            }
            let first = publisher.current_fraction();
            {
                let mut inner = publisher.lock_inner();
                for piece in inner.pieces.iter_mut() {
                    if piece.state == STEP_RUNNING {
                        piece.frac = 0.1;
                    }
                }
            }
            let second = publisher.current_fraction();
            assert!(
                (0.02..=0.97).contains(&first) && (0.02..=0.97).contains(&second),
                "fractions out of bounds: {first} then {second}"
            );
            assert!(second >= first, "fraction decreased: {first} then {second}");
        }
    }

    #[test]
    fn current_pieces_returns_copy() {
        let publisher = Publisher::new();
        {
            let mut inner = publisher.lock_inner();
            inner.pieces_step = "deploy".to_string();
            inner.pieces_typical = 1000;
            inner.pieces = vec![Piece {
                key: "shell".to_string(),
                label: "shell".to_string(),
                state: STEP_RUNNING.to_string(),
                ..Piece::default()
            }];
        }
        let mut view = publisher.current_pieces();
        view.pieces[0].label = "changed".to_string();
        view.pieces.push(Piece::default());
        let got = publisher.current_pieces();
        assert_eq!(got.pieces.len(), 1);
        assert_eq!(got.pieces[0].label, "shell");
    }

    #[test]
    fn piece_run_state_fields_omit_until_set() {
        let lock = env_lock();
        let _lock = lock;
        let runtime = temp_dir("pieces-runtime");
        let _guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &runtime.to_string_lossy())]);
        let publisher = Publisher::new();
        {
            let mut inner = publisher.lock_inner();
            inner.active = true;
            inner.phase = "running".to_string();
            inner.steps = vec![RunStep {
                key: "deploy".to_string(),
                state: STEP_RUNNING.to_string(),
                ..RunStep::default()
            }];
        }
        publisher.write();
        let body = std::fs::read_to_string(crate::updater::runstate::run_state_path()).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&body).unwrap();
        for key in ["pieces", "piecesStep", "piecesTypical", "firstBuild"] {
            assert!(
                raw.get(key).is_none(),
                "empty run-state unexpectedly contains {key:?}: {body}"
            );
        }

        {
            let mut inner = publisher.lock_inner();
            inner.pieces = vec![Piece {
                key: "shell".to_string(),
                label: "shell".to_string(),
                state: STEP_RUNNING.to_string(),
                ..Piece::default()
            }];
            inner.pieces_step = "deploy".to_string();
            inner.pieces_typical = 1000;
            inner.first_build = true;
        }
        publisher.write();
        let state: RunState = serde_json::from_str(
            &std::fs::read_to_string(crate::updater::runstate::run_state_path()).unwrap(),
        )
        .unwrap();
        assert_eq!(state.pieces.len(), 1);
        assert_eq!(state.pieces_step, "deploy");
        assert_eq!(state.pieces_typical, 1000);
        assert!(state.first_build);
    }
}
