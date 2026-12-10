#!/usr/bin/env bash
# fixture test for redku-cmd-game-mode (the one-click competitive toggle). stubs
# the shell control plane and privileged helpers, points state + sysfs scan at a
# tmp dir, so the real compositor, wifi radio and power profile are never
# touched. verifies:
#   - toggle lifecycle
#   - compositor overrides and exact reversion
#   - the power profile flips to performance and the PRIOR one comes back, not a
#     guessed default
#   - the privileged system tune is applied on start and restored on stop
#   - wifi power-save delegated to the privileged redku-wifi-powersave via
#     pkexec (off on start, on on stop)
#   - refuses on battery, before touching anything
#   - clean no-op when there's no wifi device or a helper is missing
#
# helpers are addressed through their env seams (REDKU_*_BIN) rather than by
# removing a stub from PATH. a bare PATH removal cannot express "absent": on a
# deployed machine `command -v` still finds the real helper in /usr/bin, so the
# absent-helper case silently tested nothing and failed for weeks.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
gm="$here/../ryoku/shell/scripts/redku-cmd-game-mode"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

bin="$tmp/bin"; mkdir -p "$bin"
calls="$tmp/calls.log"

logger() {  # name -> stub that records its argv and exits 0
  cat >"$bin/$1" <<EOF
#!/usr/bin/env bash
echo "$1 \$*" >>"$calls"
exit 0
EOF
}
logger pkexec
logger redku-wifi-powersave
logger redku-game-tune

printf '#!/usr/bin/env bash\necho "notify-send $*" >> "%s"\nexit 0\n' "$calls" >"$bin/notify-send"

# redku-shell stub with a real backing value. It exposes the same state and set
# calls as the daemon, so a wrong restore is visible rather than merely logged.
profile="$tmp/profile"; echo balanced >"$profile"
cat >"$bin/redku-shell" <<EOF
#!/usr/bin/env bash
echo "redku-shell \$*" >>"$calls"
case "\${1:-}:\${2:-}" in
  powerprofiles:state)
    jq -cn --arg active "\$(cat "$profile")" \
      '{active_profile:\$active,profiles:["power-saver","balanced","performance"]}'
    ;;
  powerprofiles:set)
    printf '%s\n' "\${3:-}" >"$profile"
    ;;
  *) exit 1 ;;
esac
EOF

# redku-idle owns the AC/battery question; exit 1 = on AC (permissive default).
ac="$tmp/on_ac"; : >"$ac"
cat >"$bin/redku-idle" <<EOF
#!/usr/bin/env bash
echo "redku-idle \$*" >>"$calls"
[[ -f "$ac" ]] && exit 1
exit 0
EOF

# A stubbed redku CLI reports compositor capabilities and models the observable
# decoration override. A caps line without live evaluation stands in for a
# compositor that must be left untouched.
deco="$tmp/decorations"
mk_ryoku() {  # path caps -> a redku stub whose `wm status` prints caps
  cat >"$1" <<EOF
#!/usr/bin/env bash
case "\$*" in
  "wm status") echo "Capabilities: $2" ;;
  "wm act decoration.gameMode on") touch "$deco" ;;
  "wm act decoration.gameMode off") rm -f "$deco" ;;
