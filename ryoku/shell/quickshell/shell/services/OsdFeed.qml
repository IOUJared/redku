pragma Singleton

import QtQuick
import Quickshell
import Quickshell.Io
import Ryoku.Ui.Singletons

// QML view of the daemon `osd` topic. The volume and mic OSDs read PipeWire
// directly (Redku owns the audio graph in QML), but brightness has no
// QML-observable source: the media keys and the brightness verb both drive the
// backlight directly, so the daemon watches the primary backlight and pushes
// {brightness:{seq,value}} here. The brightness OSD shows when `brightnessSeq`
// advances and binds `brightness` (0..1) to its bar. Contract 12 sec 3, sec 9.
Singleton {
    id: root

    property real brightness: 0
    property int brightnessSeq: 0
    property int previewSeq: 0
    property real expectedMicVolume: -1
    property double expectedMicVolumeAt: 0

    // The lock-key readout (Caps, Num, Win, Fn, Scroll) rides the daemon
    // osd topic's lock frame: the daemon owns the compositor locks read
    // and the keyboard LED watches.
    property string lockText: ""
    property string lockIcon: ""
    property int lockSeq: 0
    // The lock OSD is built 1.5s after the shell starts. A press in that gap
    // is still shown. A window created after this span does not replay it.
    readonly property int lockReplayMs: 3000
    property double lockAt: 0

    function expectMicVolume(value) {
        root.expectedMicVolume = value
        root.expectedMicVolumeAt = Date.now()
    }

    function acceptsMicVolume(value) {
        return root.expectedMicVolumeAt > 0
            && Date.now() - root.expectedMicVolumeAt < 1500
            && Math.abs(value - root.expectedMicVolume) < 0.015
    }


    signal volumeRequested()
    signal brightnessRequested()
    signal micRequested()
    signal keyboardRequested()
    signal lockRequested()
    signal mediaRequested(string action)
    signal hideRequested()

    // The label and the glyph are fixed at request time, so a later lock change
    // never rewrites the pop-up that is still showing.
    function showLock(text, icon) {
        root.lockText = text;
        root.lockIcon = icon;
        root.lockAt = Date.now();
        root.lockSeq = root.lockSeq + 1;
        root.lockRequested();
    }

    IpcHandler {
        target: "osd"
        function preview(): void { root.previewSeq++; }
        function volume(): void { root.volumeRequested(); }
        function brightness(): void { root.brightnessRequested(); }
        function mic(): void { root.micRequested(); }
        function keyboard(): void { root.keyboardRequested(); }
        function lock(text: string, icon: string): void { root.showLock(text, icon); }
        function media(action: string): string {
            const normalized = action.length === 0 ? "play" : action
            if (!["play", "pause", "next", "previous"].includes(normalized))
                return "Unknown action: play, pause, next or previous"
            root.mediaRequested(normalized)
            return normalized
        }
        function hide(): void { root.hideRequested(); }
    }
    readonly property string sockPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-shell.sock"

    function lockText(key, on) {
        switch (key) {
        case "caps": return on ? I18n.tr("Caps Lock On") : I18n.tr("Caps Lock Off");
        case "num": return on ? I18n.tr("Num Lock On") : I18n.tr("Num Lock Off");
        case "scroll": return on ? I18n.tr("Scroll Lock On") : I18n.tr("Scroll Lock Off");
        case "win": return on ? I18n.tr("Win Lock On") : I18n.tr("Win Lock Off");
        case "fn": return on ? I18n.tr("Fn Lock On") : I18n.tr("Fn Lock Off");
        default: return "";
        }
    }

    function apply(line) {
        try {
            const frame = JSON.parse(line);
            const b = frame.brightness;
            if (b) {
                if (typeof b.value === "number")
                    root.brightness = Math.max(0, Math.min(1, b.value));
                if (typeof b.seq === "number")
                    root.brightnessSeq = b.seq;
            }
            const l = frame.lock;
            if (l && typeof l.seq === "number" && l.seq !== root.lockSeq) {
                const text = root.lockText(l.key, l.on === true);
                if (text)
                    root.showLock(text, l.key + "-lock");
            }
        } catch (e) {
            // A malformed frame must never wedge the OSD; keep the last value.
        }
    }

    // Subscribe once for the whole shell; every screen's brightness OSD reads
    // this singleton rather than opening its own socket.
    Socket {
        id: sub
        property int retryMs: 2000
        path: root.sockPath
        parser: SplitParser { onRead: line => root.apply(line) }
        Component.onCompleted: connected = true
        onConnectionStateChanged: {
            if (connected) {
                sub.retryMs = 2000;
                write("subscribe osd\n");
                flush();
            } else {
                sub.retryMs = Math.min(sub.retryMs * 2, 30000);
                retry.restart();
            }
        }
    }

    // The daemon may be down at load or restart under the shell; retry quietly.
    Timer {
        id: retry
        interval: sub.retryMs
        onTriggered: if (!sub.connected) sub.connected = true
    }
}
