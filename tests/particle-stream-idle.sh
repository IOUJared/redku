#!/usr/bin/env bash
# Runtime Qt 6 QML test for the qsbar ParticleStream mode-7 dormant pacing.
# It stages the real ParticleStream offscreen with mocked Quickshell
# modules and shell.services singletons, a stub theme/layout pair, and a
# stub AudioData (the PipeWire plugin is only loadable inside quickshell);
# no live compositor, session bus or user config is touched.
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

tmp="$(mktemp -d "${TMPDIR:-/tmp}/redku-particle-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/imports/Quickshell/Io" \
    "$tmp/imports/Quickshell/Services/Mpris" \
    "$tmp/imports/Quickshell/Services/UPower" \
    "$tmp/imports/shell/services" \
    "$tmp/imports/Ryoku/Ui/Singletons" \
    "$tmp/src/modules" \
    "$tmp/src/test" \
    "$tmp/home" "$tmp/config" "$tmp/runtime" "$tmp/cache" "$tmp/state"

qsb="$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar"

# Stage the real bodies; the only edits are inlining enum constants the
# mock modules cannot carry (same approach as tests/mpris-widget.sh).
sed -e 's/UPowerDeviceState\.Charging/1/g' \
    -e 's/UPowerDeviceState\.FullyCharged/2/g' \
    "$qsb/modules/ParticleStream.qml" > "$tmp/src/modules/ParticleStream.qml"
sed -e 's/MprisPlaybackState\.Stopped/0/g' \
    -e 's/MprisPlaybackState\.Playing/1/g' \
    -e 's/MprisPlaybackState\.Paused/2/g' \
    -e 's/Mpris\.players\.values/Mpris._players/g' \
    "$qsb/modules/MprisSelect.qml" > "$tmp/src/modules/MprisSelect.qml"
cat > "$tmp/src/modules/AudioData.qml" <<'QML'
import QtQuick
Item {
    property bool muted: false
    property int volume: 0
    function refresh() {}
}
QML
cat > "$tmp/src/modules/qmldir" <<'QMLDIR'
ParticleStream 1.0 ParticleStream.qml
MprisSelect 1.0 MprisSelect.qml
AudioData 1.0 AudioData.qml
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

cat > "$tmp/imports/Quickshell/Services/UPower/qmldir" <<'QMLDIR'
module Quickshell.Services.UPower
singleton UPower 1.0 UPower.qml
QMLDIR
cat > "$tmp/imports/Quickshell/Services/UPower/UPower.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property var displayDevice: null
}
QML

cat > "$tmp/imports/shell/services/qmldir" <<'QMLDIR'
module shell.services
singleton Perf 1.0 Perf.qml
singleton Media 1.0 Media.qml
singleton Wm 1.0 Wm.qml
singleton AudioBars 1.0 AudioBars.qml
QMLDIR
cat > "$tmp/imports/shell/services/Perf.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property bool reduceMotion: false
    property bool ambientMotion: true
    property int pollFactor: 1
    property bool fullRate: false
}
QML
cat > "$tmp/imports/shell/services/Media.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property bool playing: false
}
QML
cat > "$tmp/imports/shell/services/Wm.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property var windows: []
    property var focusedWorkspace: null
    property var focusedWindow: null
    property var workspaces: []
    property string focusedOutput: ""
    function windowsOnWorkspace(name) { return [] }
    function workspaceByName(name) { return null }
}
QML
cat > "$tmp/imports/shell/services/AudioBars.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property bool active: false
    property real energy: 0
    function setActive(owner, enabled) {}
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

cp "$root/tests/qml/tst_particle_stream.qml" "$tmp/src/test/tst_particle_stream.qml"

HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" \
    XDG_RUNTIME_DIR="$tmp/runtime" XDG_CACHE_HOME="$tmp/cache" \
    XDG_STATE_HOME="$tmp/state" QT_QPA_PLATFORM=offscreen \
    QML2_IMPORT_PATH="$tmp/imports${QML2_IMPORT_PATH:+:$QML2_IMPORT_PATH}" \
    timeout 60s "$runner" -import "$tmp/imports" \
    -input "$tmp/src/test/tst_particle_stream.qml"
