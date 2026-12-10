# ryoku/shell/

The Redku desktop shell: the bar, panels, launcher, and screenshot tool that run
on top of the Hyprland config in `ryoku/hyprland`. It ships in the `redku-desktop`
package as the base config under `/usr/share/redku/config`, which
`redku materialize` copies into `~/.config`.

## Layout

- `ipc/` The control plane: one Go program, `redku-shell`. As `redku-shell daemon`
  it supervises the Quickshell components, starts the clipboard helpers (the
  selection watcher and the selection keeper) and the wallpaper helpers, and
  listens on a single Unix socket. As `redku-shell <command>` it is a
  thin client that forwards a command to that socket; Hyprland keybinds use it.
- `quickshell/` The hand-written QML UI. `shell/` is the one consolidated
  surface host: the frame bars in the `qsbar` style, the launcher, the workspace
  overview, the OSD, notifications, clipboard, capture and confirm surfaces, and
  the bar panels. Its `Singletons/Config` watches `~/.config/redku/shell.json`,
  so Redku Settings retunes the live appearance without a reload. Beside it sit
  the small single-purpose hosts: `keys/` and `keys-hint/` (the shortcut
  cheatsheet), `ryoshot/` (capture and beautify), `welcome/` (first run),
  `ryopin/` (pinned windows), `reload-cover/` (the reload splash) and `plugins/`
  (the third-party widget loader). These render the shell; they hold no daemon
  logic.
- `plugin/` `Ryoku.Blobs`, the packaged C++/QML SDF module used by the frame and
  active edge surfaces. `build.sh` builds it onto a QML import path.
- `matugen/` Palette generation from the current wallpaper (the kitty palette, the
  Hyprland colors, and the shell visualiser palette at `~/.cache/redku/colors.json`).
- `qt6ct/` The Qt platform theme config (`qt6ct.conf`): the icon theme
  (`Papirus-Dark`) and Fusion style for Qt apps. GTK apps are themed by the
  Hyprland autostart (`gsettings color-scheme`), not a shipped file.
- `systemd/` The user session target.

The session entry runs `redku-power-cutover session-start`. It binds the shared
user services to the foreground login1 session under a sleep guard, then starts
the shell, idle timers, lid owner and wallpaper in that order. An inactive
session is secured and observed instead of taking ownership.

## The IPC

Everything that controls the shell goes through `redku-shell`, so there is one
socket and one place that knows how to talk to the components:

| Command | Effect |
|---|---|
| `redku-shell daemon` | supervise the persistent components, clipboard history and wallpaper workers, then serve the socket |
| `launcher`, `overview`, `clipboard`, `settings`, `quicksettings`, `notifications`, `cheatsheet`, `screenshot` | open the matching shell surface on the active monitor; `settings` and `quicksettings` both open the Hub |
| `menu <app-launcher\|quick-settings\|screenshot>` | the older spelling of the same surfaces |
| `plugin <id>` | open a third-party bar widget's surface |
| `bar <list\|catalog\|move\|show\|hide\|set\|position\|form\|defaults\|settings>` | read and retune the frame bar |
| `lock` | lock the screen with qylock |
| `suspend` | from the active login1 session, require compositor-secure qylock, release its sleep block, then ask login1 to suspend |
| `unlock-prepare session <id>` | internal qylock handoff: require this daemon to own the named active session, acquire the hard block, and reject unlock while login1 is entering sleep |
| `theme [<scheme>\|catalog]` | select a palette by name, or list the catalogue |
| `wallpaper [set <path>]` | change the wallpaper and retheme |
| `gtk apply <light\|dark>` | write the GTK colour scheme for the session |
| `voice` | toggle Voxtype transcription and its live mic surface |
| `powerprofiles <state\|set PROFILE>` | read or set the power profile |
| `reload`, `status`, `ping`, `quit` | manage the daemon |

The daemon resolves the active monitor itself, so the client and the keybinds stay
dumb. Build it with `go build` in `ipc/`; the binary belongs on `PATH` as
`redku-shell`.

