#!/usr/bin/env bash
#
# stage.sh: lay a Redku install into a package root.
#
#   stage.sh <pkgdir> <bin-dir> <qml-dir> <repo-root>
#
# PKGBUILD calls this from package(); it is also runnable by hand against a
# throwaway prefix, which is how the payload is checked without a build:
#
#   tmp=$(mktemp -d); mkdir -p "$tmp/bin" "$tmp/qml"
#   packaging/arch/stage.sh "$tmp/root" "$tmp/bin" "$tmp/qml" "$PWD"
#
# The file list mirrors ryoku/shell/deploy.sh, which installs the same tree into
# a dev box's $HOME, and the Arch payload this repo shipped before the trim. A
# missing source is an error rather than a silent skip, so a rename or a trim
# that outruns the package fails the build instead of shipping a broken desktop.
set -euo pipefail

pkgdir=${1:?stage.sh: missing pkgdir}
bins=${2:?stage.sh: missing compiled-binary dir}
qmlin=${3:?stage.sh: missing built-qml dir}
repo=${4:?stage.sh: missing repo root}

repo=$(cd "$repo" && pwd)
[[ -d $repo/ryoku ]] || { echo "stage.sh: $repo is not a Redku checkout" >&2; exit 1; }
[[ -d $bins ]] || { echo "stage.sh: no binary dir $bins" >&2; exit 1; }
[[ -d $qmlin ]] || { echo "stage.sh: no QML dir $qmlin" >&2; exit 1; }

cfg=$pkgdir/usr/share/redku/config
share=$pkgdir/usr/share/redku
qml=$pkgdir/usr/lib/qt6/qml
appshare=$pkgdir/usr/share
bindir=$pkgdir/usr/bin
udev=$pkgdir/usr/lib/udev/rules.d
polkit=$pkgdir/usr/share/polkit-1/rules.d
sunit=$pkgdir/usr/lib/systemd/system
uunit=$pkgdir/usr/lib/systemd/user

say() { printf '  stage: %s\n' "$*"; }

# need <path>: a required source.
need() { [[ -e $1 ]] || { echo "stage.sh: missing $1" >&2; exit 1; }; }

# install_bin <path>: a shipped executable, by its basename.
install_bin() {
  need "$1"
  install -Dm755 "$1" "$bindir/$(basename "$1")"
}

# install_tree <src-dir> <dest-dir>: a whole directory minus the authoring-time
# helper a checkout ships beside it (the package has no use for a script that
# copies the same files a second time) and build noise.
install_tree() {
  local src=$1 dest=$2
  need "$src"
  install -d "$dest"
  cp -a "$src/." "$dest/"
  rm -rf "$dest/install.sh" "$dest/build" "$dest/__pycache__"
  find "$dest" -name .git -prune -exec rm -rf {} + 2>/dev/null || true
  find "$dest" -name '*.test.mjs' -delete 2>/dev/null || true
}

# install_glob <dest-dir> <src-glob...>: every regular file a glob yields. An
# empty glob is a packaging bug, so say which one instead of shipping nothing.
install_glob() {
  local dest=$1; shift
  local f found=0
  for f in "$@"; do
    [[ -f $f ]] || continue
    found=1
    install -Dm644 "$f" "$dest/$(basename "$f")"
  done
  (( found )) || { echo "stage.sh: nothing matched $*" >&2; exit 1; }
}

# --------------------------------------------------------------------------- #
# Compiled programs. Every shipped program is a Rust port now (the CLI
# cut over last); the Go tree is frozen as the parity spec. The two
# native QML plugins arrive prebuilt in the qml dir.
# --------------------------------------------------------------------------- #

for prog in redku redku-host redku-shell redku-hub redku-palette-bridge \
  redku-wm-hyprland redku-hub-ui redku-shell-ui; do
  install_bin "$bins/$prog"
done
say "installed the compiled programs"

# --------------------------------------------------------------------------- #
# Shell helpers the daemon, the bar and the keybinds call by bare name.
# --------------------------------------------------------------------------- #

