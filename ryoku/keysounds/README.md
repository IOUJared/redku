# keysounds

The shared parts of Redku's key-press sounds: the sample profiles and the
importer that makes one from any Mechvibes pack. The engine itself is the
`keysounds` Hyprland plugin (`ryoku/hyprland/plugins/keysounds`).

A profile is a directory of short `.wav` / `.oga` / `.ogg` files named by role
(`down-*`, `up-*`, `space-*`, `enter-*`, `backspace-*`), one picked at random
per press so typing never sounds like a loop. Every shipped profile is a real
switch recording cut from the MIT-licensed
[Mechvibes](https://github.com/hainguyents13/mechvibes) packs; `profiles.txt`
maps each to its pack, and the licence ships beside the samples
(`redku-keysounds-profiles`).

Turning the feature on, its settings and adding a profile: [usage.md](usage.md).

Profiles are looked up under `$XDG_DATA_HOME/redku/keysounds` (yours) then
`/usr/share/redku/keysounds` (the package), so a profile of yours shadows a
shipped one of the same name.

## The engine

The feature is the `keysounds` compositor plugin
(`ryoku/hyprland/plugins/keysounds`), which sees every key the compositor sees.
This tree holds the parts it shares with the importer: the shipped profiles and
the sample layout they use.

## Any Mechvibes pack

`redku-keysounds-import <pack-dir> [--name <profile>]` turns a pack from
[mechvibes.com](https://mechvibes.com) (a folder with `config.json`) into a
profile under `~/.local/share/redku/keysounds/`, slicing sprite packs and
copying per-key packs, release sounds included when the pack has them, every
sample normalised to one level. Needs `ffmpeg`.
