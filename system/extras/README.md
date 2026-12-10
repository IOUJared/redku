# system/extras/

Small package helpers that ship to `/usr/bin` with `redku-desktop`. They are
called by `redku doctor`, by `redku` updates, and by hand; nothing here runs at
boot and nothing fetches from the network on its own.

## The helpers

- `redku-pkg-add` install repository packages through `redku-host pkg install`
  (pacman, dnf or xbps). Needs a TTY for the sudo prompt, which is why a caller
  that installs opens a floating terminal.
- `redku-pkg-aur-add` install AUR packages with the system AUR helper (yay/paru),
  on Arch and CachyOS only.
- `redku-pkg-remove` remove packages: `pacman -Rs` on Arch and CachyOS, so
  orphaned dependencies go too, and `redku-host pkg remove` elsewhere.
- `redku-pkg-multilib` enable the `[multilib]` repo, for packages that need the
  lib32 libraries (Steam, for one).
- `redku-pkg-cachyos` add the `[cachyos-v3]` repo (CachyOS key, x86-64-v3 only)
  so `linux-cachyos` installs through pacman. Additive and idempotent: it never
  touches `[core]`/`[extra]` or the stock kernel, and leaves out the baseline
  `[cachyos]` repo and its forked pacman.
- `redku-cmd-present` the one presence test (`command -v`) shared by the helpers,
  so "is X here?" has one answer.

## Boundaries

Package transactions go through `redku-host` and, on Arch and CachyOS, the AUR
helper; this subsystem does not reimplement them, and it never holds its own
package tables.
