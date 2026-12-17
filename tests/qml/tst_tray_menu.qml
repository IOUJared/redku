import QtQuick
import QtTest
import shell.services

Item {
    id: harness
    width: 600
    height: 600

    TestCase {
        id: testCase
        name: "TrayMenuRuntime"
        when: windowShown

        function makeMenu() {
            const comp = Qt.createComponent(Qt.resolvedUrl("../bar/TrayMenu.qml"))
            verify(comp.status === Component.Ready, "component ready: " + comp.errorString())
            const menu = comp.createObject(harness, { edge: "top", scale: 1 })
            verify(!!menu, "TrayMenu created")
            wait(20)
            return menu
        }

        function sampleTree() {
            return {
                id: 0,
                children: [
                    {
                        id: 1, label: "_Open", type: "", enabled: true, visible: true,
                        children: [
                            { id: 2, label: "Child _item", type: "", enabled: true, visible: true }
                        ]
                    },
                    { id: 3, type: "separator", enabled: true, visible: true },
                    { id: 4, label: "Hidden", type: "", enabled: true, visible: false },
                    {
                        id: 5, label: "Disabled", type: "", enabled: false, visible: true,
                        toggleType: "checkmark", toggleState: 1, iconName: "emblem"
                    }
                ]
            }
        }

        function test_rows_flatten_hide_invisible_and_disclose_submenus() {
            Tray.reset()
            Tray.items = [{ service: "app-1", menu: sampleTree(), hasMenu: true }]
            const menu = makeMenu()
            menu.service = "app-1"
            wait(20)
            verify(menu.currentItem !== null, "live item resolved by service key")
            verify(menu.menu !== null, "menu tree attached")

            const collapsed = menu.rowsFor(menu.menu, 0, [])
            compare(collapsed.length, 3, "hidden entry omitted; parent, separator, disabled kept")
            compare(collapsed[0].node.id, 1)
            compare(collapsed[0].depth, 0)
            compare(collapsed[0].hasKids, true, "submenu parent marked")
            compare(collapsed[1].sep, true, "separator typed")
            compare(collapsed[2].node.id, 5)
            compare(collapsed[2].node.enabled, false)

            verify(!menu.isExpanded(1), "submenu starts collapsed")
            menu.toggleExpand(1)
            verify(menu.isExpanded(1), "submenu expanded")
            const expanded = menu.rowsFor(menu.menu, 0, [])
            compare(expanded.length, 4, "child row disclosed inline")
            compare(expanded[1].node.id, 2)
            compare(expanded[1].depth, 1, "child indented by depth")
            menu.toggleExpand(1)
            verify(!menu.isExpanded(1), "submenu collapses again")

            compare(menu.cleanLabel("_Open"), "Open", "mnemonic stripped")
            compare(menu.cleanLabel("Save __ As"), "Save _ As", "escaped underscore kept")
            menu.destroy()
        }

        function test_open_for_triggers_about_to_show_and_activate_closes() {
            Tray.reset()
            const tree = sampleTree()
            Tray.items = [{ service: "app-2", menu: tree, hasMenu: true }]
            const menu = makeMenu()
            menu.edge = "top"
            menu.scale = 1
            menu.testQsWindow = {
                window: { width: 800, height: 600 },
                mapFromItem: function(item, x, y) { return { x: 120, y: 40 } }
            }
            const iconCell = { width: 24, height: 24 }
            menu.openFor(Tray.items[0], iconCell)
            verify(menu.open, "menu opens for a live item")
            compare(menu.service, "app-2", "service key snapshotted")
            compare(menu.aX, 120)
            compare(menu.aY, 40)
            compare(menu.aW, 24)
            compare(menu.sW, 800)
            compare(menu.sH, 600)
            compare(Tray.aboutToShowCalls.length, 1, "aboutToShow fired once")
            compare(Tray.aboutToShowCalls[0], "app-2")
            compare(menu.rows.length, 3, "rows bound while open")

            menu.activate(2)
            compare(Tray.menuEventCalls.length, 1, "menu click forwarded")
            compare(Tray.menuEventCalls[0][0], "app-2")
            compare(Tray.menuEventCalls[0][1], 2)
            compare(menu.open, false, "leaf activation closes the card")

            // Anchor placement stays inside the screen margins.
            compare(menu.placeX(100), 120 + 24 / 2 - 100 / 2)
            compare(menu.placeY(80), 40 + 24 + 6)
            menu.aX = 780
            verify(menu.placeX(100) <= menu.sW - 100 - menu.m, "card clamped to right margin")
            menu.aY = -50
            compare(menu.placeY(80), menu.m, "card clamped to top margin")
            menu.destroy()
        }

        function test_item_disappearing_closes_open_menu_and_loading_states_render() {
            Tray.reset()
            Tray.items = [{
                service: "app-3", hasMenu: true, menuLoading: true,
                menu: undefined, menuError: undefined, title: "Mock"
            }]
            const menu = makeMenu()
            menu.service = "app-3"
            menu.testQsWindow = {
                window: { width: 800, height: 600 },
                mapFromItem: function() { return { x: 10, y: 10 } }
            }
            menu.openFor(Tray.items[0], { width: 24, height: 24 })
            verify(menu.open, "loading item opens card")
            compare(menu.rows.length, 0, "loading state has no rows")

            // Item gains its menu after aboutToShow: the card re-renders live.
            Tray.items = [{
                service: "app-3", hasMenu: true, menuLoading: false,
                menu: sampleTree(), title: "Mock"
            }]
            wait(20)
            verify(menu.currentItem !== null, "relocated item")
            verify(menu.menu !== null, "published menu appears in the open card")
            compare(menu.rows.length, 3, "runtime rows update with the live menu")

            // Item exits while the card is open: close instead of hanging.
            Tray.items = []
            wait(20)
            verify(menu.currentItem === null, "item gone")
            compare(menu.open, false, "open card closes when its item disappears")

            // A genuinely menu-less item is not stuck open.
            Tray.items = [{ service: "app-4", hasMenu: false, menu: undefined }]
            const menuless = makeMenu()
            menuless.service = "app-4"
            menuless.testQsWindow = {
                window: { width: 800, height: 600 },
                mapFromItem: function() { return { x: 10, y: 10 } }
            }
            menuless.openFor(Tray.items[0], { width: 24, height: 24 })
            verify(menuless.open, "menu-less item can open its sane No Menu card")
            compare(menuless.rows.length, 0, "no stale menu rows")
            menuless.destroy()
            menu.destroy()
        }
    }
}
