pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

// Shared plugin discovery: one discover.sh --all run per shell (debounced
// 400 ms after plugins.json writes) feeding every host — qsbar BarPlugins
// (topbarGlyph) and the frame PluginPopouts (framePopout). Previously each
// per-monitor host instance spawned its own copy at boot and per write.
Singleton {
    id: root

    readonly property string _shellDir: Quickshell.env("REDKU_SHELL_DIR")
    readonly property string _script: (_shellDir && _shellDir.length > 0)
        ? _shellDir + "/quickshell/plugins/discover.sh"
        : (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config"))
            + "/quickshell/plugins/discover.sh"

    // Every installed plugin, raw discover.sh --all output.
    property var all: []
    property bool ready: false

    function reload() {
        discoverProc.running = false
        discoverProc.running = true
    }

    Process {
        id: discoverProc
        command: ["bash", root._script, "--all"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                var list = []
                try { list = JSON.parse(this.text || "[]") } catch (e) { list = [] }
                root.all = Array.isArray(list) ? list : []
                root.ready = true
            }
        }
    }

    Timer {
        id: discoverDebounce
        interval: 400
        onTriggered: root.reload()
    }

    FileView {
        path: (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config"))
            + "/redku/plugins.json"
        watchChanges: true
        printErrors: false
        onFileChanged: discoverDebounce.restart()
    }
}
