#!/usr/bin/env bash
# Live behavioral checks for the Void init translation. Runs the actual
# translated service scripts under a real `runsvdir` inside a Void Linux
# container (ghcr.io/void-linux/void-glibc), against stub binaries, and asserts
# the behaviors the static half (tests/void-init.sh) cannot: oneshot parking
# and re-run, restart-on-crash vs park-on-clean, transient user supervision,
# the ExecStop down sentinel, BindsTo down-propagation, the timer loop,
# failed-wait parking, user-service precedence, live envdir publication,
# ordered session startup, and envdir rendering.
#
# This is the empirical basis for the runit semantics the translations rely on
# (a finish exit code does not gate restarts; only an sv down request parks,
# and finish sees $1=-1 $2=15 for one). If Void's runit ever changes that,
# this test goes red first.
#
#   tests/void-init-runit.sh            # needs docker + network (pulls the image)
#   REDKU_VOID_IMAGE=... tests/void-init-runit.sh
set -euo pipefail

ROOT=${REDKU_PATH:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}
IMAGE=${REDKU_VOID_IMAGE:-ghcr.io/void-linux/void-glibc:latest}

command -v docker >/dev/null 2>&1 || { echo "void-init-runit: docker not available; skipping live runit checks" >&2; exit 0; }

HOST_BUILD=$(mktemp -d)
HARNESS_PATH=$(mktemp)
trap 'rm -rf "$HOST_BUILD"; rm -f "$HARNESS_PATH"' EXIT
(cd "$ROOT/ryoku/cli" && CGO_ENABLED=0 go build -o "$HOST_BUILD/redku-host" ./cmd/redku-host)

# The in-container harness: one POSIX sh script (Void's /bin/sh is dash), the
# repo bind-mounted read-only at /repo. One runsvdir for the whole suite;
# tests steer it with sv up/sv down and the stub control files. Services a
# test wants to start itself are installed with a `down` file so runsvdir
# does not auto-start them.
HARNESS=$(cat <<'HARNESS_EOF'
set -e
xbps-install -Sy runit >/dev/null 2>&1

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }

export WORK=/tmp/rt
rm -rf "$WORK"
mkdir -p "$WORK/bin" "$WORK/ctl" "$WORK/svc" "$WORK/home/.config/quickshell/shell" "$WORK/run"
export REDKU_BIN_DIR="$WORK/bin"
export REDKU_INIT_LIB=/repo/void/init/lib
export REDKU_WAIT_BUDGET_SCALE=0   # waits poll once, never sleep-loop
export HOME="$WORK/home"
export XDG_RUNTIME_DIR="$WORK/run"
export REDKU_BT_SYS="$WORK/fakesys"
export LOG="$WORK/events"
: > "$LOG"
# stub binaries: log "name args", then behave per $WORK/ctl/<name>:
# run (default) = sleep forever, exit0 = clean stop, crash = exit 9.
mkstub() {
	cat > "$WORK/bin/$1" <<EOF
#!/bin/sh
echo "$1 \$*" >> "$LOG"
case \$(cat "$WORK/ctl/$1" 2>/dev/null || echo run) in
	exit0) exit 0 ;;
	crash) exit 9 ;;
	*)     exec sleep 300 ;;
esac
EOF
	chmod +x "$WORK/bin/$1"
}
for b in redku-shell redku-qylock-activate redku-power-cutover redku-hub \
	redku-idle redku-clamshell pipewire bluetoothctl \
	redku-palette-bridge redku \
	nmcli \
	dbus-update-activation-environment redku-reload-cover redku-host; do
	mkstub "$b"
done
# argument-aware stubs: a binary that is both a pre-start hook and the daemon
# must exit for the hook and stay up for the daemon.
cat > "$WORK/bin/redku-shell" <<'EOF'
#!/bin/sh
echo "redku-shell $*" >> "$LOG"
[ "$1" = quit ] && exit 0
case $(cat "$WORK/ctl/redku-shell" 2>/dev/null || echo run) in
	exit0) exit 0 ;;
	crash) exit 9 ;;
	*)     exec sleep 300 ;;
esac
EOF
chmod +x "$WORK/bin/redku-shell"

