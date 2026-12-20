#!/usr/bin/env bash
# Runtime Qt 6 QML test for the qsbar MPRIS widget EQ sampling cadence: the
# bars must sample the shared AudioBars feed on the widget tick instead of
# committing a bar frame per feed frame, with pixel-quantized heights.
# Stages the real widget offscreen with a mutable AudioBars mock; no live
# compositor, MPRIS daemon, session bus or user config is touched.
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

tmp="$(mktemp -d "${TMPDIR:-/tmp}/redku-mpris-sampling-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/imports/Quickshell/Io" \
    "$tmp/imports/Quickshell/Services/Mpris" \
    "$tmp/imports/shell/services" \
    "$tmp/src/modules" \
    "$tmp/src/test" \
    "$tmp/home" "$tmp/config" "$tmp/runtime" "$tmp/cache" "$tmp/state"

qsb="$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar"

for f in MprisWidget.qml IconText.qml TooltipMixin.qml; do
    cp "$qsb/modules/$f" "$tmp/src/modules/$f"
done
sed -e 's/MprisPlaybackState\.Stopped/0/g' \
    -e 's/MprisPlaybackState\.Playing/1/g' \
    -e 's/MprisPlaybackState\.Paused/2/g' \
    -e 's/Mpris\.players\.values/Mpris._players/g' \
    "$qsb/modules/MprisSelect.qml" > "$tmp/src/modules/MprisSelect.qml"
cat > "$tmp/src/modules/qmldir" <<'QMLDIR'
MprisWidget 1.0 MprisWidget.qml
MprisSelect 1.0 MprisSelect.qml
IconText 1.0 IconText.qml
TooltipMixin 1.0 TooltipMixin.qml
QMLDIR

cat > "$tmp/imports/Quickshell/qmldir" <<'QMLDIR'
module Quickshell
singleton Quickshell 1.0 Quickshell.qml
QMLDIR
cat > "$tmp/imports/Quickshell/Quickshell.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property var screens: []
    function env(name) { return "" }
}
QML

cat > "$tmp/imports/Quickshell/Io/qmldir" <<'QMLDIR'
module Quickshell.Io
Process 1.0 Process.qml
StdioCollector 1.0 StdioCollector.qml
SplitParser 1.0 SplitParser.qml
FileView 1.0 FileView.qml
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
cat > "$tmp/imports/Quickshell/Io/SplitParser.qml" <<'QML'
import QtQuick
QtObject {
    signal read(string line)
}
QML
cat > "$tmp/imports/Quickshell/Io/FileView.qml" <<'QML'
import QtQuick
QtObject {
    property string path: ""
    property bool watchChanges: false
    property bool printErrors: true
    property var textData: ""
    signal fileChanged()
    signal loaded()
    signal loadFailed()
    function reload() {}
    function text() { return textData }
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
singleton Perf 1.0 Perf.qml
singleton AudioBars 1.0 AudioBars.qml
QMLDIR
cat > "$tmp/imports/shell/services/Perf.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property bool reduceMotion: false
    property bool pillFrozen: false
    property int pollFactor: 1
}
QML
cat > "$tmp/imports/shell/services/AudioBars.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var activeOwners: []
    property var levels: []
    readonly property int bars: 40
    readonly property real energy: 0.4
    readonly property bool active: activeOwners.length > 0
    function setActive(owner, enabled) {
        var next = root.activeOwners.filter(function(o) { return o !== owner })
        if (enabled) next.push(owner)
        root.activeOwners = next
    }
}
QML

cp "$root/tests/qml/tst_mpris_widget_sampling.qml" "$tmp/src/test/tst_mpris_widget_sampling.qml"

HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" \
    XDG_RUNTIME_DIR="$tmp/runtime" XDG_CACHE_HOME="$tmp/cache" \
    XDG_STATE_HOME="$tmp/state" QT_QPA_PLATFORM=offscreen \
    QML2_IMPORT_PATH="$tmp/imports${QML2_IMPORT_PATH:+:$QML2_IMPORT_PATH}" \
    timeout 60s "$runner" -import "$tmp/imports" \
    -input "$tmp/src/test/tst_mpris_widget_sampling.qml"
