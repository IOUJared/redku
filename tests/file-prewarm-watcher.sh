#!/usr/bin/env bash
# The file-manager prewarm watcher is now `redku-host app-prewarm files`
# (Rust, rust/host/src/prewarm.rs). This gate checks the wiring: the login
# autostart uses the inline workspace rule with the Rust verb, the old
# bash/jq watcher is gone, and the Rust state-machine/integration tests cover
# the parked window, localized loading, early-navigation and timeout cases.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/.." && pwd)"
autostart="$repo/ryoku/hyprland/modules/autostart.lua"
rules="$repo/ryoku/hyprland/modules/window_rules.lua"

if [[ -e "$repo/ryoku/hyprland/scripts/redku-file-prewarm" ]]; then
    echo "file-prewarm-watcher: legacy bash/jq watcher still present" >&2
    exit 1
fi
if ! grep -q 'hl.dispatch(hl.dsp.exec_cmd("\[workspace special:redku-file-warmup silent\] redku-host app-prewarm files"))' "$autostart"; then
    echo "file-prewarm-watcher: autostart is not wired to the Rust prewarm" >&2
    exit 1
fi
if grep -q 'redku-file-warmup' "$rules"; then
    echo "file-prewarm-watcher: a static window rule must not park Nautilus windows" >&2
    exit 1
fi
if ! grep -q 'pub const WARM_WORKSPACE: &str = "special:redku-file-warmup";' "$repo/rust/host/src/prewarm.rs"; then
    echo "file-prewarm-watcher: Rust watcher workspace constant missing" >&2
    exit 1
fi
if ! grep -q 'fn early_super_e_on_pid_matched_normal_window_is_never_parked' "$repo/rust/host/src/prewarm.rs" ||
    ! grep -q 'fn watcher_ignores_localized_loading_on_parked_window' "$repo/rust/host/src/prewarm.rs"; then
    echo "file-prewarm-watcher: regression tests missing from prewarm.rs" >&2
    exit 1
fi
echo "file-prewarm-watcher: ok (Rust app-prewarm wired, legacy watcher removed)"