cat > "$WORK/bin/redku-host" <<'EOF'
#!/bin/sh
echo "redku-host $*" >> "$LOG"
if [ "$*" = "session ensure --user" ] && [ -n "${REDKU_TEST_PROVISION_DIR:-}" ]; then
	mkdir -p "$REDKU_TEST_PROVISION_DIR/redku-idle"
	cp /repo/void/init/user/redku-idle/run "$REDKU_TEST_PROVISION_DIR/redku-idle/run"
	cp /repo/void/init/user/redku-idle/finish "$REDKU_TEST_PROVISION_DIR/redku-idle/finish"
	cp /repo/void/init/user/redku-idle/down "$REDKU_TEST_PROVISION_DIR/redku-idle/down"
	chmod +x "$REDKU_TEST_PROVISION_DIR/redku-idle/run" "$REDKU_TEST_PROVISION_DIR/redku-idle/finish"
fi
case $(cat "$WORK/ctl/redku-host" 2>/dev/null || echo exit0) in
	crash) exit 9 ;;
	*) exit 0 ;;
esac
EOF
chmod +x "$WORK/bin/redku-host"

cat > "$WORK/bin/redku-power-cutover" <<'EOF'
#!/bin/sh
echo "redku-power-cutover $*" >> "$LOG"
[ "${1:-}" = session-start-logged ] || exit 0
while IFS= read -r name || [ -n "$name" ]; do
	case $name in ""|\#*) continue ;; esac
	service=$REDKU_USER_SERVICE_DIR/$name
	[ ! -e "$service/.redku-disabled" ] || continue
	sv restart "$service" >/dev/null
done < "$REDKU_RUNIT_SESSION_SERVICES"
EOF
chmod +x "$WORK/bin/redku-power-cutover"

cat > "$WORK/bin/redku-idle" <<'EOF'
#!/bin/sh
echo "redku-idle $* wayland=${WAYLAND_DISPLAY:-}" >> "$LOG"
case $(cat "$WORK/ctl/redku-idle" 2>/dev/null || echo run) in
	exit0) exit 0 ;;
	crash) exit 9 ;;
	*)     exec sleep 300 ;;
esac
EOF
chmod +x "$WORK/bin/redku-idle"

# hook-only stubs must return, never sleep.
for b in redku-qylock-activate redku-power-cutover redku-hub redku \
	nmcli \
	dbus-update-activation-environment redku-reload-cover redku-host; do
	echo exit0 > "$WORK/ctl/$b"
done

cat > "$WORK/snapper-cleanup" <<'EOF'
#!/bin/sh
echo "snapper-cleanup" >> "$LOG"
EOF
chmod +x "$WORK/snapper-cleanup"
export REDKU_SNAPPER_CLEANUP_SCRIPT="$WORK/snapper-cleanup"
export REDKU_SNAPPER_CLEANUP_INITIAL=0 REDKU_SNAPPER_CLEANUP_PERIOD=1

install_svc() { # repo-dir name [park]
	mkdir -p "$WORK/svc/$2"
	cp "$1/run" "$WORK/svc/$2/run"; chmod +x "$WORK/svc/$2/run"
	if [ -f "$1/finish" ]; then cp "$1/finish" "$WORK/svc/$2/finish"; chmod +x "$WORK/svc/$2/finish"; fi
	[ "${3:-}" = park ] && touch "$WORK/svc/$2/down"
	return 0
}
install_svc /repo/void/init/user/redku-shell redku-shell
install_svc /repo/void/init/user/redku-bootstrap redku-bootstrap
install_svc /repo/void/init/user/redku-idle redku-idle park
install_svc /repo/void/init/user/redku-eq redku-eq
install_svc /repo/void/init/user/redku-bluetooth-reset redku-bluetooth-reset
install_svc /repo/void/init/system/redku-var-state redku-var-state
install_svc /repo/void/init/system/redku-network-kill-guard redku-network-kill-guard
install_svc /repo/void/init/system/snapper-cleanup snapper-cleanup

