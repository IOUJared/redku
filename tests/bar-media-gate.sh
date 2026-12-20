#!/usr/bin/env bash
# Gate test for the GPUI bar slice stand-down (WP10 slice b3).
#
# The QML bar must stand its MPRIS slot, workspace slot and clock
# down ONLY under REDKU_SHELL_UI_BAR=1, which the daemon sets in the
# qs (and shell-ui)
# environment iff its single bar_enabled() predicate holds: shell-ui
# resolves, the `bar` component is not disabled, and the daemon env
# opted in. With the env unset (the default), nothing in QML changes
# and the QML bar owns everything exactly as before.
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
grep -q 'width: trayWidget.implicitWidth' "$barslot" \
    || fail "BarSlot.qml tray slot must keep its width under styleOwnsBar (GPUI tray owns the icons, QML notif bell stays)"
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
grep -q 'playing: root.playing' "$music" \
    || fail "Music.qml push() must send playing for the bar-media publisher"
grep -q 'onPlayingChanged' "$music" \
    || fail "Music.qml onPlayingChanged missing"
grep -q 'if (Config.styleOwnsBar)' "$shell_root" \
    && grep -q 'Music.push()' "$shell_root" \
    || fail "shell.qml must instantiate Music under styleOwnsBar so bar-media gets track pushes"

echo "bar-media-gate: PASS"
