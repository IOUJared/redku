#!/usr/bin/env bash
# Gate: every daemon subscription service retries with exponential
# backoff (2 s doubling to a 30 s cap, reset on connect) instead of a
# fixed 2 s timer. A subscription the daemon keeps closing (unknown
# topic, daemon down) otherwise reconnects every 2 s forever and
# floods the shell log with PeerClosed warnings. Icons.qml keeps its
# fixed 2000 ms timer: that one is an index debounce, not a retry.
set -uo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
services="$here/ryoku/shell/quickshell/shell/services"

fail=0
check() { # check <description> <ok:0/1>
	if [[ "$2" != 0 ]]; then
		echo "FAIL: $1" >&2
		fail=1
	fi
}

# file:socket-id for the 14 services with retry timers.
cases="
Clipboard.qml:sub
Keypresses.qml:sub
Music.qml:sub
Network.qml:sub
Nightlight.qml:sub
NotifHistory.qml:daemonSub
OsdFeed.qml:sub
Polkit.qml:sub
PowerProfiles.qml:sub
Presence.qml:sub
SurfaceFeed.qml:sub
Tray.qml:sub
Updates.qml:sub
Weather.qml:sub
"

for entry in $cases; do
	file="${entry%%:*}"
	sock="${entry##*:}"
	path="$services/$file"
	[[ -f "$path" ]] || { echo "FAIL: $file missing" >&2; fail=1; continue; }

	grep -q "property int retryMs: 2000" "$path"
	check "$file declares retryMs starting at 2000" $?
	grep -q "interval: $sock.retryMs" "$path"
	check "$file retry timer binds to $sock.retryMs" $?
	! grep -q "interval: 2000" "$path"
	check "$file has no fixed 2000 ms retry interval" $?
	grep -q "$sock.retryMs = 2000;" "$path"
	check "$file resets retryMs on connect" $?
	grep -q "$sock.retryMs = Math.min($sock.retryMs \* 2, 30000);" "$path"
	check "$file doubles retryMs capped at 30000 on disconnect" $?

	double_line="$(grep -n "$sock.retryMs = Math.min" "$path" | head -n1 | cut -d: -f1)"
	restart_line="$(grep -n "retry.restart();" "$path" | head -n1 | cut -d: -f1)"
	[[ -n "$double_line" && -n "$restart_line" && "$double_line" -lt "$restart_line" ]]
	check "$file applies backoff before retry.restart()" $?
done

grep -q "interval: 2000" "$services/Icons.qml"
check "Icons.qml debounce timer stays at a fixed 2000 ms" $?

if [[ "$fail" == 0 ]]; then
	echo "socket-reconnect-backoff: all 14 services back off, Icons debounce untouched"
fi
exit "$fail"