# preconditions:
# - bootstrap parks (config already materialized)
mkdir -p "$HOME/.config/redku"; touch "$HOME/.config/quickshell/shell/shell.qml"
# - redku-shell needs WAYLAND_DISPLAY (ConditionEnvironment)
export WAYLAND_DISPLAY=wayland-0
# - eq's filter-chain.conf stays absent: it must park
# - bluetooth-reset: fake radio present, but no session D-Bus in this
#   container, so it must park
mkdir -p "$REDKU_BT_SYS/class/bluetooth"; touch "$REDKU_BT_SYS/class/bluetooth/hci0"
# - network-kill marker absent: the guard must park

RSD=
ERSD=
SRSD=
CRSD=
URSD=
MRSD=
cleanup() {
	for pid in "$RSD" "$ERSD" "$SRSD" "$CRSD" "$URSD" "$MRSD"; do
		[ -n "$pid" ] && kill "$pid" 2>/dev/null || true
	done
}
trap cleanup EXIT
runsvdir "$WORK/svc" >/dev/null 2>&1 &
RSD=$!

# grep -c prints 0 and exits 1 on no match; `|| true` keeps the single 0 line.
count() { grep -c "^$1" "$LOG" 2>/dev/null || true; }
stat_of() { cat "$WORK/svc/$1/supervise/stat" 2>/dev/null || echo none; }
wait_stat() { # svc expected [timeout-quarters]
	i=0; while [ "$i" -lt "${3:-80}" ]; do
		[ "$(stat_of "$1")" = "$2" ] && return 0
		sleep 0.25; i=$((i+1))
	done
	return 1
}
stat_at() { cat "$1/$2/supervise/stat" 2>/dev/null || echo none; }
wait_stat_at() { # service-root svc expected [timeout-quarters]
	i=0; while [ "$i" -lt "${4:-80}" ]; do
		[ "$(stat_at "$1" "$2")" = "$3" ] && return 0
		sleep 0.25; i=$((i+1))
	done
	return 1
}
wait_count_ge() { # pattern n [timeout-quarters]
	i=0; while [ "$i" -lt "${3:-80}" ]; do
		[ "$(count "$1")" -ge "$2" ] && return 0
		sleep 0.25; i=$((i+1))
	done
	return 1
}

#### 1. failed-wait parking: eq (missing config file) and bluetooth-reset
####    (no session D-Bus) park instead of crash-looping.
wait_stat redku-eq down || fail "redku-eq did not park when its ConditionPathExists file is absent"
[ "$(count 'pipewire -c')" -eq 0 ] || fail "redku-eq started pipewire despite a missing config"
wait_stat redku-bluetooth-reset down || fail "bluetooth-reset did not park without a session bus"
pass "failed condition/ordering waits park, never crash-loop"

#### 2. system oneshots: var-state creates the tree and parks; the network
####    kill guard parks without its armed marker.
wait_stat redku-var-state down || fail "var-state did not park after running"
[ -d /var/lib/redku/boot ] || fail "var-state did not create /var/lib/redku/boot"
[ "$(stat -c %a /var/lib/redku/boot)" = 1777 ] || fail "var-state boot dir mode is $(stat -c %a /var/lib/redku/boot), want 1777"
[ "$(stat -c %a /var/lib/redku/greeter-primary)" = 666 ] || fail "var-state greeter-primary mode wrong"
wait_stat redku-network-kill-guard down || fail "kill-guard did not park without its marker"
[ "$(count 'redku-network-kill boot')" -eq 0 ] || fail "kill-guard ran the helper without its armed marker"
pass "system oneshots run their work and park; conditions honored"

#### 3. oneshot condition flip + re-run: bootstrap parks with config present,
####    does its work after the config vanishes, then parks again.
wait_stat redku-bootstrap down || fail "bootstrap did not park with config present"
[ "$(count 'redku materialize')" -eq 0 ] || fail "bootstrap materialized despite existing config"
rm -rf "$HOME/.config/redku"
sv up "$WORK/svc/redku-bootstrap"
wait_count_ge 'redku materialize' 1 || fail "bootstrap did not materialize after the config vanished"
wait_stat redku-bootstrap down || fail "bootstrap did not park after materialize"
pass "oneshot re-runs on sv up and parks after its work"