### Mouse remapping

The Hub's Input > Mouse tab talks to the daemon through `mouse.state`,
`mouse.map`, `mouse.capture`, and `mouse.test`. Bindings live in
`~/.config/redku/mousemap.json` and take effect immediately. The embedded
catalogue gives common Logitech, Razer, SteelSeries, Corsair, Glorious and Zowie
mice their model names and printed button labels; unknown mice keep the same
capability-based generic path.

MMO mice can publish their numbered side grid on a keyboard-class evdev
interface. The daemon pairs only a sibling of an already-classified physical
mouse, grabs that interface only when one of its keys is bound, and replays every
unbound event through its uinput clone. A macro binding is an ordered list of
key-down, key-up, tap and delay steps with a repeat count. It runs asynchronously
and can either finish after the source button is released or cancel and release
held keys.

## Dependencies

Beyond Hyprland, quickshell, `go` (to build `redku-shell`), and cmake + ninja +
qt6-shadertools (to build the `Ryoku.Blobs` plugin), the shell calls its own
`redku-cmd-*` helpers (brightness, night light, OCR, QR, recording, radio) and
the usual Wayland tools: `wl-clipboard` (`wl-copy` sets the selection for
captures and history picks; the daemon watches the clipboard itself),
`wl-clip-persist`
(keeps the selection when the app that copied closes), `imagemagick`
(wallpaper thumbnails), `hyprpicker`, `hypridle` (idle), and, on hardware that
wants them, `brightnessctl` (laptop backlight) and `upower` (battery state);
`wireplumber` (`wpctl`), `pipewire-pulse`
(`pactl` voice-call state and mic source), `cava` (music, mic, and desktop visualizers), `playerctl` (media keys),
`jq`, `glib2` (`gio`), `curl` (weather and LocalSend), and `python`/`openssl`/
`libnotify`/`xdg-utils` (the LocalSend file stash and opening stashed files).
The frame-surface tools use `grim`/`slurp`, `hyprpicker`, `curl`/`jq`, `mpv`,
`tesseract`, `zbar`, `gpu-screen-recorder`, and the night-light backend
(`hyprsunset` on Hyprland, `wlsunset` on niri, reached through the wm seam).
The ``Super+` `` voice dictation drives `voxtype` (optional, from `voxtype-bin`)
for the transcription and `wtype` to type it into the focused app; pick the
engine and model in Redku Settings' Dictation page.
The keybinds open `kitty` (terminal) and `nautilus` (files). Fonts: JetBrains
Mono Nerd and Noto; cursor: Bibata. The lock is qylock, from `ryoku/`.

## Develop it live

Run the shell straight from this checkout on a running Hyprland session, no
install required:

    ryoku/shell/dev-run.sh       # build redku-shell, then run it with REDKU_SHELL_DIR set
    ryoku/hyprland/dev-binds.sh on  # optional: bind the shell keys for this session
    ryoku/shell/dev-stop.sh      # stop it (restore your keys with: redku wm act config.reload)
    redku deploy                # build + materialize this checkout into ~/.config, then reload

The daemon launches each component with `qs -p`, so your own `~/.config` is never
touched, and quickshell hot-reloads QML edits, so changes show as you save.
On an installed system, `redku update` is the real system update: a snapper
pre-snapshot, `pacman -Syu` plus the AUR, a config materialize, a shell reload,
then a post-snapshot. `redku deploy` is the dev-only path that builds the Go
binaries and the plugin and materializes from a checkout. Both leave user files
(`hypr/user.lua`, `fish/user.fish`) untouched.

## Install

This tree ships in the single `redku-desktop` package: it builds `redku-shell`
to `/usr/bin`, installs the `Ryoku.Blobs` plugin onto the QML import path
(`redku-shell` points `QML2_IMPORT_PATH` there for the components it supervises),
and lays the QML and configs under `/usr/share/redku/config` for `redku
materialize` to copy into `~/.config`. The lock screen is qylock, shipped by
`ryoku/lockscreen`; the shell does not replace it.
