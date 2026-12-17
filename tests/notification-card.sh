#!/usr/bin/env bash
# Runtime Qt 6 QML tests for the notification card, the popup surface, and the
# in-shell tray menu. They run offscreen with mocked shell.services singletons
# and temp HOME/XDG dirs; no live compositor or user config is touched.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
runner="${QMLTESTRUNNER:-/usr/lib/qt6/bin/qmltestrunner}"
if [[ ! -x "$runner" ]]; then
    runner="$(command -v qmltestrunner || true)"
fi
if [[ -z "$runner" || ! -x "$runner" ]]; then
    echo "::error::Qt 6 qmltestrunner not found" >&2
    exit 1
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/imports/Quickshell" \
    "$tmp/imports/shell/services" \
    "$tmp/imports/Ryoku/Ui/Singletons" \
    "$tmp/ryoku/shell/quickshell/shell/modules/notifications" \
    "$tmp/ryoku/shell/quickshell/shell/modules/bar" \
    "$tmp/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/panels" \
    "$tmp/ryoku/shell/quickshell/shell/modules/test" \
    "$tmp/ryoku/shell/quickshell/shell/services" \
    "$tmp/imports/notifmocks" \
    "$tmp/runtime" "$tmp/home" "$tmp/config"
ln -s "$root/ryoku/shell/quickshell/shell/components" \
    "$tmp/ryoku/shell/quickshell/shell/components"
ln -s "$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/modules" \
    "$tmp/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/modules"

# The distro Quickshell QML plugin is only loadable inside the quickshell
# binary, not plain qmltestrunner. Stage the real card, popup and tray-menu
# files; the only edits are stripping layer-shell attached-property lines and
# replacing layer-shell anchor booleans with a plain Item stub, plus giving the
# framebar tray menu's attached QsWindow lookup a test-double property. Every
# behaviour under test (wrapping, clamp/expand, scroll cap, aboutToShow, menu
# rows, state labels) runs against the real QML bodies.
cp "$root/ryoku/shell/quickshell/shell/modules/notifications/NotificationCard.qml" \
    "$tmp/ryoku/shell/quickshell/shell/modules/notifications/NotificationCard.qml"
sed -e '/^import Quickshell\.Wayland$/d' \
    -e '/^[[:space:]]*WlrLayershell\./d' \
    -e 's/ExclusionMode\.Normal/0/' \
    -e '/^[[:space:]]*margins\./d' \
    -e '/^    anchors\./d' \
    "$root/ryoku/shell/quickshell/shell/modules/notifications/NotificationPopups.qml" \
    > "$tmp/ryoku/shell/quickshell/shell/modules/notifications/NotificationPopups.qml"
sed -e '/^import Quickshell\.Wayland$/d' \
    -e '/^[[:space:]]*WlrLayershell\./d' \
    -e 's/ExclusionMode\.Ignore/0/' \
    -e 's/anchors { top: true; bottom: true; left: true; right: true }/anchors.fill: parent/' \
    -e 's/root\.QsWindow/root.testQsWindow/g' \
    -e '/^    property bool open: false$/a\    property var testQsWindow: null' \
    "$root/ryoku/shell/quickshell/shell/modules/bar/TrayMenu.qml" \
    > "$tmp/ryoku/shell/quickshell/shell/modules/bar/TrayMenu.qml"
sed -e '/^import Quickshell\.Wayland$/d' \
    -e '/^[[:space:]]*WlrLayershell\./d' \
    -e 's/ExclusionMode\.Ignore/0/' \
    -e 's/anchors { top: true; bottom: true; left: true; right: true }/anchors.fill: parent/' \
    "$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/panels/TrayMenu.qml" \
    > "$tmp/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/panels/TrayMenu.qml"
