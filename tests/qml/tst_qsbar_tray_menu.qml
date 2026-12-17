import QtQuick
import QtTest
import shell.services

Item {
    id: harness
    width: 600
    height: 600

    TestCase {
        id: testCase
        name: "QsbarTrayMenuRuntime"
        when: windowShown

        function makeRoot() {
            return Qt.createQmlObject('import QtQuick 2.15; QtObject {'
                + ' property var activePopupScreen: null;'
                + ' property bool trayMenuVisible: false;'
                + ' property string trayMenuService: "app-1";'
                + ' property int v2BarHeight: 42;'
                + ' property real panelRadius: 8;'
                + ' property color bg: "#111111";'
                + ' property color panelOuterBorderColor: "#333333";'
                + ' property int panelOuterBorderW: 1;'
                + ' property real trayMenuX: 100;'
                + ' property string barPosition: "top";'
                + ' property string trayMenuIcon: "";'
                + ' property string trayMenuTitle: "App";'
                + ' property color ink: "#ffffff";'
                + ' property string mono: "monospace";'
                + ' property color seal: "#ff5555";'
                + ' property color sumi: "#888888";'
                + ' property color sumiHi: "#aaaaaa";'
                + ' property color sep: "#333333";'
                + ' property color fillActive: "#444444";'
                + ' property real panelButtonRadius: 4;'
                + ' property color pillShadow: "#000000";'
                + ' property bool barShadowEnabled: false;'
                + ' }', harness)
        }

        function makeMenu(root) {
            const comp = Qt.createComponent(Qt.resolvedUrl("../bar/barstyles/qsbar/panels/TrayMenu.qml"))
            verify(comp.status === Component.Ready, "component ready: " + comp.errorString())
            const menu = comp.createObject(harness, { root: root })
            verify(!!menu, "qsbar TrayMenu created")
            wait(30)
            return menu
        }

        function sampleTree() {
            return {
                id: 0,
                children: [
                    {
                        id: 1, label: "_File", type: "", enabled: true, visible: true,
                        children: [
                            { id: 2, label: "Open", type: "", enabled: true, visible: true }
                        ]
                    },
                    { id: 3, type: "separator", enabled: true, visible: true },
                    { id: 4, label: "Hidden", type: "", enabled: true, visible: false }
                ]
            }
        }

        function walk(item, out) {
            out = out || []
            if (!item || out.indexOf(item) >= 0)
                return out
            out.push(item)
            const kids = item.children || []
            for (let i = 0; i < kids.length; i++)
                walk(kids[i], out)
            return out
        }

        function findText(root, text) {
            const all = walk(root, [])
            for (let i = 0; i < all.length; i++)
                if (typeof all[i].text === "string" && all[i].text === text)
                    return all[i]
            return null
        }

        function test_loading_error_and_no_menu_rows() {
            Tray.reset()
            const root = makeRoot()
            Tray.items = [{
                service: "app-1", hasMenu: true, menuLoading: true,
                menu: undefined, menuError: undefined
            }]
            root.trayMenuVisible = true
            const menu = makeMenu(root)
            wait(30)
            compare(Tray.aboutToShowCalls.length, 1, "aboutToShow on visible change")
            compare(Tray.aboutToShowCalls[0], "app-1")
            compare(menu.rows.length, 0, "loading has no rows")

            const loading = findText(menu, "Loading")
            const unavailable = findText(menu, "Menu Unavailable")
            const noMenu = findText(menu, "No Menu")
            verify(!!loading && !!unavailable && !!noMenu, "all three state rows exist")
            verify(loading.parent.visible, "loading row visible while fetching")
            verify(!unavailable.parent.visible, "error row hidden while loading")
            verify(!noMenu.parent.visible, "no-menu row hidden while loading")

            Tray.items = [{
                service: "app-1", hasMenu: true, menuLoading: false,
                menuError: true, menu: undefined
            }]
            wait(20)
            verify(unavailable.parent.visible, "unavailable row visible on menu error")
            verify(!loading.parent.visible, "loading row hidden on error")

            Tray.items = [{ service: "app-1", hasMenu: false, menu: undefined }]
            wait(20)
            verify(noMenu.parent.visible, "no-menu row visible for a menu-less item")
            verify(!unavailable.parent.visible, "error row hidden for a menu-less item")
            menu.destroy()
            root.destroy()
        }

        function test_live_menu_renders_rows_and_activation_drives_tray() {
            Tray.reset()
            const root = makeRoot()
            root.trayMenuService = "app-1"
            root.trayMenuVisible = true
            const tree = sampleTree()
            Tray.items = [{ service: "app-1", hasMenu: true, menu: tree }]
            const menu = makeMenu(root)
            wait(30)
            compare(menu.rows.length, 2, "hidden entry omitted, separator kept")
            compare(menu.rows[0].node.id, 1)
            compare(menu.rows[0].hasKids, true)
            compare(menu.rows[1].sep, true)

            menu.toggleExpand(1)
            verify(menu.isExpanded(1))
            compare(menu.rowsFor(menu.menu, 0, []).length, 3, "submenu child disclosed")
            compare(menu.cleanLabel("_File"), "File")

            menu.activate(2)
            compare(Tray.menuEventCalls.length, 1, "leaf click sent to tray")
            compare(Tray.menuEventCalls[0][0], "app-1")
            compare(Tray.menuEventCalls[0][1], 2)
            compare(root.trayMenuVisible, false, "activation closes the popup")

            // Reopen, then let the app quit: only the missing item closes the card.
            root.trayMenuVisible = true
            wait(20)
            compare(menu.rows.length, 2, "reopened menu still has its rows")
            Tray.items = []
            wait(20)
            compare(menu.currentItem, null, "item disappeared")
            compare(root.trayMenuVisible, false, "menu closed on item disappearance")
            menu.destroy()
            root.destroy()
        }
    }
}
