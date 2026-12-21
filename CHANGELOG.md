# Changelog

Notable changes to this fork. Entries before Redku are Ryoku's history and stay
with upstream in git; this file starts at the fork.

## Unreleased

### Changed
- `redku doctor` is an order of magnitude faster: ownership probes read the
  local pacman database (with live-query fallback) instead of spawning
  `pacman -Qo` per file, report checks run concurrently, and the shell-load
  crash window is measured from the shell process start time.
- Workspace keybinds dispatch through a Rust provider verb over the
  compositor request socket instead of a shell pipeline, cutting keypress
  latency from roughly 15 ms to under 1 ms.
- The shell tray watcher is event-driven over D-Bus signals instead of
  polling, removing its idle wakeups almost entirely.
- Idle work across the shell daemon, Hub and shell-ui is event-driven
  instead of polled: hidden Hub pages park their timers and telemetry,
  the night-light watcher caches its target pid instead of scanning
  /proc four times a second, the settings watcher uses inotify with a
  polling fallback, mousemap and wm watchers block on events, and
  notification popups stop re-shaping text every frame.
- The bar's media widget no longer renders every vsync while music plays:
  the title marquee, EQ bars and vinyl step on timers instead of infinite
  animations, which on a 540 Hz panel cut the shell's playback CPU from
  about a quarter of a core toward the paused level. The reactor stream
  idles at 2 fps, vitals poll every 5 s when no panel shows them, and the
  voxtype status poll runs one process instead of a bash pipeline.
- shell-ui animations step at 16 ms instead of once per vsync (about 8x
  fewer frames per popup on high-refresh outputs).
- palette-bridge, the presence, lock-recovery, updates and backlight
  watchers block on events instead of waking several times a second.
- Volume keys compute the step in the shell daemon from a live level read
  instead of a bash, jq and awk chain. Brightness keys no longer stall up
  to 2 s on slow DDC monitors: the level is re-read in the background.
  Caps and Num Lock read the keyboard LEDs instead of forking a query.
- The notification history stays connected when another notification
  daemon (such as dunst) owns the bus name, instead of reconnecting every
  2 s and filling the shell log. Shell services back off reconnects up to
  30 s.
- The bar's EQ and title marquee share one 50 ms tick with pixel-
  quantized bar heights (the EQ now samples at 20 Hz instead of 30), so a
  playing track costs about 20 bar frames a second instead of 55.
- A GPUI bar rendered by `redku-shell-ui` (default on; set
  `REDKU_SHELL_UI_BAR=0` in the shell daemon's environment or disable the
  `bar` component in performance.json to keep the QML bar) draws the bar's
  media title and EQ, workspaces, clock, pinned tray items and battery
  from daemon topics only when something changes. The tray toggle opens
  the QML tray panel, and tray pins are shared with the QML bar through
  the daemon. cava runs only while something plays.
- The Hub keeps its pages prebuilt but holds no daemon subscriptions while
  it is hidden.
- The GPUI bar matches the QML qsbar in look and function: previous/
  play-pause/next transport glyphs act on the same player the title shows
  and the title opens the QML music panel, bar text uses JetBrainsMono
  Nerd Font with the QML sizes and the wallpaper/widget palette, pinned
  tray items stay in their own cell clear of the notification bell, and
  geometry is shared with the QML layout (zero- or multi-item trays,
  icon-only vitals, scale and bottom-bar configs).

### Fixed
- The shell daemon no longer spins two cores re-reading power-supply
  files when the UPower signal stream goes away (system bus or UPower
  restart); the auto power saver had the same loop.
- shell-ui memory no longer grows by about 4 MB per distinct notification
  image: images are decoded once at display size into a bounded cache.
- The tray icon cache no longer grows forever: icons are stored once by
  content at tray size (a 4 MB file becomes a few KB) and stale ones are
  pruned.
- The backlight watcher no longer forks a helper every 30 s on machines
  without a backlight.
- The night-light watcher no longer wakes every 2 s: it follows its
  state files with inotify and the backend process with a pidfd.
- The notification bell no longer shares the bar's tray cell: the QML
  slot reserves a minimum tray cell and the GPUI tray row aligns to it.
- The GPUI bar segments follow the live QML bar layout: the QML bar
  publishes its slot rectangles through the daemon (`bar-anchors`) and
  `redku-shell-ui` moves and resizes its layer windows when the layout
  reflows, so the tray icons stay next to the notification bell.
- Changing the wallpaper or theme (from the daemon, Hub or an external
  writer) now recolours the GPUI bar immediately; the daemon watches the
  palette files and republishes the settings frame.

## 0.1.0

The first Redku release: Ryoku's desktop, cut down to one machine and shipped as
one local package.

### Added
- `packaging/arch`, which builds `redku-desktop` from this checkout. The
  package carries the Go programs, the QML plugin and the base `~/.config`
  tree, and installs a Hyprland login entry. The package `provides`
  `redku-desktop-hyprland` and `redku-desktop-compositor`, so the doctor sees
  the bundle it cannot read through `provides`.
- `redku materialize`, which lays the packaged base tree into `~/.config`
  declaratively and prunes files a release stops shipping. `redku-bootstrap`
  runs it at first login.
- `bin/redku-budget`, which measures the idle desktop stack against the 250 MB
  RSS and 1% CPU target.

### Changed
- The installed surface is Redku: binaries, packages, XDG paths, unit names,
  catalogue ids and titles. `bin/redku-surface` is the codemod that defines the
  rename and is re-run after every upstream merge.
- The QML import namespace stays `Ryoku.Ui` (with `Ryoku.Blobs` and
  `Ryoku.Spatial3D` under `/usr/lib/qt6/qml/Ryoku`) because it is upstream's
  module path, not a user-facing name.
- Wallpapers are stills: `hyprpaper` paints the current one, the shell no longer
  renders an animated desktop, and the dynamic palette follows the wallpaper
  through matugen.
- The launcher catalog ships three variants (`main`, `hero`, `okshell`). A saved
  id from a retired style falls back to the default.
- The doctor no longer treats ryotunes as a required desktop package. Redku
  ships no repository that carries it, so an absent app is a note.

### Removed
- The distribution around the desktop: the ISO, the TUI and backend installers,
  the upstream pacman repository and its keyring, the release tree, the
  channel gates and the installer tests. There is no installation target and no
  upgrade channel.
- Compositor and shell surfaces beyond one desktop: the niri and Wayfire
  sessions are no longer offered, and the other shell trees (the inir and stage
  surfaces, the desktop widget set), the phone surface, the sidebar, the dock,
  the visualizer, the game bar, the app store, the VM manager, the AI panel and
  the assistant harness are gone.
- Bar styles other than `qsbar`, plus the compositor backdrop renderer, the
  in-shell wallpaper daemon and the retired agent harness. `redku` installs no
  agent service or configuration of its own.
- Laptop and peripheral features a desktop does not use: battery, brightness,
  DDC, easyeffects and the LV2 plugin sets.
