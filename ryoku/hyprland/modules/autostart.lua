-- The Hyprland provider's login bootstrap; a second compositor ships its own.
hl.on("hyprland.start", function()
    -- gnome-keyring is started by PAM/systemd at login; a second
    -- --start here only re-printed its env (3rd starter incl. XDG
    -- autostart). Cursor theme is set by env.lua and overridden by
    -- settings.lua, so the old cursor.set here was pure waste.
    hl.exec_cmd("gsettings set org.gnome.desktop.interface color-scheme prefer-dark && gsettings set org.gnome.desktop.interface gtk-theme adw-gtk3-dark")
    -- adw-gtk3-dark, not Adwaita-dark: stock Adwaita GTK3 hardcodes its colours,
    -- so the palette Redku generates barely reaches GTK3 apps, while adw-gtk3
    -- derives its rules from the named colours we already emit. The daemon owns
    -- accent-color; do not set it here. (Both gsettings calls now share the
    -- single shell fork above.)
    -- Folder icons follow the wallpaper accent: redku-cmd-folders builds a small
    -- Papirus-Dark overlay under ~/.local/share/icons tinted to the palette and
    -- selects it. Rebuilt on every palette change by the shell's matugen hook.
    hl.exec_cmd("command -v redku-cmd-folders >/dev/null 2>&1 && redku-cmd-folders")
    -- The shared entrypoint keeps this config init-neutral while preserving
    -- the ordered environment handoff and stale-session restart on every
    -- supported service supervisor.
    hl.exec_cmd("redku-host session start xdg-desktop-portal-hyprland.service xdg-desktop-portal-gtk.service")
    -- Park one Nautilus window on a special workspace at login so the first
    -- Super+E reuses the warm window (~30 ms) instead of a cold GTK start.
    -- The inline workspace rule applies only to this command's own process
    -- tree, so no window rule ever matches a real Nautilus window. The Rust
    -- watcher bounds the parked window's lifetime and claims it on first open.
    hl.dispatch(hl.dsp.exec_cmd("[workspace special:redku-file-warmup silent] redku-host app-prewarm files"))
    -- Pre-warm the shell launcher behind the boot cover so the first
    -- Super+R after login does not pay first-activation init cost.
    hl.exec_cmd("command -v redku-shell-prewarm >/dev/null 2>&1 && redku-shell-prewarm")
    -- Polkit: the shell's own agent owns the slot (REDKU_POLKIT_AGENT=1 in
    -- env.lua). hyprpolkitagent's user unit is no longer enabled, so there
    -- is nothing to stop here: the old stop only raced its start.
    -- DPI autoscale runs from displays.lua on monitor.added/removed (which
    -- fires at startup per output); the old hyprland.start call here was a
    -- duplicate full script run per login (flock coalesced them anyway).
    -- per-output tiling kept while the display link is off; does nothing when linked
    hl.exec_cmd("command -v redku-output-tiling >/dev/null 2>&1 && redku-output-tiling restore")
    -- Per-device Bluetooth codec memory. WirePlumber restores a device's PROFILE
    -- across reconnects but not its A2DP codec, so a user who picked one has to
    -- pick it again every single time the buds come back. `watch` reconciles on
    -- every card event and owns a per-user lock, so compositor reloads cannot
    -- create duplicate subscriptions.
    hl.exec_cmd("command -v redku-bt-audio >/dev/null 2>&1 && redku-bt-audio watch")
    -- Keyring default: no app ever prompts for a keyring password out of the box.
    -- `keyring init` records the mode once and seeds a blank passwordless default
    -- keyring for never-ask (idempotent; a no-op once a mode is chosen). Best
    -- effort: an old redku without the subcommand just fails silently here.
    hl.exec_cmd("command -v redku >/dev/null 2>&1 && redku keyring init")
    hl.exec_cmd("command -v redku-gpu >/dev/null 2>&1 && redku-gpu persist")
    -- Power knobs the kernel forgets across a reboot: the battery charge ceiling
    -- and the PCIe link policy are plain sysfs values, so a stored choice has to
    -- be pushed back at login or it silently lapses. A no-op with no
    -- ~/.config/redku/power.json, and on a desktop or a box without the knobs.
    hl.exec_cmd("command -v redku-power >/dev/null 2>&1 && redku-power apply")
    -- Device lighting: push the stored look back at the keyboards and mice the
    -- user put under Redku's control (wallpaper picker > Settings > Lighting). A no-op, and
    -- no OpenRGB at all, until lighting is on with a device adopted.
    hl.exec_cmd("command -v redku-hub >/dev/null 2>&1 && redku-hub lighting apply")
    hl.exec_cmd("command -v redku-mic >/dev/null 2>&1 && redku-mic")
    -- Night light: hyprsunset is a plain process a reboot drops, so restore the
    -- warm screen when the user left it on. A no-op when it was off or absent.
    hl.exec_cmd("command -v redku-cmd-nightlight >/dev/null 2>&1 && redku-cmd-nightlight restore")
    -- Booted into a btrfs snapshot from the Limine menu: offer the one-click
    -- restore. limine-snapper-sync ships this as an XDG autostart entry, which
    -- Hyprland never runs (no autostart manager), so start it here; on a normal
    -- boot it detects no snapshot and exits silently.
    hl.exec_cmd("command -v limine-snapper-restore >/dev/null 2>&1 && limine-snapper-restore --notify")
    -- Welcome tour and first-boot keyboard hint: the tour once per tour
    -- version, the hint exactly once ever. The behaviour lives in
    -- redku-session-intro so every compositor's autostart calls the same
    -- script. Bump the tour version in the helper when the tour changes
    -- materially (beta 18 = 18).
    hl.exec_cmd("command -v redku-session-intro >/dev/null 2>&1 && redku-session-intro welcome")
    hl.exec_cmd("command -v redku-session-intro >/dev/null 2>&1 && redku-session-intro keys-hint")
end)
