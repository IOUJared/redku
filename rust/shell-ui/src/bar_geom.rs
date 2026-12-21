//! Pure qsbar slot geometry, ported from the QML bar (`BarSlot.qml` +
//! `Theme.qml` tokens). The GPUI bar segments are separate layer
//! windows, so their on-screen rects are computed here from the same
//! inputs the QML row layout uses: bar edge/gaps/scale, the layout
//! document, per-widget visibility, separators, per-widget pads and
//! each widget's implicit width. Windows are created with exclusive
//! zone -1 on the overlay layer so they land in the strip the QML bar
//! reserves instead of below its exclusive zone.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

/// Catalogue order and gid/visibility mapping from
/// `barstyles/qsbar/core/widgets.json` (id, gid, visKey).
pub const CATALOG: [(&str, &str, Option<&str>); 13] = [
    ("launcher", "G1", None),
    ("workspaces", "G2", None),
    ("status", "G3", Some("status")),
    ("vitals", "G20", Some("vitals")),
    ("volume", "G6", Some("volume")),
    ("clock", "G8", None),
    ("media", "G9", Some("mpris")),
    ("quick", "G10", Some("quick")),
    ("network", "G11", Some("network")),
    ("power", "G14", Some("power")),
    ("bluetooth", "G15", Some("bluetooth")),
    ("storage", "G18", Some("storage")),
    ("layout", "G19", Some("layout")),
];

/// QML `Theme` mod defaults for widgets the settings frame omits.
fn default_visible(id: &str) -> bool {
    !matches!(id, "power" | "bluetooth")
}

pub fn gid_of(id: &str) -> Option<&'static str> {
    CATALOG
        .iter()
        .find(|(i, _, _)| *i == id)
        .map(|(_, g, _)| *g)
}

/// G8 centre-group content widths (weather/clock/date/indicators),
/// the inputs behind the in-G8 clock slot position.
#[derive(Debug, Clone, PartialEq)]
pub struct G8Widths {
    pub weather: f32,
    pub clock: f32,
    pub date: f32,
    pub icons: f32,
    pub show_weather: bool,
    pub show_date: bool,
    pub show_icons: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeomSettings {
    pub top: bool,
    pub scale: f32,
    pub gap_top: i32,
    pub gap_bottom: i32,
    pub gap_left: i32,
    pub gap_right: i32,
    pub auto_hide: bool,
    /// Full/islands shells stretch across the output; compact shells
    /// (fit/dock/notch) centre a content-width surface and are not
    /// modelled (callers fall back to the legacy placement).
    pub stretch: bool,
    pub islands: bool,
    /// Raw layout ids from `qsbar.layout` (normalised in `slot_rects`).
    pub left: Vec<String>,
    pub center: Vec<String>,
    pub right: Vec<String>,
    /// Widget id -> on/off (catalogue visKey applied).
    pub visible: HashMap<String, bool>,
    /// Gids with a separator after them (`qsbar.barSeps`).
    pub seps: HashSet<String>,
    /// Gid -> `widgetGeom` pad.
    pub pads: HashMap<String, i32>,
    /// Widget id -> implicit width (see `default_widths`).
    pub widths: HashMap<String, f32>,
    /// Live tray cells in G3 (pinned items + overflow toggle) at
    /// geometry time. Settings frames carry no tray state, so
    /// `settings_from_frame` uses the 1-cell representative (the
    /// overflow toggle alone); the GPUI tray window is created
    /// wide and right-aligned to the bell, which makes the
    /// startup count non-load-bearing for the bell (see
    /// `slot_rects`).
    pub tray_cells: usize,
    /// Gids in `qsbar.iconOnlyGids`.
    pub icon_only: HashSet<String>,
    pub mpris_title_width: f32,
    pub mpris_full: bool,
    pub launcher_mode_text: bool,
    pub launcher_text: String,
    pub launcher_icon: String,
    pub g8: G8Widths,
}

impl GeomSettings {
    pub fn is_visible(&self, id: &str) -> bool {
        self.visible
            .get(id)
            .copied()
            .unwrap_or_else(|| default_visible(id))
    }
    pub fn width_of(&self, id: &str) -> f32 {
        self.widths.get(id).copied().unwrap_or(0.0)
    }
    pub fn pad_of(&self, gid: &str) -> i32 {
        self.pads.get(gid).copied().unwrap_or(0)
    }
    pub fn gap_lead(&self) -> i32 {
        if self.top {
            self.gap_top
        } else {
            self.gap_bottom
        }
    }
}

/// On-screen rect of one bar segment window (output-relative px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BarSlots {
    pub workspaces: Option<SlotRect>,
    pub media: Option<SlotRect>,
    pub clock: Option<SlotRect>,
    /// Tray cell row inside the G3 status slot (see `slot_rects`).
    pub tray: Option<SlotRect>,
    /// QML notification bell cell inside the G3 status slot, right
    /// of the tray cell. Exposed so geometry tests can pin the
    /// no-shared-pixels contract between the GPUI tray window and
    /// the QML bell (the live overlap bug).
    pub notif: Option<SlotRect>,
    /// Battery cell immediately left of the G3 status slot.
    pub battery: Option<SlotRect>,
    pub strip_h: f32,
    pub gap_lead: f32,
}

/// G3 status-group pieces (`BarSlot.qml` compStatus): the tray row
/// (`statusTrayRow.spacing = v2IconClusterSpacing`, BarSlot.qml:974,
/// Theme.qml:843), the notification bell cell, and 2*5px group
/// padding inside the slot's implicit width. The 4px
/// `v2InlineSpacing` belongs to the outer `statusRow`, which holds
/// only the tray row — using it here widened the modelled slot by
/// 2px and shifted the GPUI tray window into the QML bell cell.
/// Created tray window width: `TRAY_MAX_CELLS` cells, right-aligned
/// so its right edge matches the default cell's right edge (the
/// row inside right-aligns; see `bar_tray::tray_row_x`).
pub const STATUS_TRAY_WINDOW_W: f32 = crate::bar_tray::tray_window_width();

/// Live tray row width for `cells` cells (`TrayWidget.qml`
/// `reservedWidth`): cells of `TRAY_CELL_W` joined by the cluster
/// spacing. Zero cells reserve nothing.
pub fn tray_row_width(cells: usize) -> f32 {
    crate::bar_tray::row_width_for_cells(cells)
}

/// G3 status slot content width for `cells` tray cells. This is
/// the width BarSlot.qml freezes the slot to under the gate: the
/// tray reservation (live row, but at least one cell) plus the
/// cluster spacing, the notif cell and two group pads.
///
/// The one-cell minimum is load-bearing: production seeds
/// `tray_cells: 1` and creates the GPUI windows once from that
/// model, so a live drop to 0 cells must freeze at the same 60px
/// instead of shrinking the QML right lane 24px under the fixed
/// media/battery/tray windows.
pub fn status_slot_width(cells: usize) -> f32 {
    tray_row_width(cells.max(1)) + STATUS_ROW_SPACING + STATUS_NOTIF_W + 2.0 * STATUS_GROUP_PAD
}

