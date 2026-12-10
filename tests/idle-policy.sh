#!/usr/bin/env bash
set -euo pipefail

repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
helper="$repo/system/hardware/power/redku-idle"
tmp="$(mktemp -d)"
idle_pid=""
replacement_pid=""
cleanup() {
  [[ -z $idle_pid ]] || kill "$idle_pid" 2>/dev/null || true
  [[ -z $replacement_pid ]] || kill "$replacement_pid" 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT
bin="$tmp/bin"
conf="$tmp/hypridle.conf"
mkdir -p "$bin" "$tmp/proc"

# fake_daemon <path>: a process that stays alive under its own name (comm is
# the script's basename). Not a renamed copy of sleep: on uutils coreutils
# sleep is a multicall binary that dispatches on argv[0] and exits at once
# under any other name.
fake_daemon() {
  cat >"$1" <<'EOF'
#!/bin/sh
sleep "${1:-60}" &
child=$!
trap 'kill "$child" 2>/dev/null; exit 0' TERM INT HUP
wait "$child"
EOF
  chmod +x "$1"
}

# wait_fake_ready <pid>: the fake has read its script and forked its sleeper,
# so its file may be replaced and its comm is already its own name.
wait_fake_ready() {
  local _
  for _ in {1..300}; do
    [[ -n $(pgrep -P "$1" 2>/dev/null) ]] && return 0
    sleep 0.01
  done
  printf 'fake daemon %s did not start\n' "$1" >&2
  return 1
}

cat >"$bin/redku-power" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$REDKU_IDLE_TEST_POLICY"
EOF
cat >"$bin/redku-hw-laptop" <<'EOF'
#!/usr/bin/env bash
[[ ${1:-} == is-laptop ]]
EOF
cat >"$bin/redku-hw-backlight" <<'EOF'
#!/usr/bin/env bash
printf 'intel_backlight\n'
EOF
cat >"$bin/redku" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$REDKU_IDLE_WM_LOG"
if [[ $* == "wm act output.power on" ]]; then
  count=0
  [[ ! -r $REDKU_IDLE_WM_COUNT ]] || count="$(<"$REDKU_IDLE_WM_COUNT")"
  count=$((count + 1))
  printf '%s\n' "$count" >"$REDKU_IDLE_WM_COUNT"
  if [[ -e ${REDKU_IDLE_WM_FAIL_ALWAYS:-/nonexistent} ]] ||
     (( count <= ${REDKU_IDLE_WM_FAIL_ON_COUNT:-0} )); then
    exit 1
  fi
fi
EOF
cat >"$bin/brightnessctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
operation=""
value=""
while (( $# )); do
  case "$1" in
    --device=*) device="${1#*=}" ;;
    --device|-d) shift; device="${1:-}" ;;
    get|max) operation="$1" ;;
    set) operation=set; shift; value="${1:-}" ;;
  esac
  shift
done
[[ ${device:-} == intel_backlight ]]
case "$operation" in
  get)
    cat "$REDKU_IDLE_TEST_BACKLIGHT/brightness"
    ;;
  max)
    cat "$REDKU_IDLE_TEST_BACKLIGHT/max_brightness"
    ;;
  set)
    current="$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")"
    case "$value" in
      *-)
        next=$((current - ${value%-}))
        (( next >= 0 )) || next=0
        ;;
      *)
        next="$value"
        ;;
    esac
    printf '%s\n' "$next" >"$REDKU_IDLE_TEST_BACKLIGHT/brightness"
    ;;
  *)
    exit 2
    ;;
