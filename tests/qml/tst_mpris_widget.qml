import QtQuick
import QtTest
import Quickshell.Services.Mpris
import shell.services
import "../modules"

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
            + ' property int tooltipShows: 0;'
            + ' property int tooltipHides: 0;'
            + ' function widgetContentColor(gid, fallback) { return fallback }'
            + ' function widgetHasFill(gid) { return false }'
            + ' function showTooltip(text, x, topY, bottomY, owner) { tooltipShows++ }'
            + ' function hideTooltip(owner) { tooltipHides++ }'
            + ' }', stage)
    }

    function makePlayer(props) {
        var p = Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property string dbusName: "org.mpris.MediaPlayer2.test";'
            + ' property string identity: "Test Player";'
            + ' property int playbackState: 1;'
            + ' property string trackTitle: "A Long Song Title That Overflows The Marquee";'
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
            + ' property int toggleCalls: 0;'
            + ' property int prevCalls: 0;'
            + ' property int nextCalls: 0;'
            + ' function togglePlaying() { toggleCalls++ }'
            + ' function previous() { prevCalls++ }'
            + ' function next() { nextCalls++ }'
            + ' }', stage)
        if (props) {
            for (var k in props)
                p[k] = props[k]
        }
        return p
    }

    function makeWidget(root) {
        var w = widgetFactory.createObject(stage, { root: root })
        if (!w) throw new Error("MprisWidget created")
        w.x = 40
        w.y = 20
        return w
    }

    function walk(item, out) {
        out = out || []
        if (!item || out.indexOf(item) >= 0)
            return out
        out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; i++)
            walk(kids[i], out)
        return out
    }

    function findMarquee(widget) {
        var all = walk(widget, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.visible && Math.round(it.width) === 88 && Math.round(it.height) === 28)
                return it
        }
        return null
    }

    function findMarqueeText(widget) {
        var clip = findMarquee(widget)
        if (!clip) return null
        for (var i = 0; i < clip.children.length; i++) {
            var c = clip.children[i]
            if (c.text !== undefined)
                return c
        }
        return null
    }

    function findDefaultRow(widget) {
        var clip = findMarquee(widget)
        return clip ? clip.parent : null
    }

    function findFullRow(widget) {
        var all = walk(widget, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.visible && Math.round(it.width) === 144 && Math.round(it.height) === 28)
                return it
        }
        return null
    }

    function findVinyl(widget) {
        var all = walk(widget, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.visible && Math.round(it.width) === 18 && Math.round(it.height) === 18)
                return it
        }
        return null
    }

    function titlePoint(widget) {
        var clip = findMarquee(widget)
        if (!clip) throw new Error("marquee/title hit area exists")
        return clip.mapToItem(widget, 20, clip.height / 2)
    }

    TestCase {
        id: tc
        name: "MprisWidgetClicks"
        when: windowShown

        function cleanup() {
            for (var i = stage.children.length - 1; i >= 0; i--) {
                var c = stage.children[i]
                if (c && c.destroy)
                    c.destroy()
            }
            Mpris._players = []
        }

        function test_idle_edge_click_toggles() {
            // Regression: the idle note is 15 px wide inside a 31 px widget;
            // the 8 px padding on each side had no MouseArea, so a click on the
            // widget edge was swallowed.
            Mpris._players = []
            var root = makeRoot()
            var widget = makeWidget(root)
            wait(80)
            verify(widget.width > 0.5, "idle widget visible")
            verify(widget.width > 20, "idle widget wider than glyph: " + widget.width)
            // Glyph centre and padding edge both toggle exactly once per click.
            mouseClick(widget, widget.width / 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "first centre click opens")
            mouseClick(widget, widget.width / 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "second centre click closes")
            mouseClick(widget, 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "first edge click opens")
            mouseClick(widget, 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "second edge click closes")
        }

        function test_active_gap_and_padding_click_toggles() {
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            var widget = makeWidget(root)
            wait(120)
            var row = findDefaultRow(widget)
            verify(!!row, "transport/title row exists")
            // Gap between the first two transport glyphs (4 px spacing).
            var a = row.children[0]
            var b = row.children[1]
            var gapX = (a.x + a.width + b.x) / 2
            var gp = row.mapToItem(widget, gapX, row.height / 2)
            mouseClick(widget, gp.x, gp.y, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "first gap click opens")
            mouseClick(widget, gp.x, gp.y, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "second gap click closes")

            // Right-hand padding outside the equalizer bars.
            mouseClick(widget, widget.width - 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "right padding click opens")
        }

        function test_title_click_toggles_and_controls_stay_functional() {
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot()
            var widget = makeWidget(root)
            wait(120)
            var tp = titlePoint(widget)
            mouseClick(widget, tp.x, tp.y, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "title click opens")
            mouseClick(widget, tp.x, tp.y, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "title click closes")

            var row = findDefaultRow(widget)
            verify(!!row, "row exists")
            var prev = row.children[0]
            var play = row.children[1]
            var next = row.children[2]
            var pp = play.mapToItem(widget, play.width / 2, play.height / 2)
            mouseClick(widget, pp.x, pp.y, Qt.LeftButton)
            wait(30)
            compare(player.toggleCalls, 1, "play/pause button toggles playback")
            compare(root.mprisVisible, false, "play button does not open popup")
            var prp = prev.mapToItem(widget, prev.width / 2, prev.height / 2)
            mouseClick(widget, prp.x, prp.y, Qt.LeftButton)
            var np = next.mapToItem(widget, next.width / 2, next.height / 2)
            mouseClick(widget, np.x, np.y, Qt.LeftButton)
            wait(30)
            compare(player.prevCalls, 1, "previous button dispatches")
            compare(player.nextCalls, 1, "next button dispatches")
            compare(root.mprisVisible, false, "transport buttons never open popup")
        }

        function test_full_mode_padding_click_and_vinyl_animation() {
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot()
            root.mprisBarStyle = "full"
            var widget = makeWidget(root)
            wait(120)
            var fullRow = findFullRow(widget)
            verify(!!fullRow, "full mode row exists")
            verify(widget.width > fullRow.width, "full mode has padding")
            mouseClick(widget, 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "first padding click opens full mode")
            mouseClick(widget, 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "second padding click closes full mode")
            mouseClick(widget, widget.width / 2, widget.height / 2, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "centre click opens full mode")

            var vinyl = findVinyl(widget)
            verify(!!vinyl, "vinyl mark exists")
            var r1 = vinyl.rotation
            wait(250)
            var r2 = vinyl.rotation
            verify(r2 > r1, "vinyl spins at vsync while playing: " + r1 + " -> " + r2)
            player.playbackState = 2
            player.isPlaying = false
            wait(80)
            var p1 = vinyl.rotation
            wait(180)
            var p2 = vinyl.rotation
            fuzzyCompare(p2, p1, 0.01, "vinyl holds its angle while paused")
            player.playbackState = 1
            player.isPlaying = true
            wait(220)
            verify(vinyl.rotation > p2, "vinyl resumes spinning on play")

            // Leaving full mode stops the spin at the held angle, and returning
            // resumes from it without snapping back to 0.
            var beforeExit = vinyl.rotation
            root.mprisBarStyle = "default"
            wait(120)
            var parked = vinyl.rotation
            verify(parked >= beforeExit - 1, "leaving full mode does not rewind the angle")
            wait(250)
            fuzzyCompare(vinyl.rotation, parked, 0.01, "vinyl holds its angle with full mode off")
            root.mprisBarStyle = "full"
            wait(180)
            verify(vinyl.rotation > parked || parked > 320,
                "vinyl resumes from the held angle: " + parked + " -> " + vinyl.rotation)

            // Hiding the widget stops the animation without losing the angle.
            var beforeHide = vinyl.rotation
            root.modMpris = false
            wait(320)
            var hiddenAngle = vinyl.rotation
            verify(hiddenAngle >= beforeHide - 1, "hiding does not rewind the angle")
            wait(250)
            fuzzyCompare(vinyl.rotation, hiddenAngle, 0.01, "vinyl stops while the widget is hidden")
            root.modMpris = true
            wait(350)
            verify(vinyl.rotation > hiddenAngle || hiddenAngle > 320,
                "vinyl resumes from the held angle after unhide: " + hiddenAngle + " -> " + vinyl.rotation)
        }

        function test_marquee_loop_resets_to_start_hold() {
            // Regression: the SequentialAnimation loop had a leading 2 s pause
            // at the end position because nothing reset x=0 at the loop
            // boundary, so every repeat parked 2.9 s at the clipped tail and
            // then snapped to the start when the scroll began.
            var player = makePlayer({ trackTitle: "A Long Enough Song Title" })
            Mpris._players = [player]
            var root = makeRoot()
            var widget = makeWidget(root)
            wait(160)
            var clip = findMarquee(widget)
            var text = findMarqueeText(widget)
            verify(!!clip && !!text, "marquee clip and text exist")
            var overflow = clip.overflow !== undefined ? clip.overflow
                : Math.max(0, text.implicitWidth - clip.width + 4)
            verify(overflow > 20, "test title overflows the marquee: " + overflow)
            var dur = Math.round(overflow * 20)

            wait(60)
            fuzzyCompare(text.x, 0, 0.5, "starts in the 2 s hold at x=0")
            wait(2000 + dur / 2 - 220)
            verify(text.x < -overflow * 0.15 && text.x > -overflow * 0.85,
                "scrolls through the middle: " + text.x)
            wait(dur / 2 + 300)
            verify(text.x <= -overflow + 2, "holds at the tail after the scroll: " + text.x)
            wait(900 + 450)
            fuzzyCompare(text.x, 0, 0.5,
                "resets to x=0 for the next start hold, got " + text.x)
            wait(1800)
            verify(text.x < 0, "next scroll begins after the start hold: " + text.x)

            player.playbackState = 2
            player.isPlaying = false
            wait(80)
            var held = text.x
            wait(200)
            fuzzyCompare(text.x, held, 0.5, "marquee holds while paused")
        }

        function test_multiple_players_selection_is_stable() {
            var paused = makePlayer({ playbackState: 2, isPlaying: false,
                trackTitle: "Paused Song", trackArtist: "Paused Artist" })
            var playing = makePlayer({ playbackState: 1, isPlaying: true,
                trackTitle: "Playing Song", trackArtist: "Playing Artist" })
            Mpris._players = [paused, playing]
            var root = makeRoot()
            var widget = makeWidget(root)
            wait(120)
            compare(widget.player, playing, "playing player is selected")
            compare(widget.playing, true, "playing state true")
            paused.trackTitle = "Paused Song Updated"
            wait(60)
            compare(widget.player, playing, "metadata update on other player does not steal selection")
            compare(widget.playing, true, "still playing")
        }
    }
}