#### 4. Restart=always: redku-shell crash-loops under runsv, never parks.
####    sv term (not restart): a crash-looping service is down more often
####    than up, so sv's up-wait would time out; TERM just kills the run
####    child and runsv re-runs it into the crash mode.
echo crash > "$WORK/ctl/redku-shell"
before4=$(count 'redku-shell daemon')
sv term "$WORK/svc/redku-shell" || true
wait_count_ge 'redku-shell daemon' $((before4+3)) 120 || fail "redku-shell did not keep re-running after crashes (Restart=always), count=$(count 'redku-shell daemon')"
pass "Restart=always re-runs the daemon after a crash"

#### 5. ExecStop gating: qylock --prepare-stop fires only on a requested down.
echo run > "$WORK/ctl/redku-shell"
wait_stat redku-shell run || fail "redku-shell did not come back up in run mode"
before=$(count 'redku-qylock-activate --prepare-stop')
sv down "$WORK/svc/redku-shell"
wait_stat redku-shell down || fail "redku-shell did not stop on sv down"
wait_count_ge 'redku-qylock-activate --prepare-stop' $((before+1)) || fail "ExecStop hook did not fire on the requested down"
sleep 1
[ "$(count 'redku-qylock-activate --prepare-stop')" -eq $((before+1)) ] || fail "ExecStop hook fired more than once for one down"
pass "ExecStop hook fires on requested down only (finish -1 sentinel)"

#### 6. Restart=on-failure: clean self-exit parks and stays parked.
echo exit0 > "$WORK/ctl/redku-idle"
sv up "$WORK/svc/redku-idle"
wait_count_ge 'redku-idle start' 1 || fail "redku-idle never ran"
wait_stat redku-idle down || fail "redku-idle did not park on a clean exit (Restart=on-failure)"
sleep 3
[ "$(stat_of redku-idle)" = down ] || fail "redku-idle restarted after a clean exit"
pass "Restart=on-failure parks on clean exit and stays parked"

#### 7. timer translations fire their work on schedule.
wait_count_ge 'snapper-cleanup' 1 || fail "snapper-cleanup loop never ran"
sleep 3
[ "$(count 'snapper-cleanup')" -ge 2 ] || fail "snapper-cleanup loop did not repeat on its period"
pass "timer translations loop on their schedules"

#### 8. wait-for predicates (env, file, !-inverse).
. /repo/void/init/lib/wait-for
export REDKU_WAIT_BUDGET_SCALE=1
FOO=bar; export FOO
wait_env FOO 2 || fail "wait_env did not see an exported var"
unset FOO
if wait_env FOO 1; then fail "wait_env matched an unset var"; fi
touch "$WORK/afile"
wait_file "$WORK/afile" 2 || fail "wait_file did not see an existing file"
if wait_file "!$WORK/afile" 1; then fail "wait_file ! matched an existing file"; fi
rm -f "$WORK/afile"
wait_file "!$WORK/afile" 2 || fail "wait_file ! did not match an absent file"
pass "wait-for predicates behave"

#### 10. a user service wins over a same-named system service whose status is
####     unreadable to the Turnstile service user.
# The container leaves this as a dangling symlink until its system runit boots.
[ ! -L /var/service ] || rm -f /var/service
mkdir -p "$WORK/collision-svc/dbus" "$WORK/collision-svc/waiter" \
	/var/service/dbus/supervise
printf '%s\n' run > /var/service/dbus/supervise/stat
chmod 600 /var/service/dbus/supervise/stat
cat > "$WORK/collision-svc/dbus/run" <<'EOF'
#!/bin/sh
exec sleep 300
EOF
cat > "$WORK/collision-svc/waiter/run" <<'EOF'
#!/bin/sh
. /repo/void/init/lib/wait-for
wait_service dbus 5 || exec sv down .
printf '%s\n' started >> /tmp/rt/collision-events
exec sleep 300
EOF
chmod +x "$WORK/collision-svc/dbus/run" "$WORK/collision-svc/waiter/run"
: > "$WORK/collision-events"
chown -R nobody "$WORK/collision-svc" "$WORK/collision-events"
chpst -u nobody runsvdir "$WORK/collision-svc" >/dev/null 2>&1 &
CRSD=$!
wait_stat_at "$WORK/collision-svc" waiter run \
	|| fail "user waiter did not start past the unreadable system dbus status"
i=0
while ! grep -qxF started "$WORK/collision-events"; do
	[ "$i" -lt 80 ] || fail "user waiter did not observe the sibling dbus service"
	sleep 0.25
	i=$((i+1))