# Stage NotifHistory for the fallback-store unit tests with the Quickshell
# plugin types replaced by small mocks (FileView -> in-memory MockFs,
# Socket/SplitParser no-ops, MockEnv supplies XDG dirs).
{
    echo 'import notifmocks'
    echo 'import shell.services'
    sed -e '/^pragma Singleton$/d' \
        -e '/^import Quickshell$/d' \
        -e '/^import Quickshell\.Io$/d' \
        -e 's/^Singleton {/Item {/' \
        -e 's/Quickshell\.env(/MockEnv.env(/g' \
        "$root/ryoku/shell/quickshell/shell/services/NotifHistory.qml"
} > "$tmp/ryoku/shell/quickshell/shell/services/NotifHistory.qml"
cp "$root/tests/qml/tst_notif_history.qml" \
    "$tmp/ryoku/shell/quickshell/shell/services/tst_notif_history.qml"

cp "$root/tests/qml/tst_notification_card.qml" \
    "$tmp/ryoku/shell/quickshell/shell/modules/test/tst_notification_card.qml"
cp "$root/tests/qml/tst_notification_popups.qml" \
    "$tmp/ryoku/shell/quickshell/shell/modules/test/tst_notification_popups.qml"
cp "$root/tests/qml/tst_tray_menu.qml" \
    "$tmp/ryoku/shell/quickshell/shell/modules/test/tst_tray_menu.qml"
cp "$root/tests/qml/tst_qsbar_tray_menu.qml" \
    "$tmp/ryoku/shell/quickshell/shell/modules/test/tst_qsbar_tray_menu.qml"
# Stage the real qsbar tray NotificationPanel for the action-button layering
# test; only the Quickshell layer-shell attached properties are stripped.
sed -e '/^import Quickshell\.Wayland$/d' \
    -e '/^import Quickshell\.Io$/d' \
    -e '/^import Quickshell\.Services\.Notifications$/d' \
    -e '/^[[:space:]]*WlrLayershell\./d' \
    -e 's/ExclusionMode\.Ignore/0/' \
    -e 's/WlrKeyboardFocus\.Exclusive/0/' \
    -e 's/WlrKeyboardFocus\.None/0/' \
    -e 's/anchors { top: true; bottom: true; left: true; right: true }/anchors.fill: parent/' \
    "$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/panels/NotificationPanel.qml" \
    > "$tmp/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/panels/NotificationPanel.qml"
cp "$root/tests/qml/tst_notification_panel.qml" \
    "$tmp/ryoku/shell/quickshell/shell/modules/test/tst_notification_panel.qml"

cat > "$tmp/imports/Quickshell/qmldir" <<'QMLDIR'
module Quickshell
PanelWindow 1.0 PanelWindow.qml
QMLDIR

cat > "$tmp/imports/Quickshell/PanelWindow.qml" <<'QML'
import QtQuick
Item {
    id: panel
    property var screen: null
    property color color: "transparent"
    property int exclusionMode: 0
    property int exclusiveZone: 0
    width: implicitWidth
    height: implicitHeight
}
QML

cat > "$tmp/imports/Ryoku/Ui/Singletons/qmldir" <<'QMLDIR'
module Ryoku.Ui.Singletons
singleton Tokens Tokens.qml
QMLDIR

cat > "$tmp/imports/Ryoku/Ui/Singletons/Tokens.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    function uiScaleFor(name) { return 1 }
    readonly property int durFastSpatial: 60
    readonly property var curveDefaultSpatial: [0.38, 1.21, 0.22, 1, 1, 1]
    readonly property var curveDefaultEffects: [0.34, 0.8, 0.34, 1, 1, 1]
}
QML

cat > "$tmp/imports/shell/services/qmldir" <<'QMLDIR'
module shell.services
singleton Theme Theme.qml
singleton Config Config.qml
singleton Icons Icons.qml
singleton Notifs Notifs.qml
singleton Motion Motion.qml
singleton Tray Tray.qml
singleton I18n I18n.qml
QMLDIR

cat > "$tmp/imports/shell/services/Theme.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property color surface: "#20242e"
    property color onSurface
    property color onSurfaceVariant
    property color outline: "#3a4152"
    property color outlineVariant: "#2f3544"
    property color primary: "#7aa2f7"
    property color onPrimary
    property color vermLit: "#8fb3ff"
    property real paddingMd: 12
    property real paddingSm: 6
    property real paddingLg: 14
    property real borderWidth: 1
    property real radiusWidget: 8
    property real radiusWindow: 10
    property real windowOpacity: 1
    property string fontPrimary: "sans-serif"
    property real fontSm: 13
    property real fontMd: 15
    property real iconSm: 16
    property real iconLg: 28
    Component.onCompleted: {
        root.onSurface = "#e6e9f0"
        root.onSurfaceVariant = "#a0a8b8"
        root.onPrimary = "#10131a"
    }
}
QML

