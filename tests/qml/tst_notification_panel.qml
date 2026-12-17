import QtQuick
import QtTest
import shell.services

Item {
    id: harness
    width: 500
    height: 900

    TestCase {
        id: testCase
        name: "NotificationPanelActions"
        when: windowShown

        function makeRoot() {
            return Qt.createQmlObject('import QtQuick 2.15; QtObject {'
                + ' property var activePopupScreen: null;'
                + ' property bool notifVisible: true;'
                + ' property int v2BarHeight: 42;'
                + ' property real notifBarX: 100;'
                + ' property real notifCaretBarX: 100;'
                + ' property string barPosition: "top";'
                + ' property int notifCount: 0;'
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
                + ' property color fillHover: "#333333";'
                + ' property color fillIdle: "#222222";'
                + ' property real panelButtonRadius: 4;'
                + ' property color pillShadow: "#000000";'
                + ' property bool barShadowEnabled: false;'
                + ' function setPanelInsetX(x) { }'
                + ' }', harness)
        }

        function makePanel(root) {
            const comp = Qt.createComponent(Qt.resolvedUrl("../bar/barstyles/qsbar/panels/NotificationPanel.qml"))
            verify(comp.status === Component.Ready, "component ready: " + comp.errorString())
            const panel = comp.createObject(harness, { root: root })
            verify(!!panel, "NotificationPanel created")
            panel.width = 500
            panel.height = 900
            wait(350)
            return panel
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
                if (typeof all[i].text === "string" && all[i].text === text
                        && all[i].visible)
                    return all[i]
            return null
        }

        function test_action_buttons_receive_clicks_without_opening_the_row() {
            NotifHistory.reset()
            const calls = []
            NotifHistory.items = [{
                id: 7,
                appName: "Mail",
                summary: "Hello",
                body: "Body",
                arrivalMs: 1000,
                actions: [
                    { key: "open", label: "Open", invoke: function() { calls.push("open") } }
                ],
                visibleActions: [
                    { key: "reply", text: "Reply", identifier: "reply",
                      invoke: function() { calls.push("reply") } },
                    { key: "delete", text: "Delete", identifier: "delete",
                      invoke: function() { calls.push("delete") } }
                ],
                dismiss: function() {}
            }]
            const root = makeRoot()
            const panel = makePanel(root)
            const deleteText = findText(panel, "Delete")
            verify(!!deleteText, "action button label is rendered")
            const point = deleteText.mapToItem(panel, deleteText.width / 2, deleteText.height / 2)
            mouseClick(panel, point.x, point.y, Qt.LeftButton)
            wait(60)
            compare(calls.length, 1, "the action button received the click")
            compare(calls[0], "delete", "the clicked action ran, not the first action")
            compare(NotifHistory.openCalls.length, 0, "the row open handler did not steal the click")
            compare(root.notifVisible, true, "clicking an action keeps the panel open")

            // Clicking the row text still routes to the notification open handler.
            const summaryText = findText(panel, "Hello")
            verify(!!summaryText, "summary text is rendered")
            const rowPoint = summaryText.mapToItem(panel, summaryText.width / 2, summaryText.height / 2)
            mouseClick(panel, rowPoint.x, rowPoint.y, Qt.LeftButton)
            wait(60)
            compare(NotifHistory.openCalls.length, 1, "row click opens the notification")
            compare(NotifHistory.openCalls[0], 7)
            panel.destroy()
        }
    }
}
