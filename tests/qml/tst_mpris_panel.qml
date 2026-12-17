import QtQuick
import QtTest
import Quickshell.Services.Mpris
import shell.services
import "../panels"

Item {
    id: harness
    width: 1000
    height: 700

    Item { id: stage; anchors.fill: parent }

    Component { id: panelFactory; MprisPanel { } }

    function makeRoot(open) {
        var r = Qt.createQmlObject('import QtQuick 2.15; QtObject {'
            + ' property var activePopupScreen: null;'
            + ' property bool mprisVisible: false;'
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
            + ' property int insetCalls: 0;'
            + ' function setPanelInsetX(x) { insetCalls++ }'
            + ' }', stage)
        r.mprisVisible = !!open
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

    function makePanel(root) {
        var panel = panelFactory.createObject(stage, { root: root })
        if (!panel) throw new Error("MprisPanel created")
        return panel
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

    function findText(panel, text) {
        var all = walk(panel, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.text !== undefined && String(it.text) === text && it.visible === true)
                return it
        }
        return null
    }

    function findCard(panel) {
        var all = walk(panel, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.width === 560 && it.opacity !== undefined && it.radius !== undefined)
                return it
        }
        return null
    }

    function findDisc(panel) {
        var all = walk(panel, [])
        for (var i = 0; i < all.length; i++) {
            if (all[i].spinAngle !== undefined)
                return all[i]
        }
        // Geometry fallback so the spin test also runs against the pre-fix
        // implicit `NumberAnimation on rotation` disc and reports its reset.
        for (var j = 0; j < all.length; j++) {
            var it = all[j]
            if (it.rotation !== undefined && Math.abs(it.width - 137.76) < 1
                    && Math.abs(it.height - 137.76) < 1
                    && it.parent && Math.abs(it.parent.width - 137.76) < 1)
                return it
        }
        return null
    }

    function findPlayedBar(panel) {
        var all = walk(panel, [])
        for (var i = 0; i < all.length; i++) {
            var it = all[i]
            if (it.height === 5 && it.radius === 2.5
                    && it.parent && it.parent.height === 5 && it.parent !== it)
                return it
        }
        return null
    }

    function findVisibleText(panel, text) {
        var it = findText(panel, text)
        if (it && effectiveOpacity(it) > 0.5)
            return it
        return null
    }

    TestCase {
        id: tc
        name: "MprisPanel"
        when: windowShown

        function cleanup() {
            for (var i = stage.children.length - 1; i >= 0; i--) {
                var c = stage.children[i]
                if (c && c.destroy)
                    c.destroy()
            }
            Mpris._players = []
            AudioBars.reset()
            Equalizer.reset()
        }

        function test_born_open_first_show_runs_intro_and_claims_audio() {
            // Regression: LazyLoader creates the panel after mprisVisible turns
            // true. At Component.onCompleted the old guard checked `visible`,
            // which was still false (reveal 0 + 1 ms binding timer), so intro
            // never started and every content property stayed at opacity 0.
            Mpris._players = [makePlayer()]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(750)
            compare(panel.visible, true, "panel mapped on born-open")
            compare(panel.inCover, 1, "cover intro completed on first show")
            compare(panel.inText, 1, "text intro completed on first show")
            compare(panel.inControls, 1, "controls intro completed on first show")
            compare(panel.inEq, 1, "eq intro completed on first show")
            compare(panel.inPresets, 1, "presets intro completed on first show")
            verify(Equalizer.refreshCount >= 1, "equalizer refreshed on first show")
            verify(AudioBars.isActive(panel), "AudioBars claimed while playing on first show")
            verify(!!findVisibleText(panel, "Test Song"), "track title visible on first show")
        }

        function test_born_open_reveal_animates_from_zero() {
            // Regression: a born-open panel whose reveal initialized to 1 never
            // played the 160 ms reveal transition, so the first open after every
            // teardown popped in at full opacity.
            Mpris._players = [makePlayer()]
            var root = makeRoot(true)
            var panel = makePanel(root)
            verify(panel.reveal < 1, "born-open reveal does not initialize at 1")
            wait(50)
            verify(panel.reveal > 0 && panel.reveal < 1,
                "born-open reveal is animating at 50 ms: " + panel.reveal)
            var card = findCard(panel)
            verify(!!card, "card item exists")
            compare(card.opacity < 1, true, "card is not fully opaque mid-reveal: " + card.opacity)
            wait(220)
            fuzzyCompare(panel.reveal, 1, 0.001, "reveal reaches 1")
            compare(panel.visible, true, "panel mapped after reveal")
            compare(card.opacity, 1, "card fully opaque after reveal")
        }

        function test_born_open_no_player_shows_empty_state() {
            Mpris._players = []
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(750)
            compare(panel.inCover, 1, "empty-state card intro completed")
            compare(panel.inText, 1, "empty-state text visible")
            verify(!!findVisibleText(panel, "No song playing"), "empty state copy shown")
            verify(!!findVisibleText(panel, "no active player"), "empty state subtitle shown")
        }

        function test_metadata_artwork_progress_seek_and_transport() {
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(750)
            verify(!!findVisibleText(panel, "Test Song"), "title rendered")
            verify(!!findVisibleText(panel, "Test Artist"), "artist rendered")
            verify(!!findVisibleText(panel, "Test Album"), "album rendered")
            compare(panel.player, player, "active player bound")
            compare(panel.curLen, 180, "track length read")
            verify(!!findVisibleText(panel, "3:00"), "track length shown on progress row")
            verify(panel.shownPos >= 40 && panel.shownPos < 45, "position advances while playing")
            panel.seekTo(0.5)
            compare(player.position, 90, "seek writes target position")
            verify(!!findVisibleText(panel, "music_note"), "artwork falls back to glyph when absent")

            var pauseIcon = findText(panel, "pause")
            verify(!!pauseIcon, "play/pause transport button exists")
            var pp = pauseIcon.mapToItem(panel, pauseIcon.width / 2, pauseIcon.height / 2)
            mouseClick(panel, pp.x, pp.y, Qt.LeftButton)
            wait(40)
            compare(player.toggleCalls, 1, "play/pause button toggles player")
            var prevIcon = findText(panel, "skip_previous")
            verify(!!prevIcon, "previous button exists")
            var vp = prevIcon.mapToItem(panel, prevIcon.width / 2, prevIcon.height / 2)
            mouseClick(panel, vp.x, vp.y, Qt.LeftButton)
            wait(40)
            compare(player.prevCalls, 1, "previous button dispatches")
        }

        function test_mask_click_away_and_fade_through() {
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(350)
            verify(!!panel.mask, "panel has an input mask")
            compare(panel.mask.width, panel.width, "mask covers panel while open")
            compare(panel.mask.height, panel.height, "mask height covers panel while open")

            // A click inside the card is swallowed and keeps the card open.
            var cp = panel.mapToItem(panel, panel.width / 2, 150)
            mouseClick(panel, cp.x, cp.y, Qt.LeftButton)
            wait(30)
            compare(root.mprisVisible, true, "card click does not dismiss")

            // A click outside the card closes the card.
            mouseClick(panel, 5, 5, Qt.LeftButton)
            wait(20)
            compare(root.mprisVisible, false, "outside click closes panel")
            compare(panel.mask.width, 0, "mask clears immediately while fading out")
            compare(panel.mask.height, 0, "mask height clears while fading out")
            wait(260)
            compare(panel.visible, false, "panel unmaps after fade")
        }

        function test_progress_timer_stops_when_hidden_and_reveal_animates_reopen() {
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(700)
            verify(panel.curPos > 40, "position advances while the panel is visible: " + panel.curPos)

            root.mprisVisible = false
            wait(40)
            verify(panel.reveal > 0 && panel.reveal < 1,
                "resident close animates reveal out: " + panel.reveal)
            wait(220)
            compare(panel.visible, false, "panel unmaps after the close fade")
            var held = panel.curPos
            wait(600)
            fuzzyCompare(panel.curPos, held, 0.001, "position extrapolation stops while hidden")

            root.mprisVisible = true
            wait(40)
            verify(panel.reveal > 0 && panel.reveal < 1,
                "resident reopen animates reveal in: " + panel.reveal)
            wait(800)
            compare(panel.visible, true, "reopened panel mapped")
            compare(panel.inText, 1, "reopened intro completed")
            verify(panel.curPos > held + 0.1, "position extrapolation resumes when reopened")
        }

        function test_position_poll_is_2hz_and_paused_resyncs() {
            // Regression: the poll must stay at the original 2 Hz cadence (no
            // extra wakeups while a paused track is on screen), yet a paused
            // panel must still resync track length/position from the player.
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(320)
            fuzzyCompare(panel.curPos, 40, 0.01,
                "no 250 ms poll tick before the 500 ms timer fires: " + panel.curPos)
            wait(750)
            verify(panel.curPos >= 40.4, "position advances on the 500 ms poll: " + panel.curPos)

            player.playbackState = 2
            player.isPlaying = false
            wait(60)
            player.position = 75
            player.length = 210
            wait(650)
            fuzzyCompare(panel.curPos, 75, 0.01,
                "paused panel resyncs position from the player: " + panel.curPos)
            compare(panel.curLen, 210, "paused panel resyncs track length")
            wait(600)
            fuzzyCompare(panel.curPos, 75, 0.01, "paused position holds between resyncs")
        }

        function test_progress_width_animates_between_poll_ticks() {
            // The 2 Hz poll must not make the played bar step once per tick:
            // the linear width Behavior interpolates at vsync between ticks.
            var player = makePlayer({ position: 10, length: 60 })
            Mpris._players = [player]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(200)
            var played = findPlayedBar(panel)
            verify(!!played, "played progress bar exists")
            verify(played.width > 1, "played bar starts partway through: " + played.width)
            var prev = played.width
            var advancing = 0
            var total = 6
            for (var i = 0; i < total; i++) {
                wait(150)
                var cur = played.width
                if (cur > prev + 0.02)
                    advancing++
                prev = cur
            }
            verify(advancing >= total - 1,
                "played bar advances smoothly between 500 ms poll ticks: "
                + advancing + "/" + total + " samples")
        }

        function test_disc_spin_pauses_and_holds_across_reopen() {
            var player = makePlayer()
            Mpris._players = [player]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(400)
            var disc = findDisc(panel)
            verify(!!disc, "disc spin holder exists")
            var a1 = disc.rotation
            wait(200)
            var a2 = disc.rotation
            verify(a2 > a1, "disc spins while playing: " + a1 + " -> " + a2)

            player.playbackState = 2
            player.isPlaying = false
            wait(80)
            var p1 = disc.rotation
            wait(200)
            var p2 = disc.rotation
            fuzzyCompare(p2, p1, 0.01, "disc holds its angle while paused")
            player.playbackState = 1
            player.isPlaying = true
            wait(220)
            verify(disc.rotation > p2, "disc resumes spinning on play")

            var beforeClose = disc.rotation
            root.mprisVisible = false
            wait(300)
            compare(panel.visible, false, "panel unmapped after close fade")
            var held = disc.rotation
            verify(held >= beforeClose - 1, "closing does not rewind the disc angle")
            wait(220)
            fuzzyCompare(disc.rotation, held, 0.01, "disc holds its angle while closed")
            root.mprisVisible = true
            wait(300)
            compare(panel.visible, true, "panel remapped on reopen")
            verify(disc.rotation > held || held > 350,
                "disc resumes from the held angle: " + held + " -> " + disc.rotation)
        }

        function test_multiple_players_shared_selection_no_flap() {
            var paused = makePlayer({ playbackState: 2, isPlaying: false,
                trackTitle: "Paused Song" })
            var playing = makePlayer({ playbackState: 1, isPlaying: true,
                trackTitle: "Playing Song" })
            Mpris._players = [paused, playing]
            var root = makeRoot(true)
            var panel = makePanel(root)
            wait(350)
            compare(panel.player, playing, "playing player selected")
            paused.trackTitle = "Paused Song Changed"
            wait(60)
            compare(panel.player, playing, "metadata update does not flap player")
            verify(!!findVisibleText(panel, "Playing Song"), "playing title stays on card")
        }
    }
}
