pragma Singleton

import QtQuick
import Quickshell
import Quickshell.Io

// QML view of the daemon `shell-surface` topic. The daemon publishes surface
// toggles and requests here instead of spawning `qs ipc` per keypress, so a
// press that lands while the shell is still loading after login waits in the
// daemon's pending slot and is delivered once this socket subscribes. Frames
// feed the same applySurfaceRequest path as the IPC handler and shortcuts.
Singleton {
    id: root

    readonly property string sockPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-shell.sock"

    signal requested(string id, string monitor)

    function apply(line) {
        try {
            const frame = JSON.parse(line);
            if (!frame || typeof frame !== "object")
                return;
            if (frame.action !== "toggle" && frame.action !== "surface")
                return;
            if (typeof frame.id !== "string" || frame.id.length === 0)
                return;
            root.requested(frame.id, typeof frame.monitor === "string" ? frame.monitor : "");
        } catch (e) {
            // A malformed frame must never wedge the surface channel.
        }
    }

    Socket {
        id: sub
        property int retryMs: 2000
        path: root.sockPath
        parser: SplitParser { onRead: line => root.apply(line) }
        Component.onCompleted: connected = true
        onConnectionStateChanged: {
            if (connected) {
                sub.retryMs = 2000;
                write("subscribe shell-surface\n");
                flush();
            } else {
                sub.retryMs = Math.min(sub.retryMs * 2, 30000);
                retry.restart();
            }
        }
    }

    // The daemon may restart under the shell; reconnect quietly so the next
    // keypress is delivered.
    Timer {
        id: retry
        interval: sub.retryMs
        onTriggered: if (!sub.connected) sub.connected = true
    }
}
