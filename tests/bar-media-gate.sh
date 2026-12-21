#!/usr/bin/env bash
# Gate test for the GPUI bar slice stand-down (WP10 slice b3).
#
# The QML bar must stand its MPRIS slot, workspace slot and clock
# down ONLY under REDKU_SHELL_UI_BAR=1, which the daemon sets in the
# qs (and shell-ui)
# environment iff its single bar_enabled() predicate holds: shell-ui
# resolves, the `bar` component is not disabled, and the daemon env
# did not opt out (REDKU_SHELL_UI_BAR=0). With the env unset (QML
# fallback, e.g. no shell-ui binary), nothing in QML changes and the
# QML bar owns everything exactly as before.
#
# The daemon side of the predicate is unit-tested in
# rust/shell/src/lifecycle.rs (bar_gate / qs_env_inner); this script
# pins the QML wiring so the stand-down cannot drift from the env
# name, and so Music.qml keeps feeding `playing` to the daemon
# bar-media publisher (additive music.track field; the music topic
# frame shape is unchanged).
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
shell_dir="$here/ryoku/shell/quickshell/shell"
config="$shell_dir/services/Config.qml"
audiobars="$shell_dir/services/AudioBars.qml"
music="$shell_dir/services/Music.qml"
barslot="$shell_dir/modules/bar/barstyles/qsbar/BarSlot.qml"
shell_root="$shell_dir/shell.qml"

fail() {
    echo "bar-media-gate: FAIL: $1" >&2
    exit 1
}

grep -q 'REDKU_SHELL_UI_BAR") === "1"' "$config" \
    || fail "Config.qml must expose styleOwnsBar from REDKU_SHELL_UI_BAR"
grep -q 'readonly property bool styleOwnsBar' "$config" \
    || fail "Config.qml styleOwnsBar property missing"
grep -q '!Config.styleOwnsBar' "$audiobars" \
    || fail "AudioBars.qml analysing gate must include !Config.styleOwnsBar (single cava owner)"
grep -q 'root.modMpris && !Svc.Config.styleOwnsBar' "$barslot" \
    || fail "BarSlot.qml G9 group must stand down under styleOwnsBar"
grep -q 'case "G2": return !Svc.Config.styleOwnsBar' "$barslot" \
    || fail "BarSlot.qml G2 group must stand down under styleOwnsBar"
grep -q 'visible: !Svc.Config.styleOwnsBar' "$barslot" \
    || fail "BarSlot.qml clock must stand down under styleOwnsBar (slot width kept)"
# Tray (WP10 slice a-tray): the QML TrayWidget stands down under the
# same env while its slot width is kept by an explicit wrapper width
# (the clockSlot pattern), so the QML notification bell beside it and
# every slot after G3 keep their geometry. At least two widgets carry
# the visible gate: the clock and the tray.
grep -q 'width: Svc.Config.styleOwnsBar' "$barslot" \
    || fail "BarSlot.qml tray slot must reserve the GPUI tray cell width under styleOwnsBar (QML notif bell stays clear)"
grep -q ': trayWidget.implicitWidth' "$barslot" \
    || fail "BarSlot.qml tray slot must keep the gate-off implicit width"
[ "$(grep -c 'visible: !Svc.Config.styleOwnsBar' "$barslot")" -ge 2 ] \
    || fail "BarSlot.qml tray widget must stand down under styleOwnsBar"
grep -q 'register_bar_battery' "$here/rust/shell/src/daemon.rs" \
    || fail "daemon must register the additive battery topic for the GPUI bar"
grep -q '"battery"' "$here/rust/shell/src/battery.rs" \
    || fail "battery.rs must publish the battery topic"
grep -q 'mod bar_tray;' "$here/rust/shell-ui/src/main.rs" \
    || fail "shell-ui must carry the GPUI tray segment"
grep -q 'mod bar_battery;' "$here/rust/shell-ui/src/main.rs" \
    || fail "shell-ui must carry the GPUI battery segment"
# Tray panel + pin sharing (WP10 a-tray fix): the GPUI overflow
# toggle opens the QML TrayPanel through the daemon shell-surface
# relay (the notifications precedent in VariantRoot), and the pin
# list's single source is the daemon tray topic frame: QML writes
# pins through Tray.setPin (tray.pin call), GPUI writes through
# the same call and renders pins from the frame.
tray_service="$shell_dir/services/Tray.qml"
theme_qml="$shell_dir/modules/bar/barstyles/qsbar/Theme.qml"
variant_root="$shell_dir/modules/bar/barstyles/qsbar/VariantRoot.qml"
grep -q 'function setPin' "$tray_service" \
    || fail "Tray.qml must write pins through the daemon tray.pin call"
