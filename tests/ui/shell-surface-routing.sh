#!/usr/bin/env bash
# The shell must route every keybind surface to exactly one owner: the GPUI
# shell-ui when the daemon sets the matching REDKU_SHELL_UI_* env, else the
# in-process QML surface (and the Hub for the power rollback). The clipboard
# case regressed to toggling a stood-down QML surface because styleOwns()
# ignored styleOwnsClipboard; Super+V did nothing while shell-ui ran.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/services" "$work/config/redku" "$work/runtime" "$work/home" \
         "$work/imports/Redku" "$work/imports/Ryoku/Ui"
cp "$repo/ryoku/shell/quickshell/shell/services/Config.qml" "$work/services/Config.qml"
printf 'singleton Config 1.0 Config.qml\n' >"$work/services/qmldir"
cp "$here/shell-surface-routing-probe.qml" "$work/shell.qml"
ln -s "$repo/ryoku/shell/framebars" "$work/imports/Redku/FrameBars"
ln -s "$repo/ryoku/ui/Singletons" "$work/imports/Ryoku/Ui/Singletons"

run_probe() { # <extra env args...>
    env -u REDKU_SHELL_UI_LAUNCHER -u REDKU_SHELL_UI_POWER \
        -u REDKU_SHELL_UI_CLIPBOARD -u REDKU_SHELL_UI_OSD \
        -u REDKU_SHELL_UI_CONFIRM -u REDKU_SHELL_UI_NOTIFICATIONS \
        XDG_CONFIG_HOME="$work/config" XDG_RUNTIME_DIR="$work/runtime" \
        HOME="$work/home" QT_QPA_PLATFORM=offscreen \
        QML_IMPORT_PATH="$work/imports:$HOME/.local/lib/qt6/qml:/usr/lib/qt6/qml" \
        QML2_IMPORT_PATH="$work/imports:$HOME/.local/lib/qt6/qml:/usr/lib/qt6/qml" \
        "$@" timeout 20 qs -p "$work/shell.qml" 2>&1 || true
}

owned="$(run_probe REDKU_SHELL_UI_LAUNCHER=1 REDKU_SHELL_UI_POWER=1 REDKU_SHELL_UI_CLIPBOARD=1)"
if ! grep -qF 'ROUTING|true|true|true|forward|forward|forward|toggle|toggle|toggle|' <<<"$owned"; then
    echo "shell-surface-routing: shell-ui ownership misrouted:" >&2
    sed -n '1,80p' <<<"$owned" >&2
    exit 1
fi

fallback="$(run_probe)"
if ! grep -qF 'ROUTING|false|false|false|toggle|quicksettings|toggle|toggle|toggle|toggle|' <<<"$fallback"; then
    echo "shell-surface-routing: QML fallback misrouted:" >&2
    sed -n '1,80p' <<<"$fallback" >&2
    exit 1
fi
# Both real shell entry points (the shortcut bus and the daemon IPC handler)
# must go through the single Config.surfaceRoute decision. This is a source
# check because loading the full shell needs a live Quickshell session.
shell="$repo/ryoku/shell/quickshell/shell/shell.qml"
if [[ $(grep -c 'Config.surfaceRoute(id)' "$shell") -lt 2 ]]; then
    echo "shell-surface-routing: shell.qml does not route both entry points via Config.surfaceRoute" >&2
    exit 1
fi
if ! grep -qF 'Spawn.run(["redku-shell", id])' "$shell"; then
    echo "shell-surface-routing: shell.qml does not forward owned surfaces to redku-shell" >&2
    exit 1
fi
if ! grep -q 'case "clipboard": return styleOwnsClipboard' "$repo/ryoku/shell/quickshell/shell/services/Config.qml"; then
    echo "shell-surface-routing: Config.qml styleOwns does not map clipboard ownership" >&2
    exit 1
fi
if grep -q 'ipc_call_n("shell", "picker", "wallpaper"' "$repo/rust/shell/src/dispatch.rs"; then
    echo "shell-surface-routing: wallpaper no-arg still uses blocking qs ipc" >&2
    exit 1
fi
if ! grep -qF 'publish_shell_surface(daemon, "picker:wallpaper")' "$repo/rust/shell/src/dispatch.rs"; then
    echo "shell-surface-routing: wallpaper no-arg does not publish on shell-surface" >&2
    exit 1
fi
if ! grep -qF 'id.startsWith("picker:")' "$repo/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/VariantRoot.qml"; then
    echo "shell-surface-routing: qsbar does not route picker: surface requests" >&2
    exit 1
fi
echo "shell-surface-routing: owned surfaces forward to shell-ui, unowned stay in QML"
