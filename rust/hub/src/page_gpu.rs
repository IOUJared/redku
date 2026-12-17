//! Graphics & Power ("Machine") Hub page (GPUI slice).
//!
//! Port of `ryoku/hub/quickshell/pages/GpuPage.qml`. The QML page is
//! self-contained: every backend read/write is a `redku-hub gpu|
//! cpu` argv call, so this page uses the same verbs through
//! `backend::run` / `backend::run_json`:
//!
//! - loads on open: `gpu caps`, `gpu apply availability`,
//!   `gpu mode get`, `gpu mux get`, `gpu tune caps`,
//!   `gpu tune preset list`, `cpu active` then `cpu caps <profile>`,
//!   plus a one-shot version of the QML live-telemetry probe.
//! - writes: `gpu mode set <m>`, `gpu mux set <m>`,
//!   `gpu tune set <gpu> <id> <value>`, `gpu tune reset`,
//!   `gpu tune preset apply|save|delete <name>`,
//!   `cpu set <scope> <id> <value>`, `cpu switch <name>`,
//!   `gpu apply disable`, `gpu apply enable --dry-run` (plan), and
//!   the kitty-spawned `gpu apply enable`.
//!
//! The live power-profile switch (`cpu switch`) is the QML verb; the
//! backend forwards it to the shell daemon's
//! `powerprofiles.setProfile {profile}` call, and `cpu active`
//! returns `{activeProfile, profiles}` — the same data as the
//! daemon's `powerprofiles.state {active_profile, profiles}`. The
//! QML page never calls the daemon directly, so neither does this
//! page; the daemon stays the single owner of the pick.
//!
//! Slice deviations from the QML page:
//! - Sliders track locally while dragging and write once on
//!   release (rounded, like the QML `Slid` seat). The QML `Slid`
//!   fires per seat, which would escalate through pkexec on every
//!   mouse move; one write per gesture keeps the prompt honest.
//! - `cpu caps` also returns battery charge-limit/ASPM tunables
//!   and idle `battery.*` steppers, which the QML file loads but
//!   its repeaters do not render (its schema lists BATTERY and
//!   ON BATTERY groups). They are rendered here, capability-gated
//!   and scoped `battery` / `idle` exactly as `cpu set` expects.
//!
//! Everything else follows the QML sections and order.
//!
//! Live telemetry polls on the same 2 s cadence as QML's timer, and
//! preset naming accepts on Enter like the QML entry.

use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, rgba, Bounds, Context, Entity, FontWeight, MouseButton, Pixels, Render,
    ScrollHandle, Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::{Submitted, TextField};
use redku_i18n::t;

// --- palette (mirrors main.rs / page_window.rs) ----------------------------

fn accent() -> gpui::Rgba {
    rgba(0x7aa2f7ff)
}
fn dark_on_accent() -> gpui::Rgba {
    rgba(0x10131aff)
}
fn card_bg() -> gpui::Rgba {
    rgba(0x14161cff)
}
fn line_c() -> gpui::Rgba {
    rgba(0x2a2e3aff)
}
fn line_strong() -> gpui::Rgba {
    rgba(0x3b4252ff)
}
fn text_c() -> gpui::Rgba {
    rgba(0xe6e9f0ff)
}
fn dim_c() -> gpui::Rgba {
    rgba(0x9aa5ceff)
}
fn faint_c() -> gpui::Rgba {
    rgba(0x565f89ff)
}
fn track_off() -> gpui::Rgba {
    rgba(0x2a2e3aff)
}
fn error_c() -> gpui::Rgba {
    rgba(0xe06c75ff)
}

// --- small helpers (mirroring the QML property derivations) ----------------