done
sv down "$WORK/collision-svc/waiter" "$WORK/collision-svc/dbus"
kill "$CRSD" 2>/dev/null || true
CRSD=
pass "user service dependency wins over an unreadable same-named system service"

#### 11. wait_env watches Turnstile's envdir and reloads it before exec.
echo run > "$WORK/ctl/redku-idle"
mkdir -p "$WORK/envsvc/redku-idle" "$WORK/delayed-env"
cp /repo/void/init/user/redku-idle/run "$WORK/envsvc/redku-idle/run"
cp /repo/void/init/user/redku-idle/finish "$WORK/envsvc/redku-idle/finish"
chmod +x "$WORK/envsvc/redku-idle/run" "$WORK/envsvc/redku-idle/finish"
delayed_before=$(count 'redku-idle start')
env -u WAYLAND_DISPLAY \
	TURNSTILE_ENV_DIR="$WORK/delayed-env" \
	REDKU_WAIT_WAYLAND=10 \
	runsvdir "$WORK/envsvc" >/dev/null 2>&1 &
ERSD=$!
sleep 1
[ "$(count 'redku-idle start')" -eq "$delayed_before" ] \
	|| fail "WAYLAND_DISPLAY-gated service started before the envdir value appeared"
printf '%s' wayland-delayed > "$WORK/delayed-env/WAYLAND_DISPLAY"
wait_count_ge 'redku-idle start' $((delayed_before+1)) \
	|| fail "WAYLAND_DISPLAY-gated service did not start after envdir publication"
grep -q '^redku-idle start wayland=wayland-delayed$' "$LOG" \
	|| fail "daemon did not receive the WAYLAND_DISPLAY loaded after the wait"
sv down "$WORK/envsvc/redku-idle"
kill "$ERSD" 2>/dev/null || true
ERSD=
pass "env-gated service observes a late Turnstile value before exec"

#### 12. a down-marked service stays parked until session-start publishes the
####     compositor environment and delegates the roster to the lifecycle owner.
mkdir -p "$WORK/session-lib" "$WORK/session-svc/redku-idle" "$WORK/session-env"
cp /repo/void/init/lib/wait-for "$WORK/session-lib/wait-for"
cp /repo/void/init/env/xdg-dirs "$WORK/session-lib/xdg-dirs"
printf '%s\n' redku-idle > "$WORK/session-lib/session-services"
cp /repo/void/init/user/redku-idle/run "$WORK/session-svc/redku-idle/run"
cp /repo/void/init/user/redku-idle/finish "$WORK/session-svc/redku-idle/finish"
touch "$WORK/session-svc/redku-idle/down"
chmod +x "$WORK/session-lib/wait-for" "$WORK/session-lib/xdg-dirs" \
	"$WORK/session-svc/redku-idle/run" "$WORK/session-svc/redku-idle/finish"
session_before=$(count 'redku-idle start')
env -u WAYLAND_DISPLAY \
	TURNSTILE_ENV_DIR="$WORK/session-env" \
	REDKU_INIT_LIB="$WORK/session-lib" \
	REDKU_WAIT_WAYLAND=10 \
	runsvdir "$WORK/session-svc" >/dev/null 2>&1 &
SRSD=$!
wait_stat_at "$WORK/session-svc" redku-idle down \
	|| fail "down-marked session service did not remain parked at runsvdir start"
sleep 1
[ "$(count 'redku-idle start')" -eq "$session_before" ] \
	|| fail "down-marked session service ran before session-start"
PATH="$WORK/bin:$PATH" \
	TURNSTILE_ENV_DIR="$WORK/session-env" \
	REDKU_INIT_LIB="$WORK/session-lib" \
	REDKU_USER_SERVICE_DIR="$WORK/session-svc" \
	REDKU_RUNIT_SESSION_SERVICES="$WORK/session-lib/session-services" \
	WAYLAND_DISPLAY=wayland-session DISPLAY=:9 \
	/repo/void/init/session/session-start
wait_stat_at "$WORK/session-svc" redku-idle run \
	|| fail "session-start did not bring the roster service up"
grep -q '^redku-idle start wayland=wayland-session$' "$LOG" \
	|| fail "roster daemon did not receive session-start's compositor environment"
