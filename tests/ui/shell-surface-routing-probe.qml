import QtQuick
import Quickshell
import "services" as Services

// Loads the real Config.qml (copied beside this probe by the test script) and
// prints the routing decision for each owned surface. The script runs it once
// with the REDKU_SHELL_UI_* env gates on and once with them off.
ShellRoot {
    Component.onCompleted: {
        const c = Services.Config;
        const fields = [
            c.styleOwns("launcher"),
            c.styleOwns("power"),
            c.styleOwns("clipboard"),
            c.surfaceRoute("launcher"),
            c.surfaceRoute("power"),
            c.surfaceRoute("clipboard"),
            c.surfaceRoute("settings"),
            c.surfaceRoute("cheatsheet"),
            c.surfaceRoute("overview"),
            c.surfaceRoute("unknown")
        ];
        console.log("ROUTING|" + fields.join("|"));
        Qt.quit();
    }
}