/// FNV-1a hash for element ids built from tunable keys.
fn hash_key(text: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn str_field<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

fn bool_field(obj: &Value, key: &str) -> bool {
    obj.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn f64_field(obj: &Value, key: &str, default: f64) -> f64 {
    obj.get(key).and_then(|v| v.as_f64()).unwrap_or(default)
}

fn fmt_num_trim(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// The QML live-telemetry probe, verbatim: a runtime-suspended
/// discrete GPU reports `asleep` instead of being probed awake.
const LIVE_PROBE: &str = r##"
for st in /sys/bus/pci/drivers/nvidia/*/power/runtime_status; do
  [ -r "$st" ] || continue
  IFS= read -r s < "$st"
  [ "$s" = suspended ] && { echo asleep; exit 0; }
  break
done
g=$(nvidia-smi --query-gpu=temperature.gpu,utilization.gpu --format=csv,noheader,nounits 2>/dev/null | head -1)
if [ -n "$g" ]; then echo "$g" | tr ',' ' '; exit 0; fi
for d in /sys/class/drm/card*/device; do
  [ -r "$d/gpu_busy_percent" ] || continue
  u=$(cat "$d/gpu_busy_percent" 2>/dev/null)
  t=$(cat "$d"/hwmon/hwmon*/temp1_input 2>/dev/null | head -1)
  echo "$((t/1000)) $u"; exit 0
done
"##;

// --- slider track bounds (page_window.rs BoundsRecorder pattern) ----------

/// Records a slider track's painted bounds each frame so mouse
/// handlers can map window coordinates to a value fraction.
struct BoundsRecorder {
    inner: gpui::Stateful<gpui::Div>,
    cell: Rc<RefCell<Option<Bounds<Pixels>>>>,
}

impl gpui::Element for BoundsRecorder {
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
        *self.cell.borrow_mut() = Some(bounds);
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

const TRACK_W: f32 = 220.0;

fn slider_fraction(
    cell: &Rc<RefCell<Option<Bounds<Pixels>>>>,
    x: Pixels,
    lo: f64,
    hi: f64,
) -> Option<f64> {
    let bounds = (*cell.borrow())?;
    let width = bounds.size.width.as_f32();
    if width <= 0.0 {
        return None;
    }
    let frac = ((x - bounds.origin.x).as_f32() / width).clamp(0.0, 1.0);
    let value = lo + f64::from(frac) * (hi - lo);
    Some((value * 1000.0).round() / 1000.0)
}

// --- page ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegKind {
    Mode,
    Mux,
    LiveProfile,
    EditProfile,
}

pub struct GpuPage {
    scroll: ScrollHandle,
    plan_scroll: ScrollHandle,
    // gpu caps dossier + passthrough availability
    caps: Value,
    caps_error: String,
    pt_loaded: bool,
    pt_available: bool,
    pt_reason: String,
    // graphics mode
    mode: String,
    performance_available: bool,
    performance_reason: String,
    performance_route: String,
    mode_warn: String,
    // hardware display-routing switch (MUX)
    mux: Value,
    mux_error: String,
    // per-session GPU tuning + presets
    tune: Vec<Value>,
    presets: Vec<Value>,
    tune_error: String,
    show_advanced: bool,
    naming_preset: bool,
    preset_field: Entity<TextField>,
    // cpu power profiles + battery + idle (one `cpu caps` payload)
    cpu: Vec<Value>,
    cpu_profiles: Vec<String>,
    cpu_active: String,
    cpu_profile: String,
    cpu_error: String,
    // passthrough actions
    action_error: String,
    plan_text: String,
    planning: bool,
    enabling: bool,
    show_checks: bool,
    // live telemetry snapshot (2 s poll, like QML's timer)
    live_temp: i64,
    live_util: i64,
    live_ok: bool,
    live_asleep: bool,
    live_probing: bool,
    /// Initial snapshot loaded (async via on_show; the constructor
    /// no longer blocks on nine backend subprocesses).
    loaded: bool,
    initial_loading: bool,
    _subs: Vec<gpui::Subscription>,
    // slider drag in flight: "scope|gpu|id"
    active_drag: Option<String>,
}

struct CpuInitial {
    cpu: Vec<Value>,
    cpu_profiles: Vec<String>,
    cpu_active: String,
    cpu_profile: String,
    cpu_error: String,
}

/// Everything the synchronous constructor reload() used to fetch,
/// collected on a background thread (see on_show).
struct GpuInitial {
    caps: Value,
    caps_error: String,
    pt_available: bool,
    pt_reason: String,
    mode: String,
    performance_available: bool,
    performance_reason: String,
    performance_route: String,
    mux: Value,
    tune: Vec<Value>,
    presets: Vec<Value>,
    cpu: Vec<Value>,
    cpu_profiles: Vec<String>,
    cpu_active: String,
    cpu_profile: String,
    cpu_error: String,
    live_raw: String,
}

impl GpuPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let preset_field = cx.new(|cx| TextField::new(cx, "Name this preset…"));
        let mut page = GpuPage {
            scroll: ScrollHandle::new(),
            plan_scroll: ScrollHandle::new(),
            caps: json!({}),
            caps_error: String::new(),
            pt_loaded: false,
            pt_available: false,
            pt_reason: String::new(),
            mode: "hybrid".to_string(),
            performance_available: true,
            performance_reason: String::new(),
            performance_route: String::new(),
            mode_warn: String::new(),
            mux: json!({}),
            mux_error: String::new(),
            tune: Vec::new(),
            presets: Vec::new(),
            tune_error: String::new(),
            show_advanced: false,
            naming_preset: false,
            preset_field,
            cpu: Vec::new(),
            cpu_profiles: Vec::new(),
            cpu_active: String::new(),
            cpu_profile: String::new(),
            cpu_error: String::new(),
            action_error: String::new(),
            plan_text: String::new(),
            planning: false,
            enabling: false,
            show_checks: false,
            live_temp: 0,
            live_util: 0,
            live_ok: false,
            live_asleep: false,
            live_probing: false,
            loaded: false,
            initial_loading: false,
            _subs: Vec::new(),
            active_drag: None,
        };
        // No reload() here: the constructor used to block the GPUI
        // thread on nine backend subprocesses (~1.2 s measured).
        // The initial snapshot loads async from on_show (first
        // select while the window is visible); the 2 s telemetry
        // tick below stays visibility-gated either way.
        // Enter in the preset name field accepts, like QML.
        let subscription = cx.subscribe(
            &page.preset_field.clone(),
            |this: &mut Self, _field, _event: &Submitted, cx| {
                if this.naming_preset {
                    this.save_preset(cx);
                }
            },
        );
        page._subs.push(subscription);
        // Live telemetry: the QML page polls every 2 s.
        crate::live::poll_ticks_gated(cx, std::time::Duration::from_secs(2), "gpu", |this, cx| {
            this.refresh_live_async(cx);
        });
        page
    }

    // --- synchronous loads (the QML Process commands, on open) ------------

    fn reload(&mut self) {
        let snap = Self::collect_gpu_initial();
        self.apply_gpu_initial(snap);
    }

    /// First-show initial load, off the UI thread (see new()).
    pub fn on_show(&mut self, cx: &mut Context<Self>) {
        if self.loaded || self.initial_loading {
            return;
        }
        self.initial_loading = true;
        backend::spawn_work(cx, GpuPage::collect_gpu_initial, |this, cx, snap| {
            this.initial_loading = false;
            this.apply_gpu_initial(snap);
            cx.notify();
        });
    }

    fn apply_gpu_initial(&mut self, snap: GpuInitial) {
        self.caps = snap.caps;
        self.caps_error = snap.caps_error;
        self.pt_loaded = true;
        self.pt_available = snap.pt_available;
        self.pt_reason = snap.pt_reason;
        self.mode = snap.mode;
        self.performance_available = snap.performance_available;
        self.performance_reason = snap.performance_reason;
        self.performance_route = snap.performance_route;
        self.mux = snap.mux;
        self.tune = snap.tune;
        self.presets = snap.presets;
        self.cpu = snap.cpu;
        self.cpu_profiles = snap.cpu_profiles;
        self.cpu_active = snap.cpu_active;
        self.cpu_profile = snap.cpu_profile;
        self.cpu_error = snap.cpu_error;
        self.apply_live_output(&snap.live_raw);
        self.loaded = true;
    }

    fn collect_gpu_initial() -> GpuInitial {
        let (caps, caps_error) = Self::collect_caps();
        let (pt_available, pt_reason) = Self::collect_pt_availability();
        let (mode, performance_available, performance_reason, performance_route) =
            Self::collect_mode();
        let cpu = Self::collect_cpu("");
        let live_raw = Command::new("bash")
            .args(["-c", LIVE_PROBE])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        GpuInitial {
            caps,
            caps_error,
            pt_available,
            pt_reason,
            mode,
            performance_available,
            performance_reason,
            performance_route,
            mux: Self::collect_mux(),
            tune: Self::collect_tune(),
            presets: Self::collect_presets(),
            cpu: cpu.cpu,
            cpu_profiles: cpu.cpu_profiles,
            cpu_active: cpu.cpu_active,
            cpu_profile: cpu.cpu_profile,
            cpu_error: cpu.cpu_error,
            live_raw,
        }
    }

    fn reload_tune(&mut self) {
        self.load_tune();
        self.load_presets();
    }

    fn collect_caps() -> (Value, String) {
        match backend::run_json(&["gpu", "caps"]) {
            Ok(value) if value.is_object() => (value, String::new()),
            Ok(_) => (
                json!({}),
                "redku-hub gpu caps did not return an object".to_string(),
            ),
            Err(err) => (json!({}), err),
        }
    }

    fn collect_pt_availability() -> (bool, String) {
        match backend::run_json(&["gpu", "apply", "availability"]) {
            Ok(value) => (
                bool_field(&value, "available"),
                str_field(&value, "reason").to_string(),
            ),
            Err(_) => (false, String::new()),
        }
    }

    fn collect_mode() -> (String, bool, String, String) {
        match backend::run_json(&["gpu", "mode", "get"]) {
            Ok(status) => {
                let mode = str_field(&status, "mode");
                (
                    if mode.is_empty() {
                        "hybrid".to_string()
                    } else {
                        mode.to_string()
                    },
                    status.get("performance_available") != Some(&Value::Bool(false)),
                    str_field(&status, "performance_reason").to_string(),
                    str_field(&status, "performance_route").to_string(),
                )
            }
            Err(_) => ("hybrid".to_string(), true, String::new(), String::new()),
        }
    }

    fn collect_mux() -> Value {
        match backend::run_json(&["gpu", "mux", "get"]) {
            Ok(value) if value.is_object() => value,
            _ => json!({}),
        }
    }

    fn load_mux(&mut self) {
        self.mux = Self::collect_mux();
    }

    fn collect_tune() -> Vec<Value> {
        match backend::run_json(&["gpu", "tune", "caps"]) {
            Ok(Value::Array(rows)) => rows,
            _ => Vec::new(),
        }
    }

    fn load_tune(&mut self) {
        self.tune = Self::collect_tune();
    }

    fn collect_presets() -> Vec<Value> {
        match backend::run_json(&["gpu", "tune", "preset", "list"]) {
            Ok(Value::Array(rows)) => rows,
            _ => Vec::new(),
        }
    }

    fn load_presets(&mut self) {
        self.presets = Self::collect_presets();
    }

    fn collect_cpu_caps(profile: &str) -> Vec<Value> {
        match backend::run_json(&["cpu", "caps", profile]) {
            Ok(Value::Array(rows)) => rows,
            _ => Vec::new(),
        }
    }

    fn collect_cpu(current_profile: &str) -> CpuInitial {
        match backend::run_json(&["cpu", "active"]) {
            Ok(value) => {
                let cpu_active = str_field(&value, "activeProfile").to_string();
                let cpu_profiles: Vec<String> = value
                    .get("profiles")
                    .and_then(|v| v.as_array())
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|row| row.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let cpu_profile = if !current_profile.is_empty() {
                    current_profile.to_string()
                } else if !cpu_active.is_empty() {
                    cpu_active.clone()
                } else {
                    cpu_profiles.first().cloned().unwrap_or_default()
                };
                let cpu = Self::collect_cpu_caps(&cpu_profile);
                CpuInitial {
                    cpu,
                    cpu_profiles,
                    cpu_active,
                    cpu_profile,
                    cpu_error: String::new(),
                }
            }
            Err(err) => CpuInitial {
                cpu: Vec::new(),
                cpu_profiles: Vec::new(),
                cpu_active: String::new(),
                cpu_profile: current_profile.to_string(),
                cpu_error: err,
            },
        }
    }

    fn load_cpu_active(&mut self) {
        let c = Self::collect_cpu(&self.cpu_profile.clone());
        if !c.cpu_error.is_empty() {
            // Old behaviour: a failed `cpu active` clears the caps
            // rows + error but keeps the previous profile selection.
            self.cpu = Vec::new();
            self.cpu_error = c.cpu_error;
            return;
        }
        self.cpu = c.cpu;
        self.cpu_profiles = c.cpu_profiles;
        self.cpu_active = c.cpu_active;
        self.cpu_profile = c.cpu_profile;
        self.cpu_error = c.cpu_error;
    }

    fn load_cpu_caps(&mut self) {
        self.cpu = Self::collect_cpu_caps(&self.cpu_profile.clone());
    }

    /// One telemetry poll round, async so the 2 s tick never
    /// stalls the UI on the probe subprocess.
    fn refresh_live_async(&mut self, cx: &mut Context<Self>) {
        if self.live_probing {
            return;
        }
        self.live_probing = true;
        backend::spawn_work(
            cx,
            || {
                Command::new("bash")
                    .args(["-c", LIVE_PROBE])
                    .output()
                    .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                    .unwrap_or_default()
            },
            |this, _cx, raw| {
                this.live_probing = false;
                this.apply_live_output(&raw);
            },
        );
    }

    fn apply_live_output(&mut self, raw: &str) {
        self.live_ok = false;
        self.live_asleep = false;
        let raw = raw.trim();
        if raw == "asleep" {
            self.live_asleep = true;
            return;
        }
        let parts: Vec<&str> = raw.split_whitespace().collect();
        if parts.len() >= 2 {
            self.live_temp = parts[0].parse().unwrap_or(0);
            self.live_util = parts[1].parse().unwrap_or(0);
            self.live_ok = true;
        }
    }

    // --- derived QML properties -------------------------------------------

    fn gpu_slot(&self, key: &str) -> Option<&Value> {
        self.caps.get(key).filter(|v| v.is_object())
    }

    fn render_gpu(&self) -> Option<&Value> {
        let passthrough = self.gpu_slot("passthrough");
        let host = self.gpu_slot("host");
        if let Some(p) = passthrough.filter(|p| bool_field(p, "drivesDisplay")) {
            return Some(p);
        }
        if let Some(h) = host.filter(|h| bool_field(h, "drivesDisplay")) {
            return Some(h);
        }
        host.or(passthrough)
    }

    fn render_name(&self) -> String {
        self.render_gpu()
            .map(|gpu| str_field(gpu, "model").to_string())
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| "your GPU".to_string())
    }

    fn dgpu_name(&self) -> String {
        self.gpu_slot("passthrough")
            .map(|gpu| str_field(gpu, "model").to_string())
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| "the discrete GPU".to_string())
    }

    fn tag(&self, gpu: &str) -> String {
        if gpu == "idle" {
            return String::new();
        }
        if gpu == "cpu" {
            return "CPU".to_string();
        }
        if gpu == "battery" {
            return "Battery".to_string();
        }
        if gpu == "platform" {
            return "Chassis".to_string();
        }
        if self
            .gpu_slot("passthrough")
            .is_some_and(|p| str_field(p, "slot") == gpu)
        {
            return "dGPU".to_string();
        }
        if self
            .gpu_slot("host")
            .is_some_and(|h| str_field(h, "slot") == gpu)
        {
            return "iGPU".to_string();
        }
        "GPU".to_string()
    }

    fn thermal_now(&self) -> String {
        self.tune
            .iter()
            .find(|t| str_field(t, "id") == "thermal")
            .map(|t| str_field(t, "value").to_string())
            .unwrap_or_default()
    }

    fn status_line(&self) -> String {
        let mut line = format!("{} renders here", self.render_name());
        if self.live_ok {
            line.push_str(&format!(
                "  ·  {}°C  ·  {}% GPU",
                self.live_temp, self.live_util
            ));
        } else if self.live_asleep {
            line.push_str("  ·  suspended, drawing no power");
        }
        let thermal = self.thermal_now();
        if !thermal.is_empty() {
            line.push_str(&format!("  ·  {thermal}"));
        }
        line
    }

    fn pt_unavailable(&self) -> bool {
        self.pt_loaded && !self.pt_available
    }

    fn pt_pending(&self) -> bool {
        self.caps_error.is_empty() && (self.caps.get("verdict").is_none() || !self.pt_loaded)
    }

    fn pt_text(&self) -> String {
        if self.pt_unavailable() {
            if !self.pt_reason.is_empty() {
                return self.pt_reason.clone();
            }
            return "GPU passthrough is not available on this system.".to_string();
        }
        match str_field(&self.caps, "verdict") {
            "ready" => format!(
                "Ready. {} is free for a VM to claim, and returns to the desktop when the VM stops.",
                self.dgpu_name()
            ),
            "needs-relogin" => {
                "Set up. Log out and back in once, then it is ready.".to_string()
            }
            "needs-reboot" => format!(
                "Your screen runs on {}. Switch to Hybrid GPU mode in the BIOS (look for GPU Mode, MUX, or Hybrid/Optimus) and reboot, so the built-in GPU drives the display and the discrete GPU is free.",
                self.dgpu_name()
            ),
            "needs-setup" => {
                "Not set up yet. Review the changes, then enable it below.".to_string()
            }
            "incapable" => {
                "This machine can't pass a GPU to a VM. Open the readiness checks below for why."
                    .to_string()
            }
            _ => {
                if !self.caps_error.is_empty() {
                    "Couldn't read your graphics hardware.".to_string()
                } else {
                    "Checking…".to_string()
                }
            }
        }
    }

    fn idle_on(&self) -> bool {
        self.cpu
            .iter()
            .find(|t| str_field(t, "id") == "enabled" && str_field(t, "gpu") == "idle")
            .map(|t| str_field(t, "value") == "on")
            .unwrap_or(false)
    }

    // --- writes (exact QML argv; failures surface as text) ------------------

    fn reload_page(&mut self, cx: &mut Context<Self>) {
        self.reload();
        cx.notify();
    }

    fn set_mode(&mut self, mode: &str, cx: &mut Context<Self>) {
        if mode == "performance" && !self.performance_available {
            return;
        }
        self.mode_warn.clear();
        match backend::run(&["gpu", "mode", "set", mode]) {
            Ok(_) => self.reload(),
            Err(err) => self.mode_warn = err,
        }
        cx.notify();
    }

    fn set_mux(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.mux_error.clear();
        match backend::run(&["gpu", "mux", "set", mode]) {
            Ok(text) => {
                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                    if value.is_object() {
                        self.mux = value;
                    } else {
                        self.load_mux();
                    }
                } else {
                    self.load_mux();
                }
            }
            Err(err) => self.mux_error = err,
        }
        cx.notify();
    }

    fn cpu_switch(&mut self, name: &str, cx: &mut Context<Self>) {
        self.cpu_error.clear();
        match backend::run(&["cpu", "switch", name]) {
            Ok(_) => self.load_cpu_active(),
            Err(err) => self.cpu_error = err,
        }
        cx.notify();
    }

    fn edit_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        self.cpu_profile = name.to_string();
        self.load_cpu_caps();
        cx.notify();
    }

    /// One TuneCell write: an empty scope routes to
    /// `gpu tune set <gpu> <id> <value>` (per session), any other
    /// scope to `cpu set <scope> <id> <value>` (persisted), exactly
    /// like the QML `TuneCell.apply`.
    fn apply_tunable(
        &mut self,
        cx: &mut Context<Self>,
        scope: &str,
        gpu: &str,
        id: &str,
        value: &str,
    ) {
        if scope.is_empty() {
            self.tune_error.clear();
            match backend::run(&["gpu", "tune", "set", gpu, id, value]) {
                Ok(_) => self.reload_tune(),
                Err(err) => {
                    self.tune_error = err;
                    self.reload_tune();
                }
            }
        } else {
            self.cpu_error.clear();
            match backend::run(&["cpu", "set", scope, id, value]) {
                Ok(_) => self.load_cpu_caps(),
                Err(err) => {
                    self.cpu_error = err;
                    self.load_cpu_caps();
                }
            }
        }
        cx.notify();
    }

    fn tune_reset(&mut self, cx: &mut Context<Self>) {
        self.tune_error.clear();
        match backend::run(&["gpu", "tune", "reset"]) {
            Ok(_) => self.reload_tune(),
            Err(err) => self.tune_error = err,
        }
        cx.notify();
    }

    fn apply_preset(&mut self, cx: &mut Context<Self>, name: &str) {
        self.tune_error.clear();
        match backend::run(&["gpu", "tune", "preset", "apply", name]) {
            Ok(_) => self.reload_tune(),
            Err(err) => self.tune_error = err,
        }
        cx.notify();
    }

    fn save_preset(&mut self, cx: &mut Context<Self>) {
        let name = self.preset_field.read(cx).text.trim().to_string();
        if name.is_empty() {
            return;
        }
        self.naming_preset = false;
        self.tune_error.clear();
        match backend::run(&["gpu", "tune", "preset", "save", &name]) {
            Ok(_) => self.reload_tune(),
            Err(err) => self.tune_error = err,
        }
        cx.notify();
    }

    fn delete_preset(&mut self, cx: &mut Context<Self>, name: &str) {
        self.tune_error.clear();
        match backend::run(&["gpu", "tune", "preset", "delete", name]) {
            Ok(_) => self.reload_tune(),
            Err(err) => self.tune_error = err,
        }
        cx.notify();
    }

    fn act_disable_passthrough(&mut self, cx: &mut Context<Self>) {
        self.action_error.clear();
        match backend::run(&["gpu", "apply", "disable"]) {
            Ok(_) => self.reload(),
            Err(err) => self.action_error = err,
        }
        cx.notify();
    }

    fn review_enable(&mut self, cx: &mut Context<Self>) {
        if !self.pt_loaded || !self.pt_available {
            return;
        }
        match backend::run(&["gpu", "apply", "enable", "--dry-run"]) {
            Ok(text) => {
                self.plan_text = text;
                self.planning = true;
            }
            Err(err) => self.action_error = err,
        }
        cx.notify();
    }

    fn enable_in_terminal(&mut self, cx: &mut Context<Self>) {
        // The QML Spawn.runApp(["kitty", "--class", "redku-gpu", "-e",
        // "sh", "-c", "redku-hub gpu apply enable; …"]) verbatim: the
        // privileged enable builds a kernel module, so it runs where
        // its pkexec prompt is visible.
        let spawned = Command::new("kitty")
            .args([
                "--class",
                "redku-gpu",
                "-e",
                "sh",
                "-c",
                "redku-hub gpu apply enable; echo; read -n1 -rsp 'Done. Press any key to close…'; echo",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match spawned {
            Ok(_) => {
                self.planning = false;
                self.plan_text.clear();
                self.enabling = true;
            }
            Err(err) => {
                self.action_error = format!("kitty: {err}");
            }
        }
        cx.notify();
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        self.enabling = false;
        self.reload();
        cx.notify();
    }

    // --- slider drag bookkeeping -------------------------------------------

    fn drag_key(scope: &str, gpu: &str, id: &str) -> String {
        format!("{scope}|{gpu}|{id}")
    }

    fn tunable_list_mut(&mut self, scope: &str) -> &mut Vec<Value> {
        if scope.is_empty() {
            &mut self.tune
        } else {
            &mut self.cpu
        }
    }

    fn set_local_current(&mut self, scope: &str, gpu: &str, id: &str, value: f64) {
        for entry in self.tunable_list_mut(scope).iter_mut() {
            if str_field(entry, "gpu") == gpu && str_field(entry, "id") == id {
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("current".to_string(), json!(value));
                }
                return;
            }
        }
    }

    fn tunable_current(&self, scope: &str, gpu: &str, id: &str) -> f64 {
        let list = if scope.is_empty() {
            &self.tune
        } else {
            &self.cpu
        };
        list.iter()
            .find(|t| str_field(t, "gpu") == gpu && str_field(t, "id") == id)
            .map(|t| f64_field(t, "current", 0.0))
            .unwrap_or(0.0)
    }

    fn commit_drag(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.active_drag.take() else {
            return;
        };
        let parts: Vec<String> = key.split('|').map(str::to_string).collect();
        if parts.len() != 3 {
            return;
        }
        let (scope, gpu, id) = (parts[0].clone(), parts[1].clone(), parts[2].clone());
        let value = self.tunable_current(&scope, &gpu, &id).round();
        self.apply_tunable(cx, &scope, &gpu, &id, &format!("{value}"));
    }

    // --- shared controls -----------------------------------------------------
    // (Toggle / Segmented / Stepper / SliderRow hand-rolled divs in the
    // main.rs palette, mirroring page_window.rs.)

    fn action_button<F>(
        cx: &mut Context<Self>,
        id: impl Into<gpui::ElementId>,
        label: &str,
        primary: bool,
        handler: F,
    ) -> gpui::AnyElement
    where
        F: Fn(&mut Self, &mut Context<Self>) + 'static,
    {
        div()
            .id(id)
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(if primary { accent() } else { line_strong() })
            .cursor_pointer()
            .bg(if primary { accent() } else { card_bg() })
            .text_color(if primary { dark_on_accent() } else { text_c() })
            .text_size(px(13.))
            .on_click(cx.listener(move |this, _event, _window, cx| handler(this, cx)))
            .child(label.to_string())
            .into_any()
    }

    fn section_card(title: &str, rows: Vec<gpui::AnyElement>) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(line_c())
            .bg(card_bg())
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(dim_c())
                    .child(title.to_string()),
            )
            .children(rows)
            .into_any()
    }

    fn note_row(text: &str) -> gpui::AnyElement {
        div()
            .px_4()
            .py_2()
            .text_size(px(13.))
            .text_color(dim_c())
            .whitespace_normal()
            .child(text.to_string())
            .into_any()
    }

    fn error_row(text: &str) -> gpui::AnyElement {
        div()
            .px_4()
            .py_2()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(error_c())
            .whitespace_normal()
            .child(text.to_string())
            .into_any()
    }

    fn labelled_row(label: &str, desc: &str, control: gpui::AnyElement) -> gpui::AnyElement {
        let mut left = div().flex_1().flex().flex_col().gap_1().child(
            div()
                .text_size(px(14.))
                .text_color(text_c())
                .child(label.to_string()),
        );
        if !desc.is_empty() {
            left = left.child(
                div()
                    .text_size(px(12.))
                    .text_color(dim_c())
                    .whitespace_normal()
                    .child(desc.to_string()),
            );
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(line_c())
            .child(left)
            .child(control)
            .into_any()
    }

    /// Stacked variant for wide segmented controls (the QML `block` rows).
    fn labelled_block(label: &str, desc: &str, control: gpui::AnyElement) -> gpui::AnyElement {
        let mut top = div().flex_col().gap_1().child(
            div()
                .text_size(px(14.))
                .text_color(text_c())
                .child(label.to_string()),
        );
        if !desc.is_empty() {
            top = top.child(
                div()
                    .text_size(px(12.))
                    .text_color(dim_c())
                    .whitespace_normal()
                    .child(desc.to_string()),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(line_c())
            .child(top)
            .child(control)
            .into_any()
    }

    fn segmented(
        &self,
        cx: &mut Context<Self>,
        prefix: &'static str,
        options: &[(String, String)],
        current: &str,
        kind: SegKind,
    ) -> gpui::AnyElement {
        let mut row = div().flex().flex_wrap().gap_1();
        for (value, label) in options {
            let active = value == current;
            let click_value = value.clone();
            row = row.child(
                div()
                    .id((prefix, hash_key(&format!("{prefix}={value}"))))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if active { accent() } else { line_c() })
                    .cursor_pointer()
                    .bg(if active { accent() } else { card_bg() })
                    .text_color(if active { dark_on_accent() } else { dim_c() })
                    .text_size(px(13.))
                    .on_click(cx.listener(move |this, _event, _window, cx| match kind {
                        SegKind::Mode => this.set_mode(&click_value, cx),
                        SegKind::Mux => this.set_mux(&click_value, cx),
                        SegKind::LiveProfile => this.cpu_switch(&click_value, cx),
                        SegKind::EditProfile => this.edit_profile(&click_value, cx),
                    }))
                    .child(label.clone()),
            );
        }
        row.into_any()
    }

    fn tune_toggle(
        &self,
        cx: &mut Context<Self>,
        scope: &str,
        gpu: &str,
        id: &str,
        on: bool,
    ) -> gpui::AnyElement {
        let key = Self::drag_key(scope, gpu, id);
        let click_scope = scope.to_string();
        let click_gpu = gpu.to_string();
        let click_id = id.to_string();
        let knob_left = if on { 23.0 } else { 3.0 };
        div()
            .id(("gpu-toggle", hash_key(&key)))
            .relative()
            .w(px(44.))
            .h(px(24.))
            .rounded_full()
            .cursor_pointer()
            .bg(if on { accent() } else { track_off() })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let next = if on { "off" } else { "on" };
                this.apply_tunable(cx, &click_scope, &click_gpu, &click_id, next);
            }))
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(px(knob_left))
                    .w(px(18.))
                    .h(px(18.))
                    .rounded_full()
                    .bg(text_c()),
            )
            .into_any()
    }

    fn tune_segmented(
        &self,
        cx: &mut Context<Self>,
        scope: &str,
        gpu: &str,
        id: &str,
        options: &[String],
        current: &str,
    ) -> gpui::AnyElement {
        let mut row = div().flex().flex_wrap().gap_1();
        for option in options {
            let active = option == current;
            let click_scope = scope.to_string();
            let click_gpu = gpu.to_string();
            let click_id = id.to_string();
            let click_value = option.clone();
            row = row.child(
                div()
                    .id((
                        "gpu-tseg",
                        hash_key(&format!("{scope}|{gpu}|{id}={option}")),
                    ))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if active { accent() } else { line_c() })
                    .cursor_pointer()
                    .bg(if active { accent() } else { card_bg() })
                    .text_color(if active { dark_on_accent() } else { dim_c() })
                    .text_size(px(13.))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.apply_tunable(
                            cx,
                            &click_scope,
                            &click_gpu,
                            &click_id,
                            &click_value.clone(),
                        );
                    }))
                    .child(option.clone()),
            );
        }
        row.into_any()
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_stepper(
        &mut self,
        cx: &mut Context<Self>,
        scope: &str,
        gpu: &str,
        id: &str,
        dir: f64,
        lo: f64,
        hi: f64,
        step_by: f64,
    ) {
        let cur = self.tunable_current(scope, gpu, id);
        let mut next = (cur + dir * step_by).clamp(lo, hi);
        if step_by >= 1.0 {
            next = next.round();
            self.apply_tunable(cx, scope, gpu, id, &format!("{}", next as i64));
        } else {
            next = (next * 100.0).round() / 100.0;
            self.apply_tunable(cx, scope, gpu, id, &fmt_num_trim(next));
        }
    }

    fn tune_stepper(
        &self,
        cx: &mut Context<Self>,
        scope: &str,
        gpu: &str,
        id: &str,
        tunable: &Value,
    ) -> gpui::AnyElement {
        let lo = f64_field(tunable, "min", 0.0);
        let hi = {
            let max = f64_field(tunable, "max", 0.0);
            if max == 0.0 {
                60.0
            } else {
                max
            }
        };
        let step_by = {
            let step = f64_field(tunable, "stepBy", 0.0);
            if step == 0.0 {
                1.0
            } else {
                step
            }
        };
        let unit = str_field(tunable, "unit").to_string();
        let current = f64_field(tunable, "current", 0.0);
        let shown = if step_by >= 1.0 || unit == "min" {
            format!("{}{}", current.round() as i64, unit)
        } else {
            format!("{}{}", fmt_num_trim(current), unit)
        };
        let key = Self::drag_key(scope, gpu, id);

        let dec_scope = scope.to_string();
        let dec_gpu = gpu.to_string();
        let dec_id = id.to_string();
        let dec_btn = div()
            .id(("gpu-step-dec", hash_key(&key)))
            .w(px(28.))
            .h(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_color(line_c())
            .cursor_pointer()
            .text_color(dim_c())
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.apply_stepper(cx, &dec_scope, &dec_gpu, &dec_id, -1.0, lo, hi, step_by);
            }))
            .child(t("−"));
        let inc_scope = scope.to_string();
        let inc_gpu = gpu.to_string();
        let inc_id = id.to_string();
        let inc_btn = div()
            .id(("gpu-step-inc", hash_key(&key)))
            .w(px(28.))
            .h(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_color(line_c())
            .cursor_pointer()
            .text_color(dim_c())
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.apply_stepper(cx, &inc_scope, &inc_gpu, &inc_id, 1.0, lo, hi, step_by);
            }))
            .child(t("+"));

        div()
            .flex()
            .items_center()
            .gap_1()
            .child(dec_btn)
            .child(
                div()
                    .w(px(60.))
                    .flex()
                    .justify_center()
                    .text_color(text_c())
                    .text_size(px(13.))
                    .font_family("monospace")
                    .child(shown),
            )
            .child(inc_btn)
            .into_any()
    }

    fn tune_slider(
        &self,
        cx: &mut Context<Self>,
        scope: &str,
        gpu: &str,
        id: &str,
        tunable: &Value,
    ) -> gpui::AnyElement {
        let lo = f64_field(tunable, "min", 0.0);
        let hi = {
            let max = f64_field(tunable, "max", 0.0);
            if max == 0.0 {
                1.0
            } else {
                max
            }
        };
        let unit = str_field(tunable, "unit").to_string();
        let current = f64_field(tunable, "current", lo).clamp(lo, hi);
        let frac = if hi > lo {
            ((current - lo) / (hi - lo)) as f32
        } else {
            0.0
        };
        let fill_w = (frac * TRACK_W).max(0.0);
        let key = Self::drag_key(scope, gpu, id);
        let cell: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));

        let down_cell = cell.clone();
        let down_scope = scope.to_string();
        let down_gpu = gpu.to_string();
        let down_id = id.to_string();
        let down_key = key.clone();
        let move_cell = cell.clone();
        let move_scope = scope.to_string();
        let move_gpu = gpu.to_string();
        let move_id = id.to_string();
        let move_key = key.clone();

        let track = div()
            .id(("gpu-slider", hash_key(&key)))
            .relative()
            .w(px(TRACK_W))
            .h(px(28.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                    this.active_drag = Some(down_key.clone());
                    if let Some(value) = slider_fraction(&down_cell, event.position.x, lo, hi) {
                        this.set_local_current(&down_scope, &down_gpu, &down_id, value.round());
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                    if this.active_drag.as_deref() != Some(move_key.as_str()) {
                        return;
                    }
                    if !event.dragging() {
                        this.commit_drag(cx);
                        return;
                    }
                    if let Some(value) = slider_fraction(&move_cell, event.position.x, lo, hi) {
                        this.set_local_current(&move_scope, &move_gpu, &move_id, value.round());
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.commit_drag(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.commit_drag(cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .right(px(0.))
                    .top(px(12.))
                    .h(px(4.))
                    .rounded_full()
                    .bg(track_off()),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(12.))
                    .w(px(fill_w))
                    .h(px(4.))
                    .rounded_full()
                    .bg(accent()),
            )
            .child(
                div()
                    .absolute()
                    .left(px((fill_w - 8.0).max(0.0)))
                    .top(px(6.))
                    .w(px(16.))
                    .h(px(16.))
                    .rounded_full()
                    .bg(text_c()),
            );

        let shown = format!("{}{}", current.round() as i64, unit);
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(BoundsRecorder {
                inner: track,
                cell: cell.clone(),
            })
            .child(
                div()
                    .w(px(64.))
                    .flex()
                    .justify_end()
                    .text_color(dim_c())
                    .text_size(px(13.))
                    .font_family("monospace")
                    .child(shown),
            )
            .into_any()
    }

    /// One backend tunable as a row, control chosen from its kind —
    /// the QML `TuneCell`. An empty `scope` writes through
    /// `gpu tune set`; a non-empty scope through `cpu set <scope>`.
    fn tune_row(&self, cx: &mut Context<Self>, tunable: &Value, scope: &str) -> gpui::AnyElement {
        let gpu = str_field(tunable, "gpu").to_string();
        let id = str_field(tunable, "id").to_string();
        let kind = str_field(tunable, "kind").to_string();
        let label_text = str_field(tunable, "label").to_string();
        let tag = self.tag(&gpu);
        let label = if tag.is_empty() {
            label_text.clone()
        } else {
            format!("{tag} · {label_text}")
        };
        let desc = {
            let declared = str_field(tunable, "desc");
            if !declared.is_empty() {
                declared.to_string()
            } else if str_field(tunable, "risk") == "advanced" {
                "Advanced · per session, can misbehave".to_string()
            } else {
                "Applies now, resets on reboot".to_string()
            }
        };

        match kind.as_str() {
            "toggle" => {
                let on = str_field(tunable, "value") == "on";
                Self::labelled_row(&label, &desc, self.tune_toggle(cx, scope, &gpu, &id, on))
            }
            "slider" => Self::labelled_row(
                &label,
                &desc,
                self.tune_slider(cx, scope, &gpu, &id, tunable),
            ),
            "stepper" => Self::labelled_row(
                &label,
                &desc,
                self.tune_stepper(cx, scope, &gpu, &id, tunable),
            ),
            _ => {
                let options: Vec<String> = tunable
                    .get("options")
                    .and_then(|v| v.as_array())
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|row| row.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let current = str_field(tunable, "value").to_string();
                let control = self.tune_segmented(cx, scope, &gpu, &id, &options, &current);
                // QML: a segment with 3+ options or any long option word
                // gets its own band so the labels cannot wrap into the
                // next row.
                let wide = options.len() >= 3 || options.iter().any(|o| o.chars().count() > 8);
                if wide {
                    Self::labelled_block(&label, &desc, control)
                } else {
                    Self::labelled_row(&label, &desc, control)
                }
            }
        }
    }

    fn disclosure_row(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        open: bool,
        closed_label: &str,
        open_label: &str,
        handler: fn(&mut Self, &mut Context<Self>),
    ) -> gpui::AnyElement {
        div()
            .id(id)
            .px_4()
            .py_2()
            .flex()
            .gap_2()
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _event, _window, cx| handler(this, cx)))
            .child(div().text_size(px(12.)).text_color(dim_c()).child(if open {
                "⌄"
            } else {
                "›"
            }))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(dim_c())
                    .child(if open { open_label } else { closed_label }.to_string()),
            )
            .into_any()
    }

    fn toggle_advanced(&mut self, cx: &mut Context<Self>) {
        self.show_advanced = !self.show_advanced;
        cx.notify();
    }

    fn toggle_checks(&mut self, cx: &mut Context<Self>) {
        self.show_checks = !self.show_checks;
        cx.notify();
    }

    fn clear_action_error(&mut self, cx: &mut Context<Self>) {
        self.action_error.clear();
        cx.notify();
    }

    fn close_plan(&mut self, cx: &mut Context<Self>) {
        self.planning = false;
        self.plan_text.clear();
        cx.notify();
    }

    fn show_preset_name(&mut self, cx: &mut Context<Self>) {
        self.naming_preset = true;
        cx.notify();
    }

    // --- sections ------------------------------------------------------------

    fn render_mode_card(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        self.gpu_slot("host")?;

        let mut mode_options: Vec<(String, String)> = vec![
            ("hybrid".to_string(), "Hybrid".to_string()),
            ("performance".to_string(), "Performance".to_string()),
            ("passthrough".to_string(), "Passthrough".to_string()),
        ];
        if !self.performance_available {
            mode_options.retain(|(value, _)| value != "performance");
        }

        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(Self::labelled_block(
            "Graphics mode",
            "Software choice: which GPU renders the desktop. Takes effect on your next login.",
            self.segmented(cx, "gpu-mode", &mode_options, &self.mode, SegKind::Mode),
        ));

        if !self.performance_available || self.performance_route == "external" {
            let text = if self.performance_available {
                format!(
                    "Performance renders on {} only when a monitor is plugged into one of its ports at login; otherwise the built-in GPU keeps rendering. While it renders, the built-in screen can stay dark after login or sleep.",
                    self.dgpu_name()
                )
            } else {
                let reason = if self.performance_reason.is_empty() {
                    "Switch the laptop's graphics MUX to discrete first.".to_string()
                } else {
                    self.performance_reason.clone()
                };
                format!("Performance unavailable. {reason}")
            };
            rows.push(Self::note_row(&text));
        }

        let explainer = match self.mode.as_str() {
            "hybrid" => format!(
                "Hybrid keeps the built-in GPU primary for battery; apps can still use {} on demand.",
                self.dgpu_name()
            ),
            "performance" => {
                if str_field(&self.caps, "chassis") == "laptop" && bool_field(&self.mux, "capable") {
                    format!(
                        "Performance pins {} as primary, so video decode and GPU work leave the CPU's heat budget. This laptop has a display-routing switch: set it to Discrete below and reboot to move the screen to {}, for the full effect.",
                        self.dgpu_name(),
                        self.dgpu_name()
                    )
                } else {
                    format!(
                        "Performance pins {} as primary: fastest, more power draw.",
                        self.dgpu_name()
                    )
                }
            }
            _ => format!(
                "Passthrough runs the desktop on the built-in GPU so {} is free for a VM.",
                self.dgpu_name()
            ),
        };
        rows.push(Self::note_row(&explainer));

        if bool_field(&self.mux, "capable") {
            let mux_options: Vec<(String, String)> = vec![
                ("hybrid".to_string(), "Hybrid".to_string()),
                ("discrete".to_string(), "Discrete".to_string()),
            ];
            rows.push(Self::labelled_block(
                "Display wired to",
                "Hardware (GPU Mode / MUX / Optimus): which GPU drives the screen. Reboot to apply.",
                self.segmented(
                    cx,
                    "gpu-mux",
                    &mux_options,
                    str_field(&self.mux, "mode"),
                    SegKind::Mux,
                ),
            ));
            if bool_field(&self.mux, "reboot_pending") {
                rows.push(Self::note_row("Reboot to move the display."));
            }
        }
        if !self.mux_error.is_empty() {
            rows.push(Self::error_row(&self.mux_error.clone()));
        }
        if !self.mode_warn.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .child(
                        div()
                            .rounded_md()
                            .border_1()
                            .border_color(line_strong())
                            .px_3()
                            .py_2()
                            .text_size(px(13.))
                            .text_color(text_c())
                            .whitespace_normal()
                            .child(self.mode_warn.clone()),
                    )
                    .into_any(),
            );
        }

        Some(Self::section_card("REDKU RENDERS ON", rows))
    }

    fn render_cpu_card(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let cpu_tune: Vec<&Value> = self
            .cpu
            .iter()
            .filter(|t| str_field(t, "gpu") == "cpu")
            .collect();
        if cpu_tune.is_empty() {
            return None;
        }

        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        if !self.cpu_profiles.is_empty() {
            let options: Vec<(String, String)> = self
                .cpu_profiles
                .iter()
                .map(|p| (p.clone(), p.clone()))
                .collect();
            rows.push(Self::labelled_block(
                "Live profile",
                "Changes the active profile now.",
                self.segmented(
                    cx,
                    "gpu-live-profile",
                    &options,
                    &self.cpu_active,
                    SegKind::LiveProfile,
                ),
            ));
        }

        let edit_options: Vec<(String, String)> = if !self.cpu_profiles.is_empty() {
            self.cpu_profiles
                .iter()
                .map(|p| (p.clone(), p.clone()))
                .collect()
        } else {
            ["power-saver", "balanced", "performance"]
                .iter()
                .map(|p| (p.to_string(), p.to_string()))
                .collect()
        };
        rows.push(Self::labelled_block(
            "Editing profile",
            "",
            self.segmented(
                cx,
                "gpu-edit-profile",
                &edit_options,
                &self.cpu_profile,
                SegKind::EditProfile,
            ),
        ));
        let edit_note = if !self.cpu_active.is_empty() {
            format!(
                "This edits what the profile does, not which one is live. {} is active now.",
                self.cpu_active
            )
        } else {
            "This edits what the profile does, not which one is live.".to_string()
        };
        rows.push(Self::note_row(&edit_note));

        for tunable in cpu_tune {
            rows.push(self.tune_row(cx, tunable, &self.cpu_profile.clone()));
        }
        if !self.cpu_error.is_empty() {
            rows.push(Self::error_row(&self.cpu_error.clone()));
        }
        rows.push(Self::note_row(
            "CPU boost and PPT/TDP limits are left out on purpose. On this hardware the firmware governs them, so a slider would report success and change nothing (boost measured 95.1 vs 95.0 °C; PPT writes are accepted then ignored).",
        ));

        Some(Self::section_card("CPU POWER PROFILES", rows))
    }

    fn render_battery_card(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let battery_tune: Vec<&Value> = self
            .cpu
            .iter()
            .filter(|t| str_field(t, "gpu") == "battery")
            .collect();
        if battery_tune.is_empty() {
            return None;
        }
        let rows: Vec<gpui::AnyElement> = battery_tune
            .iter()
            .map(|tunable| self.tune_row(cx, tunable, "battery"))
            .collect();
        Some(Self::section_card("BATTERY", rows))
    }

    fn render_tuning_card(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(Self::note_row(
            "Tuning is live and per session. Everything resets on reboot; there is nothing to save and nothing to undo but a reboot.",
        ));

        if !self.tune.is_empty() {
            let mut preset_contents: Vec<gpui::AnyElement> = Vec::new();
            preset_contents.push(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(dim_c())
                    .child(t("PRESETS"))
                    .into_any(),
            );
            let mut flow = div().flex().flex_wrap().gap_2().items_center();
            for preset in &self.presets {
                let name = str_field(preset, "name").to_string();
                if name.is_empty() {
                    continue;
                }
                let apply_name = name.clone();
                let mut chip = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(Self::action_button(
                        cx,
                        ("gpu-preset-apply", hash_key(&name)),
                        &name,
                        false,
                        move |this, cx| this.apply_preset(cx, &apply_name.clone()),
                    ));
                if !bool_field(preset, "builtin") {
                    let delete_name = name.clone();
                    chip = chip.child(Self::action_button(
                        cx,
                        ("gpu-preset-delete", hash_key(&name)),
                        "×",
                        false,
                        move |this, cx| this.delete_preset(cx, &delete_name.clone()),
                    ));
                }
                flow = flow.child(chip);
            }
            flow = flow.child(Self::action_button(
                cx,
                "gpu-preset-save-open",
                "Save current…",
                false,
                Self::show_preset_name,
            ));
            flow = flow.child(Self::action_button(
                cx,
                "gpu-tune-reset",
                "Reset all",
                false,
                Self::tune_reset,
            ));
            preset_contents.push(flow.into_any());

            if self.naming_preset {
                preset_contents.push(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(260.)).child(self.preset_field.clone()))
                        .child(Self::action_button(
                            cx,
                            "gpu-preset-save",
                            "Save",
                            true,
                            Self::save_preset,
                        ))
                        .into_any(),
                );
            }
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .children(preset_contents)
                    .into_any(),
            );
        }

        for tunable in self.tune.iter().filter(|t| str_field(t, "risk") == "safe") {
            rows.push(self.tune_row(cx, tunable, ""));
        }
        if self.tune.is_empty() {
            rows.push(Self::note_row(
                "Your graphics driver exposes no tunable knobs on this session. Everything here is read-only on this hardware.",
            ));
        }

        let adv_tune: Vec<&Value> = self
            .tune
            .iter()
            .filter(|t| str_field(t, "risk") == "advanced")
            .collect();
        if !adv_tune.is_empty() {
            rows.push(self.disclosure_row(
                cx,
                "gpu-advanced-toggle",
                self.show_advanced,
                "Advanced · per session, can misbehave",
                "Hide advanced",
                Self::toggle_advanced,
            ));
            if self.show_advanced {
                rows.push(
                    div()
                        .px_4()
                        .py_2()
                        .child(
                            div()
                                .rounded_md()
                                .border_1()
                                .border_color(line_strong())
                                .px_3()
                                .py_2()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_c())
                                .whitespace_normal()
                                .child(
                                    "Overclocking, undervolting and fan control can freeze the GPU or the desktop. Every change is per session and clears on reboot; if the screen misbehaves, reboot to recover.",
                                ),
                        )
                        .into_any(),
                );
                for tunable in &adv_tune {
                    rows.push(self.tune_row(cx, tunable, ""));
                }
            }
        }

        if !self.tune_error.is_empty() {
            rows.push(Self::error_row(&self.tune_error.clone()));
        }
        rows.push(Self::note_row(
            "Want deeper overclocking (voltage curves, fan curves)? Install LACT, a dedicated GPU control daemon.",
        ));

        Self::section_card("TUNING · THIS SESSION", rows)
    }

    fn render_idle_cards(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let mut cards = Vec::new();
        let general: Vec<&Value> = self
            .cpu
            .iter()
            .filter(|t| {
                str_field(t, "gpu") == "idle"
                    && (str_field(t, "id") == "enabled" || str_field(t, "id") == "onDesktops")
            })
            .collect();
        if !general.is_empty() {
            let rows: Vec<gpui::AnyElement> = general
                .iter()
                .map(|tunable| self.tune_row(cx, tunable, "idle"))
                .collect();
            cards.push(Self::section_card("IDLE", rows));
        }

        if self.idle_on() {
            let battery: Vec<&Value> = self
                .cpu
                .iter()
                .filter(|t| {
                    str_field(t, "gpu") == "idle" && str_field(t, "id").starts_with("battery.")
                })
                .collect();
            if !battery.is_empty() {
                let rows: Vec<gpui::AnyElement> = battery
                    .iter()
                    .map(|tunable| self.tune_row(cx, tunable, "idle"))
                    .collect();
                cards.push(Self::section_card("ON BATTERY", rows));
            }

            let ac: Vec<&Value> = self
                .cpu
                .iter()
                .filter(|t| str_field(t, "gpu") == "idle" && str_field(t, "id").starts_with("ac."))
                .collect();
            if !ac.is_empty() {
                let rows: Vec<gpui::AnyElement> = ac
                    .iter()
                    .map(|tunable| self.tune_row(cx, tunable, "idle"))
                    .collect();
                cards.push(Self::section_card("PLUGGED IN", rows));
            }
        }
        cards
    }

    fn render_passthrough_card(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(Self::note_row(&format!(
            "Free {} from the desktop and bind it to vfio so a virtual machine can own it for near-native performance. This sets up the host only; you run the VM yourself (libvirt + Looking Glass). Everyday VMs need none of this.",
            self.dgpu_name()
        )));

        let dot_color = if self.pt_pending() {
            faint_c()
        } else if self.pt_available && str_field(&self.caps, "verdict") == "ready" {
            accent()
        } else {
            rgba(0x00000000)
        };
        rows.push(
            div()
                .flex()
                .gap_2()
                .px_4()
                .py_1()
                .child(
                    div()
                        .mt_1()
                        .w(px(7.))
                        .h(px(7.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(text_c())
                        .bg(dot_color),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(
                            if self.pt_pending()
                                || (self.pt_available
                                    && str_field(&self.caps, "verdict") == "ready")
                            {
                                dim_c()
                            } else {
                                text_c()
                            },
                        )
                        .whitespace_normal()
                        .child(self.pt_text()),
                )
                .into_any(),
        );

        if bool_field(&self.caps, "enabled") {
            rows.push(
                div()
                    .px_4()
                    .py_1()
                    .child(Self::action_button(
                        cx,
                        "gpu-pt-disable",
                        "Disable passthrough",
                        false,
                        Self::act_disable_passthrough,
                    ))
                    .into_any(),
            );
        } else if (self.pt_unavailable() || str_field(&self.caps, "verdict") != "incapable")
            && !self.planning
            && !self.enabling
        {
            let label = if self.pt_unavailable() {
                "Passthrough unavailable"
            } else {
                "Review changes"
            };
            let armed = self.pt_loaded && self.pt_available;
            let button =
                Self::action_button(cx, "gpu-pt-review", label, armed, Self::review_enable);
            rows.push(
                div()
                    .px_4()
                    .py_1()
                    .child(if armed {
                        button
                    } else {
                        div().opacity(0.45).child(button).into_any()
                    })
                    .into_any(),
            );
        }

        if self.planning {
            rows.push(
                div()
                    .id("gpu-plan-scroll")
                    .mx_4()
                    .my_2()
                    .h(px(220.))
                    .overflow_y_scroll()
                    .track_scroll(&self.plan_scroll)
                    .rounded_md()
                    .border_1()
                    .border_color(line_c())
                    .child(
                        div()
                            .p_3()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(dim_c())
                            .whitespace_normal()
                            .child(self.plan_text.clone()),
                    )
                    .into_any(),
            );
            rows.push(
                div()
                    .flex()
                    .gap_2()
                    .px_4()
                    .py_1()
                    .child(Self::action_button(
                        cx,
                        "gpu-pt-enable",
                        "Enable passthrough",
                        true,
                        Self::enable_in_terminal,
                    ))
                    .child(Self::action_button(
                        cx,
                        "gpu-pt-close",
                        "Close",
                        false,
                        Self::close_plan,
                    ))
                    .into_any(),
            );
        }

        if self.enabling {
            rows.push(Self::note_row(
                "Setting up in a terminal window (it builds a kernel module, so it can take a few minutes). Click Recheck when it finishes.",
            ));
            rows.push(
                div()
                    .px_4()
                    .py_1()
                    .child(Self::action_button(
                        cx,
                        "gpu-pt-recheck",
                        "Recheck",
                        false,
                        Self::recheck,
                    ))
                    .into_any(),
            );
        }

        rows.push(self.disclosure_row(
            cx,
            "gpu-checks-toggle",
            self.show_checks,
            "Readiness checks",
            "Hide readiness checks",
            Self::toggle_checks,
        ));
        if self.show_checks {
            if let Some(checks) = self.caps.get("checks").and_then(|v| v.as_array()) {
                for check in checks {
                    let level = str_field(check, "level");
                    let attn = matches!(level, "warn" | "bad" | "fail");
                    rows.push(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_4()
                            .h(px(30.))
                            .child(
                                div()
                                    .w(px(7.))
                                    .h(px(7.))
                                    .flex_none()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if attn { text_c() } else { rgba(0x00000000) })
                                    .bg(if attn { rgba(0x00000000) } else { text_c() }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(13.))
                                    .text_color(dim_c())
                                    .child(str_field(check, "label").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_family("monospace")
                                    .text_color(if attn { text_c() } else { faint_c() })
                                    .child(str_field(check, "value").to_string()),
                            )
                            .into_any(),
                    );
                }
            }
        }

        Self::section_card("GPU PASSTHROUGH · ADVANCED", rows)
    }
}

impl Render for GpuPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut content = div().flex().flex_col().gap_5().px_6().py_6();

        // Head (the QML full-bleed head; kept inside the scroll so the
        // page render is content-only).
        content = content.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(16.)).h(px(1.)).bg(text_c()))
                        .child(
                            div()
                                .text_size(px(9.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(dim_c())
                                .child(t("DEVICES")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(22.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(text_c())
                        .child(t("Machine")),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(dim_c())
                        .whitespace_normal()
                        .child(
                            "Power profiles, graphics tuning, and which GPU renders the desktop.",
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(faint_c())
                        .whitespace_normal()
                        .child(self.status_line()),
                ),
        );

        if !self.caps_error.is_empty() {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_c())
                            .child(t("Couldn't read your graphics hardware.")),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(dim_c())
                            .whitespace_normal()
                            .child(self.caps_error.clone()),
                    )
                    .child(Self::action_button(
                        cx,
                        "gpu-caps-retry",
                        "Retry",
                        true,
                        Self::reload_page,
                    )),
            );
        }

        if let Some(card) = self.render_mode_card(cx) {
            content = content.child(card);
        }
        if let Some(card) = self.render_cpu_card(cx) {
            content = content.child(card);
        } else if !self.cpu_error.is_empty() {
            // `cpu active` failed, so the CPU card hides (QML hides it
            // too); keep the failure visible instead of silent.
            content = content.child(
                div()
                    .text_size(px(13.))
                    .text_color(error_c())
                    .whitespace_normal()
                    .child(format!(
                        "CPU power profiles unavailable: {}",
                        self.cpu_error
                    )),
            );
        }
        if let Some(card) = self.render_battery_card(cx) {
            content = content.child(card);
        }
        content = content.child(self.render_tuning_card(cx));
        for card in self.render_idle_cards(cx) {
            content = content.child(card);
        }
        content = content.child(self.render_passthrough_card(cx));

        if !self.action_error.is_empty() {
            content = content.child(
                div()
                    .id("gpu-action-error")
                    .cursor_pointer()
                    .rounded_md()
                    .border_1()
                    .border_color(line_strong())
                    .px_4()
                    .py_3()
                    .flex()
                    .gap_3()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.clear_action_error(cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(faint_c())
                            .text_size(px(11.))
                            .text_color(text_c())
                            .child(t("ERROR")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(text_c())
                            .whitespace_normal()
                            .child(self.action_error.clone()),
                    ),
            );
        }

        div()
            .id("gpu-scroll")
            .flex_1()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .bg(rgba(0x1a1d24ff))
            .text_color(text_c())
            .child(content)
    }
}
