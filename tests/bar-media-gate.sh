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
# the representative labels at the widget font (bar_geom
# vitals_slot_width), not a literal total; wide labels clip inside
# the slot; no width animation runs under the gate. The G3 freeze
# adds cluster spacing only for a non-empty tray row, matching
# bar_geom::status_slot_width at 0 cells.
grep -q 'Svc.Config.styleOwnsBar ? frozenWidth : vitalsRow.implicitWidth' "$barslot" \
    || fail "BarSlot.qml vitals slot width must freeze under styleOwnsBar (derived frozenWidth)"
grep -q 'readonly property real frozenWidth' "$barslot" \
    || fail "BarSlot.qml vitals frozenWidth derivation missing"
grep -q 'iconOnly("G20")' "$barslot" \
    || fail "BarSlot.qml vitals frozenWidth must branch on icon-only G20"
grep -q 'vitalsMemRep.implicitWidth' "$barslot" \
    || fail "BarSlot.qml vitals frozenWidth must measure the 100 GB representative label"
grep -q '? 137 :' "$barslot" \
    && fail "BarSlot.qml must not pin the vitals freeze to the literal 137" || true
grep -q 'fn vitals_slot_width' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom must carry the shared vitals_slot_width model"
grep -q 'fn status_slot_width' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom must carry the shared status_slot_width model"
grep -q 'traySlot.width > 0 ? barSlot.root.v2IconClusterSpacing' "$barslot" \
    || fail "BarSlot.qml G3 freeze must add cluster spacing only for a non-empty tray row (0-cell edge)"
grep -q 'trayWidget.reservedWidth' "$barslot" \
    || fail "BarSlot.qml tray slot must reserve the dynamic GPUI tray row width under the gate"
grep -q 'readonly property real reservedWidth' "$shell_dir/modules/bar/barstyles/qsbar/modules/TrayWidget.qml" \
    || fail "TrayWidget must expose the visibility-independent reservedWidth"
grep -q 'duration: Svc.Config.styleOwnsBar ? 0 : 200' "$barslot" \
    || fail "BarSlot frozen slots must not animate width under styleOwnsBar"
# Palette live update (M1): after matugen writes colors.json the
# daemon republishes a settings frame so GPUI segments re-read the
# palette files; the paint-done hook is the post-apply signal.
grep -q 'set_paint_done_hook' "$here/rust/shell/src/settings.rs" \
    || fail "settings registrar must install the paint-done republish hook (palette refresh)"
grep -q 'notify_paint_done' "$here/rust/shell/src/theming.rs" \
    || fail "paint worker must notify after matugen applies a theme"
# G9 fill (M3): the GPUI media segment draws the widget fill rect
# behind its contrast content colour (QML suppresses the slot
# surface for gpuiReserved G9, so GPUI owns the fill too).
grep -q 'widget_fill_color' "$here/rust/shell-ui/src/bar_style.rs" \
    || fail "BarPalette must expose widget_fill_color for the GPUI-owned fill surface"
grep -q 'media_fill_rect' "$here/rust/shell-ui/src/bar.rs" \
    || fail "GPUI media segment must draw the G9 fill rect behind its content"
grep -q 'STATUS_ROW_SPACING: f32 = 2.0' "$here/rust/shell-ui/src/bar_geom.rs" \
    || fail "bar_geom status spacing must be v2IconClusterSpacing (2px)"

echo "bar-media-gate: PASS"
