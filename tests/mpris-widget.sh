#!/usr/bin/env bash
# Runtime Qt 6 QML tests for the qsbar music (MPRIS) widget and its now-playing
# card. They run offscreen with mocked Quickshell shell.services singletons,
# a LazyLoader-style host and temp HOME/XDG dirs; no live compositor, MPRIS
# daemon, session bus or user config is touched.
set -euo pipefail

root="${REDKU_PATH:-$(cd "$(dirname "$0")/.." && pwd)}"
runner="${QMLTESTRUNNER:-/usr/lib/qt6/bin/qmltestrunner}"
if [[ ! -x "$runner" ]]; then
    runner="$(command -v qmltestrunner || true)"
fi
if [[ -z "$runner" || ! -x "$runner" ]]; then
    echo "::error::Qt 6 qmltestrunner not found" >&2
    exit 1
fi

tmp="$(mktemp -d "${TMPDIR:-/tmp}/redku-mpris-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/imports/Quickshell/Io" \
    "$tmp/imports/Quickshell/Services/Mpris" \
    "$tmp/imports/shell/services" \
    "$tmp/imports/Ryoku/Ui/Singletons" \
    "$tmp/src/panels" \
    "$tmp/src/modules" \
    "$tmp/src/test" \
    "$tmp/home" "$tmp/config" "$tmp/runtime" "$tmp/cache" "$tmp/state"

qsb="$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar"

# The distro Quickshell QML plugin is only loadable inside the quickshell
# binary, not plain qmltestrunner. Stage the real panel and widget bodies; the
# only edits are stripping the layer-shell attached properties/import and
# replacing window anchor booleans with an Item stub. MprisSelect's enum
# constants are inlined for the mock Quickshell.Services.Mpris module.
sed -e '/^import Quickshell\.Wayland$/d' \
    -e '/^[[:space:]]*WlrLayershell\./d' \
    -e 's/ExclusionMode\.Ignore/0/' \
    -e 's/anchors { top: true; bottom: true; left: true; right: true }/anchors.fill: parent/' \
    "$qsb/panels/MprisPanel.qml" > "$tmp/src/panels/MprisPanel.qml"

for f in MprisWidget.qml MprisArtwork.qml UiText.qml IconText.qml \
    PillShadow.qml AiPanelSurface.qml ConnectedPanelSurface.qml TooltipMixin.qml; do
    cp "$qsb/modules/$f" "$tmp/src/modules/$f"
done
sed -e 's/MprisPlaybackState\.Stopped/0/g' \
    -e 's/MprisPlaybackState\.Playing/1/g' \
    -e 's/MprisPlaybackState\.Paused/2/g' \
    -e 's/Mpris\.players\.values/Mpris._players/g' \
    "$qsb/modules/MprisSelect.qml" > "$tmp/src/modules/MprisSelect.qml"

cat > "$tmp/src/panels/qmldir" <<'QMLDIR'
MprisPanel MprisPanel.qml
QMLDIR
cat > "$tmp/src/modules/qmldir" <<'QMLDIR'
MprisWidget 1.0 MprisWidget.qml
MprisSelect 1.0 MprisSelect.qml
MprisArtwork 1.0 MprisArtwork.qml
UiText 1.0 UiText.qml
IconText 1.0 IconText.qml
PillShadow 1.0 PillShadow.qml
AiPanelSurface 1.0 AiPanelSurface.qml
ConnectedPanelSurface 1.0 ConnectedPanelSurface.qml
TooltipMixin 1.0 TooltipMixin.qml
QMLDIR

cat > "$tmp/imports/Quickshell/qmldir" <<'QMLDIR'
module Quickshell
PanelWindow 1.0 PanelWindow.qml
Region 1.0 Region.qml
QMLDIR
cat > "$tmp/imports/Quickshell/PanelWindow.qml" <<'QML'
import QtQuick
Item {
    id: panel
    property var screen: null
    property color color: "transparent"
    property int exclusionMode: 0
    // Mirrors Quickshell's PanelWindow.mask input region: a still-mapped window
    // whose mask is empty is click-through, so its children must ignore input.
    property var mask: null
    enabled: !mask || mask.width > 0
}
QML
cat > "$tmp/imports/Quickshell/Region.qml" <<'QML'
import QtQuick
QtObject {
    property int x: 0
    property int y: 0
    property int width: 0
    property int height: 0
    property var item: null
}
QML