for s in "$repo/ryoku/shell/scripts"/redku-* "$repo/ryoku/shell/scripts"/*.sh; do
  [[ -f $s ]] || continue
  install_bin "$s"
done
for s in "$repo/ryoku/hyprland/scripts"/redku-*; do
  [[ -f $s && $(basename "$s") != redku-workspace ]] || continue
  install_bin "$s"
done
# redku-workspace is the provider's `workspace` verb under a neutral name
# (argv[0] selects it), so the keybind runs one process instead of the shell
# shim beside it.
ln -sf redku-wm-hyprland "$bindir/redku-workspace"
# Hardware and container helpers: everything with an execute bit under the
# `redku-*` name, which is the glob deploy.sh installs.
for s in "$repo/system/hardware"/*/redku-* "$repo/system/containers"/redku-*; do
  [[ -f $s && -x $s ]] || continue
  install_bin "$s"
done
for s in "$repo/system/extras"/redku-*; do
  install_bin "$s"
done
for s in redku-fastfetch redku-plugins-place redku-boot-apply \
  redku-windows-entry redku-polkit-reload; do
  case $s in
    redku-fastfetch) install_bin "$repo/ryoku/apps/fastfetch/$s" ;;
    redku-plugins-place) install_bin "$repo/ryoku/shell/quickshell/plugins/$s" ;;
    redku-boot-apply) install_bin "$repo/system/boot/$s" ;;
    redku-windows-entry) install_bin "$repo/system/boot/limine/$s" ;;
    redku-polkit-reload) install_bin "$repo/system/policy/$s" ;;
  esac
done
install_bin "$repo/ryoku/lockscreen/redku-qylock-activate"
install_bin "$repo/ryoku/lockscreen/redku-qylock-lock"
install_bin "$repo/ryoku/lockscreen/qylock/quickshell-lockscreen/redku-qylock-unlock-prepare"
say "installed the shell and hardware helpers"

# --------------------------------------------------------------------------- #
# QML modules: the design system, the native plugins, the shared frame-bar
# schema, the plugin kit, and the compositor bridge. The protected namespaces
# (`Ryoku.Ui`, `Ryoku.Blobs`, `Ryoku.Spatial3D`) import from their own root; the
# rest from `Redku/`.
# --------------------------------------------------------------------------- #

install_tree "$repo/ryoku/ui" "$qml/Ryoku/Ui"
install_tree "$qmlin/Ryoku/Blobs" "$qml/Ryoku/Blobs"
install_tree "$qmlin/Ryoku/Spatial3D" "$qml/Ryoku/Spatial3D"
install_tree "$repo/ryoku/shell/framebars" "$qml/Redku/FrameBars"
install_tree "$repo/ryoku/shell/quickshell/plugins/kit" "$qml/Redku/PluginKit"
install_tree "$repo/ryoku/wm/hyprland/qml" "$qml/Redku/Wm/Hyprland"
say "installed the QML modules"

# --------------------------------------------------------------------------- #
# The shipped config base. `redku materialize` and the doctor lay this tree into
# ~/.config, so it mirrors what deploy.sh writes, one directory per surface.
# --------------------------------------------------------------------------- #

# The compositor payload lands under the config dir name it reads:
# hyprland -> hypr.
for wm in hyprland; do
  install_tree "$repo/ryoku/$wm" "$cfg/${wm%land}"
done

install -Dm644 "$repo/ryoku/hyprland/hyprland-portals.conf" \
  "$cfg/xdg-desktop-portal/hyprland-portals.conf"

install -Dm644 "$repo/ryoku/apps/hyprland-preview-share-picker/config.yaml" \
  "$cfg/hyprland-preview-share-picker/config.yaml"

install_tree "$repo/ryoku/shell/quickshell" "$cfg/quickshell"