/// Vitals (G20) geometry, shared with BarSlot.qml's frozen slot.
/// Per widget (`MemoryWidget.qml` / `CpuWidget.qml`):
/// `implicitWidth = row + 18`; mem row = 16px ring + 4px spacing +
/// 12px mono label; cpu row = 15px icon + 4px + label. The two
/// widgets sit in a row spaced by `v2InlineSpacing` (4). Icon-only
/// G20 hides both labels. These constants are the component
/// internals both sides mirror: BarSlot.qml derives its frozen
/// width from TextMetrics over the same representative labels, so
/// no magic total exists on either side.
pub const VITALS_MEM_ICON_W: f32 = 16.0;
pub const VITALS_CPU_ICON_W: f32 = 15.0;
pub const VITALS_LABEL_GAP: f32 = 4.0;
pub const VITALS_WIDGET_PAD: f32 = 18.0;
pub const VITALS_ROW_SPACING: f32 = 4.0;
/// Representative labels the frozen slot is sized for: the widest
/// realistic live labels (`100 GB` / `100%`). Wider live labels
/// (`1000 GB`) exceed the slot and clip inside it (BarSlot.qml
/// `clip: true`), never drawing over the neighbouring slots.
pub const VITALS_MEM_REP_LABEL: &str = "100 GB";
pub const VITALS_CPU_REP_LABEL: &str = "100%";

/// Live vitals content width for the given labels (labels dropped
/// when icon-only). `vitals_slot_width` is this at the
/// representative labels.
pub fn vitals_content_width(icon_only: bool, mem_label: &str, cpu_label: &str) -> f32 {
    let mem = VITALS_MEM_ICON_W
        + if icon_only {
            0.0
        } else {
            VITALS_LABEL_GAP + mono_width(mem_label, 12.0, 0.0)
        }
        + VITALS_WIDGET_PAD;
    let cpu = VITALS_CPU_ICON_W
        + if icon_only {
            0.0
        } else {
            VITALS_LABEL_GAP + mono_width(cpu_label, 12.0, 0.0)
        }
        + VITALS_WIDGET_PAD;
    mem + VITALS_ROW_SPACING + cpu
}

/// The frozen G20 slot width shared with BarSlot.qml under the
/// gate: `vitals_content_width` at the representative labels (151
/// normal, 71 icon-only, at any barScale: scale moves only the
/// strip height in both models).
pub fn vitals_slot_width(icon_only: bool) -> f32 {
    vitals_content_width(icon_only, VITALS_MEM_REP_LABEL, VITALS_CPU_REP_LABEL)
}
pub const STATUS_NOTIF_W: f32 = 26.0;
pub const STATUS_ROW_SPACING: f32 = 2.0;
pub const STATUS_GROUP_PAD: f32 = 5.0;
/// Battery cell width: one RailStatus button cell (`RailButton.qml`
/// minimum 36px); the GPUI segment renders the percentage text.
pub const STATUS_BATTERY_W: f32 = 36.0;

/// `Theme.v2BarHeight`: `Math.round(33 * barScale)`.
pub fn strip_height(scale: f32) -> f32 {
    (33.0 * scale).round()
}

/// JetBrainsMono advance at `px` is 0.6em per char; QML letter
/// spacing lands between characters. This is the width `Text`
/// reports as implicitWidth for the bar's mono labels.
pub fn mono_width(text: &str, px: f32, letter_spacing: f32) -> f32 {
    let n = text.chars().count() as f32;
    if n == 0.0 {
        return 0.0;
    }
    n * px * 0.6 + (n - 1.0).max(0.0) * letter_spacing
}

const WIDGET_SPACING: f32 = 6.0;
const SEP_W: f32 = 15.0;
const SECTION_SPACING: f32 = 8.0;
const CENTER_GAP: f32 = 12.0;
const ROW_MARGIN: f32 = 5.0;
const ISLANDS_PAD: f32 = 8.0;

/// `Theme._normalizeLayout`: stored ids in order (eligible, deduped),
/// then every missing catalogue id appended to the right lane.
/// Plugins are not modelled (no plugin ids in the catalogue).
fn normalize_layout(s: &GeomSettings) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut out: [Vec<String>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut used: HashSet<&str> = HashSet::new();
    for (lane, ids) in out.iter_mut().zip([&s.left, &s.center, &s.right]) {
        for id in ids.iter() {
            if gid_of(id).is_some() && used.insert(id.as_str()) {
                lane.push(id.clone());
            }
        }
    }
    for (id, _, _) in CATALOG {
        if used.insert(id) {
            out[2].push(id.to_string());
        }
    }
    (out[0].clone(), out[1].clone(), out[2].clone())
}

struct SlotInfo {
    id: String,
    x: f32,
    width: f32,
}

/// One SlotRow lane (`BarSlot.qml` SlotRow + delegate): visible slots
/// only, each `round(implicitWidth) + 2*pad + (sepAfter ? 15 : 0)`,
/// laid out with 6px spacing from `row_x`.
fn layout_row(ids: &[String], s: &GeomSettings, row_x: f32) -> (Vec<SlotInfo>, f32) {
    let mut slots = Vec::new();
    let mut x = row_x;
    for id in ids {
        if !s.is_visible(id) {
            continue;
        }
        let raw = s.width_of(id);
        if raw.round() <= 0.5 {
            continue;
        }
        let gid = gid_of(id).unwrap_or("");
        let mut w = raw.round() + 2.0 * s.pad_of(gid) as f32;
        if s.seps.contains(gid) {
            w += SEP_W;
        }
        slots.push(SlotInfo {
            id: id.clone(),
            x,
            width: w,
        });
        x += w + WIDGET_SPACING;
    }
    let total = if slots.is_empty() {
        0.0
    } else {
        x - row_x - WIDGET_SPACING
    };
    (slots, total)
}

fn find_rect(slots: &[SlotInfo], id: &str, y: f32, h: f32) -> Option<SlotRect> {
    slots.iter().find(|s| s.id == id).map(|s| SlotRect {
        x: s.x,
        y,
        width: s.width,
        height: h,
    })
}

