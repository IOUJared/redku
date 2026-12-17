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
