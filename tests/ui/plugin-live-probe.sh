#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$here/../.."
work="$(mktemp -d)"
shell_pid=""
cleanup() {
    [ -z "$shell_pid" ] || kill "$shell_pid" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

mkdir -p "$work/bin" "$work/widgets" "$work/shell/quickshell/plugins" \
    "$work/config" "$work/data" "$work/state" "$work/cache"
cp "$repo/ryoku/shell/quickshell/plugins/kit/PluginObjectSlot.qml" "$work/widgets/"
cp "$repo/ryoku/shell/quickshell/plugins/discover.sh" "$work/shell/quickshell/plugins/"
cp "$repo/ryoku/shell/quickshell/plugins/ryoku-plugins-place" "$work/bin/"
cp "$here/plugin-live-probe.qml" "$work/probe.qml"

# a plugin tree as `ryoku plugin add` leaves it: manifest and entry points side
# by side under the installed root. $2 stamps the markers so a reload is visible.
plugin_root="$work/data/ryoku/plugins/fixture"
write_plugin() {
    local version="$1" marker="$2" dir
    for dir in content service shared; do
        mkdir -p "$plugin_root/$dir"
    done
    cat >"$plugin_root/manifest.json" <<EOF
{"id":"fixture","name":"Fixture","version":"$version","entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"},"defaults":{"host":"desktopWidget"}}
EOF
    cat >"$plugin_root/shared/Inner.qml" <<EOF
import QtQuick
QtObject { property string marker: "$marker" }
EOF
    cat >"$plugin_root/service/Main.qml" <<EOF
import QtQuick
import "../shared"
QtObject { property var pluginApi; property string marker: "$marker"
    property Inner inner: Inner {}
    property string nested: inner.marker
}
EOF
    cat >"$plugin_root/content/Widget.qml" <<EOF
import QtQuick
import "../shared"
Item { property var pluginApi; property string density: "full"; property real s: 1; property real widthBudget: 240; property bool active: true; property string marker: "$marker"; property string nested: inner.marker; implicitWidth: 160; implicitHeight: 80
    Inner { id: inner }
}
EOF
}

run_place() {
    HOME="$work" XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" \
    XDG_STATE_HOME="$work/state" PATH="$work/bin:$PATH" \
    "$work/bin/ryoku-plugins-place" "$@"
}
wait_for() {
    local marker="$1"
    for _ in $(seq 1 300); do
        grep -qE "$marker" "$work/log" 2>/dev/null && return 0
        sleep 0.025
    done
    return 1
}

write_plugin 1.0.0 v1
run_place fixture enabled true
run_place fixture settings '{"label":"mine"}'

RYOKU_SHELL_DIR="$work/shell" \
HOME="$work" XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" \
XDG_STATE_HOME="$work/state" XDG_CACHE_HOME="$work/cache" \
QML_IMPORT_PATH="$repo/ryoku/shell/quickshell:${QML_IMPORT_PATH:-$work/.local/lib/qt6/qml}" \
QT_QPA_PLATFORM=offscreen timeout 30 qs -p "$work/probe.qml" >"$work/log" 2>&1 &
shell_pid=$!
original_pid=$shell_pid
wait_for 'PLUGIN-LIVE-MARKER:v1/v1:v1/v1' || { cat "$work/log"; exit 1; }

# an update replaces the tree in place; a placement write is what tells the
# shell to re-read it, the same way the installer's own write does.
write_plugin 2.0.0 v2
run_place fixture settings '{"label":"mine","round":2}'
kill -0 "$original_pid"
# the versioned entry URL is what re-compiles the plugin's own QML; a nested
# file keeps its unversioned URL, so it is asserted to still resolve, not to be
# fresh, which is the same cache the shell itself hits on an in-place update.
wait_for 'PLUGIN-LIVE-MARKER:v2/v2:v[12]/v[12]' || { cat "$work/log"; exit 1; }

rm -rf "$plugin_root"
run_place fixture forget
kill -0 "$original_pid"
wait_for 'PLUGIN-LIVE-REMOVED' || { cat "$work/log"; exit 1; }
kill "$shell_pid" 2>/dev/null || true
wait "$shell_pid" 2>/dev/null || true
shell_pid=""

jq -e '.fixture == null' "$work/config/ryoku/plugins.json" >/dev/null
grep -Eq ' ERROR|TypeError|ReferenceError' "$work/log" && { cat "$work/log"; exit 1; }
echo "plugin-live-probe: real v1 -> v2 reload -> remove in shell pid $original_pid"