esac
EOF
chmod +x "$bin"/*

export PATH="$bin:$PATH"
export HOME="$tmp/home"
export REDKU_HYPRIDLE_CONF="$conf"
export REDKU_PROC_DIR="$tmp/proc"
export REDKU_IDLE_OUTPUT_STATE_DIR="$tmp/output-state"
export REDKU_IDLE_WM_LOG="$tmp/wm.log"
export REDKU_IDLE_WM_COUNT="$tmp/wm.count"
export REDKU_OUTPUT_ON_RETRY_DELAY=0.05
export REDKU_IDLE_BRIGHTNESS_STATE_DIR="$tmp/brightness-state"
export REDKU_IDLE_TEST_BACKLIGHT="$tmp/backlight/intel_backlight"
mkdir -p "$REDKU_IDLE_TEST_BACKLIGHT"
printf '100\n' >"$REDKU_IDLE_TEST_BACKLIGHT/max_brightness"
printf '50\n' >"$REDKU_IDLE_TEST_BACKLIGHT/brightness"
export REDKU_IDLE_TEST_POLICY='{"enabled":false,"onDesktops":false}'
"$helper" render

grep -Fxq '    lock_cmd = redku-shell lock' "$conf"
grep -Fxq '    inhibit_sleep = 0' "$conf"
if grep -Eq 'before_sleep_cmd|after_sleep_cmd' "$conf"; then
  printf 'hypridle still owns suspend or wake hooks\n' >&2
  exit 1
fi
if grep -Fq 'listener {' "$conf"; then
  printf 'disabled idle policy emitted listeners\n' >&2
  exit 1
fi

export REDKU_IDLE_TEST_POLICY='{"enabled":true,"onDesktops":false,"battery":{"lockSec":30,"screenOffSec":60},"ac":{"lockSec":120,"screenOffSec":300}}'
"$helper" render
[[ $(grep -Fc 'listener {' "$conf") == 4 ]]
grep -Fq 'on-timeout = redku-idle on-battery && redku-shell lock' "$conf"
grep -Fq 'on-timeout = redku-idle on-ac && redku-idle output-off' "$conf"
grep -Fq 'on-resume = redku-idle output-on' "$conf"
if grep -Eq 'before_sleep_cmd|after_sleep_cmd' "$conf"; then
  printf 'idle listeners reintroduced suspend or global wake ownership\n' >&2
  exit 1
fi

# Void runs the same policy through swayidle when hypridle is unavailable. Keep
# this PATH isolated so a host-installed hypridle cannot mask the fallback.
sway_bin="$tmp/sway-bin"
sway_log="$tmp/swayidle.argv"
mkdir -p "$sway_bin"
for tool in bash chmod dirname flock id jq mkdir mktemp mv rm; do
  ln -s "$(command -v "$tool")" "$sway_bin/$tool"
done
ln -s "$bin/redku-power" "$sway_bin/redku-power"
ln -s "$bin/redku-hw-laptop" "$sway_bin/redku-hw-laptop"
ln -s "$bin/redku-hw-backlight" "$sway_bin/redku-hw-backlight"
ln -s "$bin/brightnessctl" "$sway_bin/brightnessctl"
cat >"$sway_bin/swayidle" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" >"$REDKU_IDLE_SWAY_LOG"
EOF
chmod +x "$sway_bin/swayidle"
export REDKU_IDLE_SWAY_LOG="$sway_log"
export REDKU_IDLE_TEST_POLICY='{"enabled":true,"onDesktops":false,"battery":{"dimSec":120,"lockSec":300,"screenOffSec":330,"suspendSec":900},"ac":{"dimSec":300,"lockSec":600,"screenOffSec":660,"suspendSec":1800}}'
PATH="$sway_bin" "$helper" start
cat >"$tmp/swayidle-default.expected" <<'EOF'
-w
lock
redku-shell lock
timeout
120
redku-idle on-battery && redku-idle brightness-dim
resume
redku-idle brightness-restore
timeout
300
redku-idle on-ac && redku-idle brightness-dim
resume
redku-idle brightness-restore
timeout
300
redku-idle on-battery && redku-shell lock
timeout
600
redku-idle on-ac && redku-shell lock
timeout
330
redku-idle on-battery && redku-idle output-off
resume
redku-idle output-on
timeout
660
redku-idle on-ac && redku-idle output-off
resume
redku-idle output-on
timeout
900
redku-idle on-battery && redku-shell suspend
timeout
1800
redku-idle on-ac && redku-shell suspend
EOF
cmp "$tmp/swayidle-default.expected" "$sway_log"

printf '10\n' >"$REDKU_IDLE_TEST_BACKLIGHT/brightness"
"$helper" brightness-dim
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 10 ]]
"$helper" brightness-dim
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 10 ]]
"$helper" brightness-restore
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 10 ]]
[[ ! -e $REDKU_IDLE_BRIGHTNESS_STATE_DIR/state ]]

printf '80\n' >"$REDKU_IDLE_TEST_BACKLIGHT/brightness"
"$helper" brightness-dim
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 20 ]]
"$helper" brightness-dim
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 20 ]]
"$helper" brightness-restore
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 80 ]]
"$helper" brightness-restore
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 80 ]]

printf '101\n' >"$REDKU_IDLE_TEST_BACKLIGHT/max_brightness"
printf '37\n' >"$REDKU_IDLE_TEST_BACKLIGHT/brightness"
"$helper" brightness-dim
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 20 ]]
"$helper" brightness-restore
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 37 ]]
"$helper" brightness-dim
"$helper" brightness-restore
[[ "$(<"$REDKU_IDLE_TEST_BACKLIGHT/brightness")" == 37 ]]

# An active policy with every stage switched off still carries swayidle's lock
# event, but emits no timeout or resume pairs.
export REDKU_IDLE_TEST_POLICY='{"enabled":true,"onDesktops":false,"battery":{"dimSec":0,"lockSec":0,"screenOffSec":0,"suspendSec":0},"ac":{"dimSec":0,"lockSec":0,"screenOffSec":0,"suspendSec":0}}'
PATH="$sway_bin" "$helper" start
cat >"$tmp/swayidle-off.expected" <<'EOF'
-w
lock
redku-shell lock
EOF
cmp "$tmp/swayidle-off.expected" "$sway_log"

rm -f "$sway_log"
export REDKU_IDLE_TEST_POLICY='{"enabled":false,"onDesktops":false}'
PATH="$sway_bin" "$helper" start
[[ ! -e $sway_log ]]

# hypridle remains preferred when both ext-idle-notify clients are installed.
cat >"$sway_bin/hypridle" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" >"$REDKU_IDLE_HYPR_LOG"
EOF
chmod +x "$sway_bin/hypridle"
export REDKU_IDLE_HYPR_LOG="$tmp/hypridle.argv"
export REDKU_IDLE_TEST_POLICY='{"enabled":true,"onDesktops":false,"battery":{"lockSec":30},"ac":{"lockSec":120}}'
PATH="$sway_bin" "$helper" start
printf '%s\n' -c "$conf" >"$tmp/hypridle.expected"
cmp "$tmp/hypridle.expected" "$REDKU_IDLE_HYPR_LOG"
[[ ! -e $sway_log ]]

# USB-C/USB PD supplies participate in battery detection, while an unreadable
# or absent external supply keeps the conservative AC fallback.
mkdir -p "$tmp/power/usb-c"
printf 'USB_C\n' >"$tmp/power/usb-c/type"
printf '0\n' >"$tmp/power/usb-c/online"
export REDKU_POWER_SUPPLY_DIR="$tmp/power"
"$helper" on-battery
printf '1\n' >"$tmp/power/usb-c/online"
"$helper" on-ac
rm -rf "$tmp/power/usb-c"
"$helper" on-ac

# Ordinary idle-DPMS resume retries transient WM failures and clears its
# generation only after outputs are confirmed on.
: >"$REDKU_IDLE_WM_LOG"
rm -f "$REDKU_IDLE_WM_COUNT"
export REDKU_IDLE_WM_FAIL_ON_COUNT=2
"$helper" output-off
"$helper" output-on
unset REDKU_IDLE_WM_FAIL_ON_COUNT
[[ $(grep -Fxc 'wm act output.power on' "$REDKU_IDLE_WM_LOG") == 3 ]]
[[ ! -e $REDKU_IDLE_OUTPUT_STATE_DIR/generation ]]

# A failed wake still clears its own generation: output-on means the user is
# back, and stale dark state must not hide visible shell surfaces.
: >"$REDKU_IDLE_WM_LOG"
rm -f "$REDKU_IDLE_WM_COUNT"
"$helper" output-off
touch "$tmp/fail-on"
export REDKU_IDLE_WM_FAIL_ALWAYS="$tmp/fail-on"
if "$helper" output-on; then
  printf 'an exhausted output-on retry unexpectedly succeeded\n' >&2
  exit 1
fi
unset REDKU_IDLE_WM_FAIL_ALWAYS
[[ ! -e $REDKU_IDLE_OUTPUT_STATE_DIR/generation ]]

# A newer off edge cancels an older wake generation between bounded retries;
# no stale retry is allowed to turn the newly idle display back on.
: >"$REDKU_IDLE_WM_LOG"
rm -f "$REDKU_IDLE_WM_COUNT"
"$helper" output-off
touch "$tmp/fail-on"
export REDKU_IDLE_WM_FAIL_ALWAYS="$tmp/fail-on"
"$helper" output-on &
wake_pid=$!
for _ in {1..200}; do
  [[ -r $REDKU_IDLE_WM_COUNT ]] && break
  sleep 0.01
done
"$helper" output-off
wait "$wake_pid"
unset REDKU_IDLE_WM_FAIL_ALWAYS
last_action="$(tail -n 1 "$REDKU_IDLE_WM_LOG")"
[[ $last_action == 'wm act output.power off' ]]
[[ -s $REDKU_IDLE_OUTPUT_STATE_DIR/generation ]]

# An update can begin with the old generated hooks still on disk. `apply`
# replaces them immediately and sends every idle suspend through the shell's
# fail-closed transaction.
cat >"$conf" <<'EOF'
general {
    before_sleep_cmd = redku-shell lock
    after_sleep_cmd = redku wm act output.power on
}
EOF
export REDKU_IDLE_TEST_POLICY='{"enabled":true,"onDesktops":false,"battery":{"suspendSec":600},"ac":{"suspendSec":1800}}'
"$helper" apply
[[ $(grep -Fc 'on-timeout = redku-idle on-battery && redku-shell suspend' "$conf") == 1 ]]
[[ $(grep -Fc 'on-timeout = redku-idle on-ac && redku-shell suspend' "$conf") == 1 ]]
if grep -Eq 'before_sleep_cmd|after_sleep_cmd|systemctl suspend' "$conf"; then
  printf 'apply preserved the pre-upgrade suspend contract\n' >&2
  exit 1
fi

# `apply` is an update safety gate: a running daemon with the old generated
# hooks must actually be gone before it reports success.
fake_daemon "$bin/hypridle"
"$bin/hypridle" 60 &
idle_pid=$!
wait_fake_ready "$idle_pid"
ln -s "/proc/$idle_pid" "$tmp/proc/$idle_pid"
export REDKU_IDLE_TEST_POLICY='{"enabled":false,"onDesktops":false}'
"$helper" apply
if kill -0 "$idle_pid" 2>/dev/null; then
  printf 'apply returned while the pre-upgrade hypridle was still alive\n' >&2
  exit 1
fi
wait "$idle_pid" 2>/dev/null || true
rm -f "$tmp/proc/$idle_pid"
idle_pid=""

# `apply` also replaces a running swayidle process and detaches the replacement
# when no service manager owns the process.
rm -f "$sway_bin/hypridle"
ln -s "$(command -v setsid)" "$sway_bin/setsid"
ln -s "$(command -v sleep)" "$sway_bin/sleep"
fake_daemon "$sway_bin/swayidle"
PATH="$sway_bin" "$sway_bin/swayidle" 60 &
idle_pid=$!
wait_fake_ready "$idle_pid"
ln -s "/proc/$idle_pid" "$tmp/proc/$idle_pid"
rm -f "$sway_bin/swayidle"
cat >"$sway_bin/swayidle" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$$" >"$REDKU_IDLE_SWAY_PID"
printf '%s\n' "$@" >"$REDKU_IDLE_SWAY_LOG"
exec sleep 60
EOF
chmod +x "$sway_bin/swayidle"
export REDKU_IDLE_SWAY_PID="$tmp/swayidle.pid"
export REDKU_IDLE_TEST_POLICY='{"enabled":true,"onDesktops":false,"battery":{"lockSec":30},"ac":{"lockSec":120}}'
PATH="$sway_bin" "$helper" apply
if kill -0 "$idle_pid" 2>/dev/null; then
  printf 'apply returned while the old swayidle process was still alive\n' >&2
  exit 1
fi
wait "$idle_pid" 2>/dev/null || true
rm -f "$tmp/proc/$idle_pid"
idle_pid=""
for _ in {1..200}; do
  [[ -r $REDKU_IDLE_SWAY_PID ]] && break
  sleep 0.01
done
replacement_pid="$(<"$REDKU_IDLE_SWAY_PID")"
kill -0 "$replacement_pid"
kill "$replacement_pid"
wait "$replacement_pid" 2>/dev/null || true
replacement_pid=""
printf 'idle policy: ok\n'
