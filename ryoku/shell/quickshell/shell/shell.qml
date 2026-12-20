//@ pragma UseQApplication
// Threaded render loop: the frame's blob melt is a per-frame spring plus live
// scene-graph MultiEffects (menu glass blur, blobs); threaded is vsync-locked and
// frees the GUI thread so those effects get regular frame deltas and never ghost
// or stutter. `basic` idled a touch cheaper on NVIDIA but smeared the live effects
// when switching menu pages, so this matches the pill's proven render setup.
//@ pragma DefaultEnv QSG_RENDER_LOOP=threaded
//@ pragma DefaultEnv QS_DROP_EXPENSIVE_FONTS=1
//@ pragma DefaultEnv QT_QUICK_FLICKABLE_WHEEL_DECELERATION=10000
pragma ComponentBehavior: Bound

import Quickshell
import shell.services
import "components"
import "modules/bar"
import "modules/launcher"
import "modules/overview"
import "modules/clipboard"
import QtQuick
import Quickshell.Io
import Quickshell.Wayland
import "modules/osd"
import "modules/notifications"
import "modules/capture"
import "modules/confirm"
import Ryoku.Ui.Singletons

/**
 * The single resident Redku shell instance.
 *
 * One ShellRoot for the whole desktop. It brings the shared service singletons
 * online, holds the per-monitor ShellState every surface binds its visibility
 * to, and registers the shell's in-QML global shortcuts. Each monitor
 * gets one Scope carrying that screen's ShellState slice (st); every migrated
 * surface is instantiated once inside it and binds its screen and its visibility
 * to the slice, so a keybind that flips a flag on the active monitor reveals or
 * hides exactly this monitor's copy in-process, where the old shell spawned a
 * redku-shell client per press across separate surface processes.
 *
 * The redku-shell daemon launches this instance as `qs -c shell`, the live
 * desktop. Where the compositor offers a global-shortcuts protocol its binds
 * dispatch straight to the shortcuts registered here.
 *
 * UseQApplication is declared once for the whole shell (the tray needs Qt
 * Widgets), replacing the six per-surface copies the old multi-process shell paid.
 */
