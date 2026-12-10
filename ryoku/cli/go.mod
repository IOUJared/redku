module ryoku-cli

go 1.23

require github.com/godbus/dbus/v5 v5.2.2

require golang.org/x/sys v0.27.0 // indirect

// the shared string runtime, an English passthrough. The path replace points at
// ryoku/i18n so the CLI builds against the in-tree copy, never a published one.
require ryoku-i18n v0.0.0

require ryoku-wm v0.0.0

replace ryoku-i18n => ../i18n

replace ryoku-wm => ../wm