grep -q 'frame.pinned' "$tray_service" \
    || fail "Tray.qml must read the shared pinned list from the tray frame"
grep -q 'readonly property var trayPinned: Tray.pinned' "$theme_qml" \
    || fail "Theme.trayPinned must bind to the shared daemon pin list"
grep -q 'id === "tray"' "$variant_root" \
    || fail "VariantRoot must toggle trayVisible on a tray surface request"
grep -q '"tray.pin"' "$here/rust/shell/src/tray.rs" \
    || fail "daemon must register tray.pin (the shared pin write)"
grep -q '"tray.panel"' "$here/rust/shell/src/tray.rs" \
    || fail "daemon must register tray.panel (the shell-surface relay)"
grep -q 'publish_shell_surface' "$here/rust/shell/src/tray.rs" \
    || fail "tray.panel must relay through the shell-surface topic"
grep -q 'PANEL_METHOD' "$here/rust/shell-ui/src/bar_tray.rs" \
    || fail "GPUI tray toggle must call tray.panel"
grep -q 'fn pin_call_args' "$here/rust/shell-ui/src/bar_tray.rs" \
    || fail "GPUI tray right-click must write pins through tray.pin"
grep -q 'fn toggle_pin' "$here/rust/shell-ui/src/bar_tray.rs" \
    && fail "GPUI tray must not keep a segment-local pin toggle" || true
grep -q 'playing: root.playing' "$music" \
    || fail "Music.qml push() must send playing for the bar-media publisher"
grep -q 'onPlayingChanged' "$music" \
    || fail "Music.qml onPlayingChanged missing"
grep -q 'if (Config.styleOwnsBar)' "$shell_root" \
    && grep -q 'Music.push()' "$shell_root" \
    || fail "shell.qml must instantiate Music under styleOwnsBar so bar-media gets track pushes"
# GPUI media interactivity (visual-parity round): transport glyphs
# and the title/EQ/idle clicks ride the daemon records registered
# in media_music.rs onto the shell-surface topic; VariantRoot
# answers the mpris toggle and the mpris:<verb> player actions, and
# Music.qml pushes transport availability for the glyph dimming.
grep -q '"music.transport"' "$here/rust/shell/src/media_music.rs" \
    || fail "daemon must register music.transport (GPUI media glyph relay)"
grep -q '"music.panel"' "$here/rust/shell/src/media_music.rs" \
    || fail "daemon must register music.panel (GPUI media panel relay)"
grep -q 'canGoPrevious' "$music" \
    || fail "Music.qml push() must send canGoPrevious for the GPUI glyph dimming"
grep -q 'canGoNext' "$music" \
    || fail "Music.qml push() must send canGoNext for the GPUI glyph dimming"
grep -q '"canPrev"' "$here/rust/shell/src/bar_media.rs" \
    || fail "bar-media frames must carry canPrev/canNext (additive)"
grep -q 'id === "mpris"' "$variant_root" \
    || fail "VariantRoot must toggle mprisVisible on an mpris surface request"
grep -q 'id.startsWith("mpris:")' "$variant_root" \
    || fail "VariantRoot must drive the player on mpris:<verb> transport relays"
grep -q 'Services.Media.toggle()' "$variant_root" \
    || fail "VariantRoot transport relay must toggle through Media (shared pick)"
grep -q 'Services.Media.player' "$variant_root" \
    || fail "VariantRoot transport must act on Media.player (the display pick)"
grep -q 'player.canGoPrevious' "$variant_root" \
    || fail "VariantRoot transport must gate previous on canGoPrevious"
grep -q 'player.canGoNext' "$variant_root" \
    || fail "VariantRoot transport must gate next on canGoNext"
grep -q 'onCanGoPreviousChanged' "$music" \
    || fail "Music.qml must re-push when canGoPrevious flips"
grep -q 'onCanGoNextChanged' "$music" \
    || fail "Music.qml must re-push when canGoNext flips"
grep -q 'publish_shell_request' "$here/rust/shell/src/media_music.rs" \
    || fail "music.transport must use request semantics (repeats never cancel)"
grep -q 'publish_shell_request(d, "dashboard")' "$here/rust/shell/src/dispatch.rs" \
    || fail "clock.dashboard must use request semantics (open, not toggle)"