cat > "$tmp/imports/Quickshell/Io/qmldir" <<'QMLDIR'
module Quickshell.Io
Process 1.0 Process.qml
StdioCollector 1.0 StdioCollector.qml
QMLDIR
cat > "$tmp/imports/Quickshell/Io/Process.qml" <<'QML'
import QtQuick
QtObject {
    property var command: []
    property bool running: false
    property var stdout: null
}
QML
cat > "$tmp/imports/Quickshell/Io/StdioCollector.qml" <<'QML'
import QtQuick
QtObject {
    property string text: ""
    signal streamFinished()
}
QML

cat > "$tmp/imports/Quickshell/Services/Mpris/qmldir" <<'QMLDIR'
module Quickshell.Services.Mpris
singleton Mpris 1.0 Mpris.qml
QMLDIR
cat > "$tmp/imports/Quickshell/Services/Mpris/Mpris.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var _players: []
}
QML

cat > "$tmp/imports/shell/services/qmldir" <<'QMLDIR'
module shell.services
singleton Audio 1.0 Audio.qml
singleton AudioBars 1.0 AudioBars.qml
singleton Equalizer 1.0 Equalizer.qml
singleton I18n 1.0 I18n.qml
singleton Perf 1.0 Perf.qml
QMLDIR
cat > "$tmp/imports/shell/services/Audio.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property var sink: null
    function nodeIcon(n) { return "speaker" }
    function nodeLabel(n) { return "Speakers" }
}
QML
cat > "$tmp/imports/shell/services/AudioBars.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var activeOwners: []
    property var calls: []
    readonly property var levels: [0.1, 0.4, 0.7, 0.5, 0.8, 0.3, 0.6, 0.9, 0.2, 0.5, 0.4, 0.3]
    readonly property int bars: 12
    readonly property real energy: 0.4
    function setActive(owner, enabled) {
        root.calls = root.calls.concat([[String(owner), !!enabled]])
        var next = root.activeOwners.filter(function(o) { return o !== owner })
        if (enabled) next.push(owner)
        root.activeOwners = next
    }
    function isActive(owner) { return root.activeOwners.indexOf(owner) !== -1 }
    function reset() { root.activeOwners = []; root.calls = [] }
}
QML
cat > "$tmp/imports/shell/services/Equalizer.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    readonly property int bandCount: 10
    readonly property var bandLabels: ["31","63","125","250","500","1k","2k","4k","8k","16k"]
    readonly property int range: 12
    readonly property var presets: ["Flat","Bass","Treble","Vocal","Pop","Rock","Jazz","Classic"]
    property var gains: [0,0,0,0,0,0,0,0,0,0]
    property string preset: "Flat"
    property bool on: false
    property int refreshCount: 0
    function gainAt(i) { return 0 }
    function presetLabel(n) { return n }
    function refresh() { root.refreshCount++ }
    function setOn(v) { root.on = v }
    function setBand(i, v) { }
    function applyPreset(p) { root.preset = p }
    function reset() { root.refreshCount = 0 }
}
QML
cat > "$tmp/imports/shell/services/I18n.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    function tr(s) { return s === undefined || s === null ? "" : String(s) }
}
QML
cat > "$tmp/imports/shell/services/Perf.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property bool reduceMotion: false
    property bool pillFrozen: false
    property int msaa: 0
}
QML

cat > "$tmp/imports/Ryoku/Ui/Singletons/qmldir" <<'QMLDIR'
module Ryoku.Ui.Singletons
singleton Tokens 1.0 Tokens.qml
QMLDIR
cat > "$tmp/imports/Ryoku/Ui/Singletons/Tokens.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    function uiScaleFor(name) { return 1 }
}
QML

for t in tst_mpris_widget.qml tst_mpris_panel.qml tst_mpris_host.qml; do
    cp "$root/tests/qml/$t" "$tmp/src/test/$t"
done

status=0
for test in tst_mpris_widget.qml tst_mpris_panel.qml tst_mpris_host.qml; do
    if ! HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" \
        XDG_RUNTIME_DIR="$tmp/runtime" XDG_CACHE_HOME="$tmp/cache" \
        XDG_STATE_HOME="$tmp/state" QT_QPA_PLATFORM=offscreen \
        QML2_IMPORT_PATH="$tmp/imports${QML2_IMPORT_PATH:+:$QML2_IMPORT_PATH}" \
        timeout 60s "$runner" -import "$tmp/imports" \
        -input "$tmp/src/test/$test"
    then
        status=1
    fi
done
exit "$status"