/// Slot rects for the three GPUI-owned segments on one output.
/// Windows span the full strip height so their content centres
/// exactly like the QML widgets (28px tall, centred in the strip).
/// Returns `None` for compact shells (see `GeomSettings.stretch`).
pub fn slot_rects(display_w: f32, display_h: f32, s: &GeomSettings) -> Option<BarSlots> {
    if !s.stretch {
        return None;
    }
    let strip_h = strip_height(s.scale);
    let lead = s.gap_lead() as f32;
    let island_x = s.gap_left as f32;
    let island_w = (display_w - s.gap_left as f32 - s.gap_right as f32).max(1.0);
    let row_inset = if s.islands {
        ROW_MARGIN + ISLANDS_PAD
    } else {
        ROW_MARGIN
    };
    let island_y = if s.top {
        lead
    } else {
        display_h - strip_h - lead
    };

    let (left_ids, center_ids, right_ids) = normalize_layout(s);
    let (left_slots, left_total) = layout_row(&left_ids, s, island_x + row_inset);
    let (_, right_total) = layout_row(&right_ids, s, 0.0);
    let right_x = island_x + island_w - row_inset - right_total;
    let (right_slots, _) = layout_row(&right_ids, s, right_x);

    // Centre lane: the clock id carries the whole G8 group width
    // (inner row + 18px of insets, `compCenter.implicitWidth`).
    let g8 = &s.g8;
    let mut inner = 0.0f32;
    let mut inner_n = 0usize;
    if g8.show_weather {
        inner += g8.weather;
        inner_n += 1;
    }
    inner += g8.clock;
    inner_n += 1;
    if g8.show_date {
        inner += g8.date;
        inner_n += 1;
    }
    if g8.show_icons && g8.icons > 0.5 {
        inner += g8.icons;
        inner_n += 1;
    }
    if inner_n > 1 {
        inner += SECTION_SPACING * (inner_n - 1) as f32;
    }
    let g8_width = inner.round() + 18.0;
    let inner_offset = ((g8_width - inner) / 2.0).round();

    let mut center_settings = s.clone();
    center_settings.widths.insert("clock".to_string(), g8_width);
    let (_, center_total) = layout_row(&center_ids, &center_settings, 0.0);
    // The centre row is clamped between the side rows (island
    // centerTargetX), falling back to the screen-clamped ideal.
    let ideal = island_x + ((island_w - center_total) / 2.0).round();
    let min_x = island_x + row_inset + left_total + CENTER_GAP;
    let max_x = right_x - CENTER_GAP - center_total;
    let center_x = if max_x < min_x {
        ideal.clamp(
            island_x + 4.0,
            (island_x + island_w - center_total - 4.0).max(island_x + 4.0),
        )
    } else {
        ideal.clamp(min_x, max_x)
    };
    let (center_slots, _) = layout_row(&center_ids, &center_settings, center_x);

    // Clock slot inside G8: after the G8 left inset (the inner row
    // offset), the weather item and one section gap when shown.
    // The clockSlot width is kept in QML under the gate, so its
    // slot rect is the ClockWidget's own implicit width.
    let clock = center_slots.iter().find(|sl| sl.id == "clock").map(|sl| {
        let mut x = sl.x + s.pad_of("G8") as f32 + inner_offset;
        if g8.show_weather {
            x += g8.weather + SECTION_SPACING;
        }
        SlotRect {
            x,
            y: island_y,
            width: g8.clock,
            height: strip_h,
        }
    });

    // Tray + battery hang off the G3 status slot wherever the
    // layout puts it. The tray row is the slot's first content
    // (past the geom pad and the 5px group pad). GPUI windows do
    // not resize, so the tray window is created wide and the row
    // right-aligns in it (its right edge is invariant; the QML
    // slot reserves the dynamic row width, see TrayWidget
    // reservedWidth). The battery cell sits one
    // widget spacing left of the status slot: qsbar has no
    // battery catalogue slot today (the glyph lives in the rail
    // styles), so this interim cell only ever shows a percentage
    // on battery machines and renders nothing on desktops.
    let status_slot = [&left_slots, &center_slots, &right_slots]
        .iter()
        .flat_map(|lane| lane.iter())
        .find(|sl| sl.id == "status");
    let (tray, notif, battery) = match status_slot {
        Some(sl) => {
            // Window wide (`STATUS_TRAY_WINDOW_W`), right edge at
            // the reserved row's end (live row, at least one cell —
            // `status_slot_width`): the row right-aligns inside it,
            // so any pin count's row ends one spacing left of the
            // bell (notif below is computed from the reservation,
            // not the window).
            let cell_x = sl.x + s.pad_of("G3") as f32 + STATUS_GROUP_PAD;
            let reserved_w = tray_row_width(s.tray_cells.max(1));
            let tray = SlotRect {
                x: cell_x + reserved_w - STATUS_TRAY_WINDOW_W,
                y: island_y,
                width: STATUS_TRAY_WINDOW_W,
                height: strip_h,
            };
            let notif = SlotRect {
                x: cell_x + reserved_w + STATUS_ROW_SPACING,
                y: island_y,
                width: STATUS_NOTIF_W,
                height: strip_h,
            };
            let battery = SlotRect {
                x: sl.x - WIDGET_SPACING - STATUS_BATTERY_W,
                y: island_y,
                width: STATUS_BATTERY_W,
                height: strip_h,
            };
            (Some(tray), Some(notif), Some(battery))
        }
        None => (None, None, None),
    };

    Some(BarSlots {
        workspaces: find_rect(&left_slots, "workspaces", island_y, strip_h),
        media: find_rect(&right_slots, "media", island_y, strip_h),
        clock,
        tray,
        notif,
        battery,
        strip_h,
        gap_lead: lead,
    })
}

/// Representative implicit widths per widget id, from the QML widget
/// formulas. Material icon glyphs advance 1em (proven by the rig
/// pitch measurements: 13px icons pitch 17 with 4px spacing);
/// mono labels advance 0.6em/char, so only character counts of the
/// dynamic labels matter. Those counts are the rig-measured idle
/// values (storage `70%`, mem `9 GB`, cpu `5%`): the QML slot itself
/// shifts by one character (7px) when a digit changes, which a
/// fixed GPUI window cannot track.
pub fn default_widths(s: &GeomSettings) -> HashMap<String, f32> {
    let mut w: HashMap<String, f32> = HashMap::new();
    let icon_only = |gid: &str| s.icon_only.contains(gid);
    // LauncherWidget: logo implicit + 12px logoPadding.
    let launcher = if s.launcher_mode_text {
        mono_width(&s.launcher_text.to_uppercase(), 12.0, 2.0) + 12.0
    } else {
        let size = match s.launcher_icon.as_str() {
            "arch" => 17.0,
            "dragon" => 16.0,
            "redku" => 15.0,
            _ => 16.0,
        };
        size + 12.0
    };
    w.insert("launcher".to_string(), launcher);
    // Workspaces: allocated at the fixed 10-pill maximum (active
    // mode count varies and GPUI windows do not resize; content
    // aligns at the slot's left edge).
    w.insert(
        "workspaces".to_string(),
        10.0 * crate::bar_workspaces::PILL_CELL_W + 9.0 * crate::bar_workspaces::PILL_SPACING,
    );
    // AudioWidget: icon 15 + 4 + percent text + 18.
    w.insert(
        "volume".to_string(),
        if s.is_visible("volume") {
            15.0 + 4.0 + mono_width("100%", 12.0, 0.0) + 18.0
        } else {
            0.0
        },
    );
    // MprisWidget: default row 3*13 icons + 4*4 spacing + title +
    // 16 EQ + 18; full row is the fixed 144px muse core + 18.
    let media = if !s.is_visible("media") {
        0.0
    } else if s.mpris_full {
        144.0 + 18.0
    } else {
        39.0 + 16.0 + s.mpris_title_width + 16.0 + 18.0
    };
    w.insert("media".to_string(), media);
    w.insert(
        "storage".to_string(),
        if s.is_visible("storage") {
            15.0 + 4.0 + mono_width("99%", 12.0, 0.0) + 18.0
        } else {
            0.0
        },
    );
    w.insert(
        "bluetooth".to_string(),
        if s.is_visible("bluetooth") {
            14.0 + 18.0
        } else {
            0.0
        },
    );
    // NetworkWidget: icon only when icon-only, else icon + SSID
    // (capped 88) + traffic meter 16, plus 18.
    let network = if !s.is_visible("network") {
        0.0
    } else if icon_only("G11") {
        15.0 + 18.0
    } else {
        15.0 + 4.0 + 88.0 + 4.0 + 16.0 + 18.0
    };
    w.insert("network".to_string(), network);
    // Status group: the shared tray model for the live cell count
    // (startup representative: one overflow cell; the tray window
    // is right-aligned to the bell, so later pin changes need no
    // resize; see slot_rects).
    w.insert(
        "status".to_string(),
        if s.is_visible("status") {
            status_slot_width(s.tray_cells)
        } else {
            0.0
        },
    );
    // Vitals: the shared frozen slot (representative `100 GB` /
    // `100%` labels, icon-only drops them). Under the gate
    // BarSlot.qml freezes the G20 slot to this same width, so the
    // fixed GPUI tray/battery windows right of the drift cannot
    // walk into the QML bell when a digit count flips, and wider
    // live labels clip inside the slot instead of overflowing it.
    let vitals = if !s.is_visible("vitals") {
        0.0
    } else {
        vitals_slot_width(icon_only("G20"))
    };
    w.insert("vitals".to_string(), vitals);
    // Quick group: three 22px cells + 2px cluster spacing + 2*5 pad.
    w.insert(
        "quick".to_string(),
        if s.is_visible("quick") {
            22.0 * 3.0 + 2.0 * 2.0 + 10.0
        } else {
            0.0
        },
    );
    w.insert(
        "power".to_string(),
        if s.is_visible("power") {
            8.0 + 18.0
        } else {
            0.0
        },
    );
    let layout = if !s.is_visible("layout") {
        0.0
    } else if icon_only("G19") {
        15.0 + 18.0
    } else {
        15.0 + 4.0 + mono_width("US", 12.0, 0.0) + 18.0
    };
    w.insert("layout".to_string(), layout);
    w.insert("clock".to_string(), s.g8.clock);
    w
}

