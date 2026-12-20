import QtQuick
import QtTest
import Quickshell.Services.Mpris
import shell.services
import "../modules"

// The EQ bars must sample the 30 fps AudioBars feed on the widget's own
// 50 ms tick (the marquee cadence) instead of binding straight to the feed:
// a feed-bound height commits a bar frame on every cava frame, on every
// output, for the whole playback. Heights are also pixel-quantized, so a
// tick whose sampled level lands in the same pixel does not commit at all.
Item {
    id: harness
    width: 800
    height: 200

    Item { id: stage; anchors.fill: parent }

    Component {
        id: widgetFactory
        MprisWidget {
            width: implicitWidth
            height: implicitHeight
        }
    }

    function makeRoot() {
        return Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property bool mprisVisible: false;'
            + ' property bool modMpris: true;'
            + ' property string mprisBarStyle: "default";'
            + ' property int mprisTitleWidth: 88;'
            + ' property color ink: "#ffffff";'
            + ' property color seal: "#ff5555";'
            + ' property string mono: "monospace";'
            + ' property var tooltipOwner: null;'
            + ' property string tooltipText: "";'
            + ' function widgetContentColor(gid, fallback) { return fallback }'
            + ' function widgetHasFill(gid) { return false }'
            + ' function showTooltip(text, x, topY, bottomY, owner) {}'
            + ' function hideTooltip(owner) {}'
            + ' }', stage)
    }

    function makePlayer() {
        return Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property string dbusName: "org.mpris.MediaPlayer2.test";'
            + ' property string identity: "Test Player";'
            + ' property int playbackState: 1;'
            + ' property string trackTitle: "A Song";'
            + ' property string trackArtist: "Artist";'
            + ' property var trackArtists: ["Artist"];'
            + ' property string trackAlbum: "Album";'
            + ' property string trackArtUrl: "";'
            + ' property real position: 30;'
            + ' property real length: 180;'
            + ' property bool isPlaying: true;'
            + ' property bool canSeek: true;'
            + ' property bool canGoPrevious: true;'
            + ' property bool canGoNext: true;'
            + ' property bool canTogglePlaying: true;'
            + ' property bool shuffleSupported: true;'
            + ' property bool loopSupported: true;'
            + ' property bool shuffle: false;'
            + ' property int loopState: 0;'
            + ' function togglePlaying() {}'
            + ' function previous() {}'
            + ' function next() {}'
            + ' }', stage)
    }

    function fillLevels(v) {
        var out = []
        for (var i = 0; i < 40; i++)
            out.push(v)
        return out
    }

    function walkVisible(item, out, parentVisible) {
        if (!item)
            return out
        var vis = parentVisible && item.visible !== false
        if (vis)
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; i++)
            walkVisible(kids[i], out, vis)
        return out
    }

    function findEqBars(widget) {
        var all = walkVisible(widget, [], true)
        var bars = []
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            // EQ rectangles are the only visible 3 px wide Rectangles in the
            // default (non-full) row.
            if (typeof it.radius === "number" && Math.round(it.width) === 3)
                bars.push(it)
        }
        return bars
    }

    // Feed mutator: reassigns AudioBars.levels every 10 ms, like a cava feed
    // publishing faster than the widget tick.
    property bool feedHigh: false
    Timer {
        id: feedMutator
        interval: 10
        repeat: true
        running: false
        onTriggered: {
            harness.feedHigh = !harness.feedHigh
            AudioBars.levels = harness.fillLevels(harness.feedHigh ? 0.95 : 0.05)
        }
    }

    TestCase {
        id: tc
        name: "MprisWidgetSampling"
        when: windowShown

        function cleanup() {
            feedMutator.running = false
            for (var i = stage.children.length - 1; i >= 0; i--) {
                var c = stage.children[i]
                if (c && c.destroy)
                    c.destroy()
            }
            Mpris._players = []
            AudioBars.levels = harness.fillLevels(0.5)
        }

        function test_eq_heights_sampled_at_tick_not_per_feed_frame() {
            var player = makePlayer()
            Mpris._players = [player]
            AudioBars.levels = harness.fillLevels(0.5)
            var widget = widgetFactory.createObject(stage, { root: makeRoot() })
            verify(!!widget, "widget created")
            wait(200)
            var bars = harness.findEqBars(widget)
            compare(bars.length, 3, "three EQ bars exist")
            var changes = 0
            bars[0].heightChanged.connect(function() { changes++ })
            feedMutator.running = true
            wait(1000)
            feedMutator.running = false
            // Feed-bound (old behaviour): one height change per mutation,
            // about 100 in 1 s. Sampled at the 50 ms tick: at most one per
            // tick, 20 in 1 s, fewer when consecutive samples quantize to
            // the same pixel.
            verify(changes < 40,
                "EQ height changes are tick-sampled, got " + changes + " in 1 s")
        }

        function test_eq_heights_pixel_quantized_and_floor_when_paused() {
            var player = makePlayer()
            Mpris._players = [player]
            // Raw level whose feedLevel() result is 0.72: unquantized height
            // would be 0.72 * 13 = 9.36 px; pixel-quantized it is exactly 9.
            AudioBars.levels = harness.fillLevels(Math.pow(0.72, 1 / 0.7))
            var widget = widgetFactory.createObject(stage, { root: makeRoot() })
            verify(!!widget, "widget created")
            wait(250)
            var bars = harness.findEqBars(widget)
            compare(bars.length, 3, "three EQ bars exist")
            fuzzyCompare(bars[0].height, 9, 0.05,
                "EQ height quantized to whole pixels, got " + bars[0].height)

            player.playbackState = 2
            player.isPlaying = false
            wait(250)
            fuzzyCompare(bars[0].height, 3, 0.05,
                "EQ bars fall to the floor height while paused, got " + bars[0].height)
        }
    }
}