install_tree "$repo/ryoku/shell/matugen" "$cfg/matugen"
install_tree "$repo/ryoku/apps/fish/conf.d" "$cfg/fish/conf.d"
install -Dm644 "$repo/ryoku/apps/fish/config.fish" "$cfg/fish/config.fish"
install_tree "$repo/ryoku/apps/terminal-shell" "$cfg/redku-terminal"
install_tree "$repo/ryoku/apps/bash" "$cfg/bash"
install_tree "$repo/ryoku/apps/zsh" "$cfg/zsh"
install_tree "$repo/ryoku/apps/starship/layouts" "$cfg/starship/layouts"
install_tree "$repo/ryoku/apps/wireplumber" "$cfg/wireplumber"
install_tree "$repo/ryoku/apps/nvim/lua" "$cfg/nvim/lua"
install_tree "$repo/ryoku/shell/environment.d" "$cfg/environment.d"
install_tree "$repo/ryoku/shell/systemd/user" "$cfg/systemd/user"

install -Dm644 "$repo/ryoku/shell/qt6ct/qt6ct.conf" "$cfg/qt6ct/qt6ct.conf"
install -Dm644 "$repo/ryoku/shell/gtk-3.0/settings.ini" "$cfg/gtk-3.0/settings.ini"
install -Dm644 "$repo/ryoku/shell/gtk-4.0/settings.ini" "$cfg/gtk-4.0/settings.ini"
install -Dm644 "$repo/ryoku/apps/btop/btop.conf" "$cfg/btop/btop.conf"
install -Dm644 "$repo/ryoku/apps/starship/starship.toml" "$cfg/starship.toml"
install -Dm644 "$repo/ryoku/apps/starship/redku-colors.toml" \
  "$cfg/starship/redku-colors.toml"
install -Dm644 "$repo/ryoku/apps/fastfetch/config.jsonc" "$cfg/fastfetch/config.jsonc"
install -Dm644 "$repo/ryoku/apps/fastfetch/redku-colors.json" \
  "$cfg/fastfetch/redku-colors.json"
install -Dm644 "$repo/ryoku/assets/brand/fastfetch-emblem.png" \
  "$cfg/fastfetch/fastfetch-emblem.png"
install -Dm644 "$repo/ryoku/apps/kitty/kitty.conf" "$cfg/kitty/kitty.conf"
install -Dm644 "$repo/ryoku/apps/kitty/current-theme.conf" "$cfg/kitty/current-theme.conf"
install -Dm644 "$repo/ryoku/apps/ghostty/config" "$cfg/ghostty/config"
install -Dm644 "$repo/ryoku/apps/ghostty/redku-colors" "$cfg/ghostty/redku-colors"
for discord in vesktop equibop; do
  install -d "$cfg/$discord/themes" "$cfg/$discord/settings"
  install -Dm644 "$repo/ryoku/apps/vesktop/themes/ryoku-discord.theme.css" \
    "$cfg/$discord/themes/ryoku-discord.theme.css"
  install -Dm644 "$repo/ryoku/apps/vesktop/settings/settings.json" \
    "$cfg/$discord/settings/settings.json"
done
install -Dm644 "$repo/ryoku/apps/nvim/init.lua" "$cfg/nvim/init.lua"
install -Dm644 "$repo/ryoku/apps/nvim/.redku-lazyvim" "$cfg/nvim/.redku-lazyvim"
install -Dm644 "$repo/ryoku/apps/yazi/yazi.toml" "$cfg/yazi/yazi.toml"
install -Dm644 "$repo/ryoku/apps/xfce4/helpers.rc" "$cfg/xfce4/helpers.rc"
install -Dm644 "$repo/ryoku/apps/pip/pip.conf" "$cfg/pip/pip.conf"
install -Dm644 "$repo/ryoku/apps/chromium-flags.conf" "$cfg/chromium-flags.conf"
install -Dm644 "$repo/ryoku/apps/chromium-flags.conf" "$cfg/chrome-flags.conf"
say "installed the config base -> /usr/share/redku/config"

# --------------------------------------------------------------------------- #
# System data the doctor and the Hub read from /usr/share/redku: the account
# seed (brand art, decor art, npmrc), the packaged rices, the shell's zshrc and
# the Discord theme's licence.
# --------------------------------------------------------------------------- #

