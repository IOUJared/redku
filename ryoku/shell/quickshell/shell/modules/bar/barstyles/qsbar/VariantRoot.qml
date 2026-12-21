// qsbar bar root: bind one bar to each real Wayland output, skip transient
// nameless/0x0 placeholder screens, and recreate a BarSlot when that output
// disappears and returns. If a screen remains valid but the layer window loses
// resources or closes, recreate only that window instead of reloading the
// complete Quickshell configuration. This is the single qsbar; the bar form
// (islands · full · fit · dock · notch) is selected via Theme.barShellStyle.

import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import QtQuick
import Ryoku.Ui.Singletons
import shell.services as Services
import "panels"
import "modules"
import "controlcenter"
import "../../../../services/lib/screens.js" as Screens

Item {
    id: root

    readonly property bool ready: lifecycleReady()

    width: 0
    height: 0

    Theme {
        id: theme
    }

    function closePopups() { theme.closePopups() }
    function layoutLock() { theme.barUnlocked = false }
    function layoutUnlock() { theme.barUnlocked = true }
    function systemUpdateRefresh() { theme.updateRefreshTick++ }
    function runReactor(kind, arg) { theme.reactorTest(kind, arg) }
    function applyTheme(payload) { theme.ipcApplyTheme(payload) }
    function applyLauncher(payload) { theme.ipcApplyLauncher(payload) }
    function reloadTheme() { theme.ipcReloadTheme() }
    function openPicker(mode) { theme.ipcOpenPicker(mode) }

    // The notification centre lives in this bar's NotificationPanel, so the
    // shell's surface bus (a rail status click, a keybind, the daemon) asks here
    // rather than for a surface of its own.
    function toggleNotifications() {
        closeControl()
        theme.notifVisible = !theme.notifVisible
    }

    // ControlCenter proxy: the panel is LazyLoader-built (below), so IPC /
    // logo callers go through here and a route requested before the item
    // exists is queued in pendingCcRoute and consumed on creation.
    property string pendingCcRoute: ""
    function openControl(route) {
        pendingCcRoute = (route === undefined || route === null) ? "" : String(route)
        if (ccLoader.item) {
            ccLoader.item.open(pendingCcRoute)
            pendingCcRoute = ""
        } else {
            theme.controlVisible = true
        }
    }
    function closeControl() { theme.controlVisible = false }

    // One bar per physical output, from the shared deduped screen list
    // (services/lib/screens.js): it drops the transient nameless/0x0 placeholder
    // and collapses a duplicate output announce, so a monitor re-add can never
    // stack a second BarSlot on the same output. A genuinely new ShellScreen still
    // makes Variants destroy the old BarSlot and instantiate a fresh one.
    readonly property var barScreens: Screens.uniqueByName(Quickshell.screens)
        .filter(screen => Tokens.barEnabledFor(screen.name))

    function lifecycleReady() {
        if (!theme._widgetsLoaded || barScreens.length === 0) return false

        var controllers = theme.barLayoutControllerKeys()
        if (controllers.length !== barScreens.length) return false

        for (var i = 0; i < barScreens.length; i++) {
            var controller = theme.barLayoutControllers[barScreens[i].name]
            if (!controller || !controller.ready || !controller.ready()) return false
        }
        return true
    }

    function activeScreenStillValid() {
        if (!theme.activePopupScreenName) return false

        for (var i = 0; i < barScreens.length; i++) {
            if (barScreens[i].name === theme.activePopupScreenName) return true
        }

        return false
    }

    function ensureActivePopupScreen() {
        if (barScreens.length === 0) {
            theme.closePopups()
            theme.activePopupScreen = null
            theme.activePopupScreenName = ""
        } else if (!activeScreenStillValid()) {
            if (theme.anyPopupVisible) theme.closePopups()
            theme.activatePopupScreen(barScreens[0])
        }
    }

    onBarScreensChanged: ensureActivePopupScreen()
    Component.onCompleted: ensureActivePopupScreen()

    // Secondary guard for failures that do not replace the ShellScreen object.
    // resourcesLost is followed by closed, so one pending flag handles the pair
    // once. A closed PanelWindow drops its backing layer-shell window; setting
    // visible=true creates a fresh one without resetting the rest of the shell.
    //
    // There is deliberately no give-up. A bar left closed is dead for the rest of
    // the session and only a hand-typed `redku reload` brings it back, so the
    // retry backs off instead of stopping. Variants destroys this Scope when it
    // replaces the delegate, which is what bounds the waiting.
    component BarWindowRecovery: Scope {
        id: recovery

        required property var targetWindow
        required property var targetScreen

        property bool pending: false
        property int attempt: 0
        property string reason: ""

        function screenReady() {
            return targetScreen !== null
                && targetScreen.name !== ""
                && targetScreen.width > 0
                && targetScreen.height > 0
        }

        function schedule(reason_) {
            if (pending) return

            pending = true
            attempt = 0
            reason = reason_
            console.warn("[BarWindowRecovery] window lost: " + reason)
            retryTimer.restart()
        }

        Connections {
            target: recovery.targetWindow

            function onResourcesLost() { recovery.schedule("resourcesLost") }
            function onClosed() { recovery.schedule("closed") }
        }

        // Grows with each failed attempt and caps, so a window that needs a moment
        // comes straight back while one that cannot map costs almost nothing.
        readonly property int retryDelay: Math.min(750 * Math.max(1, recovery.attempt), 15000)

        Timer {
            id: retryTimer
            interval: recovery.retryDelay
            repeat: false
            onTriggered: {
                // Mid-teardown the screen has no geometry yet. Wait for it rather
                // than abandoning the window: if Variants is replacing the
                // delegate this Scope goes with it, so waiting cannot outlive the
                // surface it belongs to.
                if (!recovery.screenReady()) {
                    retryTimer.restart()
                    return
                }

                recovery.attempt++
                console.warn("[BarWindowRecovery] recreating bar window (attempt "
                             + recovery.attempt + ")")
                recovery.targetWindow.visible = true
                verifyTimer.restart()
            }
        }

        Timer {
            id: verifyTimer
            interval: 1200
            repeat: false
            onTriggered: {
                if (recovery.targetWindow.backingWindowVisible) {
                    console.log("[BarWindowRecovery] bar window recovered after "
                                + recovery.attempt + " attempt(s)")
                    recovery.pending = false
                    recovery.attempt = 0
                    return
                }
                retryTimer.restart()
            }
        }
    }

    component PopupDismissLayer: PanelWindow {
        id: dismissLayer

        required property var root
        required property var targetScreen

        screen: targetScreen
        color: Qt.rgba(0, 0, 0, 0.001)
        anchors { top: true; bottom: true; left: true; right: true }
        exclusionMode: ExclusionMode.Ignore
        WlrLayershell.layer: WlrLayer.Overlay
        WlrLayershell.focusable: dismissLayer.visible
        WlrLayershell.keyboardFocus: dismissLayer.visible ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
        WlrLayershell.namespace: "quickshell-popup-dismiss"
        mask: Region { item: hitArea }

        Rectangle {
            id: hitArea
            x: 0
            y: 0
            width: dismissLayer.width
            height: dismissLayer.height
            color: Qt.rgba(0, 0, 0, 0.001)

            MouseArea {
                anchors.fill: parent
                enabled: dismissLayer.visible
                acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
                onClicked: dismissLayer.root.closePopups()
            }
        }
        visible: root.anyPopupVisible
            && !root.keyboardPopupVisible
            && targetScreen
            && targetScreen.name !== ""
            && !root.isActivePopupScreenName(targetScreen.name)
    }

    Variants {
        model: root.barScreens

        delegate: Component {
            BarSlot {
                id: barWindow
                required property var modelData

                root: theme
                screen: modelData

                BarWindowRecovery {
                    targetWindow: barWindow
                    targetScreen: barWindow.modelData
                }
            }
        }
    }

    Variants {
        model: root.barScreens

        delegate: Component {
            PopupDismissLayer {
                required property var modelData

                root: theme
                targetScreen: modelData
            }
        }
    }

    TooltipOverlay { root: theme }

    // Leaf panels are built on first open and destroyed 1 s after close
    // (the shell.qml LazyLoader pattern): panel state stays in Theme, so
    // teardown loses nothing, and at boot none of their item trees,
    // services or timers exist. Born-open items init their reveal at 1,
    // so the first open skips the slide-in; reopens inside the hold
    // keep the animation. NotificationPanel stays resident (it hosts a
    // NotificationServer), as do Network/Bluetooth/Mpris panels and
    // ControlCenter (Phase-2 lifecycle work; ControlCenter's id is an
    // IPC target below).
    LazyLoader {
        property bool open: theme.dashboardVisible
        activeAsync: open || dashboardHold.running
        onOpenChanged: if (!open && active) dashboardHold.restart()
        DashboardPopup { root: theme }
    }
    Timer { id: dashboardHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.powerProfileVisible
        activeAsync: open || powerProfileHold.running
        onOpenChanged: if (!open && active) powerProfileHold.restart()
        PowerProfilePanel { root: theme }
    }
    Timer { id: powerProfileHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.memVisible
        activeAsync: open || memHold.running
        onOpenChanged: if (!open && active) memHold.restart()
        MemoryPanel { root: theme }
    }
    Timer { id: memHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.cpuVisible
        activeAsync: open || cpuHold.running
        onOpenChanged: if (!open && active) cpuHold.restart()
        CpuPanel { root: theme }
    }
    Timer { id: cpuHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.storageVisible
        activeAsync: open || storageHold.running
        onOpenChanged: if (!open && active) storageHold.restart()
        StoragePanel { root: theme }
    }
    Timer { id: storageHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.volVisible
        activeAsync: open || volHold.running
        onOpenChanged: if (!open && active) volHold.restart()
        VolumePanel { root: theme }
    }
    Timer { id: volHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.trayVisible
        activeAsync: open || trayHold.running
        onOpenChanged: if (!open && active) trayHold.restart()
        TrayPanel { root: theme }
    }
    Timer { id: trayHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.pluginPanelVisible
        activeAsync: open || pluginHold.running
        onOpenChanged: if (!open && active) pluginHold.restart()
        PluginPanel { root: theme }
    }
    Timer { id: pluginHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.workspaceVisible
        activeAsync: open || workspaceHold.running
        onOpenChanged: if (!open && active) workspaceHold.restart()
        WorkspacePanel { root: theme }
    }
    Timer { id: workspaceHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.trayMenuVisible
        activeAsync: open || trayMenuHold.running
        onOpenChanged: if (!open && active) trayMenuHold.restart()
        TrayMenu { root: theme }
    }
    Timer { id: trayMenuHold; interval: 1000 }

    NotificationPanel { root: theme }

    // Phase-2 lazy panels: built on first open, destroyed 1 s after
    // close. Born-open init lives in each panel (NetworkPanel
    // panelShown(), MprisPanel claim/refresh onCompleted);
    // BluetoothPanel needs none (destruction stops its scan).
    LazyLoader {
        property bool open: theme.networkVisible
        activeAsync: open || networkHold.running
        onOpenChanged: if (!open && active) networkHold.restart()
        NetworkPanel { root: theme }
    }
    Timer { id: networkHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.bluetoothVisible
        activeAsync: open || bluetoothHold.running
        onOpenChanged: if (!open && active) bluetoothHold.restart()
        BluetoothPanel { root: theme }
    }
    Timer { id: bluetoothHold; interval: 1000 }
    LazyLoader {
        property bool open: theme.mprisVisible
        activeAsync: open || mprisHold.running
        onOpenChanged: if (!open && active) mprisHold.restart()
        MprisPanel { root: theme }
    }
    Timer { id: mprisHold; interval: 1000 }
    LazyLoader {
        id: ccLoader
        property bool open: theme.controlVisible
        activeAsync: open || ccHold.running
        onOpenChanged: if (!open && active) ccHold.restart()
        onItemChanged: {
            if (item && theme.controlVisible) {
                item.open(pendingCcRoute)
                pendingCcRoute = ""
            }
        }
        ControlCenter { root: theme }
    }
    Timer { id: ccHold; interval: 1000 }

    // Picker variants: only the selected pickerStyle, and only while the
    // picker is (or recently was) open — not resident from boot.
    LazyLoader {
        property bool open: theme.imagePickerVisible && (theme.pickerStyle === "tanzaku" || theme.pickerStyle === "")
        activeAsync: open || pickerHold.running
        onOpenChanged: if (!open && active) pickerHold.restart()
        ImageCarouselPanel { root: theme }
    }
    LazyLoader {
        property bool open: theme.imagePickerVisible && theme.pickerStyle === "hearthstone"
        activeAsync: open || pickerHold.running
        onOpenChanged: if (!open && active) pickerHold.restart()
        ImageCarouselHearthstone { root: theme }
    }
    LazyLoader {
        property bool open: theme.imagePickerVisible && theme.pickerStyle === "carousel"
        activeAsync: open || pickerHold.running
        onOpenChanged: if (!open && active) pickerHold.restart()
        ImageCarouselCarousel { root: theme }
    }
    Timer { id: pickerHold; interval: 1000 }
    LazyLoader { active: theme.mediaBrowserVisible && (theme.pickerStyle === "tanzaku" || theme.pickerStyle === "");  MediaBrowserPanel        { root: theme } }
    LazyLoader { active: theme.mediaBrowserVisible && theme.pickerStyle === "hearthstone";                             MediaBrowserHearthstone  { root: theme } }
    LazyLoader { active: theme.mediaBrowserVisible && theme.pickerStyle === "carousel";                                MediaBrowserCarousel     { root: theme } }

    // The bar's own IPC surface (contract 5): open QS Bar Settings on a route
    // (a keybind or `redku-shell bar settings`), close it (`bar settings close`,
    // so a script can put it away), and read the live layout as JSON.
    // settings() drives the same ControlCenter.open the logo uses.
    IpcHandler {
        target: "qsbar"
        function settings(route: string): void {
            if (route === "close") closeControl()
            else openControl(route)
        }
        function layout(): string { return JSON.stringify(theme.barLayout) }
        function notifications(): void { root.toggleNotifications() }
    }

    // A `notifications` surface request opens the notification centre hosted
    // below, whatever asked for it.
    Connections {
        target: Services.ShellState
        function onSurfaceRequested(id, mon, ctx) {
            if (id === "notifications")
                root.toggleNotifications()
            else if (id === "tray") {
                // The GPUI tray segment's overflow toggle arrives
                // here through the daemon tray.panel relay (the
                // shell-surface topic). Activate the requested
                // monitor first so the panel anchors under its own
                // tray slot, exactly as a QML widget click does
                // after the BarSlot hover activated that screen.
                theme.activatePopupScreenByName(mon)
                theme.trayVisible = !theme.trayVisible
            }
            else if (id === "mpris") {
                // GPUI media segment title/EQ/idle click, via the
                // daemon music.panel relay: flip the music panel
                // exactly like the QML MprisWidget click.
                theme.activatePopupScreenByName(mon)
                theme.mprisVisible = !theme.mprisVisible
            }
            else if (id.startsWith("mpris:")) {
                // GPUI media transport glyphs, via the daemon
                // music.transport relay: act on Media.player —
                // the same sticky pick Music.qml pushes for the
                // GPUI segment's display, so glyphs and clicks
                // never drive different players. Gated on the
                // player's caps exactly like the QML glyphs;
                // toggle goes through Media.toggle (canToggle gate).
                var player = Services.Media.player
                if (player) {
                    var verb = id.slice(6)
                    if (verb === "previous" && player.canGoPrevious) player.previous()
                    else if (verb === "next" && player.canGoNext) player.next()
                    else if (verb === "toggle-playing") Services.Media.toggle()
                }
            }
            else if (id === "dashboard") {
                // GPUI clock left-click, via the daemon
                // clock.dashboard relay: the QML clock's
                // activated -> openDash path.
                theme.activatePopupScreenByName(mon)
                theme.openDashboard()
            }
            else if (id === "workspace") {
                // GPUI workspaces right-click, via the daemon
                // workspace.panel relay: the QML widget's
                // right-click workspaceVisible flip.
                theme.activatePopupScreenByName(mon)
                theme.workspaceVisible = !theme.workspaceVisible
            }
            else if (id.startsWith("picker:"))
                root.openPicker(id.slice(7))
        }
    }

    // Theme.openBarSettings() (the contract-4 root API) requests the panel; the
    // panel lives here, so wire the request to the ControlCenter instance.
    Connections {
        target: theme
        function onBarSettingsOpenRequested(route) { openControl(route) }
    }
}