[ "$(cat "$WORK/session-env/WAYLAND_DISPLAY")" = wayland-session ] \
	|| fail "session-start did not publish WAYLAND_DISPLAY"
[ "$(cat "$WORK/session-env/DISPLAY")" = :9 ] \
	|| fail "session-start did not publish DISPLAY"
[ ! -e "$WORK/session-env/PWD" ] \
	|| fail "session-start published excluded PWD"
[ ! -e "$WORK/session-env/TURNSTILE_ENV_DIR" ] \
	|| fail "session-start published an excluded TURNSTILE variable"
grep -q '^dbus-update-activation-environment --all$' "$LOG" \
	|| fail "session-start did not update the D-Bus activation environment"
ensure_event=$(grep -n '^redku-host session ensure --user$' "$LOG" | tail -1 | cut -d: -f1)
service_event=$(grep -n '^redku-idle start wayland=wayland-session$' "$LOG" | tail -1 | cut -d: -f1)
[ -n "$ensure_event" ] && [ -n "$service_event" ] && [ "$ensure_event" -lt "$service_event" ] \
	|| fail "session-start did not provision user services before starting the roster"

sv down "$WORK/session-svc/redku-idle"
touch "$WORK/session-svc/redku-idle/.redku-disabled"
disabled_before=$(count 'redku-idle start')
PATH="$WORK/bin:$PATH" \
	TURNSTILE_ENV_DIR="$WORK/session-env" \
	REDKU_INIT_LIB="$WORK/session-lib" \
	REDKU_USER_SERVICE_DIR="$WORK/session-svc" \
	REDKU_RUNIT_SESSION_SERVICES="$WORK/session-lib/session-services" \
	WAYLAND_DISPLAY=wayland-session \
	/repo/void/init/session/session-start 2>"$WORK/disabled-session.log"
sleep 1
[ "$(count 'redku-idle start')" -eq "$disabled_before" ] \
	|| fail "session-start resurrected a user-disabled service"
rm "$WORK/session-svc/redku-idle/.redku-disabled"

echo crash > "$WORK/ctl/redku-host"
PATH="$WORK/bin:$PATH" \
	TURNSTILE_ENV_DIR="$WORK/session-env" \
	REDKU_INIT_LIB="$WORK/session-lib" \
	REDKU_USER_SERVICE_DIR="$WORK/session-svc" \
	REDKU_RUNIT_SESSION_SERVICES="$WORK/session-lib/session-services" \
	WAYLAND_DISPLAY=wayland-session \
	/repo/void/init/session/session-start 2>"$WORK/failed-provision.log"
grep -q 'could not provision Redku user services' "$WORK/failed-provision.log" \
	|| fail "session-start did not log a provisioning failure"
echo exit0 > "$WORK/ctl/redku-host"
sv down "$WORK/session-svc/redku-idle"
kill "$SRSD" 2>/dev/null || true
SRSD=
pass "session-start publishes env and starts the down-marked roster"
#### 13. first-login provisioning adds a down-marked roster service after the
####     user's runsvdir already exists; session-start waits for supervision.
mkdir -p "$WORK/fresh-svc" "$WORK/fresh-env"
env -u WAYLAND_DISPLAY \
	TURNSTILE_ENV_DIR="$WORK/fresh-env" \
	REDKU_INIT_LIB="$WORK/session-lib" \
	REDKU_WAIT_WAYLAND=10 \
	runsvdir "$WORK/fresh-svc" >/dev/null 2>&1 &
SRSD=$!
fresh_before=$(count 'redku-idle start')
PATH="$WORK/bin:$PATH" \
	TURNSTILE_ENV_DIR="$WORK/fresh-env" \
	REDKU_INIT_LIB="$WORK/session-lib" \
	REDKU_USER_SERVICE_DIR="$WORK/fresh-svc" \
	REDKU_RUNIT_SESSION_SERVICES="$WORK/session-lib/session-services" \
	REDKU_TEST_PROVISION_DIR="$WORK/fresh-svc" \
	WAYLAND_DISPLAY=wayland-fresh \
	/repo/void/init/session/session-start
wait_stat_at "$WORK/fresh-svc" redku-idle run \
	|| fail "freshly provisioned session service did not start at first login"