install_tree "$repo/ryoku/assets/brand" "$share/brand"
install_tree "$repo/ryoku/assets/ryodecors" "$share/ryodecors"
install -Dm644 "$repo/ryoku/assets/profile/profile-hero.png" "$share/profile-hero.png"
install_tree "$repo/ryoku/assets/rices" "$share/rices"
install -Dm644 "$repo/ryoku/apps/npm/npmrc" "$share/npmrc"
install -Dm644 "$repo/ryoku/hub/backend/zshrc" "$share/zsh/zshrc"
install -Dm644 "$repo/ryoku/apps/vesktop/themes/LICENSE" \
  "$pkgdir/usr/share/licenses/redku-desktop/LICENSE.ryoku-discord"
say "installed the account seed and packaged rices"

# --------------------------------------------------------------------------- #
# Applications, launchers and icons.
# --------------------------------------------------------------------------- #

install -Dm644 "$repo/ryoku/hub/redku-hub.desktop" \
  "$appshare/applications/redku-hub.desktop"
install -Dm644 "$repo/ryoku/assets/brand/logo.svg" \
  "$appshare/icons/hicolor/scalable/apps/redku-hub.svg"
install -Dm644 "$repo/ryoku/apps/xfce4/helpers/redku-terminal.desktop" \
  "$appshare/xfce4/helpers/redku-terminal.desktop"
