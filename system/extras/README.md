# system/extras/

Small package helpers that ship to `/usr/bin` with `ryoku-desktop`. They are
called by `ryoku doctor`, by `ryoku` updates, and by hand; nothing here runs at
boot and nothing fetches from the network on its own.

## The helpers

- `ryoku-pkg-add` install repository packages through `ryoku-host pkg install`
  (pacman, dnf or xbps). Needs a TTY for the sudo prompt, which is why a caller
  that installs opens a floating terminal.
- `ryoku-pkg-aur-add` install AUR packages with the system AUR helper (yay/paru),
  on Arch and CachyOS only.
- `ryoku-pkg-remove` remove packages: `pacman -Rs` on Arch and CachyOS, so
  orphaned dependencies go too, and `ryoku-host pkg remove` elsewhere.
- `ryoku-pkg-multilib` enable the `[multilib]` repo, for packages that need the
  lib32 libraries (Steam, for one).
- `ryoku-pkg-cachyos` add the `[cachyos-v3]` repo (CachyOS key, x86-64-v3 only)
  so `linux-cachyos` installs through pacman. Additive and idempotent: it never
  touches `[core]`/`[extra]` or the stock kernel, and leaves out the baseline
  `[cachyos]` repo and its forked pacman.
- `ryoku-cmd-present` the one presence test (`command -v`) shared by the helpers,
  so "is X here?" has one answer.

## Boundaries

Package transactions go through `ryoku-host` and, on Arch and CachyOS, the AUR
helper; this subsystem does not reimplement them, and it never holds its own
package tables.