grep -q 'TRANSPORT_METHOD' "$here/rust/shell-ui/src/bar.rs" \
    || fail "GPUI media glyphs must call music.transport"
grep -q 'PANEL_METHOD' "$here/rust/shell-ui/src/bar.rs" \
    || fail "GPUI media title/EQ clicks must call music.panel"
# Clock dashboard + workspace panel relays (GPUI bar clicks opening
# QML-hosted panels through the same shell-surface topic).
grep -q '"clock.dashboard"' "$here/rust/shell/src/dispatch.rs" \
    || fail "daemon must register clock.dashboard (GPUI clock left-click relay)"
grep -q '"workspace.panel"' "$here/rust/shell/src/dispatch.rs" \
    || fail "daemon must register workspace.panel (GPUI workspaces right-click relay)"
grep -q 'id === "dashboard"' "$variant_root" \
    || fail "VariantRoot must openDashboard on a dashboard surface request"
grep -q 'id === "workspace"' "$variant_root" \
    || fail "VariantRoot must toggle workspaceVisible on a workspace surface request"
grep -q 'DASHBOARD_METHOD' "$here/rust/shell-ui/src/bar_clock.rs" \
    || fail "GPUI clock left-click must call clock.dashboard"
grep -q 'PANEL_METHOD' "$here/rust/shell-ui/src/bar_workspaces.rs" \
    || fail "GPUI workspaces right-click must call workspace.panel"
# Tray/bell overlap: the G3 slot and the vitals slot widths freeze
# under the gate to the shared bar_geom model so fixed GPUI windows
# and the QML bell never share pixels. The vitals freeze measures
# the representative labels at the widget font with TextMetrics
# (bar_geom vitals_slot_width), not a literal total and not an
# invisible Text's implicitWidth; wide labels clip inside the slot;
# no width animation runs under the gate. The G3 freeze reserves at
# least one tray cell at every live count, matching
# bar_geom::status_slot_width's one-cell minimum, so the seeded-1
# to live-0 transition cannot shift the lane.
grep -q 'Svc.Config.styleOwnsBar ? frozenWidth : vitalsRow.implicitWidth' "$barslot" \
    || fail "BarSlot.qml vitals slot width must freeze under styleOwnsBar (derived frozenWidth)"
grep -q 'readonly property real frozenWidth' "$barslot" \
    || fail "BarSlot.qml vitals frozenWidth derivation missing"
grep -q 'iconOnly("G20")' "$barslot" \
    || fail "BarSlot.qml vitals frozenWidth must branch on icon-only G20"
grep -q 'TextMetrics { id: vitalsMemRep' "$barslot" \
    || fail "BarSlot.qml vitals representatives must measure with TextMetrics (visible-independent)"
grep -q 'vitalsMemRep.advanceWidth' "$barslot" \
    || fail "BarSlot.qml vitals frozenWidth must measure the 100 GB representative label via advanceWidth"
grep -q 'Text { id: vitalsMemRep' "$barslot" \
    && fail "BarSlot.qml vitals representatives must not go back to invisible Text measurers" || true
grep -q '? 137 :' "$barslot" \
    && fail "BarSlot.qml must not pin the vitals freeze to the literal 137" || true
grep -q 'fn vitals_slot_width' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom must carry the shared vitals_slot_width model"
grep -q 'fn status_slot_width' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom must carry the shared status_slot_width model"
grep -q 'cells.max(1)' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom status_slot_width must freeze at a one-cell minimum (live 0-cell transition)"
grep -q 'Math.max(trayWidget.reservedWidth, barSlot.root.v2ActionIconCellWidth)' "$barslot" \
    || fail "BarSlot.qml tray slot must reserve at least one cell under the gate (0-cell freeze)"
grep -q 'trayWidget.reservedWidth' "$barslot" \
    || fail "BarSlot.qml tray slot must reserve the dynamic GPUI tray row width under the gate"
grep -q 'readonly property real reservedWidth' "$shell_dir/modules/bar/barstyles/qsbar/modules/TrayWidget.qml" \
    || fail "TrayWidget must expose the visibility-independent reservedWidth"
grep -q 'duration: Svc.Config.styleOwnsBar ? 0 : 200' "$barslot" \
    || fail "BarSlot frozen slots must not animate width under styleOwnsBar"