cat > "$tmp/imports/shell/services/Config.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    readonly property var notifications: ({
        show_images: false,
        notification_position: "Right",
        popup_window_margins: 0
    })
    readonly property bool styleOwnsBanners: false
    property bool styleOwnsNotifications: false
}
QML

cat > "$tmp/imports/shell/services/Icons.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    function path(name, themed) { return "" }
}
QML

cat > "$tmp/imports/shell/services/Notifs.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var popups: []
    property var arrivalMs: ({})
    signal notificationRecorded(var notification)
    function timeLabel(n) { return "now" }
    function dismiss(n) {}
    function clearAll() {}
    function popupTtl(entry) { return -1 }
}
QML

cat > "$tmp/imports/shell/services/Motion.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property int rowReveal: 120
    property var rowRevealCurve: Easing.OutCubic
    property int rowFade: 100
    property int chevronRotate: 120
    property var easeType: Easing.OutCubic
    property var easeCurve: [0.2, 0.0, 0.0, 1.0]
    property int fast: 120
    property var easeStandard: Easing.OutCubic
    property int notifIn: 220
    property var notifInCurve: [0.2, 0.0, 0.0, 1.0]
    property int notifOut: 180
    property int notifHide: 260
    property bool reduce: false
}
QML

cat > "$tmp/imports/shell/services/Tray.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var items: []
    property var aboutToShowCalls: []
    property var menuEventCalls: []
    property var activateCalls: []
    property var contextMenuCalls: []
    function reset() {
        root.aboutToShowCalls = []
        root.menuEventCalls = []
        root.activateCalls = []
        root.contextMenuCalls = []
    }
    function activate(service, x, y) { root.activateCalls.push([service, x, y]) }
    function contextMenu(service, x, y) { root.contextMenuCalls.push([service, x, y]) }
    function scroll(service, delta, orientation) {}
    function aboutToShow(service) { root.aboutToShowCalls.push(service) }
    function menuEvent(service, id) { root.menuEventCalls.push([service, id]) }
}
QML

cat > "$tmp/imports/shell/services/I18n.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    function tr(s) { return s === undefined || s === null ? "" : String(s) }
}
QML

cat > "$tmp/imports/notifmocks/qmldir" <<'QMLDIR'
module notifmocks
singleton MockFs 1.0 MockFs.qml
singleton MockEnv 1.0 MockEnv.qml
singleton MockProc 1.0 MockProc.qml
FileView 1.0 FileView.qml
Socket 1.0 Socket.qml
SplitParser 1.0 SplitParser.qml
Process 1.0 Process.qml
QMLDIR

cat > "$tmp/imports/notifmocks/MockFs.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var files: ({})
    property int writes: 0
    function read(path) { return root.files[String(path)] || "" }
    function write(path, text) {
        var next = Object.assign({}, root.files);
        next[String(path)] = String(text);
        root.files = next;
        root.writes = root.writes + 1;
    }
    function reset() { root.files = ({}); root.writes = 0 }
}
QML

cat > "$tmp/imports/notifmocks/MockEnv.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var values: ({
        HOME: "/tmp/redku-notif-test-home",
        XDG_CACHE_HOME: "/tmp/redku-notif-test-cache",
        XDG_RUNTIME_DIR: "/tmp/redku-notif-test-run"
    })
    function env(name) { return root.values[String(name)] || "" }
    function reset() {
        root.values = ({
            HOME: "/tmp/redku-notif-test-home",
            XDG_CACHE_HOME: "/tmp/redku-notif-test-cache",
            XDG_RUNTIME_DIR: "/tmp/redku-notif-test-run"
        })
    }
}
QML

