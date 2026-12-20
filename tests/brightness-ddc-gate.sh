#!/usr/bin/env bash
# Regression test for redku-cmd-brightness: the DDC/CI branch must not walk
# every i2c bus when no external monitor is connected. `ddcutil detect` is the
# freeze (#176): on a hybrid laptop it touches 28 i2c buses for over 11s, and
# i2c traffic on the display controller is what locks the whole session on a
# brightness keypress. Gate it on a connected non-panel DRM connector (a sysfs
# read), the same protection 755ed028 added to the sidebar but not to this key
# handler. REDKU_DRM_PATH lets the connector set be faked.
#
# It must also cache the detected buses per connected-external set, so a docked
# user's repeated presses do not re-walk i2c every time, while a plug/unplug
# (a changed set) refreshes the walk.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
script="$here/ryoku/shell/scripts/redku-cmd-brightness"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# A fake ddcutil that counts how many times detect (the i2c walk) ran.
mkdir -p "$tmp/bin"
cat >"$tmp/bin/ddcutil" <<'EOF'
#!/usr/bin/env bash
if [[ "$1" == detect ]]; then echo detect >>"$DDC_RAN"; fi
exit 0
EOF
chmod +x "$tmp/bin/ddcutil"

# Fake the panel side too, so the test never touches a real backlight.
printf '#!/usr/bin/env bash\nexit 0\n' >"$tmp/bin/brightnessctl"
printf '#!/usr/bin/env bash\nexit 1\n' >"$tmp/bin/redku-hw-backlight"
chmod +x "$tmp/bin/brightnessctl" "$tmp/bin/redku-hw-backlight"

# connectors <set> -- build a fake DRM tree for a named connector set.
connectors() {
  rm -rf "$tmp/drm"; mkdir -p "$tmp/drm"
  case "$1" in
    panel-only)
      mkdir -p "$tmp/drm/card0-eDP-1"; echo connected >"$tmp/drm/card0-eDP-1/status" ;;
    external)
      mkdir -p "$tmp/drm/card0-eDP-1" "$tmp/drm/card1-HDMI-A-1"
      echo connected >"$tmp/drm/card0-eDP-1/status"
      echo connected >"$tmp/drm/card1-HDMI-A-1/status" ;;
    disconnected-external)
      mkdir -p "$tmp/drm/card0-eDP-1" "$tmp/drm/card1-HDMI-A-1"
      echo connected >"$tmp/drm/card0-eDP-1/status"
      echo disconnected >"$tmp/drm/card1-HDMI-A-1/status" ;;
  esac
}

# press <xdg-runtime-dir> -- one brightness keypress, echoing the detect count.
press() {
  local rt="$1"
  mkdir -p "$rt"
  : >"$tmp/ddc_ran"
  PATH="$tmp/bin:$PATH" DDC_RAN="$tmp/ddc_ran" XDG_RUNTIME_DIR="$rt" \
    REDKU_DRM_PATH="$tmp/drm" "$script" +5 >/dev/null 2>&1 || true
  wc -l <"$tmp/ddc_ran" | tr -d ' '
}

# 1. Panel-only: the walk must be skipped entirely.
connectors panel-only
n="$(press "$tmp/rt1")"
[[ $n == 0 ]] || { echo "FAIL: panel-only walked i2c ($n); want 0" >&2; exit 1; }

# 2. External present but disconnected: still skipped.
connectors disconnected-external
n="$(press "$tmp/rt2")"
[[ $n == 0 ]] || { echo "FAIL: disconnected external walked i2c ($n); want 0" >&2; exit 1; }

# 3. Connected external: the walk runs once.
connectors external
n="$(press "$tmp/rt3")"
[[ $n == 1 ]] || { echo "FAIL: connected external walked $n times; want 1" >&2; exit 1; }

# 4. A second press on the same dock reuses the cache: no new walk.
n="$(press "$tmp/rt3")"
[[ $n == 0 ]] || { echo "FAIL: repeat press re-walked i2c ($n); want 0 (cached)" >&2; exit 1; }

# 5. A different connected-external set (hotplug) refreshes the walk.
connectors external
mkdir -p "$tmp/drm/card2-DP-1"; echo connected >"$tmp/drm/card2-DP-1/status"
n="$(press "$tmp/rt3")"
[[ $n == 1 ]] || { echo "FAIL: changed dock set did not re-walk ($n); want 1" >&2; exit 1; }