fn clamp_gap(v: &Value) -> i32 {
    v.as_i64().unwrap_or(0).clamp(-12, 64) as i32
}

fn clamp_scale(v: &Value) -> f32 {
    let n = v.as_f64().unwrap_or(1.0);
    if !n.is_finite() {
        return 1.0;
    }
    ((n.clamp(1.0, 2.0) * 10.0).round() / 10.0) as f32
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a daemon `settings` frame's `qsbar` object into geometry
/// settings (Theme.qml `applyStudioSettings` ingestion), filling
/// the width table from `default_widths`.
pub fn settings_from_frame(
    frame: &Value,
    epoch_secs: i64,
    tz_offset_secs: i32,
    is24h: bool,
) -> GeomSettings {
    let q = frame.get("qsbar").cloned().unwrap_or(Value::Null);
    let get = |k: &str| q.get(k);
    let shell = get("barShellStyle")
        .and_then(Value::as_str)
        .unwrap_or("full");
    let widgets_frame = get("widgets").cloned().unwrap_or(Value::Null);
    let mut visible = HashMap::new();
    for (id, _, vis) in CATALOG {
        if let Some(key) = vis {
            let on = widgets_frame
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or_else(|| default_visible(id));
            visible.insert(id.to_string(), on);
        }
    }
    let weather_on = widgets_frame
        .get("weather")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut pads = HashMap::new();
    if let Some(obj) = get("widgetGeom").and_then(Value::as_object) {
        for (gid, g) in obj {
            if let Some(p) = g.get("pad").and_then(Value::as_i64) {
                pads.insert(gid.clone(), p as i32);
            }
        }
    }
    let clock_text = crate::bar_clock::format_clock(epoch_secs, tz_offset_secs, is24h);
    let mut s = GeomSettings {
        top: get("barPosition").and_then(Value::as_str) != Some("bottom"),
        scale: get("barScale").map(clamp_scale).unwrap_or(1.0),
        gap_top: get("barGapTop").map(clamp_gap).unwrap_or(3),
        gap_bottom: get("barGapBottom").map(clamp_gap).unwrap_or(0),
        gap_left: get("barGapLeft").map(clamp_gap).unwrap_or(0),
        gap_right: get("barGapRight").map(clamp_gap).unwrap_or(0),
        auto_hide: get("barAutoHide").and_then(Value::as_bool).unwrap_or(false),
        stretch: shell == "full" || shell == "islands",
        islands: shell == "islands",
        left: str_list(get("layout").and_then(|l| l.get("left"))),
        center: str_list(get("layout").and_then(|l| l.get("center"))),
        right: str_list(get("layout").and_then(|l| l.get("right"))),
        visible,
        seps: str_list(get("barSeps")).into_iter().collect(),
        pads,
        widths: HashMap::new(),
        // No tray state rides the settings frame: start from the
        // one-cell representative (overflow toggle alone). The tray
        // window's right-edge alignment makes this non-load-bearing
        // for the bell once pins change (see slot_rects).
        tray_cells: 1,
        icon_only: str_list(get("iconOnlyGids")).into_iter().collect(),
        mpris_title_width: {
            let n = get("mprisTitleWidth")
                .and_then(Value::as_f64)
                .unwrap_or(88.0);
            if n.is_finite() {
                n.clamp(88.0, 400.0).round() as f32
            } else {
                88.0
            }
        },
        mpris_full: get("mprisBarStyle").and_then(Value::as_str) == Some("full"),
        launcher_mode_text: get("launcherLogoMode").and_then(Value::as_str) != Some("icon"),
        launcher_text: get("launcherLogoText")
            .and_then(Value::as_str)
            .unwrap_or("redku")
            .to_string(),
        launcher_icon: get("launcherLogoIcon")
            .and_then(Value::as_str)
            .unwrap_or("redku")
            .to_string(),
        g8: G8Widths {
            // WeatherWidget at 14px: nerd glyph (0.6em) + 4 + temp
            // (representative 4-char mono temp, e.g. `72°F`).
            weather: 14.0 * 0.6 + 4.0 + mono_width("72°F", 12.0, 0.0),
            clock: mono_width(&clock_text, 12.0, 1.0),
            date: date_label_width(epoch_secs, tz_offset_secs),
            // One active 20px indicator cell plus one 4px row
            // gap (rig-measured against the QML centre row: the
            // G8 separator lands at x=1387 only with icons=24).
            icons: 24.0,
            show_weather: weather_on,
            show_date: true,
            show_icons: true,
        },
    };
    s.widths = default_widths(&s);
    s
}

/// (year, month, day) for days since the Unix epoch (Hinnant civil).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Width of the G8 date label (`Sat 19` at 10px, letter spacing 0.5).
pub fn date_label_width(epoch_secs: i64, tz_offset_secs: i32) -> f32 {
    let local = epoch_secs + tz_offset_secs as i64;
    let days = local.div_euclid(86_400);
    // 1970-01-01 was a Thursday; index 0 = Sunday.
    let weekday =
        ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][((days + 4).rem_euclid(7)) as usize];
    let (_, _, day) = civil_from_days(days);
    mono_width(&format!("{weekday} {day}"), 10.0, 0.5)
}

/// One `{x, w}` rect from a `bar-anchors` frame (output-local
/// QML window coords, rounded by the publisher). Malformed or
/// out-of-range rects read as absent: a bad segment must never
/// move a window.
fn anchor_rect(rects: &serde_json::Map<String, Value>, id: &str) -> Option<(f32, f32)> {
    let r = rects.get(id)?;
    let x = r.get("x")?.as_f64()?;
    let w = r.get("w")?.as_f64()?;
    if !x.is_finite()
        || !w.is_finite()
        || !(-16384.0..=16384.0).contains(&x)
        || !(0.5..=16384.0).contains(&w)
    {
        return None;
    }
    Some((x as f32, w as f32))
}