wait_count_ge 'redku-idle start' $((fresh_before+1)) \
	|| fail "freshly provisioned roster service never ran"
grep -q '^redku-idle start wayland=wayland-fresh$' "$LOG" \
	|| fail "freshly provisioned service missed the first-login environment"
sv down "$WORK/fresh-svc/redku-idle"
kill "$SRSD" 2>/dev/null || true
SRSD=
pass "first login provisions and starts the full session roster"

#### 14. xdg-dirs renders Turnstile envdir files with no trailing newline.
mkdir -p "$WORK/xdgbin"
cat > "$WORK/xdgbin/xdg-user-dir" <<'EOF'
#!/bin/sh
printf '%s' "$HOME/Localized$1"
EOF
chmod +x "$WORK/xdgbin/xdg-user-dir"
printf 'XDG_PICTURES_DIR="$HOME/Imagens"\n' > "$HOME/.config/user-dirs.dirs"
out="$WORK/envdir"
PATH="$WORK/xdgbin:$PATH" /repo/void/init/env/xdg-dirs "$out"
[ -f "$out/XDG_PICTURES_DIR" ] || fail "xdg-dirs did not render XDG_PICTURES_DIR"
[ "$(cat "$out/XDG_PICTURES_DIR")" = "$HOME/LocalizedPICTURES" ] || fail "xdg-dirs value wrong: $(cat "$out/XDG_PICTURES_DIR")"
lastbyte=$(od -An -tx1 "$out/XDG_PICTURES_DIR" | tr -d ' \n' | tail -c2)
[ "$lastbyte" = 0a ] && fail "xdg-dirs wrote a trailing newline (envdir values must not have one)"
pass "xdg-dirs renders Turnstile envdir files"

#### 15. redku-host transients run beneath runsv with captured launch state.
mkdir -p "$WORK/caller-cwd"
cat > "$WORK/bin/transient-probe" <<'EOF'
#!/bin/sh
printf '%s\n' "$TRANSIENT_VALUE" > "$WORK/transient.env"
pwd > "$WORK/transient.cwd"
printf '%s\n' "$PPID" > "$WORK/transient.parent"
printf '%s\n' "$$" > "$WORK/transient.pid"
sleep 300 &
printf '%s\n' "$!" > "$WORK/transient.child"
wait
EOF
chmod +x "$WORK/bin/transient-probe"
probe_value="captured value with ' apostrophe"
(
	cd "$WORK/caller-cwd"
	REDKU_HOST_INIT=runit REDKU_USER_SERVICE_DIR="$WORK/svc" \
		TRANSIENT_VALUE="$probe_value" \
		/redku-host transient start transient-live -- "$WORK/bin/transient-probe"
) || fail "redku-host did not start the supervised transient"
i=0
while [ ! -s "$WORK/transient.child" ] && [ "$i" -lt 40 ]; do
	sleep 0.1
	i=$((i+1))
done
[ "$(cat "$WORK/transient.env" 2>/dev/null)" = "$probe_value" ] ||
	fail "supervised transient did not receive the caller environment"
[ "$(cat "$WORK/transient.cwd" 2>/dev/null)" = "$WORK/caller-cwd" ] ||
	fail "supervised transient did not start in the caller working directory"
probe_parent=$(cat "$WORK/transient.parent" 2>/dev/null)
[ -n "$probe_parent" ] && [ "$(cat "/proc/$probe_parent/comm" 2>/dev/null)" = runsv ] ||
	fail "supervised transient is not a child of runsv"
REDKU_HOST_INIT=runit REDKU_USER_SERVICE_DIR="$WORK/svc" \
	/redku-host transient is-active transient-live ||
	fail "supervised transient was not active"
probe_pid=$(cat "$WORK/transient.pid")
probe_child=$(cat "$WORK/transient.child")
REDKU_HOST_INIT=runit REDKU_USER_SERVICE_DIR="$WORK/svc" \
	/redku-host transient stop transient-live ||
	fail "supervised transient did not stop"
[ ! -e "$WORK/svc/transient-live" ] ||
	fail "supervised transient service directory remained after stop"
kill -0 "$probe_pid" 2>/dev/null &&
	fail "supervised transient process survived stop"
