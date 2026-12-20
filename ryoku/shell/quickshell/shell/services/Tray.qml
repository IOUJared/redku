pragma Singleton

import QtQuick
import Quickshell
import Quickshell.Io

// QML view of the daemon `tray` topic. The StatusNotifier host lives in
// redku-shell (tray.go), so QML never speaks D-Bus itself: `subscribe tray`
// streams a full {items:[...]} frame on every change, and click intents ride
// back over a second connection. The icon precedence chain (item themed path,
// then theme name, then the nearest-24px ARGB->RGBA pixmap, then the generic
// executable fallback) is resolved server-side, so each item already carries a
// ready `iconPath` (a file) or an `iconName` (a theme name). Contract 04 sec 3.2
// (system_tray, system_tray_item).
Singleton {
    id: root

    property var items: []
    // Shared pin list, owned by the daemon and carried on every
    // tray frame (`pinned`). The GPUI tray segment reads and
    // writes the same list, so QML bar visibility and GPUI bar
    // visibility cannot drift apart.
    property var pinned: []
    readonly property string sockPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-shell.sock"

    function apply(line) {
        try {
            const frame = JSON.parse(line);
            root.items = Array.isArray(frame.items) ? frame.items : [];
            if (Array.isArray(frame.pinned))
                root.pinned = frame.pinned;
        } catch (e) {
            // A malformed frame must never wedge the strip; keep the last good set.
        }
    }

    // Click intents. Left click asks the item to act (SNI Activate). Right click
    // shows the item's menu: the shell renders the item's own dbusmenu tree (the
    // published `menu`) in-shell and drives it through menuEvent, because the SNI
    // ContextMenu method asks the app to raise its menu at a screen point, which a
    // Wayland client cannot honour (it lands anywhere, or the app has no menu and
    // raises its window instead). contextMenu stays only as the fallback for an
    // item that exposes no dbusmenu. aboutToShow lets the item populate a lazily
    // built menu before it is drawn; menuEvent clicks a menu entry by id.
    function activate(service, x, y) { root.send("tray.activate", { service: service, x: x, y: y }); }
    function contextMenu(service, x, y) { root.send("tray.contextMenu", { service: service, x: x, y: y }); }
    function scroll(service, delta, orientation) { root.send("tray.scroll", { service: service, delta: delta, orientation: orientation }); }
    function aboutToShow(service) { root.send("tray.aboutToShow", { service: service }); }
    function menuEvent(service, id) { root.send("tray.menuEvent", { service: service, item: id }); }
    function setPin(service, pinned) { root.send("tray.pin", { service: service, pinned: pinned }); }

    function send(method, args) {
        ctl.queued += "call " + method + " " + JSON.stringify(args) + "\n";
        if (ctl.connected)
            ctl.flushQueued();
        else
            ctl.connected = true;
    }

    // Subscription: connect, ask once, then stream. A second write to this
    // connection would half-close the stream (daemon rule), so calls use ctl.
    Socket {
        id: sub
        property int retryMs: 2000
        path: root.sockPath
        parser: SplitParser { onRead: line => root.apply(line) }
        Component.onCompleted: connected = true
        onConnectionStateChanged: {
            if (connected) {
                sub.retryMs = 2000;
                write("subscribe tray\n");
                flush();
            } else {
                root.items = [];
                root.pinned = [];
                sub.retryMs = Math.min(sub.retryMs * 2, 30000);
                retry.restart();
            }
        }
    }

    // The daemon may be down when the shell loads (or restart under it); retry
    // quietly so the strip repopulates once it returns.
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
