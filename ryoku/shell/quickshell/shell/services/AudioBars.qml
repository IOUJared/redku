pragma Singleton
import QtQuick
import Quickshell
import Ryoku.Blobs
import "../utils/menupoll.js" as MenuPoll

Singleton {
    id: root

    property var activeOwners: []
    readonly property bool active: activeOwners.length > 0
    // Single cava owner: when the GPUI bar slice is on, the daemon
    // owns cava for the bar-media topic and this feed stands down
    // (remaining QML EQ surfaces freeze until their own slices port;
    // the gate is an explicit opt-in and off by default).
    readonly property bool analysing: root.active && !Perf.pillFrozen && !Config.styleOwnsBar
    readonly property int bars: 40
    readonly property int fps: 30
    readonly property list<real> levels: feed.levels
    readonly property real energy: feed.energy
    readonly property bool silent: feed.silent

    function setActive(owner, enabled) {
        activeOwners = MenuPoll.setOwnership(activeOwners, owner, enabled);
    }

    CavaFeed {
        id: feed
        active: root.analysing
        bars: root.bars
        framerate: root.fps
        method: "pipewire"
        source: Audio.musicSink !== "" ? Audio.musicSink + ".monitor" : "auto"
        autosens: true
        sensitivity: 150
        noiseReduction: 25
        peakFollow: true
        staleMs: 120
    }
}
