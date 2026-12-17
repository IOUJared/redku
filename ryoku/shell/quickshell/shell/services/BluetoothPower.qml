pragma Singleton

import QtQuick
import Quickshell
import Quickshell.Bluetooth
import Quickshell.Io

Singleton {
    id: root

    readonly property var adapter: {
        if (!root.cliAvailable)
            return null;
        const adapters = Bluetooth.adapters.values;
        if (adapters.length === 0)
            return null;
        const preferred = Bluetooth.defaultAdapter;
        return preferred && adapters.indexOf(preferred) >= 0 ? preferred : adapters[0];
    }
    readonly property var devices: root.adapter !== null && Bluetooth.devices
        ? Bluetooth.devices.values : []
    readonly property bool enabled: root.adapter !== null ? root.adapter.enabled : root.cliEnabled
    readonly property bool available: root.adapter !== null || root.cliAvailable || root.blocked
    readonly property bool blocked: root.softBlocked || root.hardBlocked
        || root.adapter?.state === BluetoothAdapterState.Blocked
    property bool cliAvailable: false
    property bool cliEnabled: false
    property bool softBlocked: false
    property bool hardBlocked: false
    readonly property bool scanning: root.adapter !== null && root.adapter.discovering

    function setEnabled(on: bool): void {
        Quickshell.execDetached(["redku-bluetooth-power", on ? "on" : "off"]);
    }

    function toggle(): void {
        setEnabled(!enabled);
    }

    // The bluetoothctl probe below is only a fallback for boxes where
    // Quickshell's Bluetooth service has no adapter object: when an
    // adapter exists, enabled/available read it directly (see above) and
    // the CLI values are never consulted. The old dbus-monitor child
    // existed solely to re-run this probe on BlueZ signals — a permanent
    // process (which also leaked, orphaned to systemd-user, when a shell
    // died) to feed a fallback nothing read. Gone: adapter changes come
    // through the Connections below, and cli-only boxes get a slow
    // 30 s fallback probe instead.
    function queueRefresh(): void {
        if (root.adapter !== null)
            return;
        if (!root.scanning)
            adapterRefresh.restart();
        else if (!adapterRefresh.running)
            adapterRefresh.start();
    }

    Component.onCompleted: if (root.adapter === null) adapterState.running = true

    onAdapterChanged: {
        rfkillState.running = true;
        root.queueRefresh();
    }

    Connections {
        target: root.adapter
        function onEnabledChanged() { root.queueRefresh(); }
        function onDiscoveringChanged() { root.queueRefresh(); }
        function onStateChanged() { root.queueRefresh(); }
    }

    Timer {
        id: adapterRefresh
        interval: root.scanning ? 3000 : 100
        onTriggered: {
            adapterState.running = false;
            adapterState.running = true;
        }
    }

    Timer {
        interval: 30000
        running: root.adapter === null
        repeat: true
        onTriggered: if (!adapterState.running) adapterState.running = true
    }

    Process {
        id: adapterState
        command: ["bluetoothctl", "--timeout", "2", "show"]
        stdout: StdioCollector {
            onStreamFinished: {
                root.cliAvailable = text.indexOf("Controller") >= 0
                    && text.indexOf("No default controller") < 0;
                root.cliEnabled = /Powered:[^\\n]*yes/i.test(text);
            }
        }
    }

    Process {
        id: rfkillState
        command: ["rfkill", "-n", "-o", "TYPE,SOFT,HARD", "list", "bluetooth"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                const rows = text.trim().split("\n").map(line => line.trim().split(/\s+/))
                    .filter(fields => fields[0] === "bluetooth");
                root.softBlocked = rows.some(fields => fields[1] === "blocked");
                root.hardBlocked = rows.some(fields => fields[2] === "blocked");
            }
        }
    }
}