cat > "$tmp/imports/notifmocks/MockProc.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var commands: []
    function record(cmd) {
        var copy = [];
        for (var i = 0; i < cmd.length; i++)
            copy.push(String(cmd[i]));
        root.commands = root.commands.concat([copy]);
    }
    function reset() { root.commands = [] }
    function joined() {
        var out = [];
        for (var i = 0; i < root.commands.length; i++)
            out.push(root.commands[i].join(" "));
        return out.join("\n");
    }
}
QML

cat > "$tmp/imports/notifmocks/Process.qml" <<'QML'
import QtQuick
QtObject {
    id: proc
    property var command: []
    property bool running: false
    signal exited(int exitCode, int exitStatus)
    onRunningChanged: {
        if (proc.running) {
            MockProc.record(proc.command);
            proc.running = false;
            proc.exited(0, 0);
        }
    }
}
QML

cat > "$tmp/imports/notifmocks/FileView.qml" <<'QML'
import QtQuick
QtObject {
    id: view
    property string path: ""
    property bool blockLoading: true
    property bool atomicWrites: false
    property bool watchChanges: false
    property bool printErrors: false
    signal saved()
    function text() { return MockFs.read(view.path) }
    function setText(value) {
        MockFs.write(view.path, value);
        view.saved();
    }
    function reload() {}
}
QML

cat > "$tmp/imports/notifmocks/SplitParser.qml" <<'QML'
import QtQuick
QtObject {
    id: parser
    signal read(string line)
    function received(line) { parser.read(line) }
}
QML

cat > "$tmp/imports/notifmocks/Socket.qml" <<'QML'
import QtQuick
QtObject {
    id: sock
    property string path: ""
    property string queued: ""
    property bool connected: false
    property var parser: null
    property var writes: []
    signal connectionStateChanged()
    onConnectedChanged: sock.connectionStateChanged()
    function write(text) { sock.writes.push(String(text)) }
    function flush() {}
    function flushQueued() {}
    function feed(line) { if (sock.parser) sock.parser.received(line) }
}
QML

# Second mock import tree for the panel action test: same shell mocks plus a
# controllable NotifHistory singleton and Perf.msaa used by the panel surface.
cp -a "$tmp/imports" "$tmp/panel-imports"
cat > "$tmp/panel-imports/shell/services/NotifHistory.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    id: root
    property var items: []
    property var openCalls: []
    function reset() { root.items = []; root.openCalls = [] }
    function timeLabel(e) { return "12:00" }
    function dismiss(e) {}
    function clearAll() {}
    function open(e) { root.openCalls.push(e.id) }
}
QML
cat > "$tmp/panel-imports/shell/services/Perf.qml" <<'QML'
pragma Singleton
import QtQuick
QtObject {
    property int msaa: 0
}
QML
cat > "$tmp/panel-imports/shell/services/qmldir" <<'QMLDIR'
module shell.services
singleton Theme Theme.qml
singleton Config Config.qml
singleton Icons Icons.qml
singleton Notifs Notifs.qml
singleton Motion Motion.qml
singleton Tray Tray.qml
singleton I18n I18n.qml
singleton NotifHistory NotifHistory.qml
singleton Perf Perf.qml
QMLDIR

status=0
for test in tst_notification_card.qml tst_notification_popups.qml tst_tray_menu.qml tst_qsbar_tray_menu.qml; do
    if ! HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" XDG_RUNTIME_DIR="$tmp/runtime" \
        QT_QPA_PLATFORM=offscreen QML_XHR_ALLOW_FILE_READ=1 \
        timeout 40s "$runner" -import "$tmp/imports" \
        -input "$tmp/ryoku/shell/quickshell/shell/modules/test/$test"
    then
        status=1
    fi
done
if ! HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" XDG_RUNTIME_DIR="$tmp/runtime" \
    QT_QPA_PLATFORM=offscreen QML_XHR_ALLOW_FILE_READ=1 \
    timeout 40s "$runner" -import "$tmp/imports" \
    -input "$tmp/ryoku/shell/quickshell/shell/services/tst_notif_history.qml"
then
    status=1