echo "PASS: redku-cmd-brightness gates the i2c walk and caches it per dock set"

export XDG_STATE_HOME="$tmp/state" REDKU_DRM_PATH="$tmp/drm"
export DDC_RAN="$tmp/ddc_ran" XDG_RUNTIME_DIR="$tmp/rt4" PATH="$tmp/bin:$PATH"
cat >"$tmp/bin/ddcutil" <<'STUB'
#!/usr/bin/env bash
# Fake ddcutil with a true level per bus, kept in $stub_dir/level-<bus>:
# relative setvcp adjusts it, absolute setvcp replaces it, getvcp reads
# it (after an optional per-test delay from $stub_dir/getvcp-delay, to
# stand in for a slow bus). Level updates serialize on a stub flock so
# concurrent presses cannot tear the truth either.
echo "$*" >>"$DDC_RAN"
stub_dir=${DDC_RAN%/*}
bus= mode=
vals=()
seen10=0
prev=
for arg in "$@"; do
  [[ $arg == detect ]] && mode=detect
  [[ $arg == getvcp ]] && mode=getvcp
  [[ $prev == --bus ]] && bus=$arg
  if (( seen10 )); then
    [[ $arg != --* ]] && vals+=("$arg")
  elif [[ $arg == 10 ]]; then
    seen10=1
  fi
  prev=$arg
done
level_file="$stub_dir/level-${bus:-none}"
read_level() {
  local v=42
  [[ -r $level_file ]] && v=$(<"$level_file")
  printf '%s\n' "$v"
}
case "$mode" in
  detect) echo 'I2C bus: /dev/i2c-8' ;;
  getvcp)
    if [[ -r $stub_dir/getvcp-delay ]]; then sleep "$(<"$stub_dir/getvcp-delay")"; fi
    printf 'VCP 10 C %s 100\n' "$(read_level)"
    ;;
  *)
    [[ ! -e ${XDG_STATE_HOME:-}/fail ]] || exit 1
    (
      flock 9
      cur=$(read_level)
      case "${vals[0]:-}" in
        +) new=$((cur + vals[1])) ;;
        -) new=$((cur - vals[1])) ;;
        *) new=${vals[0]} ;;
      esac
      (( new < 0 )) && new=0
      (( new > 100 )) && new=100
      printf '%s\n' "$new" >"$level_file"
    ) 9>"$stub_dir/level.lock"
    ;;
esac
STUB
connectors external
monitor="$tmp/drm/card1-HDMI-A-1"
mkdir "$tmp/i2c-7" "$tmp/i2c-8"
ln -s "$tmp/i2c-7" "$monitor/ddc"
echo monitor-A >"$monitor/edid"
"$script" set-ddc 7 35
ln -sfn "$tmp/i2c-8" "$monitor/ddc"
restore() {
  : >"$DDC_RAN"
  "$script" restore-ddc
  [[ $(cat "$DDC_RAN") == "$1" ]] || { echo "FAIL: wanted '$1', got '$(cat "$DDC_RAN")'" >&2; exit 1; }
}
restore "setvcp 10 35 --bus 8 --noverify"
touch "$XDG_STATE_HOME/fail"
if "$script" set-ddc 8 29; then exit 1; fi
rm "$XDG_STATE_HOME/fail"
restore "setvcp 10 35 --bus 8 --noverify"
REDKU_BRIGHTNESS_REFRESH_DEBOUNCE=2 "$script" +7
# Let the detached recorder finish its read-back so its getvcp cannot
# land inside a later restore assertion's log.
deadline=$((SECONDS + 10))
while ! grep -q getvcp "$DDC_RAN" && (( SECONDS < deadline )); do sleep 0.2; done
grep -q getvcp "$DDC_RAN" || { echo "FAIL: level was never read back after the press" >&2; exit 1; }
sleep 0.5
restore "setvcp 10 42 --bus 8 --noverify"
echo monitor-B >"$monitor/edid"
restore ""
echo monitor-A >"$monitor/edid"
echo disconnected >"$monitor/status"
restore ""
echo connected >"$monitor/status"

# Detached recorder: a relative press must return without any getvcp
# on its path (on slow buses a read-back held the press flock for the
# full timeout, dropping repeat presses), yet the record must end up
# true: cold buses get seeded by the background read, and a record
# drifted by out-of-band changes is reconciled by it. The arithmetic
# advance alone can do neither.
export XDG_STATE_HOME="$tmp/state2" XDG_RUNTIME_DIR="$tmp/rt5"
record_id=$(sha256sum <"$monitor/edid")
record_id=${record_id%% *}
record="$XDG_STATE_HOME/redku/ddc/HDMI-A-1-$record_id"
ln -sfn "$tmp/i2c-8" "$monitor/ddc"
echo 60 >"$tmp/level-8"
echo 3 >"$tmp/getvcp-delay"
[[ ! -e $record ]] || { echo "FAIL: cold record pre-exists" >&2; exit 1; }

wait_record() {
  local want=$1 timeout_s=${2:-15} have=
  local deadline=$((SECONDS + timeout_s))
  while (( SECONDS < deadline )); do
    if [[ -r $record ]]; then
      have=$(<"$record")
      [[ $have == "$want" ]] && return 0
    fi
    sleep 0.2
  done
  echo "FAIL: record did not converge to $want (have '$have')" >&2
  return 1
}

assert_press_path_clean() {
  grep -q -- '--bus 8 --noverify setvcp 10 + 7' "$DDC_RAN" ||
    { echo "FAIL: press never ran its relative setvcp: $(cat "$DDC_RAN")" >&2; exit 1; }
  if grep -q getvcp "$DDC_RAN"; then
    echo "FAIL: press path ran getvcp before returning: $(cat "$DDC_RAN")" >&2
    exit 1
  fi
}

# Cold bus, slow read-back: the press returns fast with no getvcp
# logged, then the detached recorder seeds the record (60 + 7 = 67),
# reading only after the setvcp it records.
: >"$DDC_RAN"
start_ms=$(date +%s%N)
REDKU_BRIGHTNESS_REFRESH_DEBOUNCE=2 "$script" +7
elapsed_ms=$(( ($(date +%s%N) - start_ms) / 1000000 ))
(( elapsed_ms < 1500 )) ||
  { echo "FAIL: press blocked ${elapsed_ms}ms on a slow getvcp" >&2; exit 1; }
assert_press_path_clean
wait_record 67 15
setvcp_line=$(awk '/setvcp/{print NR; exit}' "$DDC_RAN")
getvcp_line=$(awk '/getvcp/{print NR; exit}' "$DDC_RAN")
(( setvcp_line < getvcp_line )) ||
  { echo "FAIL: getvcp preceded the setvcp it records: $(cat "$DDC_RAN")" >&2; exit 1; }
echo 0 >"$tmp/getvcp-delay"

# Out-of-band drift: the true level jumps to 80 behind the record's
# back (record still 67). Arithmetic alone would record 74 after
# +7; the recorder must reconcile the record to the true 87.
echo 80 >"$tmp/level-8"
: >"$DDC_RAN"
REDKU_BRIGHTNESS_REFRESH_DEBOUNCE=2 "$script" +7
assert_press_path_clean
wait_record 87 15

# Concurrent presses: whatever the press flock admits, the record
# must stay a whole valid level at every observable instant and end
# at the monitor's true level.
: >"$DDC_RAN"
for _ in 1 2 3; do REDKU_BRIGHTNESS_REFRESH_DEBOUNCE=2 "$script" +5 & done
wait
deadline=$((SECONDS + 15))
while true; do
  if [[ -r $record ]]; then
    have=$(<"$record")
    [[ $have =~ ^([0-9]{1,2}|100)$ ]] || { echo "FAIL: torn record '$have'" >&2; exit 1; }
    [[ $have == "$(<"$tmp/level-8")" ]] && break
  fi
  (( SECONDS < deadline )) ||
    { echo "FAIL: record '$(cat "$record" 2>/dev/null)' != true level '$(<"$tmp/level-8")'" >&2; exit 1; }
  sleep 0.2
done

echo "PASS: brightness record seeds cold buses, reconciles drift in the background, and survives concurrent presses"
echo "PASS: brightness follows the same monitor across bus changes, for both the slider and keys"
