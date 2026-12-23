# Redku

A trimmed Redku desktop for one machine: Arch Linux, Hyprland, the Quickshell
shell and the Hub. This repository is the single source of truth. It deploys
one way, into a live system; live machines are never the source.

Redku forks [Ryoku-dev/ryoku](https://github.com/Ryoku-dev/ryoku). There is no
ISO, no installer, no package repository and no support promise: the product is
one local Arch package that puts a working session on a box that already runs
Arch. `README.md` is the tour; `CONTRIBUTING.md` is the working loop.

## Cardinal rules

These are not negotiable. Most are enforced by the hooks in `.githooks/`.

1. **Organization is the point.** Every file and every folder has exactly one
   purpose. Before adding anything, search the repo first; if it already exists,
   reuse it. Never keep two copies of the same thing.

2. **A compositor's config is authored in that compositor's own language.**
   Hyprland is Lua modules under `ryoku/hyprland/`. One concern per file, and
   never a hand-written
   `hyprland.conf`. A standalone daemon or app that cannot read either keeps its
   own native config under its own directory (for example `hypridle.conf`,
   `matugen/config.toml`, `kitty.conf`); that is the only reason another config
   format exists. Nothing outside `ryoku/wm/` may name a compositor at all: ask
   capabilities.

3. **One concern per file.** A Lua module does one thing. A QML component is one
   component in one file. Split things out; do not pile unrelated logic together.

4. **The repo is the source of truth.** Deployment is one way: repo to
   `~/.config` (and a few system paths). Never hand-copy a live tweak back into
   the repo; change the repo and redeploy.

5. **Always pass the git hooks. Never bypass them** (`--no-verify` is
   forbidden), and wire them once in a fresh clone with
   `git config core.hooksPath .githooks`. Commit subjects read
   `[area] scope: imperative summary`, stay 72 characters or fewer, and end
   without a period. No em-dash, no authorship/attribution trailers, no filler.
   See `CONTRIBUTING.md`.

6. **Do not bury code in comments.** Code and config should read on their own.
   Comment the *why* when it is not obvious, never the *what*. Delete dead code
   instead of commenting it out. A file that is mostly comments is a smell.

7. **The desktop ships as one local package.** `packaging/arch/PKGBUILD` builds
   `redku-desktop` from this checkout: the Go programs, the QML plugin and the
   base config all build at package time. The package `provides`
   `redku-desktop-hyprland` and `redku-desktop-compositor` so the doctor's
   variant check is satisfied by the bundle. Never assume a build toolchain on
   the installed target.

8. **Every change must reach users.** A dev box runs the checkout; the installed
   box runs the package, and `redku materialize` lays the shipped base tree into
   `~/.config` while `redku doctor` reports drift. A user-facing config must be
   shipped by the package; user edits live in the `user_edits` overlay
   (`~/.config/redku/user_edits`), never in shipped files, and survive updates.
   A removed or renamed `shell.json` key needs a doctor reconciler.
   `bin/ryoku-dev-verify-delivery` enforces it.

## The surface rename

Redku keeps upstream's look and shape. Public names are Redku: the
binaries, the packages, the XDG paths, the titles and the docs.
`bin/redku-surface` is the codemod that defines the surface, and it is the
source of truth for what may be renamed.

- Keep the Go modules' directories and import paths (`ryoku/cli`, `ryoku/wm`,
  `ryoku/hub`, `ryoku/shell`, `ryoku/i18n`, `ryoku/palette-bridge`) and the QML
  namespace `Ryoku.Ui` with its install root `/usr/lib/qt6/qml/Ryoku` and the
  `libryoku-*` plugins beside it. Upstream owns those.
- Keep upstream URLs, the `Ryoku-dev` organisation, `ryoku.dev`, vendor trees
  and the third-party asset names the script protects.
- `bin/redku-surface --check` must report `0 files would change, 0 paths would
  move`. After every upstream merge, run it with `--apply`, run the gates, and
  fix anything it cannot express as a rule.

## Top-level map

| Path | Purpose |
|---|---|
| `ryoku/` | The desktop: the window-manager seam and the Hyprland config in Lua, the Quickshell surfaces, the Hub, the lockscreen, the CLI, the shared QML kit, app configs, brand assets. |
| `system/` | The machine-side pieces: units, hardware helpers, boot integration, package sets. |
| `packaging/arch` | The single `redku-desktop` package, its payload script and its login entry. |
| `tests/` | The shell, QML and packaging gates. |
| `bin/` | Repo tooling: the rename codemod, the budget check and the `ryoku-dev-*` verify scripts. |
| `.githooks/` | The commit and push gates every change must pass. |