# Palette freshness (M1): the daemon watches colors.json and
# theme.json and republishes the unchanged settings frame on any
# content change, so GPUI segments re-read the palette files for
# every writer (daemon matugen, hub-backend direct writes, external
# edits). A daemon-paint-only hook is not enough and must not
# come back.
grep -q 'start_palette_file_watch' "$here/rust/shell/src/settings.rs" \
    || fail "daemon must watch the palette files and republish the settings frame (palette refresh)"
grep -q 'matugen_colors_path' "$here/rust/shell/src/settings.rs" \
    || fail "palette watch must cover colors.json (matugen_colors_path)"
grep -q 'theme.json' "$here/rust/shell/src/settings.rs" \
    || fail "palette watch must cover theme.json (hub-backend theme writes)"
grep -q 'set_paint_done_hook' "$here/rust/shell/src/settings.rs" \
    && fail "settings registrar must not go back to the daemon-paint-only republish hook" || true
grep -q 'notify_paint_done' "$here/rust/shell/src/theming.rs" \
    && fail "theming must not go back to the daemon-paint-only republish hook" || true
# G9/G2 fills (M3/M4): the GPUI segments draw the widget fill rects
# behind their contrast content (QML suppresses the slot surfaces
# for gpuiReserved G9/G2, so GPUI owns the fills too), built before
# the content so they paint and hit-test behind it.
grep -q 'fn fill_color' "$here/rust/shell-ui/src/bar_style.rs" \
    || fail "BarPalette must expose fill_color for the GPUI-owned fill surfaces"
grep -q 'fn ordered_fill_layers' "$here/rust/shell-ui/src/bar_style.rs" \
    || fail "bar_style must own the fill-before-content paint order"
grep -q 'media_fill_rect' "$here/rust/shell-ui/src/bar.rs" \
    || fail "GPUI media segment must draw the G9 fill rect behind its content"
[ "$(grep -c 'ordered_fill_layers(fill_rect.is_some())' "$here/rust/shell-ui/src/bar.rs")" -ge 3 ] \
    || fail "every GPUI media branch (idle/muse/default) must build its fill before its content"
grep -q 'workspace_fill_rect' "$here/rust/shell-ui/src/bar_workspaces.rs" \
    || fail "GPUI workspaces segment must draw the G2 fill rect behind its pills"
awk '/workspace_fill_rect\(&palette, width\)/{f=NR} /for pill in pills/{if(!p)p=NR} END{exit !(f && p && f < p)}' "$here/rust/shell-ui/src/bar_workspaces.rs" \
    || fail "G2 fill must be built before the workspace pills"
grep -q 'STATUS_ROW_SPACING: f32 = 2.0' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom status spacing must be v2IconClusterSpacing (2px)"

# Live geometry sync: BarSlot publishes its slot rects on every
# layout change, Theme forwards them to the daemon bar.anchors
# call only under styleOwnsBar, the daemon republishes on the
# bar-anchors topic, and shell-ui moves its segment windows via
# the vendored set_layer_margin. Gate off: QML never calls, so
# nothing moves (the startup placement stands).
grep -q 'readonly property var barGeometry' "$barslot" \
    || fail "BarSlot.qml must compute live barGeometry rects for the GPUI sync"
grep -q 'onBarGeometryChanged: barSlot.root.publishBarGeometry(barGeometry)' "$barslot" \
    || fail "BarSlot.qml must publish barGeometry on every layout change"
grep -q 'function publishBarGeometry' "$theme_qml" \
    || fail "Theme.qml must forward bar geometry to the daemon"
grep -q 'Config.styleOwnsBar ||' "$theme_qml" \
    || fail "Theme.publishBarGeometry must stay gated on styleOwnsBar"
grep -q '"call bar.anchors "' "$theme_qml" \
    || fail "Theme.publishBarGeometry must call bar.anchors over the daemon socket"
grep -q 'register_bar_anchors' "$here/rust/shell/src/daemon.rs" \
    || fail "daemon must register bar.anchors and the bar-anchors topic unconditionally"
grep -q 'BAR_ANCHORS_CALL: &str = "bar.anchors"' "$here/rust/shell/src/bar_anchors.rs" \
    || fail "daemon must register the bar.anchors call"
grep -q '"bar-anchors"' "$here/rust/shell-ui/src/main.rs" \
    || fail "shell-ui must subscribe to bar-anchors under the bar gate"
grep -q 'set_layer_margin' "$here/rust/shell-ui/src/main.rs" \
    || fail "shell-ui must move segment windows via set_layer_margin"
grep -q 'fn anchors_slots' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom must map bar-anchors frames to segment rects"

echo "bar-media-gate: PASS"
