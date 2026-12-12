# ryoku/hub/

The settings backend, `redku-hub`: the data plane behind the Hub. The
frontend is the GPUI window `redku-hub-ui` (source in `rust/hub`),
opened with `Super + ,` or `redku-shell hub open`; the daemon spawns
and focuses it directly.

The QML Hub that used to live here (`quickshell/`) is retired and
deleted. The Go program under `backend/` stays as the frozen parity
spec for the Rust port in `rust/hub-backend`; do not extend it.

Everything the Hub edits is driven through the same seams the rest of
the desktop uses: `redku-hub` verbs for the desktop store, the shell
daemon socket for live settings/network/mouse state, and `redku-host`
for privileged account and system changes.
