import QtQuick
import QtTest
import Quickshell.Services.Mpris
import shell.services
import "../panels"
import "../modules"

// End-to-end reproduction of the qsbar host contract: the bar widget toggles
// Theme.mprisVisible, and a LazyLoader-style host creates MprisPanel after
// that flag is already true (asynchronous creation) and tears it down 1 s
// after close, exactly like VariantRoot.qml's LazyLoader + hold timer.
Item {
    id: harness
    width: 1000
    height: 700

    Item { id: stage; anchors.fill: parent }

    property var themeRoot: null
    property var panel: null
    // Nonzero async creation delay (a LazyLoader async-complete happens on a
    // later event-loop turn, not synchronously on the click).
    property int createDelay: 40
    // Models a loader that cancels a still-pending async load when the flag
    // closes before the item exists (the other legal LazyLoader outcome is
    // creation born-closed, covered by the default path).
    property bool cancelCreateOnClose: false

    Component { id: panelFactory; MprisPanel { } }
    Component {
        id: widgetFactory
        MprisWidget {
            width: implicitWidth
            height: implicitHeight
        }
    }

    Connections {
        target: harness.themeRoot
        function onMprisVisibleChanged() { harness.onVisibilityChanged() }
    }
    Timer {
        id: createTimer
        interval: harness.createDelay
        onTriggered: {
            // A LazyLoader's activeAsync stays true until its hold ends, so a
            // click-close before the async load finishes still yields a panel
            // born closed (root.mprisVisible false).
            if (harness.panel || !harness.themeRoot)
                return
            harness.panel = panelFactory.createObject(stage, { root: harness.themeRoot })
        }
    }
    Timer {
        id: holdTimer
        interval: 1000
        onTriggered: {
            if (harness.panel && harness.themeRoot && !harness.themeRoot.mprisVisible) {
                harness.panel.destroy()
                harness.panel = null
            }
        }
    }

    function onVisibilityChanged() {
        if (!harness.themeRoot)
            return
        if (harness.themeRoot.mprisVisible) {
            if (!harness.panel)
                createTimer.restart()
        } else if (harness.panel) {
            holdTimer.restart()
        } else if (harness.cancelCreateOnClose) {
            createTimer.stop()
        }
    }

    function makeRoot() {
        var r = Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property var activePopupScreen: null;'
            + ' property bool mprisVisible: false;'
            + ' property bool modMpris: true;'
            + ' property string mprisBarStyle: "default";'
            + ' property int mprisTitleWidth: 88;'
            + ' property int v2BarHeight: 42;'
            + ' property real mprisBarX: 400;'
            + ' property string barPosition: "top";'
            + ' property real panelRadius: 10;'
            + ' property color panelBorder: "#333333";'
            + ' property color panelOuterBorderColor: "#333333";'
            + ' property int panelOuterBorderW: 1;'
            + ' property color bg: "#111111";'
            + ' property color ink: "#ffffff";'
            + ' property string mono: "monospace";'
            + ' property color seal: "#ff5555";'
            + ' property color sumi: "#888888";'
            + ' property color sumiHi: "#aaaaaa";'
            + ' property color sep: "#333333";'
            + ' property color paper: "#181616";'
            + ' property color fillActive: "#444444";'
            + ' property color fillHover: "#333333";'
            + ' property color fillIdle: "#222222";'
            + ' property real panelButtonRadius: 4;'
            + ' property color pillShadow: "#000000";'
            + ' property bool barShadowEnabled: false;'
            + ' property var tooltipOwner: null;'
            + ' property string tooltipText: "";'
            + ' property int insetCalls: 0;'
            + ' function setPanelInsetX(x) { insetCalls++ }'
            + ' function widgetContentColor(gid, fallback) { return fallback }'
            + ' function widgetHasFill(gid) { return false }'
            + ' function showTooltip(text, x, topY, bottomY, owner) { }'
            + ' function hideTooltip(owner) { }'
            + ' }', stage)
        return r
    }

    function makePlayer(props) {
        var p = Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property string dbusName: "org.mpris.MediaPlayer2.test";'
            + ' property string identity: "Test Player";'
            + ' property int playbackState: 1;'
            + ' property string trackTitle: "Test Song";'
            + ' property string trackArtist: "Test Artist";'
            + ' property var trackArtists: ["Test Artist"];'
            + ' property string trackAlbum: "Test Album";'
            + ' property string trackArtUrl: "";'
            + ' property real position: 40;'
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

    function effectiveOpacity(item) {
        var o = 1
        var it = item
        while (it && it !== harness) {
            if (it.opacity !== undefined)
                o *= it.opacity
            it = it.parent
        }
        return o
    }

    function findVisibleText(root, text) {
        var all = walk(root, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.text !== undefined && String(it.text) === text
                    && it.visible === true && effectiveOpacity(it) > 0.5)
                return it
        }
        return null
    }

    TestCase {
        id: tc
        name: "MprisHostFirstClick"
        when: windowShown

        function cleanup() {
            createTimer.stop()
            holdTimer.stop()
            harness.cancelCreateOnClose = false
            if (harness.panel) {
                harness.panel.destroy()
                harness.panel = null
            }
            harness.themeRoot = null
            for (var i = stage.children.length - 1; i >= 0; i--) {
                var c = stage.children[i]
                if (c && c.destroy)
                    c.destroy()
            }
            Mpris._players = []
            AudioBars.reset()
            Equalizer.reset()
        }

        function makeWidget(root) {
            var w = widgetFactory.createObject(stage, { root: root })
            if (!w) throw new Error("MprisWidget created")
            w.x = 40
            w.y = 20
            return w
        }

        function titlePoint(widget) {
            var clip = findMarquee(widget)
            if (!clip) throw new Error("title hit area exists")
            return clip.mapToItem(harness, 20, clip.height / 2)
        }

        function test_first_click_opens_visible_card_and_second_closes() {
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)

            var pt = titlePoint(widget)
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "first click sets open")
            verify(!!harness.panel, "lazy host built the panel")
            compare(harness.panel.visible, true, "popup mapped on first click")
            compare(harness.panel.inCover, 1, "cover visible on first click")
            compare(harness.panel.inText, 1, "text visible on first click")
            compare(harness.panel.inControls, 1, "controls visible on first click")
            compare(harness.panel.inEq, 1, "equalizer visible on first click")
            compare(harness.panel.inPresets, 1, "presets visible on first click")
            verify(!!findVisibleText(harness.panel, "Test Song"), "track rendered on first click")
            verify(!!findVisibleText(harness.panel, "Test Artist"), "artist rendered on first click")

            // Second click at the bar-widget position lands on the panel's
            // dismiss area and closes it.
            mouseClick(harness.panel, pt.x, pt.y, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "second click closes")
            compare(harness.panel.mask.width, 0, "closing panel releases the click region")
            wait(240)
            compare(harness.panel.visible, false, "panel unmapped after close fade")
            wait(1050)
            verify(harness.panel === null, "hold timer tore the panel down")

            // Third click after teardown is another born-open first show.
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "click after teardown opens")
            verify(!!harness.panel, "panel recreated")
            compare(harness.panel.visible, true, "recreated panel mapped")
            compare(harness.panel.inCover, 1, "cover visible after teardown reopen")
            verify(!!findVisibleText(harness.panel, "Test Song"), "track visible after teardown reopen")
        }

        function test_rapid_close_open_click_through() {
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            var pt = titlePoint(widget)

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(120)
            verify(!!harness.panel && harness.panel.visible, "panel mapped")
            compare(harness.panel.mask.width > 0, true, "open panel takes input")

            // Close, then click again immediately (inside the 120 ms fade).
            mouseClick(harness.panel, pt.x, pt.y, Qt.LeftButton)
            wait(25)
            compare(root.mprisVisible, false, "first close registered")
            compare(harness.panel.visible, true, "panel still fading (mapped)")
            compare(harness.panel.mask.width, 0, "fading panel is click-through")
            mouseClick(harness, pt.x, pt.y, Qt.LeftButton)
            wait(40)
            compare(root.mprisVisible, true, "fast reopen click reaches widget")
            compare(harness.panel.mask.width > 0, true, "reopened panel takes input again")
            wait(750)
            compare(harness.panel.inCover, 1, "reopened card content visible")
            verify(!!findVisibleText(harness.panel, "Test Song"), "reopened card renders track")
        }

        function test_double_click_ends_closed_then_reopens() {
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            var pt = titlePoint(widget)

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(320)
            verify(!!harness.panel && harness.panel.visible, "first click opened")
            mouseClick(harness.panel, pt.x, pt.y, Qt.LeftButton)
            wait(40)
            compare(root.mprisVisible, false, "second quick click closed")
            wait(260)
            compare(harness.panel.visible, false, "no visible-closed popup")
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "next click reopens")
            compare(harness.panel.visible, true, "popup visible after reopen")
            compare(harness.panel.inCover, 1, "reopened content visible")
        }

        function test_toggle_before_async_panel_creation_stays_parity() {
            // Double click arriving before the async LazyLoader completes must
            // leave mprisVisible false and no visible panel; the next click
            // opens normally.
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            var pt = titlePoint(widget)

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(10)
            compare(root.mprisVisible, true, "first click opens before panel exists")
            compare(harness.panel, null, "panel still loading asynchronously")
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(120)
            compare(root.mprisVisible, false, "second pre-creation click closes")
            verify(harness.panel !== null, "async creation completed")
            compare(harness.panel.visible, false, "panel born closed is unmapped")
            compare(harness.panel.reveal, 0, "panel born closed stays hidden")

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "later click opens the resident panel")
            compare(harness.panel.visible, true, "resident panel mapped")
            compare(harness.panel.inText, 1, "resident panel intro ran")
        }

        function test_triple_click_before_creation_ends_open() {
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            var pt = titlePoint(widget)

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(5)
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(5)
            compare(root.mprisVisible, false, "second click closed while loading")
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "third click leaves it open")
            verify(harness.panel !== null, "panel created")
            compare(harness.panel.visible, true, "panel mapped")
            compare(harness.panel.inCover, 1, "first-open intro completed")
            verify(!!findVisibleText(harness.panel, "Test Song"), "track rendered")
        }

        function test_cancelled_pending_load_then_reopen() {
            harness.cancelCreateOnClose = true
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            var pt = titlePoint(widget)

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(10)
            compare(root.mprisVisible, true, "first click opens while load pending")
            compare(harness.panel, null, "panel not created yet")
            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(120)
            compare(root.mprisVisible, false, "second click closes")
            compare(harness.panel, null, "loader cancelled the pending creation")

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "later click opens")
            verify(harness.panel !== null, "panel created on the later open")
            compare(harness.panel.visible, true, "born-open panel mapped")
            compare(harness.panel.inCover, 1, "born-open intro completed")
            compare(harness.panel.inText, 1, "born-open text visible")
            verify(!!findVisibleText(harness.panel, "Test Song"), "track rendered")
        }

        function test_click_away_then_widget_reopens() {
            Mpris._players = [makePlayer()]
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            var pt = titlePoint(widget)

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(320)
            verify(!!harness.panel && harness.panel.visible, "first click opened")
            mouseClick(harness.panel, 5, 5, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, false, "click outside card dismisses")
            wait(260)
            compare(harness.panel.visible, false, "popup unmaps after dismissal")
            wait(1050)
            verify(harness.panel === null, "hold timer tore down the panel")

            mouseClick(widget, pt.x - widget.x, pt.y - widget.y, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "widget click reopens after dismissal")
            verify(!!harness.panel && harness.panel.visible, "recreated popup mapped")
            compare(harness.panel.inCover, 1, "reopened content visible")
        }

        function test_no_player_first_click_opens_empty_card() {
            Mpris._players = []
            var root = makeRoot()
            harness.themeRoot = root
            var widget = makeWidget(root)
            wait(120)
            verify(widget.width > 0.5, "idle widget visible")
            mouseClick(widget, 2, widget.height / 2, Qt.LeftButton)
            wait(800)
            compare(root.mprisVisible, true, "idle widget first click opens")
            verify(!!harness.panel, "panel created with no player")
            compare(harness.panel.visible, true, "empty card mapped")
            compare(harness.panel.inText, 1, "empty card text visible")
            verify(!!findVisibleText(harness.panel, "No song playing"), "empty state shown")
        }
    }
}
