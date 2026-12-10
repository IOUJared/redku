import QtQuick
import Quickshell
import Quickshell.Io
import "widgets" as Widgets

ShellRoot {
    id: root

    readonly property string shellDir: Quickshell.env("REDKU_SHELL_DIR")
        || (Quickshell.env("HOME") + "/.local/share/redku/shell")
    property var plugins: []
    property var entry: plugins.find(plugin => plugin.id === "fixture") || null
    readonly property string versionQuery: entry && entry.version
        ? "?v=" + encodeURIComponent(entry.version) : ""
    property string lastMarker: ""

    // the same discovery the shell runs: discover.sh reads the installed tree
    // and merges the user's placement, so this probe exercises the real path
    // instead of a fixture registry.
    Process {
        id: discover
        command: ["bash", root.shellDir + "/quickshell/plugins/discover.sh"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                var list = [];
                try { list = JSON.parse(text || "[]"); } catch (e) { list = []; }
                root.plugins = list;
            }
        }
    }

    // re-discover on a timer instead of a file watch: the probe only needs the
    // tree and placement on disk to be seen, not the shell's watch plumbing.
    Timer {
        interval: 100
        running: true
        repeat: true
        onTriggered: discover.running = true
    }

    Widgets.PluginObjectSlot {
        id: content
        source: root.entry ? "file://" + root.entry.dir + "/content/Widget.qml" + root.versionQuery : ""
        configure: (object) => {
            object.pluginApi = api;
            object.density = "full";
        }
    }

    Widgets.PluginObjectSlot {
        id: service
        source: root.entry ? "file://" + root.entry.dir + "/service/Main.qml" + root.versionQuery : ""
        configure: (object) => { object.pluginApi = api; }
    }

    QtObject {
        id: api
    }

    function inspect() {
        if (root.entry && content.item && service.item) {
            const marker = service.item.marker + "/" + content.item.marker
                + ":" + service.item.nested + "/" + content.item.nested;
            if (marker !== root.lastMarker) {
                root.lastMarker = marker;
                console.log("PLUGIN-LIVE-MARKER:" + marker);
            }
        } else if (!root.entry && root.lastMarker !== "") {
            root.lastMarker = "";
            console.log("PLUGIN-LIVE-REMOVED");
        }
    }

    Timer {
        interval: 25
        running: true
        repeat: true
        onTriggered: root.inspect()
    }
}