`release/` and `docs/` are gone. This file and `README.md` carry what they said.

## Working notes

- The QML plugin builds `Ryoku.Blobs` and `Ryoku.Spatial3D` into the package's
  `/usr/lib/qt6/qml`.
- The dynamic palette follows `$XDG_STATE_HOME/redku-wallpaper`, written by the
  wallpaper picker; `hyprpaper` paints the still.
- `bin/redku-budget` measures the idle desktop stack against the 250 MB RSS and
  1% CPU target. Run it ten minutes after login on the live session.

<!-- prowl-agent -->
## Prowl project context

This repo has a Prowl index of its files, symbols, and how they connect. For any
semantic or structural question -- where code is, what it does, who calls it, or
what a change touches -- **run the read-only prowl CLI first**; do not grep or
read whole files just to locate things. Prowl reindexes what changed before each
query, so answers stay current and are cited to file:line, returned in one call
instead of a grep hit list you then open files to disambiguate.

| Question | First command |
|---|---|
| Map the repository | `prowl overview` |
| Locate a feature or concept | `prowl search "<question>"` |
| Locate a named symbol | `prowl find <name>` |
| Read one symbol's source | `prowl def <name-or-id>` |
| Inspect a file's structure | `prowl outline <path>` |
| Trace who uses a symbol | `prowl references <name-or-id>` |
| Size a change's blast radius | `prowl impact <path>` |
| Inspect uncommitted work | `prowl wip` / `prowl changed` |
| Read a located line range | `prowl peek <file:start-end>` |

Keep grep for exact literal or regex text and glob for filename patterns. CLI
output is token-lean TOON by default; add --format human|toon|json|markdown. If
your harness also wires Prowl as an MCP server, the same index is reachable
there; the CLI needs no server and is the first choice.
<!-- /prowl-agent -->

## Rust rewrite

The Go programs are being rewritten in Rust on the long-lived
`rewrite/rust-gpui` branch, in a top-level `rust/` Cargo workspace beside
the Go tree. Go stays buildable and shipped until a crate passes its
parity gate; only then does the binary cut over (packaging `build()`/
`stage.sh`, `deploy.sh`, CI) and that Go module freezes.

- **Drop-in contracts.** Same binary names (`redku`, `redku-host`,
  `redku-hub`, `redku-shell`, `redku-palette-bridge`,
  `redku-wm-hyprland`), subcommands, exit codes, socket paths and
  framings, stdout JSON shapes, and config locations. QML, Hyprland
  binds, units, and scripts keep working against either implementation.
  The Go test scenarios are the parity spec: mirror them in Rust tests
  (failing first), then the full Go suite per module before cutover.
- **Layout.** One crate per Go module, named `redku-*` from the start
  (bin/redku-surface would rename upstream-style crate names in `.rs`
  files; `redku-*` needs no such exceptions), plus internal shared
  crates where Go already
  shares (`redku-wm-protocol` types, `redku-support` helpers). Nothing
  outside the wm crate may name a compositor, same as Go.
- **Sequence.** i18n + palette-bridge first (proves vendoring, CI, and
  gates); then a GPUI runtime spike on a real Hyprland box (layer-shell
  output targeting, IME/text input, wgpu); then wm seam + provider, Hub
  window + `redku-hub`, the shell daemon, and CLI/doctor/host in slices.
  Shell GPUI surfaces wait on the spike. The QML lockscreen stays until
  a GPUI session-lock path is proven; layer-shell alone is not a lock.
- **GPUI pin.** Official `gpui =0.3.0` + `gpui_platform =0.3.0`
  (wayland feature), exact pair, upgraded together. Controls are
  hand-rolled on GPUI core first; a widget kit is evaluated after the
  spike, not before.
- **Crates.** Vendored for offline `makepkg` (committed `Cargo.lock`),
  like the Go vendor trees. Phase-1 crates are std-only. When they
  land: `zbus` pinned at 5.x (6.0 drops `blocking`) for D-Bus
  client+server, `tokio` only in the shell daemon, `toml` behind golden
  round-trip tests against BurntSushi output. In JSON/pkexec modes
  stdout carries JSON only; diagnostics go to stderr.
- **Python.** The Redux `setup.py` installer ports with the Hub phase;
  `adapter.py` waits on replacing its Python-only PhotonEngine backend.
  The Nautilus extension stays Python (PyGObject host) and QML-coupled
  test scripts stay until their subjects port.

| Task | Command (from `rust/`) |
| --- | --- |
| Test | `cargo test --workspace` |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| Format check | `cargo fmt --all --check` |
| Build | `cargo build --workspace` |