esac
EOF
  chmod +x "$1"
}
mk_ryoku "$bin/redku" "animations, configReload, cursorSet, liveConfigEval, windowRules"
chmod +x "$bin"/*

# fake sysfs with one wifi device (overridable per-test).
net="$tmp/net"; mkdir -p "$net/wlan0/wireless" "$net/eth0"
nonet="$tmp/nonet"; mkdir -p "$nonet/eth0"

export PATH="$bin:$PATH"
export REDKU_STATE_PATH="$tmp/state"
export REDKU_GAMEMODE_STATE_FILE="$tmp/state/game-mode.enabled"
export REDKU_GAMEMODE_PROFILE_FILE="$tmp/state/game-mode.profile"
export REDKU_NET_SYSFS="$net"
export REDKU_WIFI_POWERSAVE_BIN="$bin/redku-wifi-powersave"
export REDKU_GAME_TUNE_BIN="$bin/redku-game-tune"
export REDKU_IDLE_BIN="$bin/redku-idle"
export REDKU_SHELL_BIN="$bin/redku-shell"
export REDKU_BIN="$bin/redku"
state="$REDKU_GAMEMODE_STATE_FILE"

fail() { echo "FAIL: $1" >&2; exit 1; }
on() { [[ -f $state ]]; }

"$gm" status && fail "status reported on before any start"

# --- start: compositor override + profile + tune + wifi off -----------------
: >"$calls"
"$gm" start
on || fail "start did not persist the request"
[[ -e $deco ]] || fail "start did not apply the compositor override"
grep -qF 'redku-game-tune apply' "$calls" || fail "system tune not applied"
grep -qE 'pkexec .*redku-wifi-powersave off' "$calls" || fail "WiFi helper not asked to disable power-save"
[[ "$(cat "$profile")" == performance ]] || fail "profile did not actually reach performance"
"$gm" status || fail "status reported off while on"

# --- stop: reload + tune restored + the PRIOR profile back -----------------
: >"$calls"
"$gm" stop
on && fail "stop did not clear the request"
[[ ! -e $deco ]] || fail "stop did not restore the compositor"
grep -qF 'redku-game-tune restore' "$calls" || fail "system tune not restored"
grep -qE 'pkexec .*redku-wifi-powersave on' "$calls" || fail "WiFi helper not asked to restore power-save"
[[ "$(cat "$profile")" == balanced ]] ||
  fail "restored the wrong profile (want the prior 'balanced', got '$(cat "$profile")')"
"$gm" status && fail "status reported on after stop"

# --- the prior profile is whatever was there, not a hardcoded default ------
echo power-saver >"$profile"
"$gm" start
[[ "$(cat "$profile")" == performance ]] || fail "second start did not reach performance"
"$gm" stop
[[ "$(cat "$profile")" == power-saver ]] ||
  fail "did not restore a non-default prior profile (got '$(cat "$profile")')"

# --- toggle flips both ways ------------------------------------------------
"$gm" toggle; on || fail "toggle did not turn on"
"$gm" toggle; on && fail "toggle did not turn off"

# --- on battery: refuses, and touches nothing ------------------------------
rm -f "$ac"                      # redku-idle now reports discharging
echo balanced >"$profile"
: >"$calls"
"$gm" start && fail "start succeeded on battery"
on && fail "a refused start still persisted the request"
[[ ! -e $deco ]] || fail "a refused start changed the compositor"
grep -qF 'redku-game-tune' "$calls" && fail "applied the privileged tune on battery"
[[ "$(cat "$profile")" == balanced ]] || fail "changed the power profile on battery"
: >"$ac"                         # back on AC

# --- no redku-idle at all: treated as AC, matching the house default -------
: >"$calls"
REDKU_IDLE_BIN="$tmp/nope" "$gm" start
on || fail "refused to start when the AC/battery helper is absent"
REDKU_IDLE_BIN="$tmp/nope" "$gm" stop

# --- no wifi device: compositor still applies, wifi is a clean no-op -------
: >"$calls"
REDKU_NET_SYSFS="$nonet" "$gm" start
on || fail "start failed on a no-WiFi host"
[[ -e $deco ]] || fail "compositor did not apply on a no-WiFi host"
grep -qF 'redku-wifi-powersave' "$calls" && fail "touched WiFi on a host with no WiFi device"
REDKU_NET_SYSFS="$nonet" "$gm" stop

# --- helpers absent: the rest still applies --------------------------------
: >"$calls"
REDKU_WIFI_POWERSAVE_BIN="$tmp/nope" REDKU_GAME_TUNE_BIN="$tmp/nope" "$gm" start
[[ -e $deco ]] || fail "compositor did not apply when helpers were absent"
grep -qF 'redku-wifi-powersave' "$calls" && fail "tried to call an absent WiFi helper"
grep -qF 'redku-game-tune' "$calls" && fail "tried to call an absent tune helper"
REDKU_WIFI_POWERSAVE_BIN="$tmp/nope" REDKU_GAME_TUNE_BIN="$tmp/nope" "$gm" stop

# --- a compositor with no live config eval: power still boosts, the desktop is
#     left untouched (no eval on start, no reload on stop) --------------------
mk_ryoku "$tmp/redku-nolive" "animations, windowRules, workspaces"
: >"$calls"
REDKU_BIN="$tmp/redku-nolive" "$gm" start
on || fail "start did not persist where the compositor has no live config eval"
[[ "$(cat "$profile")" == performance ]] ||
  fail "power did not boost without a compositor strip"
grep -qF 'redku-game-tune apply' "$calls" || fail "system tune skipped without a compositor strip"
: >"$calls"
REDKU_BIN="$tmp/redku-nolive" "$gm" stop
[[ ! -e $deco ]] || fail "compositor without live config evaluation was changed"
on && fail "stop did not clear the request without a compositor strip"

# A failed provider action must not advertise Game Mode as on or tune hardware.
cat >"$tmp/redku-broken" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "wm status") echo "Capabilities: configReload, liveConfigEval" ;;
  "wm act decoration.gameMode on") echo "eval rejected" >&2; exit 7 ;;
esac
EOF
chmod +x "$tmp/redku-broken"
: >"$calls"
REDKU_BIN="$tmp/redku-broken" "$gm" start >"$tmp/failure.log" 2>&1 &&
  fail "start succeeded despite a rejected decoration strip"
on && fail "a rejected decoration strip left Game Mode on"
grep -qF 'eval rejected' "$tmp/failure.log" || fail "strip error was hidden"
grep -qF 'redku-game-tune apply' "$calls" &&
  fail "tuned hardware after the decoration strip failed"

# A failed compositor reload cannot strand the power, tune or Wi-Fi restores.
cat >"$tmp/redku-restore-fails" <<EOF
#!/usr/bin/env bash
case "\$*" in
  "wm status") echo "Capabilities: configReload, liveConfigEval" ;;
  "wm act decoration.gameMode on") touch "$deco" ;;
  "wm act decoration.gameMode off") echo "reload rejected" >&2; exit 7 ;;
esac
EOF
chmod +x "$tmp/redku-restore-fails"
echo balanced >"$profile"
REDKU_BIN="$tmp/redku-restore-fails" "$gm" start
[[ "$(cat "$profile")" == performance ]] || fail "failed-reload setup did not boost power"
: >"$calls"
REDKU_BIN="$tmp/redku-restore-fails" "$gm" stop >"$tmp/restore-failure.log" 2>&1 &&
  fail "stop reported success despite failed compositor restore"
on && fail "failed compositor restore left Game Mode on"
grep -qF 'reload rejected' "$tmp/restore-failure.log" || fail "restore error was hidden"
grep -qF 'redku-game-tune restore' "$calls" || fail "failed reload skipped tune restore"
grep -qF 'redku-shell powerprofiles set balanced' "$calls" || fail "failed reload skipped profile restore"
grep -qF 'redku-wifi-powersave on' "$calls" || fail "failed reload skipped Wi-Fi restore"
grep -qF 'Off - desktop restored' "$calls" &&
  fail "failed reload announced successful desktop restoration"

echo "game-mode: all checks passed"
