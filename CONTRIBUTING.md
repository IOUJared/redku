# Contributing to Redku

Thanks for helping build Redku. This guide covers how to work in this
repository so your change lands cleanly. `AGENTS.md` carries the rules;
`README.md` describes the product.

## Before you start

Read [`AGENTS.md`](AGENTS.md) first. Its cardinal rules are enforced by the git
hooks in `.githooks/`, and a push that fails a hook is a push that does not land.
A clone does not install them: wire them once with

```bash
git config core.hooksPath .githooks
```

## The rules, in brief

- **Organization is the point.** Every file and folder has one purpose and
  appears once. Search before adding; if a thing exists, reference it rather than
  copying it.
- **A compositor's config is in its own language.** Hyprland is Lua modules
  under `ryoku/hyprland/`, niri is KDL under `ryoku/niri/`, one concern per file
  and never a hand-written `hyprland.conf`. Nothing outside `ryoku/wm/` may name
  a compositor: ask capabilities.
- **One concern per file.** A Lua module does one thing; a QML component is one
  component in one file.
- **The repository is the source of truth.** Deployment is one way, from the
  repository into the live machine. Never copy a live tweak back; change the
  repository and redeploy.
- **Pass the git hooks.** Never bypass them. `--no-verify` is forbidden.
- **Do not bury code in comments.** Comment the *why* when it is not obvious,
  never the *what*. Delete dead code instead of commenting it out.

## Set up the dev loop

Redku is developed on a running Arch machine with Hyprland and Quickshell. Edit
the repository, deploy, and test live:

```bash
ryoku/shell/dev-run.sh          # build redku-shell and run it from the checkout
ryoku/hyprland/dev-binds.sh on  # bind the shell keys for this session
ryoku/shell/dev-stop.sh         # stop the dev shell
ryoku/shell/deploy.sh           # lay the repo configs into ~/.config
```

`dev-run.sh` leaves your own `~/.config` untouched. `deploy.sh` applies the full
set, keeps a timestamped backup first, and is what a packaged install replaces
with `redku materialize`.

## Where changes go

- **A dependency**: `packaging/arch/PKGBUILD`, and only when the package cannot
  work without it. The desktop's dependency list is deliberately short;
  `bin/ryoku-dev-verify-pkgbuild-deps` resolves every entry.
- **A keybind or compositor concern**: a module in
  `ryoku/hyprland/modules/`, one concern per file. A capability the desktop must
  learn is a new field on the provider's `caps`, never a name test outside
  `ryoku/wm/`.
- **A shell surface**: a component under `ryoku/shell/quickshell/`, with any
  state wired through `redku-shell` (`ryoku/shell/ipc/`).
- **A setting**: a row in the matching Hub page schema plus the provider or
  daemon that writes it. If the key is removed or renamed later, add a doctor
  reconciler in the same change.
- **A system helper**: a `redku-<thing>` script under
  `system/hardware/.../`, staged by `packaging/arch/stage.sh`, and invoked by
  name from a Lua autostart or a keybind.

## Working on a compositor

The desktop reaches a compositor only through the seam at `ryoku/wm/`, and that
is the only place a compositor name may appear. The shell, Hub, CLI and
lockscreen ask what a compositor *can do*, never which one is running.

Redku ships Hyprland. The niri and Wayfire providers and their config trees
remain in the source because upstream carries them and the seam is cheap;
nothing offers them at login and nothing checks for them. Treat them as
upstream code held in trust, not as surfaces to grow.

## Verify before you commit

Test behavior on the running system, not only that a file parses:

- Lua: `luac -p <file>` parses every changed Lua file.
- Shell scripts: `bash -n <file>`; the pre-commit hook also checks staged
  scripts, and `shellcheck` runs on push.
- QML: `qmllint <file>` when available.

Then run the gates that match what you touched. They are not optional; the
hooks run them too:

- `bin/redku-surface --check` the rename is a no-op.
- `bin/ryoku-dev-verify-delivery` every shipped config reaches users.
- `bin/ryoku-dev-verify-qml-bindings` the QML still resolves its imports.
- `bin/ryoku-dev-lint-qml <root>` the QML you changed still loads, on a box
  where the Qt modules resolve.
- `bin/ryoku-dev-audit-shell-binds --check` the keybinds match the surfaces.
- `bin/ryoku-dev-verify-pkgbuild-deps` every packaged dependency resolves.
- `go build ./... && go vet ./... && go test ./...` in each Go module you
  touched (`ryoku/wm`, `ryoku/cli`, `ryoku/shell/ipc`, `ryoku/hub/backend`,
  `ryoku/palette-bridge`, `ryoku/i18n`).

The whole set, as one pass:

```bash
for t in tests/*.sh; do bash "$t"; done
```

Build the package before a change that touches the payload:

```bash
cd packaging/arch && makepkg -f --nodeps --noconfirm
```

## Commits

Every commit passes the hooks in `.githooks/`. Never use `--no-verify`.

- Subjects are `[area] scope: imperative summary`, where area is one of
  `global`, `installation`, `system`, `redku`, `docs`, `test`, `tooling`,
  `release`. Use `[redku]` for the desktop and `[global]` for a change that
  spans areas. Keep the subject 72 characters or fewer and drop the trailing
  period; `commit-msg` checks the label, the length and the period.
- No em-dash anywhere in text. No authorship or attribution trailers. No filler.
- One logical change per commit.
- Update `CHANGELOG.md` when the change is something a user would notice.

## Upstream merges

Redku tracks [Ryoku-dev/ryoku](https://github.com/Ryoku-dev/ryoku). `origin` is
this fork; `upstream` is `Ryoku-dev/ryoku`. The ritual:

1. `git fetch upstream && git merge upstream/main`
2. `bin/redku-surface --apply`, then fix what it cannot express as a rule.
3. `bin/redku-surface --check` reports `0 files would change, 0 paths would
   move`.
4. The gates above.
5. Push.

Never rebase published history. History is not rewritten on this fork.

## Reporting bugs and ideas

Open an issue on [this fork](https://github.com/IOUJared/redku/issues). Redku
does not offer user support and does not track upstream's issue tracker.
Security reports: see [`SECURITY.md`](SECURITY.md). Do not file them as public
issues.
