import QtQuick
import QtTest
import "../modules"

Item {
    id: harness
    width: 800
    height: 200

    Item { id: stage; anchors.fill: parent }

    Component {
        id: streamFactory
        ParticleStream {
            width: 600
            height: 28
        }
    }

    function makeTheme() {
        return Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property color seal: "#ff5555";'
            + ' property string colorsPath: "";'
            + ' property string themeNamePath: "";'
            + ' property string lastAppliedName: "";'
            + ' property int notifCount: 0;'
            + ' property string networkMode: "";'
            + ' property bool omarchyUpdateAvail: false;'
            + ' property bool notifSilenced: false;'
            + ' property string voxState: "idle";'
            + ' property int aiClPct5h: 0;'
            + ' property int aiCxQuotaPct: 0;'
            + ' property int aiCxPct5h: 0;'
            + ' property string aiCxQuotaLabel: "";'
            + ' property int aiOcPct5h: 0;'
            + ' }', stage)
    }

    function makeLayout() {
        // One gap between two pill runs: 100..400.
        return Qt.createQmlObject('import QtQuick 2.15; Item {'
            + ' property var pillRuns: [{ s: 0, e: 0 }, { s: 1, e: 1 }];'
            + ' function runRightEdge(i) { return i === 0 ? 100 : 500 }'
            + ' function runLeftEdge(i) { return i === 0 ? 0 : 400 }'
            + ' }', stage)
    }

    function makeStream() {
        var s = streamFactory.createObject(stage, {
            theme: makeTheme(), layout: makeLayout(), mode: 7 })
        if (!s) throw new Error("ParticleStream created")
        // Keep the armed intro out of the idle assertions below.
        s.armedIntroShown7 = true
        return s
    }

    function findCanvas(stream) {
        var all = []
        ;(function walk(item) {
            if (!item || all.indexOf(item) >= 0) return
            all.push(item)
            var kids = item.children || []
            for (var i = 0; i < kids.length; i++) walk(kids[i])
        })(stream)
        for (var j = 0; j < all.length; j++)
            if (all[j].paintTick !== undefined) return all[j]
        return null
    }

    TestCase {
        id: tc
        name: "ParticleStreamDormant"
        when: windowShown

        function cleanup() {
            for (var i = stage.children.length - 1; i >= 0; i--) {
                var c = stage.children[i]
                if (c && c.destroy)
                    c.destroy()
            }
        }

        function test_mode7_dormant_pacing() {
            // Idle, no pulses: the ambient field keeps drifting (animating7
            // stays true in mode 7) but the repaint pace is the 500 ms
            // dormant tick, not the 250 ms ambient idle tick.
            var stream = makeStream()
            var canvas = findCanvas(stream)
            verify(!!canvas, "stream canvas exists")
            stream.active = true

            var waited = 0
            while (canvas.lastPaintNow <= 0 && waited < 1500) {
                wait(40)
                waited += 40
            }
            verify(canvas.lastPaintNow > 0, "mode 7 painted a first frame")
            wait(80)
            compare(stream.pulses.length, 0, "no pulses at idle")
            verify(stream.animating7, "mode 7 keeps animating the ambient field")
            compare(canvas.paintTick, stream.reactorDormantTick7,
                "idle no-pulse paintTick is the dormant tick, got " + canvas.paintTick)

            // Pulses present but all dead: same dormant pace at the
            // end-of-frame site.
            stream.pulses = [{ t: Date.now() - 10000, k: "win", d: 1 }]
            stream.requestFrame()
            waited = 0
            while (canvas.paintTick !== stream.reactorDormantTick7 && waited < 900) {
                wait(40)
                waited += 40
            }
            compare(canvas.paintTick, stream.reactorDormantTick7,
                "dead-pulses paintTick settles to dormant tick, got " + canvas.paintTick)

            // Onset: a fresh pulse re-arms the fast tick at once.
            stream.pushPulse("win", 1, {})
            compare(canvas.paintTick, stream.reactorFrameTick7,
                "pushPulse onset sets the fast tick immediately")
            wait(150)
            compare(canvas.paintTick, stream.reactorFrameTick7,
                "live win pulse paints at the fast tick, got " + canvas.paintTick)

            // Hold phase unchanged: a held text pulse paints at the hold
            // tick (the fast/hold pacing the revert note protects).
            verify(stream.pushText("HELLO", "", 1, "long"), "text pulse pushed")
            var p = stream.pulses[stream.pulses.length - 1]
            verify(p && p.k === "text", "text pulse is last")
            p.t = Date.now() - 3000
            stream.pulses = [p]
            stream.requestFrame()
            waited = 0
            while (canvas.paintTick !== stream.reactorHoldTick7 && waited < 900) {
                wait(40)
                waited += 40
            }
            compare(canvas.paintTick, stream.reactorHoldTick7,
                "held text paints at the hold tick, got " + canvas.paintTick)
        }
    }
}