/// Map one live `bar-anchors` frame (`{screens: {name: {...}}}`,
/// published by the QML bar through the daemon) to segment rects
/// for the output whose origin is `origin` and size is `size`
/// (GPUI `display.bounds()` values). The screen is matched by
/// origin first, then by exact size when unique; with no match
/// there is no safe rect and the result is `None` (the caller
/// keeps the startup placement).
///
/// The rects are the QML items' own slot/cell rects, so the
/// derivation mirrors `slot_rects`: workspaces/media/clock are
/// direct, the tray window is the wide window right-aligned to
/// the live tray cell's right edge, and the battery cell sits
/// one widget spacing left of the status slot.
fn pick_screen(
    screens: &serde_json::Map<String, Value>,
    origin: (f32, f32),
    size: (f32, f32),
) -> Option<&Value> {
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite());
    screens
        .values()
        .find(|s| {
            num(s, "x").map(|x| x as f32) == Some(origin.0)
                && num(s, "y").map(|y| y as f32) == Some(origin.1)
        })
        .or_else(|| {
            let by_size: Vec<&Value> = screens
                .values()
                .filter(|s| {
                    num(s, "w").map(|w| w as f32) == Some(size.0)
                        && num(s, "h").map(|h| h as f32) == Some(size.1)
                })
                .collect();
            if by_size.len() == 1 {
                by_size.into_iter().next()
            } else {
                None
            }
        })
}

/// Whether the matched screen's bar sits on its top edge
/// (`bar.anchors` `top`), for margin computation.
pub fn anchors_top(frame: &Value, origin: (f32, f32), size: (f32, f32)) -> Option<bool> {
    let screens = frame.get("screens")?.as_object()?;
    pick_screen(screens, origin, size)?.get("top")?.as_bool()
}

