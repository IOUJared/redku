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
   Hyprland is Lua modules under `ryoku/hyprland/`; niri is KDL under
   `ryoku/niri/`. One concern per file, and never a hand-written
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