fi
if ! HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" XDG_RUNTIME_DIR="$tmp/runtime" \
    QT_QPA_PLATFORM=offscreen QML_XHR_ALLOW_FILE_READ=1 \
    timeout 40s "$runner" -import "$tmp/panel-imports" \
    -input "$tmp/ryoku/shell/quickshell/shell/modules/test/tst_notification_panel.qml"
then
    status=1
fi

# Run the exact fallback shell snippets embedded in NotifHistory.qml against
# real temp files, so the copy/permission guards are verified by execution and
# not only by static assertions in the mocked QML Process.
extract_script() {
    python3 - "$1" "$2" <<'PY'
import re, sys
src = open(sys.argv[1], encoding="utf-8").read()
kind = sys.argv[2]
if kind == "copy":
    m = re.search(r'var script = ((?:"(?:\\.|[^"\\])*"\s*(?:\+\s*)?)+);', src)
else:
    section = src[src.index("id: mkdirProc"):]
    m = re.search(r'"sh", "-c",\s*((?:"(?:\\.|[^"\\])*"\s*(?:\+\s*)?)+),', section)
if not m:
    sys.exit(1)
parts = re.findall(r'"((?:\\.|[^"\\])*)"', m.group(1))
print("".join(p.replace('\\"', '"').replace('\\\\', '\\') for p in parts))
PY
}
guard_tmp="$tmp/guard"
mkdir -p "$guard_tmp"
copy_script="$(extract_script "$root/ryoku/shell/quickshell/shell/services/NotifHistory.qml" copy)"
mkdir_script="$(extract_script "$root/ryoku/shell/quickshell/shell/services/NotifHistory.qml" mkdir)"
if [[ -z "$copy_script" || -z "$mkdir_script" ]]; then
    echo "::error::failed to extract NotifHistory shell guards" >&2
    status=1
else
    src="$guard_tmp/source file.png"
    printf 'guard-payload' > "$src"
    outdir="$guard_tmp/images"
    target="$outdir/notif-1.png"
    if sh -c "$copy_script" sh "$outdir" "$target" "$src" \
        && cmp -s "$src" "$target" \
        && [[ "$(stat -c %a "$outdir")" == "700" ]] \
        && [[ "$(stat -c %a "$target")" == "600" ]] \
        && [[ ! -e "$target.part" ]]
    then
        :
    else
        echo "::error::fallback image copy guard failed the real-file test" >&2
        status=1
    fi

    big="$guard_tmp/big.png"
    truncate -s 33554433 "$big"
    old="$outdir/notif-2.png"
    printf 'OLD' > "$old"
    if sh -c "$copy_script" sh "$outdir" "$old" "$big" \
        || [[ "$(cat "$old")" != "OLD" ]] || [[ -e "$old.part" ]]
    then
        echo "::error::oversized image was copied or clobbered the target" >&2
        status=1
    fi

    fifo="$guard_tmp/fifo.png"
    mkfifo "$fifo"
    if timeout 5s sh -c "$copy_script" sh "$outdir" "$outdir/notif-3.png" "$fifo" \
        || [[ -e "$outdir/notif-3.png" ]]
    then
        echo "::error::FIFO image source was not rejected promptly" >&2
        status=1
    fi

    if sh -c "$copy_script" sh "$outdir" "$old" "$guard_tmp/missing.png" \
        || [[ "$(cat "$old")" != "OLD" ]]
    then
        echo "::error::missing image source clobbered the target" >&2
        status=1
    fi

    perm_dir="$guard_tmp/perm dir"
    perm_file="$perm_dir/history.json"
    mkdir -p "$perm_dir"
    chmod 755 "$perm_dir"
    printf '{}' > "$perm_file"
    chmod 644 "$perm_file"
    if sh -c "$mkdir_script" sh "$perm_dir" "$perm_file" \
        && [[ "$(stat -c %a "$perm_dir")" == "700" ]] \
        && [[ "$(stat -c %a "$perm_file")" == "600" ]]
    then
        echo "fallback shell guards executed against real files"
    else
        echo "::error::fallback cache permission guard failed the real-file test" >&2
        status=1
    fi
fi
exit "$status"