ShellRoot {
    id: root
    // One deferred-build wave for the cheap event-driven surfaces (the OSDs and
    // the notification column), armed 1.5 s into boot so a keypress or an
    // arriving toast never waits on a component build. Everything heavier is
    // built on its own first open and torn down a grace period after every
    // close, so nothing parses, instantiates or commits for a surface nobody
    // asked for. The grace is what protects the animations: a surface is only
    // ever destroyed while it sits closed.
    property int warm: 0
    Timer { interval: 1500; running: true; repeat: false; onTriggered: root.warm = 1 }

    // Construct the shared services (ShellState's per-monitor state now, heavier
    // providers as surfaces migrate) at load rather than on the first keybind.
    ServiceLoader {
        services: [ShellState, Keypresses, KeyboardLayout, SurfaceFeed, NotifHistory]
    }

    readonly property string reloadStatePath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-reload-cover.json"
    readonly property string reloadCoverBin: Quickshell.env("REDKU_SHELL_DIR")
        ? Quickshell.env("REDKU_SHELL_DIR") + "/scripts/redku-reload-cover"
        : "redku-reload-cover"
    property string reloadToken: ""
    property bool reloadFinishSent: false
    property bool reloadReleaseArmed: false
    property var reloadScreens: ({})
    function setReloadScreenReady(name: string, ready: bool): void {
        var next = ({});
        for (var key in reloadScreens)
            next[key] = reloadScreens[key];
        next[name] = ready;
        reloadScreens = next;
        finishReloadCover();
    }
    function finishReloadCover(): void {
        if (!reloadToken || reloadFinishSent)
            return;
        for (var i = 0; i < Quickshell.screens.length; i++) {
            var screen = Quickshell.screens[i];
            if (!screen || !reloadScreens[screen.name])
                return;
        }
        if (!reloadReleaseArmed) {
            reloadReleaseArmed = true;
            reloadHold.restart();
        }
    }

    FileView {
        id: reloadState
        path: root.reloadStatePath
        blockLoading: true
        printErrors: false
        // One read at load, never again: a shell that was already up when a
        // reload armed the cover must not steal the next instance's finish by
        // re-reading the token mid-teardown.
        watchChanges: false
        onLoaded: {
            try {
                const token = JSON.parse(text() || "{}").token;
                root.reloadToken = typeof token === "string" && /^[0-9a-f]{32}$/.test(token) ? token : "";
            } catch (error) {
                root.reloadToken = "";
            }
            root.finishReloadCover();
        }
    }
    Timer {
        id: reloadHold
        interval: 1500
        onTriggered: {
            if (!root.reloadToken || root.reloadFinishSent)
                return;
            root.reloadFinishSent = true;
            reloadFinish.command = [root.reloadCoverBin, "finish", root.reloadToken];
            reloadFinish.running = true;
        }
    }

    Process {
        id: reloadFinish
    }

    // Power Saver strips compositor blur and shadow too (the heaviest present-time
    // GPU cost), reusing the decoration.lua path lowPowerMode already takes. Perf
    // folds the active power profile into its switches; mirror the profile-driven
    // "saver" flag to a cache the compositor reads, and reload it when it flips
    // so it re-reads the value live. Seeded once at load with no reload
    // (login already parsed the right value); only a later profile change reloads.
    FileView {
        id: hyprPerf
        path: (Quickshell.env("XDG_CACHE_HOME") || (Quickshell.env("HOME") + "/.cache")) + "/redku/hypr-perf.json"
        printErrors: false
        property bool armed: false
        onSaved: if (hyprPerf.armed) Wm.reloadConfig("")
        JsonAdapter { id: hyprPerfA; property bool saver: false }
        Component.onCompleted: {
            hyprPerfA.saver = Perf.saver;
            hyprPerf.writeAdapter();
        }
    }
    Connections {
        target: Perf
        function onSaverChanged() {
            hyprPerf.armed = true;
            hyprPerfA.saver = Perf.saver;
            hyprPerf.writeAdapter();
        }
    }

    // One per-monitor surface stack. Each screen gets a Scope carrying its
    // ShellState slice (st); every resident surface binds its screen and its
    // visibility to that slice, so flipping a flag on the active monitor reveals
    // or hides this monitor's copy. The order here reads top-to-bottom only; the
    // Wayland layer each surface maps on decides the real stacking.
    Variants {
        model: ShellState.screens

        Scope {
            id: perScreen
            required property var modelData
            readonly property var st: ShellState.forScreen(modelData)
            // Stills are painted by hyprpaper now, so this monitor has no
            // in-shell background tree left to wait on before the reload cover
            // can lift.
            Component.onCompleted: root.setReloadScreenReady(modelData.name, true)

            // The frame bar (Phase 2): reads its own reveal from this slice.
            Frame {
                modelData: perScreen.modelData
            }

            // Toggle-driven overlays: built on first open (async, so the key
            // press never blocks on a component build) and destroyed 15 s after
            // every close, once the slide-out has long finished.
            // The inner surface must be BORN closed and opened one tick later:
            // its reveal is driven by an active-change, and an item created with
            // the flag already true would never animate (or show) at all.
            LazyLoader {
                id: launcherLoader
                property bool open: perScreen.st ? perScreen.st.launcherOpen : false
                property bool showNow: false
                activeAsync: open || launcherHold.running
                onItemChanged: if (launcherLoader.item) Qt.callLater(function() { launcherLoader.showNow = launcherLoader.open; })
                onActiveChanged: if (!active) launcherCollect.restart()
                onOpenChanged: {
                    if (launcherLoader.open) {
                        if (launcherLoader.item) launcherLoader.showNow = true;
                        return;
                    }
                    launcherLoader.showNow = false;
                    if (launcherLoader.active) launcherHold.restart();
                }
                Launcher {
                    screen: perScreen.modelData
                    active: launcherLoader.showNow && !Config.styleOwnsLauncher
                    onRequestClose: if (perScreen.st) perScreen.st.launcherOpen = false
                }
            }
            Timer { id: launcherHold; interval: 15000 }
            Timer {
                id: launcherCollect
                interval: 1000
                onTriggered: if (!launcherLoader.active) gc()
            }
            LazyLoader {
                id: overviewLoader
                property bool open: perScreen.st ? perScreen.st.overviewOpen : false
                property bool showNow: false
                activeAsync: open || overviewHold.running
                onItemChanged: if (overviewLoader.item) Qt.callLater(function() { overviewLoader.showNow = overviewLoader.open; })
                onOpenChanged: {
                    if (overviewLoader.open) {
                        if (overviewLoader.item) overviewLoader.showNow = true;
                        return;
                    }
                    overviewLoader.showNow = false;
                    if (overviewLoader.active) overviewHold.restart();
                }
                OverviewSurface {
                    screen: perScreen.modelData
                    active: overviewLoader.showNow
                    onRequestClose: if (perScreen.st) perScreen.st.overviewOpen = false
                }
            }
            Timer { id: overviewHold; interval: 15000 }
            LazyLoader {
                id: clipboardLoader
                property bool open: perScreen.st ? perScreen.st.clipboardOpen : false
                property bool showNow: false
                activeAsync: open || clipboardHold.running
                onItemChanged: if (clipboardLoader.item) Qt.callLater(function() { clipboardLoader.showNow = clipboardLoader.open; })
                onOpenChanged: {
                    if (clipboardLoader.open) {
                        if (clipboardLoader.item) clipboardLoader.showNow = true;
                        return;
                    }
                    clipboardLoader.showNow = false;
                    if (clipboardLoader.active) clipboardHold.restart();
                }
                ClipboardSurface {
                    screen: perScreen.modelData
                    active: clipboardLoader.showNow && !Config.styleOwnsClipboard
                    onRequestClose: if (perScreen.st) perScreen.st.clipboardOpen = false
                }
            }
            Timer { id: clipboardHold; interval: 15000 }
            // Shell-wide per-monitor surfaces. The OSDs and the popup column are
            // small and event-driven (a keypress or an arriving toast must never
            // wait on a build), so they join the first wave and stay resident.
            // The capture overlays are per-flow: built on the flow's first
            // signal, kept across the flow's pauses, dropped 20 s after it ends.
            // When the GPUI shell-ui owns feedback (REDKU_SHELL_UI_OSD=1,
            // set by the daemon only while shell-ui runs), these QML OSDs
            // are built at warm-up and permanently invisible — yet each
            // still constructs an OsdSource + PwObjectTracker per monitor.
            // Skip building them entirely in that mode.
            LazyLoader {
                id: osdVolumeLoader
                activeAsync: root.warm >= 1 && !Config.styleOwnsFeedback
                OsdWindow {
                    modelData: perScreen.modelData
                    kind: "volume"
                }
            }
            LazyLoader {
                id: osdMicLoader
                activeAsync: root.warm >= 1 && !Config.styleOwnsFeedback
                OsdWindow {
                    modelData: perScreen.modelData
                    kind: "mic"
                }
            }
            LazyLoader {
                id: osdBrightnessLoader
                activeAsync: root.warm >= 1 && !Config.styleOwnsFeedback
                OsdWindow {
                    modelData: perScreen.modelData
                    kind: "brightness"
                }
            }
            LazyLoader {
                id: osdKeyboardLoader
                activeAsync: root.warm >= 1 && !Config.styleOwnsFeedback
                KeyboardOsdWindow {
                    modelData: perScreen.modelData
                }
            }
            LazyLoader {
                id: osdLockLoader
                activeAsync: root.warm >= 1 && !Config.styleOwnsFeedback
                LockOsdWindow {
                    modelData: perScreen.modelData
                }
            }
            LazyLoader {
                id: notifsLoader
                // GPUI shell-ui owns notification popups when the daemon
                // sets REDKU_SHELL_UI_NOTIFICATIONS=1; the QML column would
                // otherwise sit resident-but-unmapped forever.
                activeAsync: (root.warm >= 1 || Notifs.popups.length > 0)
                             && !Config.styleOwnsNotifications
                NotificationPopups {
                    modelData: perScreen.modelData
                }
            }
            LazyLoader {
                id: regionLoader
                property bool open: Recorder.anyActive
                activeAsync: open || regionHold.running
                onOpenChanged: if (!open && active) regionHold.restart()
                RegionOverlay {
                    modelData: perScreen.modelData
                }
            }
            Timer { id: regionHold; interval: 20000 }
            LazyLoader {
                id: captureLoader
                property bool open: Capture.selecting !== ""
                activeAsync: open || captureHold.running
                onOpenChanged: if (!open && active) captureHold.restart()
                CaptureOverlay {
                    modelData: perScreen.modelData
                }
            }
            Timer { id: captureHold; interval: 20000 }
            LazyLoader {
                id: cameraLoader
                property bool open: Camera.active
                activeAsync: open || cameraHold.running
                onOpenChanged: if (!open && active) cameraHold.restart()
                CameraOverlay {
                    modelData: perScreen.modelData
                }
            }
            Timer { id: cameraHold; interval: 20000 }
            LazyLoader {
                id: keypressLoader
                property bool open: Keypresses.active
                activeAsync: open || keypressHold.running
                onOpenChanged: if (!open && active) keypressHold.restart()
                KeypressOverlay {
                    modelData: perScreen.modelData
                }
            }
            Timer { id: keypressHold; interval: 20000 }
            // The floating recording island: the one recording HUD on every bar
            // style, a standalone layer-shell surface rather than frame chrome. It
            // shows on the output being recorded -- the screen holding the region
            // box, else the focused output, else the first screen -- so a
            // multi-monitor setup gets one island on the right screen.
            LazyLoader {
                id: recordIslandLoader
                readonly property bool isTarget: {
                    var s = perScreen.modelData;
                    var m = /^(\d+)x(\d+)\+(-?\d+)\+(-?\d+)$/.exec(Recorder.regionGeom);
                    if (m) {
                        var ox = parseInt(m[3]);
                        var oy = parseInt(m[4]);
                        return ox >= s.x && ox < s.x + s.width && oy >= s.y && oy < s.y + s.height;
                    }
                    if (Wm.focusedOutput && Wm.focusedOutput.length > 0)
                        return s.name === Wm.focusedOutput;
                    return ShellState.screens.length > 0 && ShellState.screens[0].name === s.name;
                }
                property bool open: isTarget && (Recorder.anyActive || Recorder.countingDown)
                activeAsync: open || recordIslandHold.running
                onOpenChanged: if (!open && active) recordIslandHold.restart()
                RecordIsland {
                    modelData: perScreen.modelData
                }
            }
            Timer { id: recordIslandHold; interval: 20000 }
            // Shown only on the monitor whose frame bar raised it; the positive
            // button runs the power action through the daemon, then clears.
            LazyLoader {
                id: confirmLoader
                property bool open: ShellState.sessionAction !== ""
                activeAsync: open || confirmHold.running
                onOpenChanged: if (!open && active) confirmHold.restart()
                RyokuConfirmationDialog {
                    modelData: perScreen.modelData
                    action: ShellState.sessionActionMonitor === perScreen.modelData.name ? ShellState.sessionAction : ""
                    message: ShellState.sessionMessage
                    positiveLabel: ShellState.sessionPositive
                    negativeLabel: I18n.tr("Cancel")
                    onConfirmed: a => { SessionActions.run(a); ShellState.clearSessionAction(); }
                    onCancelled: ShellState.clearSessionAction()
                }
            }
            Timer { id: confirmHold; interval: 5000 }
        }
    }

    // The single surface-toggle mapping. Every shell surface id resolves to one
    // transition here: a per-monitor ShellState flip, a global config toggle, or
    // a request onto the shared surface bus. A CustomShortcut press and the
    // `redku-shell <id>` fallback both end at the same transition, whether the
    // surface is hosted by the frame or by a sidebar.
    function toggleSurface(id) {
        const st = ShellState.forActive();
        switch (id) {
        case "barToggle":
            if (st)
                st.barRevealed = !st.barRevealed;
            break;
        case "launcher":
            if (st)
                st.launcherOpen = !st.launcherOpen;
            break;
        case "overview":
            if (Wm.caps.nativeOverview) {
                Wm.toggleOverview();
            } else if (Wm.caps.windowGeometry) {
                if (st)
                    st.overviewOpen = !st.overviewOpen;
            } else {
                // The wm topic has not populated capabilities yet. Dropping
                // the press here was silent; hold the parity and fire when
                // Wm.caps arrives (or report it if it never does).
                root.deferredOverview += 1;
                overviewCapsWait.restart();
            }
            break;
        case "quicksettings":
        case "settings":
            // The daemon opens the Hub (preloaded resident) directly; both
            // verbs work before the shell finishes loading.
            Spawn.run(["redku-shell", "settings"]);
            break;
        case "cheatsheet":
            Spawn.run(["redku-shell", "cheatsheet"]);
            break;
        case "screenshot":
            Quickshell.execDetached(["redku-cmd-ryoshot"]);
            break;
        }
    }

    // Deferred overview presses while the wm capabilities are still arriving.
    // Two presses still cancel out (odd parity flips the surface).
    property int deferredOverview: 0
    function flushDeferredOverview() {
        if (root.deferredOverview <= 0)
            return;
        if (!(Wm.caps.nativeOverview || Wm.caps.windowGeometry))
            return;
        const presses = root.deferredOverview;
        root.deferredOverview = 0;
        overviewCapsWait.stop();
        if (presses % 2 === 1)
            root.toggleSurface("overview");
    }
    Connections {
        target: Wm
        function onCapsChanged() { root.flushDeferredOverview(); }
    }
    Timer {
        id: overviewCapsWait
        interval: 2500
        onTriggered: {
            if (root.deferredOverview <= 0)
                return;
            root.deferredOverview = 0;
            Quickshell.execDetached(["notify-send", "-a", "Redku", "Redku",
                "Workspace overview is unavailable: the window-manager state did not arrive"]);
        }
    }

    // One surface-request route shared by the daemon topic (SurfaceFeed), the
    // shell IPC handler, the state bus and the global shortcuts.
    function applySurfaceRequest(id, mon) {
        const route = Config.surfaceRoute(id);
        if (route === "forward") {
            Spawn.run(["redku-shell", id]);
            return;
        }
        if (route === "quicksettings") {
            root.toggleSurface("quicksettings");
            return;
        }
        if (route === "toggle") {
            root.toggleSurface(id);
            return;
        }
        if (mon && mon.length > 0)
            ShellState.requestSurface(id, mon, undefined);
        else
            ShellState.requestSurfaceActive(id, undefined);
    }

    Connections {
        target: SurfaceFeed
        function onRequested(id, mon) { root.applySurfaceRequest(id, mon); }
    }

    // With no global-shortcuts protocol a keybind reaches the shell by spawning
    // `redku-shell <id>`. Shell-wide flag surfaces are handled here; frame menus
    // and sidebars consume the same surfaceRequested bus in their per-monitor
    // hosts, so each request still has exactly one owner.
    Connections {
        target: ShellState
        function onSurfaceRequested(id, mon, ctx) {
            switch (id) {
            case "power":
            case "launcher":
            case "clipboard":
            case "settings":
            case "cheatsheet":
                // Super+Space / Super+V / Super+Escape land here. The GPUI
                // shell-ui owns its surfaces when the daemon sets the matching
                // REDKU_SHELL_UI_* env; forward to the same daemon verb every
                // other entry point uses instead of flipping a stood-down QML
                // surface. Power falls back to the Hub when shell-ui is off.
                switch (Config.surfaceRoute(id)) {
                case "forward":
                    Spawn.run(["redku-shell", id]);
                    break;
                case "quicksettings":
                    root.toggleSurface("quicksettings");
                    break;
                case "toggle":
                    root.toggleSurface(id);
                    break;
                }
                break;
            case "barToggle":
            case "overview":
            case "screenshot":
                root.toggleSurface(id);
                break;
            }
        }
    }

    // In-process global shortcuts. Each dispatches to the one toggleSurface
    // mapping above, so the compositor's global-shortcut bind and a `redku-shell`
    // spawn drive the identical transition. Names match the compositor binds.
    CustomShortcut {
        name: "barToggle"
        description: I18n.tr("Toggle the Redku frame bar on the active monitor")
        onPressed: root.toggleSurface("barToggle")
    }
    CustomShortcut {
        name: "launcher"
        description: I18n.tr("Toggle the app launcher on the active monitor")
        onPressed: ShellState.requestSurfaceActive("launcher", undefined)
    }
    CustomShortcut {
        name: "overview"
        description: I18n.tr("Toggle the workspace overview on the active monitor")
        onPressed: root.toggleSurface("overview")
    }
    CustomShortcut {
        name: "power"
        description: I18n.tr("Open the power menu on the active monitor")
        onPressed: ShellState.requestSurfaceActive("power", undefined)
    }
    // --- Root machinery (ported from the reference pill root) --------------

    // Bring the durable services online and prewarm the slow scans so the first
    // open of each surface is instant. Ported from pill/shell.qml 170-194:
    // device restore + ddc prewarm and re-arming the persisted Keep-Awake /
    // Game Mode external inhibitors.
    Component.onCompleted: {
        Quickshell.watchFiles = !Quickshell.shellDir.startsWith(
            (Quickshell.env("XDG_CONFIG_HOME") || Quickshell.env("HOME") + "/.config") + "/quickshell/");
        Devices.restore();
        root.syncCaffeine(Flags.keepAwake ? "start" : "stop");
        if (Flags.gameMode)
            root.syncGameMode("start");
        // Display probe (ddcutil detect walks every i2c bus, measured
        // 11.5 s on a hybrid box) is deferred 15 s past boot instead of
        // racing first paint; the external-monitor fader was never
        // needed in the first seconds. startProbes() also probes on
        // first surface open, so an early mixer open still works.
        displayProbeTimer.restart();
        // Music is a lazy singleton only popouts reference; the GPUI bar's
        // media title rides its music.track pushes, so wake it when the
        // daemon owns the bar.
        if (Config.styleOwnsBar)
            Music.push();
    }

    Timer {
        id: displayProbeTimer
        interval: 15000
        repeat: false
        onTriggered: Devices.probeDisplays()
    }

    // Keep-Awake's durable inhibitor lives outside the shell so it survives a
    // reload/restart: redku-cmd-caffeine runs systemd-inhibit independent of our
    // lifetime, while the Wayland IdleInhibitor below only gives compositor-level
    // effect. Every surface toggle just flips Flags.keepAwake. (pill 246-257)
    function syncCaffeine(action) {
        Quickshell.execDetached(["redku-cmd-caffeine", action]);
    }
    Connections {
        target: Flags
        function onKeepAwakeChanged() {
            root.syncCaffeine(Flags.keepAwake ? "start" : "stop");
        }
    }

    // Game mode's compositor and WiFi tuning lives outside the shell, same shape
    // as Keep-Awake: redku-cmd-game-mode (on PATH) drives it so the tuning
    // survives a reload. The deck toggle just flips Flags.gameMode. It is
    // compositor tuning though (Hyprland live config eval), so it only fires
    // where the window manager can run it -- the deck tile and the launcher
    // action hide it there, and this stands down to match instead of running a
    // script that would no-op.
    function syncGameMode(action) {
        if (Wm.caps.liveConfigEval !== true)
            return;
        Quickshell.execDetached(["redku-cmd-game-mode", action]);
    }
    Connections {
        target: Flags
        function onGameModeChanged() {
            root.syncGameMode(Flags.gameMode ? "start" : "stop");
        }
    }

    // Do-not-disturb: the notification server suppresses popups while the flag is
    // set (the deck toggle owns the flag). (pill 196-200)
    Binding {
        target: Notifs
        property: "dnd"
        value: Flags.dnd
    }

    // Compositor-level idle inhibitor, created only while Keep-Awake is on. It
    // dies with the shell; the external caffeine bridge above keeps the durable
    // one. (pill 202-214)
    LazyLoader {
        active: Flags.keepAwake
        PanelWindow {
            id: inhibitWin
            visible: true
            implicitWidth: 1
            implicitHeight: 1
            color: "transparent"
            exclusionMode: ExclusionMode.Ignore
            WlrLayershell.layer: WlrLayer.Background
            WlrLayershell.namespace: "ryoku-frame-inhibit"
            WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
            anchors { top: true; left: true }
            IdleInhibitor { window: inhibitWin; enabled: true }
        }
    }

    // keyboard-return bounce. The frame overlay never unmaps, and dropping an
    // Exclusive grab on a mapped layer strands the keyboard (the window looks
    // active but cannot type). This 1x1 helper takes the grab and unmaps, which
    // makes Hyprland hand the keyboard back. A per-monitor FrameSurfaceLifecycle
    // pulses it through ShellState.focusRestoreRequested when a keyboard surface
    // is dismissed, since the lifecycle is per-monitor but this window is single.
    // (pill 216-237, 304-308)
    property bool kbBounce: false
    Timer {
        id: kbBounceTimer
        interval: 90
        onTriggered: root.kbBounce = false
    }
    LazyLoader {
        active: root.kbBounce
        PanelWindow {
            visible: true
            implicitWidth: 1
            implicitHeight: 1
            color: "transparent"
            exclusionMode: ExclusionMode.Ignore
            WlrLayershell.layer: WlrLayer.Overlay
            WlrLayershell.namespace: "ryoku-frame-kbfocus"
            WlrLayershell.keyboardFocus: WlrKeyboardFocus.Exclusive
            anchors { top: true; left: true }
        }
    }
    Connections {
        target: ShellState
        function onFocusRestoreRequested() {
            root.kbBounce = true;
            kbBounceTimer.restart();
        }
    }

    // the self-view is a recording companion: when the last capture stops, clear
    // it so it does not linger. (pill 872-878)
    Connections {
        target: Recorder
        function onAnyActiveChanged() {
            if (!Recorder.anyActive)
                Camera.active = false;
        }
    }

    // The polkit agent streams its prompt on a topic rather than pushing a
    // surface, so raise and drop the island from the state itself. (pill 321-329)
    Connections {
        target: Polkit
        function onActiveChanged() {
            if (Polkit.active) {
                ShellState.requestSurface("polkit", "", undefined);
            } else {
                ShellState.closeSurface("polkit", "");
            }
        }
    }

    // Daemon-facing surface channel (Phase 10 points the daemon here). Target
    // "shell" avoids the live pill's "pill" target; each call maps onto the
    // ShellState surface bus. Ported from pill/shell.qml 341-364; the SocketServer
    // fast path (pill 402-411) is deliberately omitted so this instance owns no
    // runtime socket and produces zero live side effects alongside the daemon.
    IpcHandler {
        target: "shell"
        // An empty monitor means "wherever focus is": the daemon sends "" when
        // its focused-output cache is cold.
        function openSurface(mon: string, id: string): void {
            root.applySurfaceRequest(id, mon);
        }
        function closeSurface(mon: string, id: string): void { ShellState.closeSurface(id, mon); }
        function keyringPrompt(payload: string): void {
            Keyring.apply(payload);
            ShellState.keyringPromptChanged(Keyring.promptId);
            ShellState.requestSurface("keyring", Keyring.mon !== "" ? Keyring.mon
                : (ShellState.screens.length > 0 ? ShellState.screens[0].name : ""),
                { promptId: Keyring.promptId });
        }
        function keyringHide(): void {
            Keyring.clear();
            ShellState.closeSurface("keyring", "");
        }
        function voiceShow(mon: string): void { ShellState.requestSurface("voice", mon, undefined); }
        function voiceOff(mon: string): void { ShellState.requestSurface("voice-off", mon, undefined); }
        function voiceHide(): void { ShellState.closeSurface("voice", ""); }
        function pluginPopout(mon: string, id: string): void { ShellState.requestSurface("plugin:" + id, mon, undefined); }
        function bar(mon: string, id: string): void { ShellState.requestSurface(id, mon, undefined); }
        function closeAllMenus(mon: string): void { ShellState.closeSurface("", mon); }
        function sessionConfirm(mon: string, action: string): void {
            if (Config.styleOwnsConfirm)
                SessionActions.requestConfirm(action, mon);
            else
                ShellState.askSessionAction(action, mon);
        }
    }

    IpcHandler {
        target: "keypresses"
        readonly property bool active: Keypresses.active
        readonly property string status: Keypresses.backendStatus
        readonly property string lastEvent: Keypresses.lastEventSignature
        readonly property string theme: Keypresses.theme
        readonly property string mode: Keypresses.mode
        readonly property real revision: Keypresses.previewRevision
        function activate(theme: string, mode: string, revision: string): void {
            Keypresses.activatePreview(theme, mode, revision);
        }
        function deactivate(revision: string): void {
            Keypresses.deactivatePreview(revision);
        }
        function toggle(): void { Keypresses.toggle(); }
    }
    IpcHandler {
        target: "camera"
        readonly property bool active: Camera.active
        function toggle(): void { Camera.toggle(); }
    }
    // Surface global shortcuts dispatch through the mapping above so compositor
    // global shortcuts and the `redku-shell <id>` fallback behave identically.
    CustomShortcut {
        name: "quicksettings"
        description: I18n.tr("Open the desktop settings")
        onPressed: root.toggleSurface("quicksettings")
    }

    CustomShortcut {
        name: "clipboard"
        description: I18n.tr("Open the clipboard history on the active monitor")
        onPressed: ShellState.requestSurfaceActive("clipboard", undefined)
    }

}