for d in "$repo/ryoku/apps"/*/*.desktop; do
  [[ -f $d ]] || continue
  install -Dm644 "$d" "$appshare/applications/$(basename "$d")"
done
# Default apps: the site layer, never ~/.config/mimeapps.list ("Set as default"
# owns that) and never /usr/share/applications/mimeapps.list (omarchy-settings
# owns that on Arch derivatives).
install -Dm644 "$repo/ryoku/apps/mimeapps.list" \
  "$pkgdir/usr/local/share/applications/mimeapps.list"
install -Dm644 "$repo/ryoku/apps/nautilus/redku-stash-menu.py" \
  "$appshare/nautilus-python/extensions/redku-stash-menu.py"
say "installed the launcher entries"

# --------------------------------------------------------------------------- #
# The in-session lockscreen bundle the doctor and `redku update` stage from.
# --------------------------------------------------------------------------- #

install -Dm755 "$repo/ryoku/lockscreen/install-qylock" "$share/lockscreen/install-qylock"
install_tree "$repo/ryoku/lockscreen/qylock" "$share/lockscreen/qylock"
for f in redku-greeter redku-wayland-session redku-greeter-guard; do
  install -Dm755 "$repo/ryoku/lockscreen/sddm/$f" "$share/lockscreen/$f"
done
say "installed the lockscreen bundle"

# --------------------------------------------------------------------------- #
# The palette bridge: the Go binary above plus the data tree its integration
# helpers read from /usr/share/redku/palette-bridge. `install.sh` stays in the
# tree on purpose -- it is the packaged-path entry point the Hub calls, and it
# short-circuits when this exact layout is present. Go sources, tests and the
# checkout systemd template are authoring-only and do not ship.
# --------------------------------------------------------------------------- #

install_tree "$repo/ryoku/palette-bridge" "$share/palette-bridge"
install -Dm755 "$repo/ryoku/palette-bridge/install.sh" \
  "$share/palette-bridge/install.sh"
rm -rf "$share/palette-bridge/tests" "$share/palette-bridge/packaging" \
  "$share/palette-bridge/go.mod" "$share/palette-bridge"/*.go
install -Dm755 "$repo/ryoku/palette-bridge/doctor.sh" \
  "$bindir/redku-palette-bridge-doctor"
install -Dm755 "$repo/ryoku/palette-bridge/remove-integrations.sh" \
  "$bindir/redku-palette-bridge-remove-integrations"
install -Dm644 "$repo/ryoku/palette-bridge/packaging/systemd/redku-palette-bridge.service" \
  "$uunit/redku-palette-bridge.service"
install -Dm644 "$repo/ryoku/palette-bridge/LICENSE" \
  "$pkgdir/usr/share/licenses/redku-desktop/LICENSE.palette-bridge"
say "installed the palette bridge"

# --------------------------------------------------------------------------- #
# D-Bus, environment, session units.
# --------------------------------------------------------------------------- #

install -Dm644 "$repo/system/services/manifest.tsv" "$share/services.tsv"
install -Dm644 "$repo/ryoku/shell/environment.d/redku-session.conf" \
  "$pkgdir/usr/lib/environment.d/99-redku-session.conf"
install -Dm644 "$repo/ryoku/shell/systemd/environment.d/98-redku-dbus.conf" \
  "$pkgdir/usr/lib/environment.d/98-redku-dbus.conf"
install -Dm644 "$repo/ryoku/shell/xdg/dbus-1/services/org.freedesktop.secrets.service" \
  "$share/xdg/dbus-1/services/org.freedesktop.secrets.service"
install -Dm755 "$repo/ryoku/shell/systemd/user-environment-generators/60-redku-xdg-dirs" \
  "$pkgdir/usr/lib/systemd/user-environment-generators/60-redku-xdg-dirs"

# Keep the session units in the system user-unit search path so a global
# enablement reaches accounts that do not exist yet.
for u in "$repo/ryoku/shell/systemd/user"/*.service "$repo/ryoku/shell/systemd/user"/*.target; do
  install -Dm644 "$u" "$uunit/$(basename "$u")"
done
install -Dm644 "$repo/ryoku/shell/systemd/user/xdg-desktop-portal-gnome.service.d/10-redku.conf" \
  "$uunit/xdg-desktop-portal-gnome.service.d/10-redku.conf"
install -Dm644 "$repo/system/hardware/bluetooth/redku-bluetooth-reset.service" \
  "$uunit/redku-bluetooth-reset.service"

for u in "$repo/ryoku/lockscreen/sddm/redku-greeter-guard.service" \
  "$repo/system/hardware/network/redku-network-kill-guard.service" \
  "$repo/system/hardware/network/redku-network-kill-disconnect.service" \
  "$repo/ryoku/cli/systemd/redku-boot-guard.service"; do
  install -Dm644 "$u" "$sunit/$(basename "$u")"
done
install -Dm644 "$repo/ryoku/cli/systemd/redku.tmpfiles.conf" \
  "$pkgdir/usr/lib/tmpfiles.d/redku.conf"
say "installed the session units and environment"

# --------------------------------------------------------------------------- #
# Device and privilege rules. udev, polkit, sysusers and modprobe each own a
# directory; a rule in the wrong one is silently inert, so list them by role.
# --------------------------------------------------------------------------- #

for r in 90-redku-gpu 90-redku-backlight 60-redku-i2c 60-redku-tpm-nvpcr \
  70-redku-maono 72-redku-keyboard-uaccess 62-redku-qmk-hid 54-redku-bluetooth-a2dp; do
  install_glob "$udev" "$repo/system/hardware"/*/"$r.rules"
done
for r in 54-redku-users 52-redku-timedate 55-redku-network-kill 50-redku-dns \
  51-redku-wifi-backend 48-redku-wifi-regdom 49-redku-wifi-powersave \
  46-redku-docker 47-redku-power 45-redku-gpu-mux 53-redku-game-tune; do
  install_glob "$polkit" "$repo/system/policy"/"$r.rules" \
    "$repo/system/hardware"/*/"$r.rules" "$repo/system/containers"/"$r.rules"
done
install -Dm644 "$repo/system/policy/dev.ryoku.users.policy" \
  "$pkgdir/usr/share/polkit-1/actions/dev.ryoku.users.policy"
install -Dm644 "$repo/system/hardware/ddc/redku-i2c.sysusers" \
  "$pkgdir/usr/lib/sysusers.d/redku-i2c.conf"
for c in 99-redku-audio-powersave 99-redku-controller 99-redku-bt-autosuspend; do
  install_glob "$pkgdir/usr/lib/modprobe.d" "$repo/system/hardware"/*/"$c.conf"
