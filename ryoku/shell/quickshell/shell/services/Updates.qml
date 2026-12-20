pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

// Live view of the daemon "updates" topic (redku status --json). The background
// check lives in the daemon; this just parses the streamed frame so the bar glyph
// reflects it without polling.
Singleton {
    id: root

    readonly property string sockPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-shell.sock"

    property var frame: ({})
    // A local-only Redku has one lane: the distribution's packages. There is no
    // channel to name and no incoming commit list, so the frame's package list
    // is the whole story.
    readonly property int systemPending: root.frame.systemUpdates || 0
    readonly property bool available: root.systemPending > 0
    readonly property var packages: root.frame.packages || []

    function check() { root.send("updates.check", {}); }

    function apply(line) {
        try {
            root.frame = JSON.parse(line);
        } catch (e) {}
    }

    function send(method, args) {
        ctl.queued += "call " + method + " " + JSON.stringify(args) + "\n";
        if (ctl.connected)
            ctl.flushQueued();
        else
            ctl.connected = true;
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
                write("subscribe updates\n");
                flush();
            } else {
                sub.retryMs = Math.min(sub.retryMs * 2, 30000);
                retry.restart();
            }
        }
    }

    Timer {
        id: retry
        interval: sub.retryMs
        onTriggered: if (!sub.connected) sub.connected = true
    }

    Socket {
        id: ctl
        path: root.sockPath
        property string queued: ""
        function flushQueued() {
            if (queued.length === 0)
                return;
            write(queued);
            flush();
            queued = "";
        }
        onConnectionStateChanged: if (connected) flushQueued()
    }
}
