#!/usr/bin/env bash
# Gate for the voxtype status poll in qsbar Theme.qml.
# The poll must be one direct Process (voxtype status --extended --format
# json) parsed in QML, with a 1500 ms watchdog that kills a hung process.
# The old bash/timeout/jq pipeline (3+ forks per poll) must not return.
# Fails on unpatched HEAD, passes with the direct-Process change.
set -euo pipefail
root="${REDKU_PATH:-$(cd "$(dirname "$0")/.." && pwd)}"
f="$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/Theme.qml"
fail=0
n=0
n="$(grep -c 'timeout 1 voxtype' "$f" || true)"
if [[ "$n" != "0" ]]; then
  echo "FAIL: bash/timeout voxtype pipeline present ($n match(es)); want one direct Process"; fail=1
fi
for pat in '"voxtype", "status", "--extended", "--format", "json"' \
           'JSON.parse' 'interval: 1500' 'voxWatchdog'; do
  if ! grep -q "$pat" "$f"; then echo "FAIL: missing direct voxtype poll piece: $pat"; fail=1; fi
done
# The watchdog must be armed by the refresh path and must stop a hung
# process; a present-but-unwired timer would freeze voxState forever
# behind the running guard in refreshVoxtypeStatus().
for pat in 'voxWatchdog.restart()' 'if (voxProc.running) voxProc.running = false'; do
  if ! grep -q "$pat" "$f"; then echo "FAIL: watchdog not wired to its kill path: $pat"; fail=1; fi
done
if [[ $fail -ne 0 ]]; then exit 1; fi
echo "PASS: voxtype poll is one direct Process with JSON.parse and a 1500 ms watchdog kill"
