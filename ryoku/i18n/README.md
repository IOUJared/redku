# ryoku/i18n

Redku ships English only. This module is the one place a Redku surface asks for
a displayed string, so the call sites survive if a language is ever added; the
lookup itself is a passthrough.

This file is the map of the directory.

|Path|What it is|
|---|---|
|`i18n.go`|The Go runtime: `T`, `Tf`, `Use`, `Lang`, `RTL`. English in, English out.|
|`i18n_test.go`|The contract: a wrapped string reads as written, and a language request leaves English in force.|
|`go.mod`|The module in this directory, imported by `ryoku/cli` through a path replace.|

There is no catalog, no language table and no generator. A translation payload
is not part of this fork: the strings live in the code that displays them, so a
change to a message is a change to one line and nothing has to be regenerated.

The other two readers live with the code that uses them:

- `ryoku/ui/Singletons/I18n.qml` - the QML singleton every surface imports
- `ryoku/cli` - the Go consumers (`redku`, `redku-host`), which import this module