`rust/.cargo/config.toml` sets `build.build-dir` to
`${CARGO_HOME:-$HOME/.cargo}/redku/build/<workspace-path-hash>` so the
large intermediate artifacts (deps, incremental, build scripts) stay out
of the checkout and each worktree; final binaries remain in
`rust/target/release` for `deploy.sh` and the package. `cargo clean`
removes both; `PKGBUILD` overrides it with `CARGO_BUILD_BUILD_DIR` to
keep makepkg builds inside `$srcdir`. The release profile already
applies the safe min-sized-rust settings (`strip = "symbols"`,
`lto = "thin"`, `codegen-units = 1`); `opt-level = "z"` and
`panic = "abort"` are deliberately not set (desktop CPU performance and
normal crash handling).

Status: `redku-i18n` and `redku-palette-bridge` are ported with parity
tests (including the inotify ancestor-recovery cases). Known cosmetic
wire diffs vs Go: no `Date:` header, explicit `Connection: close`, and
close-delimited (not chunked) SSE bodies; statuses, bodies, ETag, and
SSE frames are byte-identical.

GPUI spike (2026-12-10, `rust/spike/`, prototype, not shipped): on
Hyprland 0.57.2 with two 2560x1440 outputs and RADV, layer-shell surfaces
render via wgpu, and per-output targeting by `DisplayId` works on both
monitors. Caveats found: `cx.displays()` order is unstable between runs
(match by bounds, not index); an L+R-anchored surface keeps GPUI's
explicit width instead of stretching, so bars must size from the
display bounds; Top-layer surfaces stack below fullscreen windows.
Keyboard input into a focused view works; IME composition is unverified
(no input method runs on the spike box, and synthetic keys never reach
the text-input commit path; the Hub phase must re-test that path
following GPUI's input example registration).

Phase 3 (wm seam + provider) is ported: `redku-wm-protocol` (wire types),
`redku-wm` (client, detection, compat scan, bind catalogue, reclaim), and
`redku-wm-hyprland` (all 13 verbs). Verified against live Hyprland and a
fake-compositor harness: caps/state/schema/session/binds/defaults are
parsed-equal to Go, apply's generated Lua files are byte-identical,
act argv is golden-equal across 38 cases, and watch frame sequences
match. Known cosmetic diffs: JSON floats render `1.0` where Go renders
`1` (parsed-equal), and `unhonored` is sorted where Go's map order is
nondeterministic. First external crates: serde/serde_json, regex, toml
(`preserve_order`). Packaging cutover (PKGBUILD/stage/deploy building
the Rust provider) happens per binary at its parity gate, not before.

Phase 4 (Hub) is ported: `redku-hub` backend (all 19 verbs; zbus 5
blocking for ASUS Aura), the GPUI Hub window (`redku-hub-ui`: Keybinds
legend, Bar Studio, Config get/set, Status; text entry via the
platform commit path with `window.handle_input` registration), and the
Redux installer as standalone `redku-redux-setup` (adapter.py stays
Python). Verified by a Go-vs-Rust parity harness (116/117 checks;
remaining diff is serde-vs-Go JSON error wording): stdout parsed-equal
per verb, stub argv logs equal, final file trees byte-identical
(matugen.json included). Known cosmetic diffs: JSON floats (`1.0` vs
`1`) in some payloads, io/serde error wording. Aura/QMK/OpenRGB
hardware paths are unit-tested, not live-verified (no hardware here).

Phase 5 (shell daemon) is ported: `redku-shell` (tokio; zbus 5):
lifecycle/supervision/dispatch, D-Bus services (StatusNotifierWatcher
tray, PolicyKit agent behind the `REDKU_POLKIT_AGENT=1` gate with the
byte-faithful PAM helper protocol, gnome-keyring SystemPrompter with
the DH/HKDF/AES gcr exchange), settings/theming/clipboard, and the
device topics (NetworkManager, MPRIS/calendar/weather, night
light/power profiles, keyboard/mouse capture). Verified by a
Go-vs-Rust socket parity harness (25/25: settings frames incl. caps
byte-equal, themePalette equal, `powerprofiles.state` equal, theme
catalog byte-identical, final store equal) plus 442 translated crate
tests. Integration fixes worth knowing: the sleep guard's blocking
login1 connection is created on a plain thread (zbus blocking cannot
start its runtime inside a tokio worker), and `block_on_with` hops to
the blocking pool when called from a worker (a spawned future
stranded in the blocked worker's local queue otherwise starves;
regression tested). Known deviations: presence, lock recovery, updates
and backlight are event-driven (inotify, condvar, deadlines, POLLPRI with
a 30 s fallback; shared primitives in `event_wake.rs`), and so is
nightlight (inotify on its state files, pidfd on the backend, a 60 s
safety scan for starts that touch neither); matugen and
clipboard thumbnails decode via ffmpeg subprocesses (Go's own
fallback path); tray icons are deflated 48 px PNGs.
Cosmetic: JSON floats (`1.0` vs `1`) in some payloads.

Phase 6 (Hub pages) is complete: every QML Hub page is ported to GPUI
(General, Users, Displays, Connections, Input, Graphics & Power,
Animations, Lockscreen, Window Manager, Layer Rules, Bar Studio,
Desktop, Controls, App Launcher, Sounds, Keybinds editor, App
Overrides, Window Rules, Performance, Session, Profile; 22 sidebar
sections in QML group order, pages lazily created on first open; the
phase-4 Keybinds legend slice is superseded by the full editor).
Persistence follows each QML page's own model (settings patch,
whole-store save, or its own JSON file: `launcher.json`,
`performance.json`, `profile.json`). Live-verified on a real session:
the Keybinds editor renders 105 binds from the Rust backend; General
and Connections render their daemon states honestly when no daemon
answers. Slice deviations were closed page by page (live subscriptions,
drag reorder, file pickers, modals, i18n) and documented per file
until done. The QML Hub is retired: `ryoku/hub/quickshell` is deleted,
the daemon's `hub open/close` speaks only to `redku-hub-ui`, and the
GPUI Hub is the shipped frontend (the Go hub backend under
`ryoku/hub/backend` stays as the frozen parity spec).