pub fn anchors_slots(frame: &Value, origin: (f32, f32), size: (f32, f32)) -> Option<BarSlots> {
    let screens = frame.get("screens")?.as_object()?;
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite());
    let pick = pick_screen(screens, origin, size)?;
    let rects = pick.get("rects")?.as_object()?;
    let strip_h = num(pick, "stripH").map(|n| n as f32).filter(|n| *n > 0.5)?;
    let strip_y = num(pick, "stripY").map(|n| n as f32).unwrap_or(0.0);
    let seg = |id: &str| {
        anchor_rect(rects, id).map(|(x, w)| SlotRect {
            x,
            y: strip_y,
            width: w,
            height: strip_h,
        })
    };
    let status = seg("status");
    let tray = seg("tray")
        .map(|cell| {
            let right = cell.x + cell.width;
            SlotRect {
                x: right - STATUS_TRAY_WINDOW_W,
                width: STATUS_TRAY_WINDOW_W,
                ..cell
            }
        })
        .or_else(|| {
            seg("notif").map(|notif| SlotRect {
                x: notif.x - STATUS_ROW_SPACING - STATUS_TRAY_WINDOW_W,
                y: notif.y,
                width: STATUS_TRAY_WINDOW_W,
                height: notif.height,
            })
        });
    let battery = status.map(|sl| SlotRect {
        x: sl.x - WIDGET_SPACING - STATUS_BATTERY_W,
        width: STATUS_BATTERY_W,
        ..sl
    });
    Some(BarSlots {
        workspaces: seg("workspaces"),
        media: seg("media"),
        clock: seg("clock"),
        tray,
        notif: seg("notif"),
        battery,
        strip_h,
        gap_lead: strip_y,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_settings() -> GeomSettings {
        // The live qsbar config (shell.json, read-only at design
        // time): top bar, scale 1, all gaps 0, full shell, layout
        // left launcher/workspaces/volume, centre clock, right
        // media/quick/power/storage/bluetooth/network/layout/
        // status/vitals; quick/power/layout off, the rest on;
        // separators after G1/G2/G8/G11/G18. Widths are the QML
        // implicit widths derived in `default_widths` (launcher 56
        // measured off the rig screenshot's G1 fill surface,
        // workspaces allocated at the 10-pill max, media
        // 116+89, and the G8 pieces 41/65/39/24 summing to the
        // measured centre geometry).
        let mut visible = HashMap::new();
        for id in [
            "launcher",
            "workspaces",
            "clock",
            "media",
            "storage",
            "bluetooth",
            "network",
            "status",
            "vitals",
            "volume",
            "weather",
        ] {
            visible.insert(id.to_string(), true);
        }
        for id in ["quick", "power", "layout"] {
            visible.insert(id.to_string(), false);
        }
        let mut widths = HashMap::new();
        for (id, w) in [
            ("launcher", 56.0),
            ("workspaces", 265.0),
            ("volume", 46.0),
            ("media", 205.0),
            ("storage", 59.0),
            ("bluetooth", 32.0),
            ("network", 33.0),
            ("status", 60.0),
            ("vitals", 151.0),
            ("quick", 0.0),
            ("power", 0.0),
            ("layout", 0.0),
        ] {
            widths.insert(id.to_string(), w);
        }
        GeomSettings {
            top: true,
            scale: 1.0,
            gap_top: 0,
            gap_bottom: 0,
            gap_left: 0,
            gap_right: 0,
            auto_hide: false,
            stretch: true,
            islands: false,
            left: ["launcher", "workspaces", "volume"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            center: ["clock"].iter().map(|s| s.to_string()).collect(),
            right: [
                "media",
                "quick",
                "power",
                "storage",
                "bluetooth",
                "network",
                "layout",
                "status",
                "vitals",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            visible,
            seps: ["G8", "G2", "G1", "G18", "G11"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            pads: HashMap::new(),
            widths,
            tray_cells: 1,
            icon_only: ["G15", "G11"].iter().map(|s| s.to_string()).collect(),
            mpris_title_width: 116.0,
            mpris_full: false,
            launcher_mode_text: true,
            launcher_text: "redku".to_string(),
            launcher_icon: "redku".to_string(),
            g8: G8Widths {
                weather: 41.0,
                clock: 65.0,
                date: 39.0,
                icons: 24.0,
                show_weather: true,
                show_date: true,
                show_icons: true,
            },
        }
    }

    #[test]
    fn golden_user_config_top_2560x1440() {
        // Derived from BarSlot.qml for the live config:
        // strip 33 at y=0 (gapLead 0), rowInset 5, widget spacing 6,
        // separator adds 15 to its slot.
        // Left: launcher slot 56+15=71 at x5; workspaces slot at
        // 5+71+6=82, width 265+15=280 (10-pill allocation).
        // Centre: G8 inner 41+65+39+24+3*8=193, +18=211, plus
        // the G8 separator 15 = 226 wide centre row, centred at
        // round((2560-226)/2)=1167; clock inside G8 at
        // +9 (inset) +41 (weather) +8 (section spacing) = 1225
        // (rig clock ink starts 1228, divider at 1387).
        // Right: slots media205, storage59+15, bluetooth32,
        // network33+15, status60 (tray cell 22 + 2 cluster spacing
        // + notif 26 + 2*5 group pads), vitals151 (frozen under the
        // gate in QML to vitals_slot_width's representative labels)
        // = 570 + 5*6 spacing = 600; row x = 2560-5-600 = 1955,
        // media first at 1955. Inside the status slot (x 2338):
        // tray window right edge at the +5-pad cell end (2343+22
        // =2365; window 142 wide starting 2223, row right-aligned
        // inside it), notif cell after the 2px cluster spacing
        // (2367, width 26); the
        // battery cell (36) sits one spacing left of the status
        // slot at 2296. Tray and notif cells share no pixels.
        let s = slot_rects(2560.0, 1440.0, &user_settings()).expect("stretch shell");
        assert_eq!(s.strip_h, 33.0);
        assert_eq!(s.gap_lead, 0.0);
        assert_eq!(
            s.workspaces,
            Some(SlotRect {
                x: 82.0,
                y: 0.0,
                width: 280.0,
                height: 33.0
            })
        );
        assert_eq!(
            s.clock,
            Some(SlotRect {
                x: 1225.0,
                y: 0.0,
                width: 65.0,
                height: 33.0
            })
        );
        assert_eq!(
            s.media,
            Some(SlotRect {
                x: 1955.0,
                y: 0.0,
                width: 205.0,
                height: 33.0
            })
        );
        assert_eq!(
            s.tray,
            Some(SlotRect {
                x: 2223.0,
                y: 0.0,
                width: 142.0,
                height: 33.0
            })
        );
        assert_eq!(
            s.battery,
            Some(SlotRect {
                x: 2296.0,
                y: 0.0,
                width: 36.0,
                height: 33.0
            })
        );
        // The QML notification bell cell must not share pixels with
        // the GPUI tray cell (the live overlap bug): bell starts
        // after tray + the 2px cluster spacing.
        assert_eq!(
            s.notif,
            Some(SlotRect {
                x: 2367.0,
                y: 0.0,
                width: 26.0,
                height: 33.0
            })
        );
        let tray = s.tray.expect("tray");
        let notif = s.notif.expect("notif");
        assert!(
            tray.x + tray.width <= notif.x,
            "tray cell {tray:?} overlaps notif cell {notif:?}"
        );
        assert_eq!(notif.x - (tray.x + tray.width), 2.0);
    }

    #[test]
    fn tray_and_battery_follow_status_slot() {
        // Status hidden: no tray or battery rect at all.
        let mut cfg = user_settings();
        cfg.visible.insert("status".to_string(), false);
        cfg.widths.insert("status".to_string(), 0.0);
        let s = slot_rects(2560.0, 1440.0, &cfg).expect("stretch shell");
        assert_eq!(s.tray, None);
        assert_eq!(s.battery, None);
        assert_eq!(s.notif, None);
        // Bottom edge: same x geometry, strip at the bottom.
        let mut cfg = user_settings();
        cfg.top = false;
        let s = slot_rects(2560.0, 1440.0, &cfg).expect("stretch shell");
        assert_eq!(s.tray.expect("tray").y, 1407.0);
        assert_eq!(s.battery.expect("battery").y, 1407.0);
        assert_eq!(
            s.tray.expect("tray").x + s.tray.expect("tray").width,
            2365.0,
            "window right edge stays at the default cell end"
        );
        assert_eq!(s.notif.expect("notif").x, 2367.0);
    }

    #[test]
    fn golden_bottom_bar_and_scale() {
        // Bottom edge mirrors top: strip sits at
        // display_h - strip_h - gapLead; x geometry is unchanged.
        // Scale 1.5: strip = round(33*1.5)=50, y=1440-50-4=1386
        // with barGapBottom=4 (the lead gap at the bottom edge).
        let mut cfg = user_settings();
        cfg.top = false;
        cfg.gap_bottom = 4;
        let s = slot_rects(2560.0, 1440.0, &cfg).expect("stretch shell");
        assert_eq!(s.gap_lead, 4.0);
        assert_eq!(s.workspaces.expect("ws").y, 1403.0);
        assert_eq!(s.clock.expect("clock").y, 1403.0);
        assert_eq!(s.media.expect("media").y, 1403.0);
        assert_eq!(s.media.expect("media").x, 1955.0);
        // Second-config non-overlap: bottom bar, scale 1.5 below.
        let tray = s.tray.expect("tray");
        let notif = s.notif.expect("notif");
        assert!(tray.x + tray.width <= notif.x, "tray overlaps notif");
        cfg.scale = 1.5;
        let s = slot_rects(2560.0, 1440.0, &cfg).expect("stretch shell");
        assert_eq!(s.strip_h, 50.0);
        assert_eq!(s.workspaces.expect("ws").y, 1386.0);
        assert_eq!(s.workspaces.expect("ws").height, 50.0);
    }

    #[test]
    fn centre_clamps_between_rows_on_narrow() {
        // 400px wide: ideal centre 95 cannot fit between a 100px
        // left row and a 100px right row, so QML falls back to the
        // screen-clamped ideal (island centerTargetX): clock at
        // 95+9+41+8 = 153.
        let mut cfg = user_settings();
        cfg.left = ["launcher"].iter().map(|s| s.to_string()).collect();
        cfg.right = ["media"].iter().map(|s| s.to_string()).collect();
        cfg.widths.insert("launcher".to_string(), 100.0);
        cfg.widths.insert("media".to_string(), 100.0);
        cfg.seps.clear();
        let s = slot_rects(400.0, 800.0, &cfg).expect("stretch shell");
        assert_eq!(s.clock.expect("clock").x, 153.0);
        // Workspaces not in layout: no rect.
        assert_eq!(s.workspaces, None);
    }

    #[test]
    fn compact_shell_not_modelled() {
        let mut cfg = user_settings();
        cfg.stretch = false;
        assert!(slot_rects(2560.0, 1440.0, &cfg).is_none());
    }

    #[test]
    fn mono_and_date_widths_match_qml_text() {
        // PyQt-measured JetBrainsMono advances at 12px: 7.2/char.
        assert_eq!(mono_width("REDKU", 12.0, 2.0), 44.0); // 36 + 4*2
        assert!((mono_width("11:36 PM", 12.0, 1.0) - 64.6).abs() < 0.01); // 57.6 + 7*1
        assert_eq!(mono_width("", 12.0, 1.0), 0.0);
        // Sat 19 Dec 2026, 23:36 at UTC-6.
        assert_eq!(date_label_width(1797744960, -21600), 38.5);
    }

    #[test]
    fn settings_frame_parses_user_qsbar() {
        let frame = serde_json::json!({
            "qsbar": {
                "barPosition": "top", "barScale": 1,
                "barGapTop": 0, "barGapBottom": 0, "barGapLeft": 0, "barGapRight": 0,
                "barAutoHide": false, "barShellStyle": "full",
                "barSeps": ["G8", "G2", "G1", "G18", "G11"],
                "iconOnlyGids": ["G15", "G11"],
                "widgetGeom": {},
                "mprisTitleWidth": 116, "mprisBarStyle": "default",
                "launcherLogoMode": "text",
                "layout": {
                    "left": ["launcher", "workspaces", "volume"],
                    "center": ["clock"],
                    "right": ["media", "quick", "power", "storage", "bluetooth", "network", "layout", "status", "vitals"]
                },
                "widgets": {"bluetooth": true, "layout": false, "media": true, "mpris": true, "network": true, "power": false, "quick": false, "status": true, "storage": true, "vitals": true, "volume": true, "weather": true}
            },
            "general": {"clock_format_24_h": false}
        });
        let s = settings_from_frame(&frame, 1797744960, -21600, false);
        assert!(s.top);
        assert_eq!(s.scale, 1.0);
        assert_eq!(
            (s.gap_top, s.gap_bottom, s.gap_left, s.gap_right),
            (0, 0, 0, 0)
        );
        assert!(s.stretch && !s.islands);
        assert_eq!(s.mpris_title_width, 116.0);
        assert!(s.seps.contains("G2") && s.seps.contains("G18"));
        assert!(!s.is_visible("quick") && !s.is_visible("power") && !s.is_visible("layout"));
        assert!(s.is_visible("media") && s.is_visible("storage"));
        // G8 from the live moment: clock "11:36 PM" -> 64.6.
        assert!((s.g8.clock - 64.6).abs() < 0.01);
        assert_eq!(s.g8.date, 38.5);
        let widths = default_widths(&s);
        assert_eq!(widths["launcher"], 56.0);
        assert_eq!(widths["media"], 205.0);
        assert_eq!(widths["workspaces"], 265.0);
        // Frozen status/vitals widths (BarSlot.qml freezes the same
        // shared-model widths under the gate so fixed GPUI windows
        // cannot drift into the QML bell): status 22+2+26+2*5,
        // vitals from the `100 GB`/`100%` representative labels.
        assert_eq!(widths["status"], 60.0);
        assert_eq!(widths["vitals"], vitals_slot_width(false));
        assert!(
            (widths["vitals"] - 151.0).abs() < 0.01,
            "{}",
            widths["vitals"]
        );
    }

    // ── Round-3: shared vitals/tray model (builder-2 port) ──

    /// The QML vitals slot width, recomputed from the QML sources
    /// alone (MemoryWidget/CpuWidget constants + representative
    /// labels at 12px mono, 0.6em advance): this is the width
    /// BarSlot.qml's frozen expression materialises, independent
    /// of the Rust model.
    fn qml_vitals_width(icon_only: bool) -> f32 {
        let label = |s: &str| s.chars().count() as f32 * 12.0 * 0.6;
        let mem =
            16.0 + if icon_only {
                0.0
            } else {
                4.0 + label("100 GB")
            } + 18.0;
        let cpu = 15.0 + if icon_only { 0.0 } else { 4.0 + label("100%") } + 18.0;
        mem + 4.0 + cpu
    }

    /// The QML tray row width for a live cell count
    /// (TrayWidget.qml `reservedWidth`): cells of
    /// v2ActionIconCellWidth (22) joined by v2IconClusterSpacing (2).
    fn qml_tray_row_width(cells: usize) -> f32 {
        if cells == 0 {
            0.0
        } else {
            cells as f32 * 22.0 + (cells - 1) as f32 * 2.0
        }
    }

    /// The materialised QML G3 frozen width (BarSlot.qml compStatus
    /// under the gate): the tray slot reserves the live row but at
    /// least one cell (`Math.max(reservedWidth, cellWidth)`), plus
    /// cluster spacing, the 26px notif cell and 2*5 group pads.
    /// At 0 cells this is 60 — the GPUI seed width — not 38.
    fn qml_status_width(cells: usize) -> f32 {
        qml_tray_row_width(cells).max(22.0) + 2.0 + 26.0 + 2.0 * 5.0
    }

    #[test]
    fn vitals_shared_model_matches_qml_for_normal_and_icon_only() {
        assert_eq!(vitals_slot_width(false), 151.0);
        assert_eq!(vitals_slot_width(true), 71.0);
        assert_eq!(vitals_slot_width(false), qml_vitals_width(false));
        assert_eq!(vitals_slot_width(true), qml_vitals_width(true));
        let mut cfg = user_settings();
        assert_eq!(default_widths(&cfg)["vitals"], vitals_slot_width(false));
        cfg.icon_only.insert("G20".to_string());
        assert_eq!(default_widths(&cfg)["vitals"], vitals_slot_width(true));
        // barScale scales only the strip height in QML and in
        // bar_geom, so widths are scale-invariant.
        let mut scaled = user_settings();
        scaled.scale = 1.5;
        assert_eq!(default_widths(&scaled)["vitals"], vitals_slot_width(false));
        assert_eq!(default_widths(&scaled)["status"], status_slot_width(1));
    }

    #[test]
    fn vitals_wide_labels_clip_inside_the_frozen_slot() {
        let wide = vitals_content_width(false, "1000 GB", "100%");
        let slot = vitals_slot_width(false);
        assert!(wide > slot, "wide {wide} must exceed slot {slot}");
        assert_eq!(vitals_content_width(false, "100 GB", "100%"), slot);
        let short = vitals_content_width(false, "9 GB", "5%");
        assert!(short < slot);
    }

    #[test]
    fn tray_cells_goldens_disjoint_for_0_1_2_3_cells() {
        // M2: for every live pinned-cell count the materialised QML
        // status width (reserved row at least one cell + cluster
        // spacing + notif + group pads) equals the GPUI model, tray
        // and bell rects share no pixels, and the bell stays
        // right-anchored (its right edge is invariant across cell
        // counts because the right lane is right-aligned and vitals
        // is frozen).
        for cells in [0usize, 1, 2, 3] {
            let mut cfg = user_settings();
            cfg.tray_cells = cells;
            cfg.widths = default_widths(&cfg);
            assert_eq!(
                cfg.widths["status"],
                qml_status_width(cells),
                "cells={cells}: model status width must equal QML frozen width"
            );
            assert_eq!(status_slot_width(cells), qml_status_width(cells));
            assert_eq!(tray_row_width(cells), qml_tray_row_width(cells));
            let s = slot_rects(2560.0, 1440.0, &cfg).expect("stretch shell");
            let tray = s.tray.expect("tray rect");
            let notif = s.notif.expect("notif rect");
            // Logical row rect: the row right-aligns in the wide
            // tray window, so its right edge is the window's.
            let row_right = tray.x + tray.width;
            let row_left = row_right - qml_tray_row_width(cells);
            assert!(
                row_left + qml_tray_row_width(cells) <= notif.x,
                "cells={cells}: tray row overlaps bell {notif:?}"
            );
            assert_eq!(notif.x - row_right, STATUS_ROW_SPACING, "cells={cells}");
            let vitals_w = cfg.widths["vitals"].round();
            assert_eq!(
                notif.x + notif.width + 5.0 + 6.0 + vitals_w,
                2555.0,
                "cells={cells}: bell must stay anchored as pins change"
            );
        }
        // The frozen widths, pinned directly: 0 cells freezes at
        // the seeded 60, not 38.
        assert_eq!(status_slot_width(0), 60.0);
        assert_eq!(status_slot_width(1), 60.0);
        assert_eq!(status_slot_width(2), 84.0);
        assert_eq!(status_slot_width(3), 108.0);
    }

    #[test]
    fn golden_icon_only_and_scale15_keep_tray_bell_disjoint() {
        let mut cfg = user_settings();
        cfg.top = false;
        cfg.gap_bottom = 4;
        cfg.scale = 1.5;
        cfg.icon_only.insert("G20".to_string());
        cfg.tray_cells = 0;
        cfg.widths = default_widths(&cfg);
        assert_eq!(cfg.widths["vitals"], 71.0);
        assert_eq!(cfg.widths["status"], 60.0);
        let s = slot_rects(2560.0, 1440.0, &cfg).expect("stretch shell");
        assert_eq!(s.strip_h, 50.0);
        let tray = s.tray.expect("tray");
        let notif = s.notif.expect("notif");
        let row_right = tray.x + tray.width;
        assert!(
            row_right <= notif.x,
            "tray window {tray:?} overlaps bell {notif:?}"
        );
        assert_eq!(notif.x - row_right, 2.0);
        assert_eq!(tray.y, 1386.0);
        assert_eq!(notif.y, 1386.0);
    }

    #[test]
    fn tray_window_right_edge_aligns_with_default_cell() {
        // M4: window is TRAY_MAX_CELLS wide, right edge where the
        // 22px default cell's right edge was (2343+22=2365); the
        // row right-aligns in it, so 0/1/2 pinned rows all end at
        // 2365, one cluster spacing left of the bell at 2367.
        let s = slot_rects(2560.0, 1440.0, &user_settings()).expect("stretch shell");
        let tray = s.tray.expect("tray");
        let notif = s.notif.expect("notif");
        assert_eq!(tray.x + tray.width, 2365.0);
        assert_eq!(notif.x, 2367.0);
        assert_eq!(notif.x - (tray.x + tray.width), 2.0);
        for row_w in [22.0f32, 46.0, 70.0] {
            let row_x = tray.x + crate::bar_tray::tray_row_x(tray.width, row_w);
            assert_eq!(row_x + row_w, 2365.0, "row {row_w} right edge");
            assert!(row_x + row_w <= notif.x, "row never under bell");
        }
    }

    #[test]
    fn seeded_one_to_live_zero_keeps_lane_and_windows_put() {
        // M2 live transition: production seeds tray_cells=1 and the
        // GPUI windows are fixed from that model, so dropping to a
        // live 0 cells must not move any neighbouring window. The
        // one-cell-minimum freeze makes status_slot_width(0) equal
        // the seeded 60 and every rect identical to the seed's.
        assert_eq!(status_slot_width(0), 60.0);
        assert_eq!(status_slot_width(0), status_slot_width(1));
        let mut seeded = user_settings();
        seeded.widths = default_widths(&seeded);
        let mut live_zero = user_settings();
        live_zero.tray_cells = 0;
        live_zero.widths = default_widths(&live_zero);
        assert_eq!(live_zero.widths["status"], seeded.widths["status"]);
        let a = slot_rects(2560.0, 1440.0, &seeded).expect("seeded slots");
        let b = slot_rects(2560.0, 1440.0, &live_zero).expect("live-zero slots");
        assert_eq!(a.media, b.media, "media window must not shift");
        assert_eq!(a.tray, b.tray, "tray window must not shift");
        assert_eq!(a.notif, b.notif, "bell cell must not shift");
        assert_eq!(a.battery, b.battery, "battery window must not shift");
    }

    /// A `bar-anchors` frame carrying the live QML slot rects for
    /// the user config. `shift` moves the whole right lane (the
    /// bell-moved-left scenario: a right-lane widget widened by
    /// `shift` px, so every right slot reflows left).
    fn anchors_frame(shift: f32) -> Value {
        let r = |x: f32, w: f32| serde_json::json!({ "x": x - shift, "w": w });
        serde_json::json!({
            "screens": {
                "DP-1": {
                    "x": 0, "y": 0, "w": 2560, "h": 1440,
                    "top": true, "stripY": 0, "stripH": 33,
                    "rects": {
                        "workspaces": { "x": 82, "w": 280 },
                        "media": r(1955.0, 205.0),
                        "clock": { "x": 1225, "w": 65 },
                        "tray": r(2343.0, 22.0),
                        "notif": r(2367.0, 26.0),
                        "status": r(2338.0, 60.0)
                    }
                }
            }
        })
    }

    #[test]
    fn anchors_map_back_to_the_exact_startup_rects() {
        // The live QML rects for the user config must reproduce
        // the modelled startup rects pixel for pixel.
        let expected = slot_rects(2560.0, 1440.0, &user_settings()).expect("stretch shell");
        let got = anchors_slots(&anchors_frame(0.0), (0.0, 0.0), (2560.0, 1440.0))
            .expect("anchors for DP-1");
        assert_eq!(got.workspaces, expected.workspaces);
        assert_eq!(got.media, expected.media);
        assert_eq!(got.clock, expected.clock);
        assert_eq!(got.tray, expected.tray);
        assert_eq!(got.battery, expected.battery);
        assert_eq!(got.notif, expected.notif);
        assert_eq!(got.strip_h, 33.0);
    }

    #[test]
    fn bell_moved_left_40_moves_tray_battery_and_media_left_40() {
        let base = anchors_slots(&anchors_frame(0.0), (0.0, 0.0), (2560.0, 1440.0)).unwrap();
        let moved = anchors_slots(&anchors_frame(40.0), (0.0, 0.0), (2560.0, 1440.0)).unwrap();
        assert_eq!(moved.tray.unwrap().x, base.tray.unwrap().x - 40.0);
        assert_eq!(moved.battery.unwrap().x, base.battery.unwrap().x - 40.0);
        assert_eq!(moved.media.unwrap().x, base.media.unwrap().x - 40.0);
        // Row alignment is kept: the tray window's right edge
        // stays one cluster spacing left of the bell.
        let tray = moved.tray.unwrap();
        let notif = moved.notif.unwrap();
        assert_eq!(notif.x - (tray.x + tray.width), 2.0);
        // The left lane is untouched by a right-lane reflow.
        assert_eq!(moved.workspaces, base.workspaces);
        assert_eq!(moved.clock, base.clock);
    }

    #[test]
    fn anchors_match_screen_by_origin_and_tolerate_absent_rects() {
        // An output matching neither the origin nor the size of
        // the only published screen gets no rects (the caller
        // keeps its startup placement); a same-size output with
        // a shifted origin falls back to the unique size match.
        assert!(anchors_slots(&anchors_frame(0.0), (2560.0, 0.0), (1920.0, 1200.0)).is_none());
        assert!(anchors_slots(&anchors_frame(0.0), (2560.0, 0.0), (2560.0, 1440.0)).is_some());
        let mut frame = anchors_frame(0.0);
        frame["screens"]["DP-1"]["rects"]
            .as_object_mut()
            .unwrap()
            .remove("media");
        let got = anchors_slots(&frame, (0.0, 0.0), (2560.0, 1440.0)).expect("screen");
        assert_eq!(got.media, None);
        assert!(got.tray.is_some());
        // Malformed rects are dropped per segment, never panicked
        // on; the tray window then derives from the bell's left
        // edge (its right edge stays one spacing left of it).
        let mut frame = anchors_frame(0.0);
        frame["screens"]["DP-1"]["rects"]["tray"] = serde_json::json!({ "x": "left", "w": 22 });
        let got = anchors_slots(&frame, (0.0, 0.0), (2560.0, 1440.0)).expect("screen");
        assert_eq!(
            got.tray,
            Some(SlotRect {
                x: 2223.0,
                y: 0.0,
                width: 142.0,
                height: 33.0
            })
        );
    }
}