done
install -Dm644 "$repo/system/hardware/ddc/redku-i2c.conf" \
  "$pkgdir/etc/modules-load.d/redku-i2c.conf"
install -Dm644 "$repo/system/hardware/input/99-redku-uinput.conf" \
  "$pkgdir/etc/modules-load.d/99-redku-uinput.conf"
# The sessionless lid policy belongs to logind.
install -Dm644 "$repo/system/hardware/power/logind-redku-lid.conf" \
  "$pkgdir/usr/lib/systemd/logind.conf.d/10-redku-lid.conf"
# Memory pressure: systemd-oomd kills the app that fills memory (see
# system/memory/README.md); the manifest turns the service on.
install -Dm644 "$repo/system/memory/oomd.conf" \
  "$pkgdir/usr/lib/systemd/oomd.conf.d/10-redku.conf"
install -Dm644 "$repo/system/memory/app.slice.conf" \
  "$pkgdir/usr/lib/systemd/user/app.slice.d/10-redku-oomd.conf"
install -Dm644 "$repo/system/memory/session.slice.conf" \
  "$pkgdir/usr/lib/systemd/user/session.slice.d/10-redku-memory.conf"
for parent in user.slice user-.slice; do
  install -Dm644 "$repo/system/memory/user-memory-low.conf" \
    "$pkgdir/usr/lib/systemd/system/$parent.d/10-redku-memory.conf"
done
install -Dm644 "$repo/system/memory/user-service-memory-low.conf" \
  "$pkgdir/usr/lib/systemd/system/user@.service.d/10-redku-memory.conf"
# Pacman hooks: the power cutover (logind drop-in) and the polkit reload.
for h in "$repo/system/hardware/power"/9[45]-redku-power-cutover*.hook \
  "$repo/system/policy/96-redku-polkit-reload.hook"; do
  install -Dm644 "$h" "$pkgdir/usr/share/libalpm/hooks/$(basename "$h")"
done
say "installed the device and privilege rules"

# --------------------------------------------------------------------------- #
# Boot: the plymouth theme, the Limine art and hooks, the mkinitcpio hooks.
# --------------------------------------------------------------------------- #

install_tree "$repo/system/boot/plymouth/redku" "$pkgdir/usr/share/plymouth/themes/redku"
install -Dm644 "$repo/system/boot/limine/limine.conf" "$share/boot/limine.conf"
install -Dm644 "$repo/system/boot/limine/default.conf" "$share/boot/default.conf"
for h in 45-redku-windows 90-redku-restore-default; do
  install -Dm755 "$repo/system/boot/limine/$h" "$pkgdir/etc/boot/hooks/post.d/$h"
done
for h in redku-console-keys redku-gpu-trim; do
  install -Dm644 "$repo/system/boot/mkinitcpio/install/$h" \
    "$pkgdir/usr/lib/initcpio/install/$h"
done
install -Dm644 "$repo/system/boot/mkinitcpio/hooks/redku-console-keys" \
  "$pkgdir/usr/lib/initcpio/hooks/redku-console-keys"
install -Dm644 "$repo/system/boot/mkinitcpio/redku.conf" \
  "$pkgdir/etc/mkinitcpio.conf.d/redku.conf"
say "installed the boot integration"

# --------------------------------------------------------------------------- #
# The login entry. Redku starts Hyprland, so the entry mirrors the compositor's
# own session shape; the config it reads is the one materialized above.
# --------------------------------------------------------------------------- #

install -Dm644 "$repo/packaging/arch/redku.desktop" \
  "$pkgdir/usr/share/wayland-sessions/redku.desktop"
say "installed the login entry"

# --------------------------------------------------------------------------- #
# Permissions: root-owned and read-only data, executable programs.
# --------------------------------------------------------------------------- #

chmod -R u=rwX,go=rX "$pkgdir/usr"
find "$pkgdir/usr/bin" -type f -exec chmod 755 {} +
say "done"