Packaging cutover (2026-12-11, `rewrite/rust-gpui`): `packaging/arch/PKGBUILD`
now builds six of the seven shipped programs from `rust/` (`redku-hub`,
`redku-hub-ui`, `redku-shell`, `redku-palette-bridge`,
`redku-wm-hyprland`, `redku-host`), and `stage.sh` installs them beside the
remaining Go binary (`redku`). The vendored `rust/vendor` tree (wired by
`rust/.cargo/config.toml`, `Cargo.lock` committed) makes the build offline;
`makepkg` unsets `CFLAGS`/`CXXFLAGS`/`LDFLAGS` in the Rust subshells so the
`cc` crate's C deps (ring, the wayland backend shim) avoid makepkg's
`-flto=auto`.

CLI cutover (2026-12-11, `rewrite/rust-gpui`): the `redku` CLI itself is
ported (`rust/cli/`: dispatcher, updater, doctor with all 122 reconcilers,
keyboard, keyring, security-key, plugin, importer, recovery, `wm use`)
and `packaging/arch/PKGBUILD` now builds all seven shipped programs from
`rust/`: no Go is built or shipped, and `go` left `makedepends`.
`ryoku/shell/deploy.sh` builds `redku`/`redku-host` with cargo too. The Go
tree (`ryoku/cli`, `ryoku/wm`, the frozen Go modules) stays as the parity
spec; its CI unit-test workflow remains as a spec gate, not a ship gate.

