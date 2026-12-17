#!/usr/bin/env bash
# The shipped surface binds must not depend on Quickshell registering a
# compositor GlobalShortcut after startup: before that exists, Hyprland drops
# the press. They exec the daemon client, which retries the socket while the
# daemon is starting and whose topics hold a press for shell-ui.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
binds="$repo/ryoku/hyprland/modules/binds.lua"
autostart="$repo/ryoku/hyprland/modules/autostart.lua"
rules="$repo/ryoku/hyprland/modules/window_rules.lua"

if grep -v '^[[:space:]]*--' "$binds" | grep -q 'hl\.dsp\.global("redku:'; then
    echo "shell-keybind-direct: binds.lua still uses a QML-registered global shortcut" >&2
    exit 1
fi
for verb in launcher power clipboard overview; do
    if ! grep -q "hl\\.dsp\\.exec_cmd(\"redku-shell $verb\")" "$binds"; then
        echo "shell-keybind-direct: no direct daemon bind for $verb" >&2
        exit 1
    fi
done
if grep -q 'redku-host app-warm' "$autostart" ||
    ! grep -q 'redku-host app-prewarm files' "$autostart" ||
    ! grep -q 'workspace special:redku-file-warmup silent' "$autostart"; then
    echo "shell-keybind-direct: autostart does not use the Rust parked-window prewarm" >&2
    exit 1
fi
if [[ -e "$repo/ryoku/hyprland/scripts/redku-file-prewarm" ]]; then
    echo "shell-keybind-direct: bash/jq prewarm watcher must stay deleted" >&2
    exit 1
fi
if grep -q 'redku-file-warmup' "$rules"; then
    echo "shell-keybind-direct: a static window rule must not park Nautilus windows" >&2
    exit 1
fi
echo "shell-keybind-direct: shipped binds exec the daemon client; prewarm uses no static rule"