kill -0 "$probe_child" 2>/dev/null &&
	fail "supervised transient child survived stop"
pass "redku-host transient is supervised, stateful, and fully removed"

#### 16. manifest upgrade convergence: N starts its declared services; N+1
####     adds one service in each scope without another activation roster.
UP=$WORK/manifest-upgrade
mkdir -p "$UP/user" /etc/sv/manifest-system-n /etc/sv/manifest-system-n1 \
	/etc/runit/runsvdir/default /usr/share/redku
make_manifest_service() {
	dir=$1
	mkdir -p "$dir"
	cat > "$dir/run" <<'EOF'
#!/bin/sh
exec sleep 300
EOF
	chmod +x "$dir/run"
}
make_manifest_service "$UP/user/manifest-user-n"
make_manifest_service "$UP/user/manifest-user-n1"
make_manifest_service /etc/sv/manifest-system-n
make_manifest_service /etc/sv/manifest-system-n1
touch "$UP/user/manifest-user-n/down" "$UP/user/manifest-user-n1/down"
runsvdir "$UP/user" >/dev/null 2>&1 &
URSD=$!
runsvdir /etc/runit/runsvdir/default >/dev/null 2>&1 &
MRSD=$!
cat > /usr/share/redku/services.tsv <<'EOF'
id	scope	activation	systemd_unit	runit_service	user_disable_rule
manifest-user-n	user	session	-	manifest-user-n	preserve
manifest-system-n	system	boot	-	manifest-system-n	none
EOF
REDKU_HOST_INIT=runit REDKU_USER_SERVICE_DIR="$UP/user" \
	/redku-host svc reconcile --user ||
	fail "manifest N user reconcile failed"
REDKU_HOST_INIT=runit /redku-host svc reconcile --system ||
	fail "manifest N system reconcile failed"
wait_stat_at "$UP/user" manifest-user-n run ||
	fail "manifest N user service was not supervised and running"
wait_stat_at /etc/runit/runsvdir/default manifest-system-n run ||
	fail "manifest N system service was not supervised and running"
REDKU_HOST_INIT=runit REDKU_USER_SERVICE_DIR="$UP/user" \
	/redku-host svc --user disable --now manifest-user-n ||
	fail "could not record the explicit user disable"
wait_stat_at "$UP/user" manifest-user-n down ||
	fail "explicitly disabled manifest N user service stayed up"
cat > /usr/share/redku/services.tsv <<'EOF'
id	scope	activation	systemd_unit	runit_service	user_disable_rule
manifest-user-n	user	session	-	manifest-user-n	preserve
manifest-system-n	system	boot	-	manifest-system-n	none
manifest-user-n1	user	session	-	manifest-user-n1	preserve
manifest-system-n1	system	boot	-	manifest-system-n1	none
EOF
REDKU_HOST_INIT=runit REDKU_USER_SERVICE_DIR="$UP/user" \
	/redku-host svc reconcile --user ||
	fail "manifest N+1 user reconcile failed"
REDKU_HOST_INIT=runit /redku-host svc reconcile --system ||
	fail "manifest N+1 system reconcile failed"
wait_stat_at "$UP/user" manifest-user-n1 run ||
	fail "manifest N+1 user service was not supervised and running"
wait_stat_at /etc/runit/runsvdir/default manifest-system-n1 run ||
	fail "manifest N+1 system service was not supervised and running"
wait_stat_at "$UP/user" manifest-user-n down ||
	fail "manifest N+1 resurrected the explicitly disabled user service"
grep -qxF manifest-user-n1 "$UP/user/.redku-session-services" ||
	fail "manifest N+1 user service is absent from the generated roster"
if grep -qxF manifest-user-n "$UP/user/.redku-session-services"; then
	fail "explicitly disabled user service remained in the generated roster"
fi
pass "manifest N+1 starts new system and user services without reviving disables"

kill $RSD 2>/dev/null || true
echo "void-init live runit checks passed"
HARNESS_EOF
)

printf '%s' "$HARNESS" > "$HARNESS_PATH"
docker run --rm \
	-v "$ROOT:/repo:ro" \
	-v "$HARNESS_PATH:/harness.sh:ro" \
	-v "$HOST_BUILD/redku-host:/redku-host:ro" \
	"$IMAGE" sh /harness.sh
