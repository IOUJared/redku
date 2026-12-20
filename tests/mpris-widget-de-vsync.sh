#!/usr/bin/env bash
# Distinguishing regression gate for the MPRIS de-vsync fix.
# The offscreen qmltestrunner has no vsync, so pacing cannot be observed
# at runtime there; this gate asserts the source-level mechanism that
# caused a bar commit per vsync: no infinite NumberAnimation and no
# height Behavior in MprisWidget.qml, and Timer-paced replacements present.
# Fails on unpatched HEAD, passes with the de-vsync change.
set -euo pipefail
root="${REDKU_PATH:-$(cd "$(dirname "$0")/.." && pwd)}"
f="$root/ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/modules/MprisWidget.qml"
fail=0
if grep -n "Animation\.Infinite" "$f" >/dev/null; then
  echo "FAIL: Animation.Infinite still present (vsync-paced infinite animation)"; fail=1
fi
if grep -n "Behavior on height" "$f" >/dev/null; then
  echo "FAIL: Behavior on height still present (80ms vsync animation per feed frame)"; fail=1
fi
for pat in "id: uiTimer" "id: vinylTimer" "interval: 50" "interval: 33"; do
  if ! grep -q "$pat" "$f"; then echo "FAIL: missing Timer-paced replacement: $pat"; fail=1; fi
done
# Presence alone would pass with dead timers; require the live gating
# expressions (the shared tick also drives the marquee, and steps it only
# while scrolling; vinyl timer is started by syncVinylSpin). The existing
# tests/mpris-widget.sh suite remains the behavioural regression gate for
# scroll/spin semantics.
for pat in "marqueeClip.marqueeScrolling" "marqueeClip.stepScroll()" "vinylTimer.start()"; do
  if ! grep -q "$pat" "$f"; then echo "FAIL: replacement timer not wired to its gate: $pat"; fail=1; fi
done
if [[ $fail -ne 0 ]]; then exit 1; fi
echo "PASS: marquee/vinyl Timer-paced, no infinite vsync animation, no height Behavior"
