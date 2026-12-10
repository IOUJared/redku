# {{NAME}}

A Redku shell plugin (`{{ID}}`) scaffolded for the `{{HOST}}` host. The working
demo is a counter that ticks once a second; edit it into your own plugin.

## What it does

- **Service** (`service/Main.qml`): the logic, no UI. Holds the live state the
  view reads through `pluginApi.mainInstance`.
- **Widget** (`content/Widget.qml`): the one view every host mounts.
- **Panel** (`content/Panel.qml`): present only in a `--bar` scaffold; the bar
  opens it beneath the glyph.

Redku ships two hosts: `topbarGlyph` (a slot on the bar) and `framePopout`
(a panel that opens from the desktop's edge). Both mount the same
`content/Widget.qml`; only a bar plugin adds `content/Panel.qml`.

## What it reads and writes

The demo reads nothing off the machine and writes nothing. When you add real
behaviour, keep to the rules in `AGENTS.md`: read settings through
`pluginApi.pluginSettings` behind a default, write them only through
`pluginApi.saveSetting(key, value)`, and write files only under
`pluginApi.stateDir`. Every external command belongs in `bin/` or in
`dependencies.commands`; every host you contact belongs in
`capabilities.network`; a privileged action runs only through `pkexec` listed in
`capabilities.privileged`.

## Settings

| key       | type   | default | description         |
| --------- | ------ | ------- | ------------------- |
| showCount | toggle | true    | Show the tick count |

## Preview

Capture a real screenshot of the widget and save it as
`assets/preview-widget.png`, then list it under `files` in `manifest.json`. The
store shows it in the catalogue.

## Build, check, install

```
redku plugin validate .
redku plugin add . --yes
```

Enable and place it under **QS Bar Settings > Community**. A bar plugin can
instead use `redku plugin add . --bar --yes` to enable it on the current bar
immediately.

## Author

{{AUTHOR}}: this plugin is community-made (`official` is false).
