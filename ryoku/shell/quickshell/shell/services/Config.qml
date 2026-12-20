pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io
import Redku.FrameBars
import Ryoku.Ui.Singletons

// live shell appearance config. one source of truth for the look knobs Redku
// Settings' Shell section edits, plus the shipped defaults the shell falls back
// to. JSON at ~/.config/redku/shell.json, watched, so a save in Settings
// retunes the running shell on the next file event. no reload. defaults here
// are canonical; Settings mirrors them for reset-to-default and seeds nothing
// of its own.
//
// geometry = unscaled base pixels at 1080p. osd values are multiplied by the
// per-monitor scale `s` where they're read.
Singleton {
    id: root
    signal settingsLoaded()


    // frame = the painted border band. Its enable, opacity, band thickness and
    // corner radius are live knobs; the rail geometry lives in frameBars.
    property alias frameEnabled:   adapter.frameEnabled
    property alias frameOpacity:   adapter.frameOpacity
    property alias frameThickness: adapter.frameThickness
    property alias frameCorner:    adapter.frameCorner

    // osd = the volume/brightness flash and notification toasts: small edge
    // windows that share the frame surface. osdRadius rounds their corners,
    // osdOpacity fades them.
    property alias osdRadius:  adapter.osdRadius
    property alias osdOpacity: adapter.osdOpacity

    // Deck frost belongs to the desktop behind client windows. Bar styles keep
    // their own opacity controls so a growing window count cannot erase them.
    // deckFrostEnabled is the on/off switch; zero strength is a hard off.
    property alias deckFrostEnabled: adapter.deckFrostEnabled
    property alias deckFrost: adapter.deckFrost

    function deckFrostIntensity(n: int): real {
        if (root.deckFrostEnabled === false)
            return 0;
        const base = Math.max(0, Math.min(1, Number(root.deckFrost) || 0));
        if (base === 0)
            return 0;
        return base + 0.25 * (Math.max(1, n) - 1);
    }

    property alias frameBars: adapter.frameBars
    readonly property var normalizedFrameBars: FrameBars.normalize(frameBars, BarCatalog, MenuCatalog)

    // barStyle: which bar design renders. Redku ships exactly one, the QS Bar
    // folder at modules/bar/barstyles/qsbar; an old config naming another style
    // still renders it. The key stays so the Hub and shell.json keep their shape.
    property alias batteryAlerts: adapter.batteryAlerts
    property alias barStyle: adapter.barStyle
    property alias notifications: adapter.notifications
    readonly property var sounds: adapter.sounds
    readonly property var themeSizing: adapter.theme?.attributes?.sizing ?? ({})

    property alias qsbar: adapter.qsbar

    // The shipped bar draws no notification banners and no volume/brightness
    // OSD of its own, so the shell's resident ones always paint, and no shipped
    // style takes a desktop shortcut for itself. The exception is feedback:
    // when the daemon launches the GPUI shell-ui OSD beside this shell it
    // sets REDKU_SHELL_UI_OSD=1 and the QML OSD stands down.
    readonly property bool styleOwnsBanners: false
    readonly property bool styleOwnsNotificationSound: false
    readonly property bool styleOwnsFeedback: Quickshell.env("REDKU_SHELL_UI_OSD") === "1"
    // Same stand-down for the clipboard surface when the GPUI
    // shell-ui owns it (daemon sets REDKU_SHELL_UI_CLIPBOARD=1).
    readonly property bool styleOwnsClipboard: Quickshell.env("REDKU_SHELL_UI_CLIPBOARD") === "1"
    // Same stand-down for the session-confirm dialog when the GPUI
    // shell-ui owns it (daemon sets REDKU_SHELL_UI_CONFIRM=1).
    readonly property bool styleOwnsConfirm: Quickshell.env("REDKU_SHELL_UI_CONFIRM") === "1"
    // Same stand-down for notifications when the daemon owns the
    // org.freedesktop.Notifications name (REDKU_SHELL_UI_NOTIFICATIONS=1).
    readonly property bool styleOwnsNotifications: Quickshell.env("REDKU_SHELL_UI_NOTIFICATIONS") === "1"
    // Same stand-down for the launcher when the GPUI shell-ui owns it
    // (REDKU_SHELL_UI_LAUNCHER=1): the toggle entry points forward the
    // request to the daemon verb, which publishes to the GPUI surface.
    readonly property bool styleOwnsLauncher: Quickshell.env("REDKU_SHELL_UI_LAUNCHER") === "1"
    // Same stand-down for the power menu when the GPUI shell-ui owns
    // it (REDKU_SHELL_UI_POWER=1): Super+Escape forwards to the
    // daemon `power` verb instead of opening the Hub here.
    readonly property bool styleOwnsPower: Quickshell.env("REDKU_SHELL_UI_POWER") === "1"
    // The GPUI bar owns the bar slots when the daemon sets
    // REDKU_SHELL_UI_BAR=1 (its single bar_enabled predicate: shell-ui
    // resolves, bar not disabled, daemon env not opting out; the same
    // env reaches shell-ui, which creates the bar windows from it).
    // QML stands its slots and the cava feed down. Unset => QML owns
    // the bar (daemon absent, or the bar disabled).
    readonly property bool styleOwnsBar: Quickshell.env("REDKU_SHELL_UI_BAR") === "1"
    readonly property int styleNotificationMs: 0

    function styleOwns(surface) {
        switch (surface) {
        case "launcher": return styleOwnsLauncher
        case "power": return styleOwnsPower
        case "clipboard": return styleOwnsClipboard
        }
        return false
    }

    // Where a surface request for `surface` must go:
    //   "forward"      the GPUI shell-ui owns it; run `redku-shell <surface>`
    //   "quicksettings" the power-menu rollback (open the Hub) when shell-ui is off
    //   "toggle"       run the in-process QML transition (Hub, keys, overview...)
    //   ""             not a shell surface request
    // Shared by the global-shortcut bus and the daemon IPC openSurface entry so
    // both paths route a surface to exactly one owner.
    function surfaceRoute(surface) {
        switch (surface) {
        case "power":
            return styleOwnsPower ? "forward" : "quicksettings"
        case "launcher":
        case "clipboard":
            return styleOwns(surface) ? "forward" : "toggle"
        case "barToggle":
        case "overview":
        case "settings":
        case "cheatsheet":
        case "screenshot":
            return "toggle"
        }
        return ""
    }

    // clipboard: geometry and corner treatment for the bottom-centred history
    // surface. The adapter keeps it a self-contained shell.json subtree so it
    // can retune live without a shell restart.
    property alias clipboard: adapter.clipboard
    readonly property var defaultControls: ({
        "position": "top-left",
        "edgeGap": 12,
        "sections": [
            { "id": "vitals", "visible": true },
            { "id": "connections", "visible": true },
            { "id": "powerProfile", "visible": true },
            { "id": "media", "visible": false },
            { "id": "levels", "visible": true },
            { "id": "bottomControls", "visible": true }
        ],
        "hidden": []
    })
    property var controls: defaultControls

    function patchControl(key, value) {
        if (key !== "position" && key !== "edgeGap")
            return;
        const next = Object.assign({}, root.controls);
        next[key] = value;
        root.controls = next;
        shaderCtl.queued += "call settings.patch "
            + JSON.stringify({ path: "controls." + key, value: value }) + "\n";
        if (shaderCtl.connected)
            shaderCtl.flushQueued();
        else
            shaderCtl.connected = true;
    }

    // typography: a scale that grows or shrinks the whole shell (the bar text
    // and the surfaces around it), keeping the readout legible without overflow.
    property alias fontScale:  adapter.fontScale

    // The UI and terminal families are independent: proportional choices stay
    // in the shell and apps, while terminals keep an explicitly monospace face.
    // Both are set from Hub -> Global and applied system-wide by the daemon.
    property alias fontFamily:         adapter.fontFamily
    property alias terminalFontFamily: adapter.terminalFontFamily

    // fontSize: the base point size the daemon mirrors system-wide (apps and the
    // terminal). Set from Hub -> Global.
    property alias fontSize: adapter.fontSize

    // weather: an explicit location override (a city name; blank = auto-locate by
    // IP) and the temperature unit ("auto" follows the locale, else "celsius" /
    // "fahrenheit"). the Weather singleton reads both.
    property alias weatherLocation: adapter.weatherLocation
    property alias weatherUnit:     adapter.weatherUnit

    // formatLocale: the regional-formats locale (the LC_* equivalent) the shell
    // uses for dates, month/day names, numbers and currency. The interface is
    // always English, but the formats can still be Brazilian (or any Qt
    // locale). Empty = follow the system locale. Set from the Hub's Region
    // control; a plain passthrough key in shell.json.
    property alias formatLocale: adapter.formatLocale

    // screenShader: the compositor's print filter, by shader name. Persisted, and
    // applied live through the provider, which resolves the name to its shader.
    property alias screenShader: adapter.screenShader
    readonly property var screenShaders: ["", "halftone", "bone", "onebit", "vignette", "grain"]
    function setScreenShader(name) {
        const pick = root.screenShaders.indexOf(name) >= 0 ? name : "";
        root.screenShader = pick;
        shaderCtl.queued += "call settings.patch "
            + JSON.stringify({ path: "screenShader", value: pick }) + "\n";
        if (shaderCtl.connected)
            shaderCtl.flushQueued();
        else
            shaderCtl.connected = true;
        Wm.setScreenShader(pick);
    }

    // Which surface the bar's brand logo opens: "studio" (QS Bar Settings) or
    // "quick" (the Super+Esc quick-settings sidebar). Persisted like the shader,
    // read by the launcher widget and set by the switch in either panel.
    property alias launcherTarget: adapter.launcherTarget
    function setLauncherTarget(v) {
        const pick = (v === "quick") ? "quick" : "studio";
        root.launcherTarget = pick;
        shaderCtl.queued += "call settings.patch "
            + JSON.stringify({ path: "launcherTarget", value: pick }) + "\n";
        if (shaderCtl.connected)
            shaderCtl.flushQueued();
        else
            shaderCtl.connected = true;
    }

    // resolved Qt locale: the chosen region, else the system default. the
    // ".UTF-8" suffix and a BCP47 dash are normalised to what Qt.locale() wants.
    readonly property var formatLoc: {
        var f = ("" + formatLocale).trim();
        return f.length > 0 ? Qt.locale(f.split(".")[0].replace("-", "_")) : Qt.locale();
    }

    // matchWallpaper: when on, every shell surface (frame, bar, popouts, plus
    // desktop widgets, plugin tiles, the window switcher)
    // follows the live palette instead of the static Tokyo Night
    // tokens. sourced from theme.json (`FollowWallpaper`, the single colour
    // master shared with the daemon and window borders). on by default.
    property alias matchWallpaper: themeAdapter.followWallpaper

    // themePalette: the active static theme's palette (role token -> hex), which
    // the daemon resolves and writes as a top-level key in shell.json; absent for
    // the two dynamic variants (Default, Wallpaper). The shared JsonAdapter can't
    // represent a removed key -- it only overwrites keys still present -- so read
    // presence straight from the frame text: a missing key resolves to null, and
    // Theme.namedScheme then falls back to the wallpaper or base palette.
    property var themePalette: null
    function refreshThemePalette() {
        var pal = null;
        var nextControls = root.defaultControls;
        var t = file.text();
        if (t) {
            try {
                var o = JSON.parse(t);
                if (o && typeof o.themePalette === "object" && o.themePalette !== null)
                    pal = o.themePalette;
                if (o && typeof o.controls === "object" && o.controls !== null)
                    nextControls = o.controls;
            } catch (e) {
            }
        }
        themePalette = pal;
        controls = nextControls;
    }

    // brand: the desktop's mark + name, user-overridable from Redku Settings ->
    // Shell -> Global. a small cross-cutting identity master (like theme.json).
    // markText is the glyph/short-text seal (default 力); markImage an optional
    // image path that wins over the text; markTint recolours a single-colour
    // image to the accent; name is the wordmark ("Redku") shown in chrome copy.
    // Redku's own apps (the Hub, ryo* apps) never read this and keep the 力 brand.
    property alias markText:  brandAdapter.markText
    property alias markImage: brandAdapter.markImage
    property alias markTint:  brandAdapter.markTint
    property alias brandName: brandAdapter.name

    FileView {
        id: file
        path: (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config")) + "/redku/shell.json"
        blockLoading: true
        watchChanges: true
        printErrors: false
        atomicWrites: true
        onFileChanged: reload()
        onLoaded: {
            root.refreshThemePalette();
            root.settingsLoaded();
        }

        JsonAdapter {
            id: adapter
            property bool frameEnabled: true
            property real frameOpacity: 1
            property real frameThickness: 2
            property real frameCorner: 8
            property real osdRadius: 0
            property real osdOpacity: 1
            property bool deckFrostEnabled: true
            property real deckFrost: 0.45
            property real fontScale: 1.3
            property string fontFamily: "Space Grotesk"
            property string terminalFontFamily: "JetBrainsMono Nerd Font"
            property int fontSize: 11
            property string weatherLocation: ""
            property string weatherUnit: "auto"
            property string formatLocale: ""
            property string screenShader: ""
            property var frameBars: FrameBars.defaultConfig()
            property var batteryAlerts: ({ enabled: true, warningEnabled: true, criticalEnabled: true, warningPercent: 25, criticalPercent: 10 })
            property var theme: ({
                "attributes": {
                    "sizing": {
                        "radius_widget": 8,
                        "radius_window": 8
                    }
                }
            })
            property var notifications: ({
                "notification_position": "Right",
                "popup_window_margins": 0,
                "show_images": false
            })
            property var sounds: ({})
            property string barStyle: "qsbar"
            property string launcherTarget: "studio"
            property var obi: ({})
            property var qsbar: ({})
            property var clipboard: ({
                "widthPercent": 65,
                "heightPercent": 42,
                "bottomPercent": 0,
                "panelRadius": 18,
                "paneRadius": 12,
                "cardRadius": 9,
                "pruneWeekly": false
            })
        }
    }

    // The colour-source master lives in theme.json (single source: the daemon,
    // window borders and shell chrome all read it). true = follow the wallpaper.
    FileView {
        id: themeFile
        path: (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config")) + "/redku/theme.json"
        blockLoading: true
        watchChanges: true
        printErrors: false
        onFileChanged: reload()
        JsonAdapter { id: themeAdapter; property bool followWallpaper: true }
    }

    // brand identity master (mark + name), shared with doctor and the
    // Hub's Shell -> Global editor. seeded once on first run below.
    FileView {
        id: brandFile
        path: (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config")) + "/redku/brand.json"
        blockLoading: true
        watchChanges: true
        printErrors: false
        atomicWrites: true
        onFileChanged: reload()
        JsonAdapter {
            id: brandAdapter
            property string markText: "力"
            property string markImage: ""
            property bool markTint: true
            property string name: "Redku"
        }
    }

    // The daemon's control socket: shell.json is read-only here (the daemon owns
    // it and serialises every writer), so a persisted write goes through it.
    Socket {
        id: shaderCtl
        path: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-shell.sock"
        property string queued: ""
        function flushQueued() {
            if (queued.length === 0)
                return;
            write(queued);
            flush();
            queued = "";
        }
        onConnectionStateChanged: if (connected) flushQueued()
    }

    // seed only on a genuine first run (nothing to load), so a slow or failed
    // load can't overwrite a present file with defaults.
    Component.onCompleted: {
        if (!file.text()) file.writeAdapter();
        if (!brandFile.text()) brandFile.writeAdapter();
        root.refreshThemePalette();
    }
}
