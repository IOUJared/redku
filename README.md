<div align="center">

# Redku

**力と美のために** &middot; *For the sake of power and beauty.*

A trimmed Redku desktop for one machine: Hyprland, the Quickshell shell, the
Hub, and nothing else.

</div>

Redku is a fork of [Ryoku-dev/ryoku](https://github.com/Ryoku-dev/ryoku) that keeps the
desktop and cuts the distribution. There is no ISO, no installer, no package
repository and no support promise. It is one local Arch package that puts a
working Hyprland session on a machine that already runs Arch.

## What it is

- **Hyprland only.** The compositor seam ships the Hyprland provider and its
  config tree; the session, the doctor and the login entry know nothing else.
- **One bar, one shell.** The `qsbar` bar style, the launcher, the overview,
  the lock screen, the OSD, notifications, clipboard, capture and the
  confirmation surface. The other bar styles, the dock, the sidebar, the chat
  panel, the visualizer and the game bar are gone.
- **The Hub.** Every setting the desktop has lives in one window: displays,
  input, window and layer rules, keybinds, animations, the lock screen, the
  launcher, the bar, themes, GPU, performance and session.
- **The palette.** Ten named colour schemes plus `Default` and `Wallpaper`,
  which follows the current wallpaper through matugen. `hyprpaper` paints the
  still; the in-shell wallpaper renderer is gone.

## What it is not

No battery, Wi-Fi or touchpad handling that a desktop does not need, no live
wallpaper, no app store, no VM manager, no AI panel, no interface translations
beyond English. The runtime goal is a desktop stack at or below 250 MB RSS and
1% CPU ten minutes after login.

## Install

Redku is a local package. It assumes an Arch box with a working graphical
stack; it does not bring its own bootloader, kernel or display manager.

```bash
git clone https://github.com/IOUJared/redku.git
cd redku/packaging/arch
makepkg -si
```

The package installs:

| Path | What |
| --- | --- |
| `/usr/bin/redku`, `redku-host`, `redku-hub`, `redku-shell`, `redku-palette-bridge`, `redku-wm-*` | the compiled programs (the Rust rewrite plus the Go `redku`/`redku-host` pair), and the shell and hardware helpers |
| `/usr/share/redku/config` | the base `~/.config` tree |
| `/usr/lib/qt6/qml/Ryoku` | the native QML modules (`Ryoku.Blobs`, `Ryoku.Spatial3D`, `Ryoku.Ui`) |
| `/usr/share/wayland-sessions/redku.desktop` | the login entry |

`redku materialize` lays the base tree into `~/.config`. The first login does it
through `redku-bootstrap.service`, so a fresh install is complete after one
sign-in. Then log out and pick **Redku** in the greeter.

The QML module namespace is still `Ryoku.Ui`; that is upstream's import path and
the surface rename leaves it alone.

## Keys

| Keys | Action |
| --- | --- |
| `SUPER + Return` | terminal |
| `SUPER + Space` | launcher |
| `SUPER + comma` | Hub (settings) |
| `SUPER + Escape` | quick settings, which opens the Hub |
| `SUPER + W` | wallpaper picker |
| `SUPER + Tab` | overview |

## Layout

| Path | What lives there |
| --- | --- |
| `ryoku/hyprland` | the compositor config, in Lua modules |
| `ryoku/shell` | the Quickshell surfaces, the shell bus, matugen |
| `ryoku/hub` | the settings backend (its QML pages are retired; the GPUI Hub lives in `rust/hub`) |
| `ryoku/cli` | the `redku` command, the doctor, updates |
| `ryoku/wm` | the compositor seam and its providers |
| `rust/` | the Rust rewrite of the Go programs (see AGENTS.md, "Rust rewrite") |
| `ryoku/ui` | the shared QML kit |
| `ryoku/apps` | the default application configs |
| `system` | units, hardware helpers, boot integration |
| `packaging/arch` | the single `redku-desktop` package |
| `bin/redku-surface` | the rename codemod, which defines the surface |
| `bin/redku-budget` | the idle RSS/CPU budget check |

## Working on it

```bash
# Rust workspace (most shipped programs): fmt, clippy, and the parity tests
(cd rust && cargo fmt --all --check)
(cd rust && cargo clippy --workspace --all-targets -- -D warnings)
(cd rust && cargo test --workspace --locked --offline)

# Go: the still-shipped CLI pair plus the frozen modules kept as spec
# (ryoku/shell/ipc, ryoku/hub/backend, ryoku/palette-bridge are superseded
# by their Rust ports; ryoku/wm and ryoku/i18n stay as ryoku/cli deps)
for m in ryoku/cli ryoku/hub/backend ryoku/shell/ipc ryoku/wm \
         ryoku/palette-bridge ryoku/i18n; do (cd "$m" && go test ./...); done

# shell, QML, delivery and packaging gates
for t in tests/*.sh; do bash "$t"; done
bin/ryoku-dev-verify-qml-bindings
bin/ryoku-dev-audit-shell-binds --check
bin/ryoku-dev-verify-delivery
bin/ryoku-dev-verify-pkgbuild-deps

# the surface rename must be a no-op
bin/redku-surface --check
```

`bin/redku-surface` renames the installed surface after every upstream merge and
must report `0 files would change, 0 paths would move`. Anything it wants to
change is either a missed rename or new upstream text that needs a rule.

## Upstream

Redku forks [Ryoku-dev/ryoku](https://github.com/Ryoku-dev/ryoku). `origin` is
this fork, `upstream` is `Ryoku-dev/ryoku`. The ritual per merge: merge `upstream/main`,
re-run `bin/redku-surface --apply`, run the gates above, then push.

## License

GPL-3.0-or-later, inherited from upstream. Third-party pieces keep their own
licenses: the Discord theme is MIT, the palette bridge is MIT. Copyright and
author history stay with upstream.