Phase 7 (shell surfaces) begins: `redku-shell-ui` (`rust/shell-ui/`)
is a new shipped binary rendering the OSD as GPUI layer-shell
surfaces (bottom volume/mic/brightness, top keyboard-layout, one set
per output). The daemon `osd` topic now carries volume/mic/preview
sequences (read back via wpctl after its own audio verbs; the QML
shell ignores the extra keys and keeps reading PipeWire), and
`redku-shell osd preview|volume|mic` republishes on request. The
daemon supervises `redku-shell-ui` as the `shell-ui` component
beside the QS shell (binary resolved via $REDKU_SHELL_UI_BIN, daemon
sibling, or PATH; disable via performance.json `disabledComponents`),
and sets `REDKU_SHELL_UI_OSD=1` in the QS environment so the QML OSD
stands down; without a resolvable binary the env stays unset and
QML keeps owning the OSD. The Quickshell shell remains shipped until
each remaining surface passes its gate. The clipboard surface
followed the same shape: dynamic per-output layer window opened by
the daemon `clipboard` toggle publish on the `clipboard-ui` topic
when shell-ui is enabled (QS routing otherwise), history/starred
panes from the daemon clipboard topic, fuzzy search, and copy/star/
delete over the daemon calls; `REDKU_SHELL_UI_CLIPBOARD=1` stands
the QML surface down. The GPUI notification popups followed in
shell-ui (per-output top-corner stack, Notifs.qml popup model
ported: dedup-then-front, TTL expiry, DND from shell.json, arrival
chime, compact/expand cards with actions), folding the daemon
service gate into shell_ui_enabled: the daemon owns the name
whenever shell-ui runs (background retry when another server such
as dunst already holds it), and REDKU_SHELL_UI_NOTIFICATIONS stands
both QS servers down (the resident Notifs singleton and the QSbar
panel's legacy store, which the bar slice rewires to the topic).
The GPUI launcher followed (shell-ui centred palette with the
apps/windows/calculator/actions providers ported: XDG desktop-entry
scan, fuzzy tiers with the frecency tiebreak persisted to
launcher-usage.json, wm-topic window rows hidden behind app rows,
`=`/numeric calc via redku-cmd-calc, `/` actions from the QML
catalog; daemon `launcher`/`menu app-launcher` verbs publish a
`launcher-ui` toggle when shell-ui is enabled, and
REDKU_SHELL_UI_LAUNCHER stands the QML launcher down, with the
global-shortcut and bar entry points forwarding to the daemon verb).
Slice deviations (crate header): no hero modes, action shelf, or
remaining providers (find/recent/media/web) yet. The slice also
fixed two latent bugs: TextField cursor/marked invariants now
survive programmatic text assignment (sanitize + set_text; a stale
cursor panicked the next keystroke), and view-requested window
closes are deferred to the OsdView poll (handle.update fails from
inside the closing view's own handlers; the clipboard surface had
the same latent Escape-close bug).
The GPUI power menu followed (shell-ui card with Lock / Log Out /
Restart / Shut Down / Cancel, Shut Down preselected; Super+Escape
rebound from `redku:quicksettings` to `redku:power`, forwarded by QS
to the daemon `power` verb's `power-ui` toggle when shell-ui owns
it, Hub fallback otherwise; destructive items route through the
existing confirm dialog via `confirm.request`, Lock runs the daemon
lock verb). The confirm dialog's own close had the same deferred-
close bug and now uses the poll-dropped pattern too.
The Hub preloads resident: the daemon supervises `redku-hub-ui
--preload` (the `hub` component) with its window parked on
`special:hub` by window rule; `hub open` signals show over
`redku-hub-ui.sock` and summons it to the current workspace (14 ms
measured, vs ~250 ms cold spawn), `hub close` parks it back with
window.hide, and the process survives window close under
`QuitMode::Explicit` (destroyed windows recreate on next open).
Preload mode also pre-builds every Hub page at startup (constructors
load synchronously through the backend; Graphics & Power measured
1.18 s, Window Manager 348 ms, so first visits now paint instantly,
and idle CPU stayed ~0 with all pages resident). Shell-ui warms
every dynamic surface the same way (hidden create+drop at startup
for launcher, clipboard, power menu, confirm, and popup windows;
all first opens measured ≤45 ms in a fresh process).
The daemon notification server landed next:
with `REDKU_NOTIFICATIONS_DAEMON=1` in its environment it owns
`org.freedesktop.Notifications` (zbus), tracks records in memory,
streams `{notifications:[...]}` frames on the `notifications` topic,
and serves close/clear/invoke/state socket calls; the QS env gains
`REDKU_SHELL_UI_NOTIFICATIONS=1` only under the same gate, standing
the QML NotificationServer down via a Loader. The extra env gate
folds into shell_ui_enabled when the GPUI popups land. Known slice
deviations (documented in the crate header): text-glyph icons, unit
UI scale, surfaces keep their input region while transparent, and
external volume changes appear only on daemon republishes.

Upstream sync (2026-12-17, vs `upstream/unstable-dev` `6e4ca03c8`, base
`0bf11741b`): of 1457 upstream commits most are other-compositor/distro/
installer/lane work Redku trimmed. Ported into the rewrite: the `wm locks`
verb (`redku-wm` client + Hyprland provider) with the QML LockKeys OSD
chain; Steam process-tag/tearing/game-mode Lua; `redku-monitor`
mirror-name, empty-output, settle and two-pass resolve fixes; systemd-oomd
memory protection (`system/memory/` + manifest + packaging); matugen
`primary` border colour, ZapFast excluded (no such app), Zed scopes and
the `-0.03` dark-lightness baseline; palette-bridge stuck-removal ledger;
doctor portal empty-source-mask, retired-compositor `user_edits` shelving,
QML-cache pruning and checkout-first lockscreen source; hub transactional
rollback for desktop/output/icon-theme saves, lock design applied only
after the admin password (`admin-prompt`), icon-theme gsettings sync,
cursor gsettings sync and Firefox-first browser fallback; `snapshots keep`
in `redku-host`; keyboard layout slots 3/4 preserved across edits; atomic
profile writes; and small QML fixes (eyebrow elide, fog glyph, deferred
reads, Wm screen guard, `data:` cover art, colour-role fallback, Bluetooth
link progress, VPN view stability, ryoshot letter keys, volume step/snap).
Known remaining upstream items are listed in the sync report; GPUI
lock-key OSD and the volume-step settings slice wait on the dirty
shell/control work.

Second sync pass (2026-12-17): doctor Quickshell Qt-compat probe and
wm-plugin `inspect`/runtime-mismatch (provider roster split, config-tree
shipped-provider/restart nuance); `windowPlace` capability; plain
storage-limit wording; BtLink adapter parameter; Super+comma NoDisable
(legend, catalogue, disabled-set filtering, Hub page, `hub open` bind);
Cloudflare WARP row; compgen-free hardware scripts; hub transactional
rollback for Starship and theme-state saves (now fallible); phone
enable/disable rollback; `desktop keybind add|remove`; `audio`
open contract namespace (`volumeStep` validated, unknown keys kept)
with daemon `audio set-step` + `redku-volume set-step`; Bluetooth
mouse stable ids; nightlight systemd-run scoping, schedule
reconcile-on-change and boot-marker drop; sleep-guard backoff with a
shared login1 bus and reconnect wake; tray ready-only publishing,
identity-checked removal, NameHasOwner dead-owner drop and
match-before-claim; touchpad pointer speed (store field, provider
push, Hub row); number-row-by-key respelling (provider + legend +
Hub display); quick-settings top-right migration (doctor marker,
new defaults); compat-free monitor/brightness DDC memory with
restore serialization and nightlight restore retries; launcher
weather as a shell-service view with `tempC`; GPUI tiling chips
(applied-first, workspace fallback), animation preset re-probe with
row Reset/Reset-all/apply-curve, shortcut Swap, stale unhonored
reasons, launcher entries (`apps entries` backend + Hub section),
enterprise Wi-Fi (802-1x daemon profile, username on stdin) and the
captive-portal opener. Deferred deliberately: the `performance.json`
look-key retirement (the dirty decoration.lua still owns those keys),
the Advanced-toggle removal (a live GPUI feature here; upstream
removed it with the Lithic rebuild), install-reason flipping (no
`[redku]` repo to bound scope), and the GPUI lock-key OSD.

Deferred-items pass (2026-12-17): the GPUI lock-key OSD landed
(daemon `lockkeys` module: wm-locks flip detection for caps/num,
sysfs LED reads for scroll, fn/win polling; publishes the osd
topic lock frame; shell-ui renders the lock card; QML LockKeys
retired, OsdFeed consumes the frame, binds call `redku-shell osd
lock`). Daemon volume up/down route through `redku-volume`
(mute stays wpctl). The performance.json look keys retired:
doctor carries reduceMotion/motionSpeed into `theme.motion` and
a true disableBlur/disableShadows into Window style plus
`theme.effects`, then drops the retired keys (liveWallpaper60
and pauseLiveWallpaperWhenFullscreen included); decoration.lua
blur/shadows follow Window style plus low power; QML Perf/Motion
read Tokens' theme.motion/effects; the Hub Performance page
loses the retired rows and the Animations page gains the
shell-motion card (reduce, speed, panel glass/shadows writing
`theme.motion`/`theme.effects`). The global Advanced toggle and
the hub.toml `advanced` key are gone (doctor drops the line;
schema pages always show their advanced rows; the GPU page's
risky-tunable toggle stays). Install-reason flipping is bounded
by the `[redku]` repo list when configured, else redku-/ryoku-
prefixed packages the desktop requires. ZapFast gained a matugen
template wired like Sidra. Still open from upstream sync:
wm.<provider>.settingsWindow retirement.

Performance pass (2026-12-19, gauntlet audit, branch
`perf/gauntlet-fixes`): the dominant desktop cost was the QML bar while
media plays (qs median 26 ticks/s, about a quarter of a core, vs about 0
paused), because vsync-paced animations render at 540 Hz on DP-1. Fixed:
MprisWidget marquee/EQ/vinyl on timers, ParticleStream mode-7 dormant
tick, vitals cadence split, one-process voxtype poll (no latency claim,
about 1.04x; the win is forks); shell-ui animations paced at 16 ms (no
`request_animation_frame`, guarded by a test); palette-bridge self-pipe
(69.9 to 0.0 wakeups/s); daemon pollers on events; in-process volume grid
with a live wpctl read; brightness DDC read-back moved off the press
path (bus 9 `getvcp` takes about 6.1 s); lock keys from sysfs LEDs;
subscription exits logged by topic and reason with a global budget; QML
reconnect backoff; and the notifications topic now installs when the bus
name is taken (dunst), which was the 2 s PeerClosed loop. The GPUI bar
port has its first slice: daemon `bar-media` topic (`bar_media.rs`,
single cava owner, subscriber-gated, backoff) and the shell-ui media
segment (`bar.rs`), plus workspaces (`bar_workspaces.rs`) and clock
(`bar_clock.rs`), all behind `lifecycle::bar_enabled()`
(default on; `REDKU_SHELL_UI_BAR=0` or the `bar` disabled component opts
out to the QML bar). Later in the pass: the daemon's
power-sounds and auto power saver loops spun on a closed UPower channel
(about 200% CPU whenever the stream ended; select branches are now
gated), shell-ui's anon growth was GPUI's unbounded path-keyed image
cache holding full-size notification images (`thumb.rs`: decode at
display size, LRU 64, evict on prune), and the tray cache is content-
hashed, 48 px, deflated and pruned (`tray_icon_cache.rs`). Measured in a
nested Hyprland rig (two headless outputs at 540/240 Hz, the stack in a
user+PID namespace with stubbed hardware, reduce-motion off, media
playing): stack CPU 228.9% at `c0a74aca9` to 5.9% (qs 23.6% to 5.8%), and
3.7% with the GPUI bar on; 20 distinct notification images grow shell-ui
anon by 6 MB instead of 93 MB. Then: tray and battery GPUI segments
(`bar_tray.rs`, `bar_battery.rs`, daemon `battery` topic in `battery.rs`,
pins owned by the daemon tray and relayed to QML, tray panel opened over
the `shell-surface` relay), slot geometry ported from `BarSlot.qml`
(`bar_geom.rs`), cava gated on playing with condvar parking, one 50 ms
EQ/marquee tick on both the QML and GPUI media segments, and Hub
subscriptions gated on visibility with every page still prebuilt.
Steady-state rig numbers (75 s settle, 30 s window, playing): qs 24.1 to
24.7% at `c0a74aca9`; qs 1.8 to 3.0% with the gate off; qs plus shell-ui
2.3 to 2.5% with the GPUI bar (about 10x). Paused: qs 0.07%, daemon
and shell-ui 0.00%. Decided, not deferred: bar panels and the control
center stay QML-hosted (WP10 d allows it). Closed panels cost nothing
(paused stack: qs 0.07%), and qs cannot be retired by a bar cutover
anyway: it hosts 378 QML files (about 76,600 lines; panels and control
center are 16,300 of them), including the launcher and overview. The
GPUI bar is the default after the 2026-12-20 request; `REDKU_SHELL_UI_BAR=0`
in the daemon env (or `bar` in performance.json `disabledComponents`)
returns the QML bar. Its steady playing cost is close to the tuned QML
bar's (2.3 to 2.5% vs 1.8 to 3.0%), so keep measuring before changing the
default again. Bar parity pass (same day, gauntlet run
`20261220-170431`): media transport glyphs and panel click through the
daemon `music.transport`/`music.panel` relays (request semantics for
one-shot verbs, toggle for panels), `bar_style.rs` resolves the QML
palette chain (named theme, wallpaper `colors.json`, base, widget fills,
seal) and the JetBrainsMono Nerd Font tokens, `bar_geom.rs` shares the
vitals/tray/status slot model with `BarSlot.qml` (minimum one tray cell,
TextMetrics vitals at 100 GB/100%), and `settings.rs` watches the palette
files so any writer (including hub-backend) refreshes the GPUI bar.
`bar_anchors.rs` and the `bar-anchors` topic carry the QML bar's live slot
rects to `redku-shell-ui` (`bar_geom::anchors_slots`), which moves its
layer windows with the vendored `Window::set_layer_margin` when the bell
or layout shifts.

Launcher responsiveness (2026-12-23): the OsdView poll parks with no
deadline when idle, so a view-requested close that only set its pending
flag waited for an unrelated topic frame (Escape, Enter and clicks looked
dropped). Every one-shot surface now closes through
`Shared::request_close`, which wakes the poll (measured 12 to 16 ms from
Escape or Enter to unmap). The launcher re-ranks on each keystroke
(`LauncherModel::set_query`) instead of on its 90 ms tick and keeps the
top row selected while typing (`pinned_top`; only arrows or real pointer
motion pick another row, which is then followed by key), Escape closes
at once (SearchRow.qml parity), and `spawn_detached` reaps its child.

`redku-host` detection slice (2026-12-11, `rewrite/rust-gpui`): a new
`rust/host/` crate ports the dispatcher and the detection verbs (`init`,
`pkgmgr`, `snapshots [create <desc>]`, `repo channel`), mirroring
`ryoku/cli/internal/host` (`command.go`, `host.go`, `detect.go`,
`snapshots.go`, `repo.go`) verb for verb, including the byte-exact `Usage`
string and the `%q` override-error text. Later slices port `power` (init
routing + `redku-power` forwarding), `network` (helper forwarding with
`pkexec` escalation, gated on `Config.UID`/`UIDSet`), `initramfs`
(pkexec re-invoke or the manager's mkinitcpio/dracut/xbps-reconfigure
backend), and `time`/`keymap` (systemd via `timedatectl`/`localectl`;
runit via `rc.conf` and the X11 keyboard config), mirroring `power.go`,
`network.go`, `initramfs.go` and `system.go`. `auth` (`fingerprint`
status/set over the PAM stacks carrying `pam_fprintd_grosshack.so`,
including the `/usr/lib/pam.d` vendor-seed and edited-copy-keep paths) is
also ported, mirroring `auth.go`; and `session` (`start` execs the runit
`session-start` helper in place or drives systemd's
`dbus-update-activation-environment` / `redku-power-cutover` /
`systemctl try-restart` chain) is ported, mirroring `session.go`, while its
`ensure`/`check`/`fix-wrappers` subcommands stay in Go's `turnstile.go`.
`capabilities` (one JSON object with the package manager, init, snapshots,
AUR, and account-management/storage capabilities, including the
`fedoraTablePath` dnf swap and the five `usersCapability` permission specs) is
ported, mirroring `capabilities.go` and the `users.go` helpers it reads.
`app` (launch a command in a unique `app-redku-<label>-<hex>.scope` unit via
`systemd-run`, or as a detached child on runit, scrubbing the QUICKSHELL crash
environment around the launch) is ported, mirroring `app.go`; `inhibit` (exec
`systemd-inhibit`/`elogind-inhibit` in place so login1's PID agrees) mirrors
`environment.go`'s `Inhibit` and `envName`; and `transient` (systemd
`systemd-run` scope/service and runit service directories with `sv` probing)
mirrors `transient.go`. The
remaining verbs have since landed: `svc` and `pkg` with their parity
harnesses, then `phone` and `users` (the last slice). The crate is wired
into `packaging/arch/PKGBUILD`/`stage.sh` and the shipped `redku-host` is
the Rust binary; the Go module is frozen.

<!-- prowl-agent:map -->
## Prowl project map

Auto-generated from the Prowl index, refreshed on each `overview`/`init`. Prefer retrieving from Prowl (and reading the cited files) over grepping or relying on training memory; this is the current shape of the repo.

- size: 2914 files, 76330 symbols, 8621 edges (resolved 2678, external deps 4908, unresolved 1035)
- languages: go:1602 qml:654 bash:217 javascript:154 markdown:60 lua:48 json:43 cpp:36
- subsystems: ryoku/shell(455,qml) · ryoku/hub(57,qml) · ryoku/ui(57,qml) · ryoku/shell(19,css) · ryoku/hyprland(18,lua) · ryoku/lockscreen(16,qml) · ryoku/shell(15,json) · ryoku/shell(13,generic)
- entrypoints: ryoku/shell/quickshell/shell/shell.qml · ryoku/hub/quickshell/pages/InputPage.qml · ryoku/hub/quickshell/pages/AnimationsPage.qml · ryoku/hub/quickshell/pages/DisplaysPage.qml · ryoku/hub/quickshell/pages/LauncherPage.qml · ryoku/hub/quickshell/pages/ProfilePage.qml · ryoku/hyprland/hyprland.lua · ryoku/hub/quickshell/pages/KeybindsPage.qml · (+153 more)
- central files (most depended-on): tests/qylock-auth-retry/imports/Quickshell/Quickshell.qml · ryoku/ui/Singletons/Tokens.qml · ryoku/lockscreen/qylock/themes/clockwork/orbital/i18n/I18n.qml · ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar/Theme.qml · ryoku/shell/quickshell/shell/services/Perf.qml
- read these guides first: README.md · AGENTS.md · CONTRIBUTING.md

Depth on demand: `prowl find|def|outline|references <name>`, `search <text>`, `context search "<question>"`, `sketch <ui>`.
<!-- /prowl-agent:map -->
