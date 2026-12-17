import QtQuick
import QtTest
import shell.services

Item {
    id: harness
    width: 500
    height: 900

    TestCase {
        id: testCase
        name: "NotificationPopupsRuntime"
        when: windowShown

        function makeNotif(id, summary, body, actions) {
            return {
                id: id,
                appName: "Test App",
                summary: summary,
                body: body,
                actions: actions || [],
                urgency: 1,
                arrival: Date.now()
            }
        }

        function makePopup(modelData) {
            const comp = Qt.createComponent(Qt.resolvedUrl("../notifications/NotificationPopups.qml"))
            verify(comp.status === Component.Ready, "component ready: " + comp.errorString())
            const win = comp.createObject(harness, { modelData: modelData })
            verify(!!win, "popup surface created")
            wait(20)
            return win
        }

        function walk(item, out) {
            out = out || []
            if (!item || out.indexOf(item) >= 0)
                return out
            out.push(item)
            if (item.contentItem && item.contentItem !== item)
                walk(item.contentItem, out)
            const kids = item.children || []
            for (let i = 0; i < kids.length; i++)
                walk(kids[i], out)
            return out
        }

        function findOne(root, pred) {
            const all = walk(root, [])
            for (let i = 0; i < all.length; i++)
                if (pred(all[i]))
                    return all[i]
            return null
        }

        function findListView(root) {
            return findOne(root, function(o) {
                return typeof o.contentHeight === "number"
                    && typeof o.count === "number"
                    && typeof o.itemAtIndex === "function"
            })
        }

        function findCard(root) {
            return findOne(root, function(o) {
                return typeof o.toggleExpanded === "function"
                    && typeof o.compact !== "undefined"
                    && typeof o.animatedImplicitHeight === "number"
            })
        }

        function findText(root, text) {
            const all = walk(root, [])
            let hidden = null
            for (let i = 0; i < all.length; i++) {
                const o = all[i]
                if (typeof o.text === "string" && o.text === text
                    && o.wrapMode !== undefined) {
                    if (o.visible)
                        return o
                    if (!hidden)
                        hidden = o
                }
            }
            return hidden
        }

        function test_many_long_toasts_cap_height_scroll_and_expand() {
            const longBody = "This notification body is intentionally long so it must wrap across many lines without clipping. ".repeat(4)
            let entries = []
            for (let i = 0; i < 8; i++) {
                entries.push(makeNotif(i + 1,
                    "Summary " + i + " with a long wrapping title ".repeat(2),
                    i === 0 ? longBody : "Body text " + i,
                    [{ identifier: "open", text: "Open the full settings dialog for this notification action and apply every change to the system right now" }]))
            }
            Notifs.popups = entries
            const win = makePopup({ name: "DP-1", width: 1600, height: 320 })
            wait(100)

            verify(win.mapped, "surface maps while popups exist")
            compare(win.maxHeight, 320 - 32, "max height reserves inset")
            verify(win.implicitHeight <= win.maxHeight + 1,
                "surface never grows taller than the output: " + win.implicitHeight)

            const listView = findListView(win)
            verify(!!listView, "cards ListView exists")
            compare(listView.count, 8, "all notifications synced into the ListView")
            verify(listView.contentHeight > listView.height, "stack is taller than the capped surface")
            verify(listView.interactive, "capped stack scrolls instead of clipping")
            listView.contentY = listView.contentHeight - listView.height
            wait(20)
            verify(listView.contentY > 0, "scroll offset reaches the newest/oldest tail")

            const card = findCard(win)
            verify(!!card, "NotificationCard delegate instantiated")
            verify(card.compact, "popup card stays compact")
            verify(card.expandable, "long body/actions expose the expand chevron")
            const bodyText = findText(card, longBody)
            verify(!!bodyText, "long body Text exists")
            compare(bodyText.wrapMode, Text.WrapAtWordBoundaryOrAnywhere, "body wraps anywhere")
            compare(bodyText.maximumLineCount, 2, "collapsed body clamps to two lines")
            verify(bodyText.width > 100, "body text receives the card width: " + bodyText.width)
            const collapsedHeight = card.animatedImplicitHeight
            verify(collapsedHeight > 0, "card has measured height")

            card.toggleExpanded()
            wait(300)
            compare(card.expanded, true, "card expanded")
            compare(bodyText.maximumLineCount, 9999, "expanded body removes the line clamp")
            compare(bodyText.elide, Text.ElideNone, "expanded body does not elide")
            verify(bodyText.lineCount > 2, "expanded body renders all lines")
            verify(card.animatedImplicitHeight > collapsedHeight, "expanded card grows")
            const actionText = findText(card, "Open the full settings dialog for this notification action and apply every change to the system right now")
            verify(!!actionText, "action label rendered after expand")
            verify(actionText.lineCount >= 2, "long action label wraps")
            verify(actionText.parent.height >= actionText.implicitHeight,
                "action button grows with its wrapped label")

            Notifs.popups = []
            wait(500)
            verify(!win.mapped, "surface unmaps after the last popup leaves")
            win.destroy()
        }

        function test_removal_holds_exit_height_and_reconciles_by_id() {
            const a = makeNotif(10, "First", "Short body")
            const b = makeNotif(11, "Second", "Another body")
            Notifs.popups = [a, b]
            const win = makePopup({ name: "DP-1", width: 1600, height: 600 })
            wait(100)
            const listView = findListView(win)
            compare(listView.count, 2, "both cards synced")
            verify(win.exitFloor === 0, "no exit floor before removal")

            // Remove the oldest card: the surface keeps its height during the
            // exit animation rather than shrinking under the leaving card.
            Notifs.popups = [b]
            wait(20)
            compare(listView.count, 1, "removed card dropped from the model")
            verify(win.exitFloor > 0, "exit height held for the leaving card")
            wait(500)
            compare(win.exitFloor, 0, "exit floor released after the exit")
            verify(win.mapped, "surface remains mapped while a card is present")

            // Removing an item mid-list reconciles by id, not index.
            const c = makeNotif(12, "Third", "Third body")
            Notifs.popups = [c, b]
            wait(80)
            compare(listView.count, 2, "new card inserted")
            verify(listView.itemAtIndex(0) !== null, "newest card has a delegate")
            Notifs.popups = [c]
            wait(80)
            compare(listView.count, 1, "only the surviving card remains")

            Notifs.popups = []
            wait(500)
            verify(!win.mapped, "unmapped when list empties")
            win.destroy()
        }
    }
}
