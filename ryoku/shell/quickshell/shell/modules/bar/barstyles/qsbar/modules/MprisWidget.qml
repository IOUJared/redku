import QtQuick
import QtQuick.Effects
import Quickshell
import Quickshell.Io
import Quickshell.Services.Mpris
import shell.services

Item {
    id: rootMod
    required property var root

    // shared player selection (ghost-filtering) - see MprisSelect.qml
    MprisSelect { id: sel }
    readonly property var  player:  sel.player
    readonly property bool active:  sel.active
    readonly property bool playing: sel.playing
    readonly property bool fullMode: root.mprisBarStyle === "full"
    readonly property int titleWidth: root.mprisTitleWidth
    readonly property bool motionAllowed: !Perf.reduceMotion && !Perf.pillFrozen
    readonly property color contentColor: root.widgetContentColor("G9", root.ink)
    readonly property color accentColor: root.widgetHasFill("G9")
        ? contentColor
        : root.seal

    readonly property string trackLabel: {
        if (!player) return ""
        var t = player.trackTitle  || ""
        var a = player.trackArtist || ""
        return a ? t + "  ·  " + a : t
    }

    // ── FULL / muse: compact real-audio waveform ───────────────────
    // Sliced from the shared 30 fps AudioBars feed (MusicBars pattern).
    // This used to spawn a private 60 fps cava per monitor and repaint a
    // Canvas per line — a second capture of the same sink for no gain.
    readonly property int museBands: 24
    readonly property bool museWanted: rootMod.visible && rootMod.active
        && rootMod.fullMode && rootMod.playing && rootMod.motionAllowed
    // Sampled on the shared widget tick (uiTimer below), never bound straight
    // to the feed: a feed-bound slice committed a bar frame per cava frame.
    // Cleared on the not-wanted edge, which restores the floor slivers
    // through the rectangles' undefined fallback.
    property var museLevels: []
    onMuseWantedChanged: {
        AudioBars.setActive(rootMod, rootMod.museWanted || rootMod.eqWanted)
        if (!rootMod.museWanted)
            rootMod.museLevels = []
    }
    Component.onCompleted: {
        AudioBars.setActive(rootMod, rootMod.museWanted || rootMod.eqWanted)
        syncVinylSpin()
    }
    Component.onDestruction: AudioBars.setActive(rootMod, false)

    // 18 px of travel (see the muse rectangles): quantizing the sampled
    // level to whole pixels means a tick landing in the same pixel assigns
    // the same value and commits nothing.
    function sampleMuseLevels() {
        var src = AudioBars.levels
        var n = AudioBars.bars
        var out = []
        for (var i = 0; i < rootMod.museBands; i++) {
            var lo = Math.floor(i / rootMod.museBands * n)
            var hi = Math.max(lo + 1, Math.floor((i + 1) / rootMod.museBands * n))
            var sum = 0, cnt = 0
            for (var k = lo; k < hi && k < n; k++) {
                sum += (src && k < src.length) ? src[k] : 0
                cnt++
            }
            out.push(Math.round(Math.min(1, Math.pow(cnt > 0 ? sum / cnt : 0, 0.7)) * 18) / 18)
        }
        rootMod.museLevels = out
    }

    // ── equalizer bar heights (0.0 - 1.0) ──
    // Driven by the shared AudioBars feed (30 fps cava), sampled on the
    // widget tick below: real levels at a bounded commit rate. This replaced
    // three infinite SequentialAnimations bouncing fake levels — those
    // ticked every vsync (540/s on DP-1), forcing a bar commit per frame all
    // playback.
    readonly property bool eqWanted: rootMod.visible && rootMod.playing && rootMod.motionAllowed
    readonly property bool eqActive: rootMod.eqWanted && !rootMod.fullMode
    onEqWantedChanged: AudioBars.setActive(rootMod, rootMod.eqWanted || rootMod.museWanted)

    function feedLevel(lo, hi) {
        var src = AudioBars.levels
        var n = AudioBars.bars
        if (!src || n === 0)
            return 0.08
        var sum = 0, cnt = 0
        for (var k = lo; k < hi && k < n; k++) {
            sum += src[k] || 0
            cnt++
        }
        return Math.max(0.08, Math.min(1, Math.pow(cnt > 0 ? sum / cnt : 0, 0.7)))
    }

    // Sampled heights, updated only by sampleEqLevels() on the shared tick.
    // Binding the rectangles to the feed instead committed a bar frame per
    // cava frame on every output for the whole playback.
    property real sampledH1: 0.08
    property real sampledH2: 0.08
    property real sampledH3: 0.08
    readonly property real barH1: rootMod.eqActive ? rootMod.sampledH1 : 0.08
    readonly property real barH2: rootMod.eqActive ? rootMod.sampledH2 : 0.08
    readonly property real barH3: rootMod.eqActive ? rootMod.sampledH3 : 0.08

    // 13 px of travel (the EQ item is 14 px tall, minus 1): quantizing to
    // whole pixels keeps steady passages from committing on every tick.
    function sampleEqLevels() {
        rootMod.sampledH1 = Math.round(rootMod.feedLevel(0, 10) * 13) / 13
        rootMod.sampledH2 = Math.round(rootMod.feedLevel(10, 26) * 13) / 13
        rootMod.sampledH3 = Math.round(rootMod.feedLevel(26, 40) * 13) / 13
    }

    // One 50 ms tick drives the marquee and samples the EQ/waveform levels,
    // so the whole widget commits at most once per tick instead of once per
    // cava frame plus once per marquee step interleaved. The marquee keeps
    // its exact 50 ms step cadence and holds; the sampled bars follow the
    // same smoothed feed, read at the tick rather than per frame.
    Timer {
        id: uiTimer
        interval: 50
        repeat: true
        running: marqueeClip.marqueeScrolling || rootMod.eqActive || rootMod.museWanted
        onTriggered: {
            if (marqueeClip.marqueeScrolling)
                marqueeClip.stepScroll()
            if (rootMod.eqActive)
                rootMod.sampleEqLevels()
            if (rootMod.museWanted)
                rootMod.sampleMuseLevels()
        }
    }

    // Vinyl rotation steps on a 33 ms Timer, not a vsync-paced
    // NumberAnimation: a running animation commits a frame every vsync
    // (540/s on DP-1) for a 3.2 s revolution nobody can resolve past
    // ~30 fps. Stopping the timer leaves spinAngle at the held angle, and
    // resuming continues from there, as the old explicit animation did.
    function syncVinylSpin() {
        if (!vinylTimer) return
        var want = rootMod.visible && rootMod.fullMode && rootMod.active
            && rootMod.playing && rootMod.motionAllowed
        if (!want)
            vinylTimer.stop()
        else if (!vinylTimer.running)
            vinylTimer.start()
    }
    onMotionAllowedChanged: {
        if (marqueeClip) marqueeClip.resetMarquee()
        syncVinylSpin()
    }
    onFullModeChanged: {
        if (!fullMode) marqueeClip.resetMarquee()
        syncVinylSpin()
    }
    onVisibleChanged: syncVinylSpin()
    onActiveChanged: syncVinylSpin()
    onPlayingChanged: syncVinylSpin()

    visible: implicitWidth > 0.5
    implicitWidth: root.modMpris
        ? (active
            ? ((fullMode ? fullRow.implicitWidth : defaultRow.implicitWidth) + 18)
            : (idleNote.implicitWidth + 16))
        : 0
    implicitHeight: 28
    opacity: root.modMpris ? 1 : 0

    Behavior on opacity { NumberAnimation { duration: 140; easing.type: Easing.OutCubic } }

    Behavior on implicitWidth {
        NumberAnimation { duration: 220; easing.type: Easing.OutCubic }
    }

    // Whole-widget fallback click: hits the padding and gaps the individual
    // glyph MouseAreas do not cover. Transport buttons and the title areas sit
    // above this and keep their own actions.
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton
        cursorShape: Qt.PointingHandCursor
        onClicked: { tip.hide(); root.mprisVisible = !root.mprisVisible }
    }

    // ── idle: a single music-note, clickable to open the no-song panel ──
    IconText {
        id: idleNote
        anchors.centerIn: parent
        visible: !rootMod.active
        text: ""   // music_note
        font.pixelSize: 15
        color: Qt.rgba(rootMod.contentColor.r, rootMod.contentColor.g, rootMod.contentColor.b, 0.45)
        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.LeftButton
            cursorShape: Qt.PointingHandCursor
            onClicked: root.mprisVisible = !root.mprisVisible
        }
    }

    Row {
        id: defaultRow
        visible: rootMod.active && !rootMod.fullMode
        anchors.centerIn: parent
        spacing: 4

        // ── prev ──
        IconText {
            anchors.verticalCenter: parent.verticalCenter
            text: ""
            font.pixelSize: 13
            fill: 1
            color: (rootMod.player && rootMod.player.canGoPrevious)
                ? Qt.rgba(rootMod.contentColor.r, rootMod.contentColor.g, rootMod.contentColor.b, 0.7)
                : Qt.rgba(rootMod.contentColor.r, rootMod.contentColor.g, rootMod.contentColor.b, 0.22)
            Behavior on color { ColorAnimation { duration: 150 } }
            MouseArea {
                anchors.fill: parent; cursorShape: Qt.PointingHandCursor
                onClicked: if (rootMod.player) rootMod.player.previous()
            }
        }

        // ── play / pause ──
        IconText {
            anchors.verticalCenter: parent.verticalCenter
            text: rootMod.playing ? "" : ""
            font.pixelSize: 13
            fill: 1
            color: rootMod.accentColor
            MouseArea {
                anchors.fill: parent; cursorShape: Qt.PointingHandCursor
                onClicked: if (rootMod.player) rootMod.player.togglePlaying()
            }
        }

        // ── next ──
        IconText {
            anchors.verticalCenter: parent.verticalCenter
            text: ""
            font.pixelSize: 13
            fill: 1
            color: (rootMod.player && rootMod.player.canGoNext)
                ? Qt.rgba(rootMod.contentColor.r, rootMod.contentColor.g, rootMod.contentColor.b, 0.7)
                : Qt.rgba(rootMod.contentColor.r, rootMod.contentColor.g, rootMod.contentColor.b, 0.22)
            Behavior on color { ColorAnimation { duration: 150 } }
            MouseArea {
                anchors.fill: parent; cursorShape: Qt.PointingHandCursor
                onClicked: if (rootMod.player) rootMod.player.next()
            }
        }

        // ── marquee title ──
        // Plain clipping now: the old MultiEffect masked layer re-rasterised
        // an FBO + mask pass on every scroll tick (60/s), the single most
        // expensive item in the bar while a long title scrolled.
        Item {
            id: marqueeClip
            implicitWidth: rootMod.titleWidth
            width: rootMod.titleWidth
            height: 28
            anchors.verticalCenter: parent.verticalCenter
            clip: true

            // The title is the widget's own surface -- the transport glyphs beside
            // it keep their own clicks -- so this is where a click means "show me
            // the track", i.e. open the now-playing card.
            MouseArea {
                anchors.fill: parent
                acceptedButtons: Qt.LeftButton
                cursorShape: Qt.PointingHandCursor
                onClicked: { tip.hide(); root.mprisVisible = !root.mprisVisible }
            }

            Text {
                id: marqueeText
                anchors.verticalCenter: parent.verticalCenter
                text: rootMod.trackLabel
                color: rootMod.contentColor
                font.family: root.mono
                font.pixelSize: 12
                x: 0
                Behavior on color { ColorAnimation { duration: 200 } }
                onTextChanged: marqueeClip.resetMarquee()
            }
            onWidthChanged: if (marqueeText) resetMarquee()

            readonly property real overflow: Math.max(0,
                marqueeText.implicitWidth - marqueeClip.width + 4)
            readonly property bool marqueeScrolling: overflow > 0
                && rootMod.visible && rootMod.playing && !rootMod.fullMode && rootMod.motionAllowed
            onOverflowChanged: resetMarquee()
            onMarqueeScrollingChanged: resetMarquee()

            // Scroll stepped by the shared widget tick (uiTimer, 50 ms): 50 px/s
            // in 2.5 px steps with a 2 s hold at start and 0.9 s at the end. A
            // vsync-paced NumberAnimation here committed a bar frame every
            // vsync (540/s on DP-1) for the whole scroll; 20 fps steps are
            // visually identical at 50 px/s.
            property int marqueePhase: 0 // 0 = start hold, 1 = scrolling, 2 = tail hold
            property int marqueeTicks: 0
            function stepScroll() {
                marqueeTicks++
                if (marqueePhase === 0) {
                    if (marqueeTicks >= 40) {
                        marqueePhase = 1
                        marqueeTicks = 0
                    }
                } else if (marqueePhase === 1) {
                    marqueeText.x = Math.max(-overflow, marqueeText.x - 2.5)
                    if (marqueeText.x <= -overflow) {
                        marqueePhase = 2
                        marqueeTicks = 0
                    }
                } else if (marqueeTicks >= 18) {
                    // Loop boundary: return to the start before the leading
                    // 2 s hold, otherwise every repeat parks at the tail.
                    marqueeText.x = 0
                    marqueePhase = 0
                    marqueeTicks = 0
                }
            }

            function resetMarquee() {
                if (!marqueeText) return
                marqueeText.x = 0
                marqueePhase = 0
                marqueeTicks = 0
            }

            Connections {
                target: rootMod
                function onPlayingChanged() { marqueeClip.resetMarquee() }
                function onVisibleChanged() { marqueeClip.resetMarquee() }   // stop/restart the scroll when the widget is hidden (toggle off)
            }
        }

        // ── equalizer bars ──
        // Three scene-graph rectangles showing the tick-sampled AudioBars
        // levels. No height Behavior: a Behavior restarts an 80 ms
        // vsync-paced animation on every feed frame, so the animation clock
        // (and a bar commit per vsync) never idled during playback.
        Item {
            id: eqBars
            implicitWidth: 16
            width: 16
            height: 14
            anchors.verticalCenter: parent.verticalCenter

            readonly property color tint: rootMod.accentColor

            Repeater {
                model: 3
                Rectangle {
                    required property int index
                    width: 3
                    radius: 1.5
                    height: Math.max(3, (index === 0 ? rootMod.barH1 : index === 1 ? rootMod.barH2 : rootMod.barH3) * (eqBars.height - 1))
                    x: 1.5 + index * 5
                    anchors.bottom: parent.bottom
                    color: eqBars.tint
                }
            }
            MouseArea {
                anchors.fill: parent
                acceptedButtons: Qt.LeftButton
                cursorShape: Qt.PointingHandCursor
                onClicked: { tip.hide(); root.mprisVisible = !root.mprisVisible }
            }
        }
    }

    // ── FULL: muse-style vinyl · centered waveform · transport state ──
    Item {
        id: fullRow
        visible: rootMod.active && rootMod.fullMode
        anchors.centerIn: parent
        implicitWidth: fullMuseCore.width
        implicitHeight: 28

        Item {
            id: fullMuseCore
            anchors.centerIn: parent
            width: 144
            height: 28

            Row {
                id: museRow
                anchors.centerIn: parent
                spacing: 7

                Item {
                    id: vinylMark
                    width: 18
                    height: 18
                    anchors.verticalCenter: parent.verticalCenter
                    transformOrigin: Item.Center
                    property real spinAngle: 0
                    rotation: spinAngle
                    // 33 ms steps (360 deg per 3.2 s), stopped at the held angle
                    // whenever the spin is not wanted; see syncVinylSpin.
                    Timer {
                        id: vinylTimer
                        interval: 33
                        repeat: true
                        running: false
                        onTriggered: vinylMark.spinAngle =
                            (vinylMark.spinAngle + 3.75) % 360
                    }

                    Canvas {
                        id: vinylCanvas
                        anchors.fill: parent
                        antialiasing: true
                        property color tint: rootMod.accentColor
                        onTintChanged: requestPaint()
                        onPaint: {
                            var ctx = getContext("2d")
                            ctx.clearRect(0, 0, width, height)
                            ctx.strokeStyle = tint
                            ctx.fillStyle = tint
                            ctx.lineWidth = 1.4

                            ctx.beginPath()
                            ctx.arc(width / 2, height / 2, 7.2, 0, Math.PI * 2)
                            ctx.stroke()
                            ctx.globalAlpha = 0.55
                            ctx.beginPath()
                            ctx.arc(width / 2, height / 2, 4.6, -0.35, 2.35)
                            ctx.stroke()
                            ctx.beginPath()
                            ctx.arc(width / 2, height / 2, 4.6, 2.8, 5.5)
                            ctx.stroke()
                            ctx.globalAlpha = 1
                            ctx.beginPath()
                            ctx.arc(width / 2, height / 2, 1.45, 0, Math.PI * 2)
                            ctx.fill()
                        }
                        Component.onCompleted: requestPaint()
                    }

                }

                Item {
                    id: museWaveform
                    width: 96
                    height: 22
                    anchors.verticalCenter: parent.verticalCenter

                    // Scene-graph bars over the shared AudioBars feed;
                    // was a Canvas repainting per 60 fps cava line.
                    Repeater {
                        model: rootMod.museBands
                        Rectangle {
                            required property int index
                            readonly property real lvl: rootMod.museLevels[index] !== undefined
                                                        ? rootMod.museLevels[index] : 0.04
                            width: 2
                            radius: 1
                            height: 2 + lvl * 18
                            y: (parent.height - height) / 2
                            x: index * 4.087
                            color: rootMod.accentColor
                        }
                    }
                }

                Item {
                    id: transportMark
                    anchors.verticalCenter: parent.verticalCenter
                    width: 16
                    height: 18

                    Row {
                        anchors.centerIn: parent
                        spacing: 3
                        visible: rootMod.playing
                        Repeater {
                            model: 2
                            Rectangle {
                                width: 3
                                height: 10
                                radius: 1
                                color: rootMod.accentColor
                            }
                        }
                    }

                    Canvas {
                        id: playCanvas
                        anchors.centerIn: parent
                        width: 11
                        height: 12
                        visible: !rootMod.playing
                        antialiasing: true
                        property color tint: rootMod.accentColor
                        onTintChanged: requestPaint()
                        onPaint: {
                            var ctx = getContext("2d")
                            ctx.clearRect(0, 0, width, height)
                            ctx.fillStyle = tint
                            ctx.beginPath()
                            ctx.moveTo(2, 1)
                            ctx.lineTo(width - 1, height / 2)
                            ctx.lineTo(2, height - 1)
                            ctx.closePath()
                            ctx.fill()
                        }
                        Component.onCompleted: requestPaint()
                    }
                }
            }

            MouseArea {
                anchors.fill: parent
                z: 2
                hoverEnabled: true
                acceptedButtons: Qt.LeftButton
                cursorShape: Qt.PointingHandCursor
                // Full mode shows no transport glyphs, so a click on it means the
                // same as a click on the compact title: open the now-playing card,
                // where play/pause (and Space) live. The wheel still skips tracks.
                onClicked: { tip.hide(); root.mprisVisible = !root.mprisVisible }
                onWheel: function(wheel) {
                    if (!rootMod.player || wheel.angleDelta.y === 0) return
                    if (wheel.angleDelta.y > 0) {
                        if (rootMod.player.canGoNext) rootMod.player.next()
                    } else if (rootMod.player.canGoPrevious) {
                        rootMod.player.previous()
                    }
                    wheel.accepted = true
                }
            }
        }
    }

    readonly property string tooltipText: player
        ? (player.trackArtist ? player.trackArtist + " - " + player.trackTitle : player.trackTitle)
        : ""

    TooltipMixin { id: tip; root: rootMod.root; owner: rootMod; text: rootMod.tooltipText }

    MouseArea {
        anchors.fill: parent
        hoverEnabled: true
        acceptedButtons: Qt.RightButton
        onEntered: { if (rootMod.tooltipText) tip.show() }
        onExited:  { tip.hide() }
        onClicked: { tip.hide(); root.mprisVisible = !root.mprisVisible }
    }
}
