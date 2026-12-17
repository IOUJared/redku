pragma ComponentBehavior: Bound

import QtQuick
import Quickshell
import Quickshell.Io
import shell.services

// Discovery for installed plugins that can ride the bar. Runs the shared
// discover.sh in --all mode (every installed plugin, enabled or not) so it can
// answer two questions at once:
//   - `barCapable`: every installed plugin whose manifest declares topbarGlyph,
//     for the add-widget picker and the barCatalog (installed != on the bar).
//   - `pluginIds` / `plugins`: the ones actually enabled AND hosted on the bar,
//     which are the layout entries the slot machinery renders.
// Enabled state and per-plugin settings come from the same plugins.json every
// other host reads, so a placement change here retunes the bar live.
Item {
    id: root

    // Every installed plugin (enabled or not), raw discover.sh --all output.
    property var all: []
    // Installed plugins whose manifest lists topbarGlyph in hosts.
    property var barCapable: []
    // Enabled plugins currently hosted on the bar (host === "topbarGlyph").
    property var plugins: []
    property var pluginIds: []

    width: 0
    height: 0

    // Discovery is the shared PluginDiscovery singleton (one --all run
    // per shell); reload() stays as the daemon/IPC entry point.
    function reload() { PluginDiscovery.reload() }

    // Entry for any installed plugin id (searches the full --all set so the
    // catalogue and the render host resolve the same manifest/dir).
    function entryFor(id) {
        for (var i = 0; i < root.all.length; i++)
            if (root.all[i].id === id) return root.all[i]
        return null
    }

    function isEnabledBar(id) { return root.pluginIds.indexOf(id) >= 0 }

    function _manifestHostsBar(p) {
        var hosts = p && p.manifest ? p.manifest.hosts : null
        return Array.isArray(hosts) && hosts.indexOf("topbarGlyph") >= 0
    }

    function syncPlugins(list) {
        root.all = list

        var capable = []
        for (var i = 0; i < list.length; i++)
            if (root._manifestHostsBar(list[i])) capable.push(list[i])
        root.barCapable = capable

        var enabled = []
        for (var k = 0; k < list.length; k++) {
            var p = list[k]
            if (p && p.placement && p.placement.enabled === true
                    && p.placement.host === "topbarGlyph") enabled.push(p)
        }
        root.plugins = enabled

        var ids = []
        for (var j = 0; j < enabled.length; j++) ids.push(enabled[j].id)
        var same = ids.length === root.pluginIds.length
        if (same) {
            for (var m = 0; m < ids.length; m++)
                if (ids[m] !== root.pluginIds[m]) { same = false; break }
        }
        if (!same) root.pluginIds = ids
    }

    Connections {
        target: PluginDiscovery
        function onAllChanged() { root.syncPlugins(PluginDiscovery.all) }
    }

    Component.onCompleted: root.syncPlugins(PluginDiscovery.all)
}
