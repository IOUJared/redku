import QtQuick
import QtTest
import QtQuick.Shapes

Item {
    id: harness
    width: 500
    height: 900

    TestCase {
        id: testCase
        name: "NotificationCardLayout"
        when: windowShown

        function makeCard(notif, props) {
            const comp = Qt.createComponent(Qt.resolvedUrl("../notifications/NotificationCard.qml"))
            verify(comp.status === Component.Ready, "component ready: " + comp.errorString())
            const p = Object.assign({ notif: notif, width: 400 }, props || {})
            const card = comp.createObject(harness, p)
            verify(!!card, "card created")
            wait(50)
            return card
        }

        function collectTexts(item, out) {
            out = out || []
            if (item.text !== undefined)
                out.push(item)
            for (let i = 0; i < item.children.length; i++)
                collectTexts(item.children[i], out)
            return out
        }

        function collectTimers(item, out) {
            out = out || []
            if (item.resources) {
                for (let i = 0; i < item.resources.length; i++) {
                    if (item.resources[i].interval !== undefined)
                        out.push(item.resources[i])
                }
            }
            if (item.children)
                for (let i = 0; i < item.children.length; i++)
                    collectTimers(item.children[i], out)
            return out
        }

        function findText(item, text) {
            const texts = collectTexts(item, [])
            let fallback = null
            for (let i = 0; i < texts.length; i++) {
                if (texts[i].text !== text)
                    continue
                if (texts[i].visible)
                    return texts[i]
                fallback = texts[i]
            }
            return fallback
        }

        function test_long_app_name_and_action_labels_wrap() {
            const appName = "A very long application name that must wrap instead of being truncated"
            const actionText = "Open the full settings dialog for this notification action and apply every change to the system right now"
            const notif = {
                id: 1, appName: appName, summary: "Summary",
                body: "", actions: [{ identifier: "open", text: actionText }],
                urgency: 1
            }
            const card = makeCard(notif, { compact: false })
            const nameText = findText(card, appName)
            verify(!!nameText, "app name Text exists")
            compare(nameText.wrapMode, Text.WrapAtWordBoundaryOrAnywhere, "app name wraps")
            verify(nameText.truncated === false, "app name is not truncated")
            verify(nameText.lineCount > 1, "long app name occupies multiple lines")

            const actionTextItem = findText(card, actionText)
            verify(!!actionTextItem, "action label Text exists")
            compare(actionTextItem.wrapMode, Text.WrapAtWordBoundaryOrAnywhere, "action label wraps")
            verify(actionTextItem.truncated === false, "action label is not truncated")
            verify(actionTextItem.lineCount > 1, "long action label occupies multiple lines")
            verify(actionTextItem.parent.height > actionTextItem.font.pixelSize + 12,
                "action button grows for the wrapped label")
            card.destroy()
        }

        function test_compact_body_expands_and_shows_all_lines() {
            const body = "This is a long notification body. ".repeat(12)
            const actionText = "Open"
            const notif = {
                id: 2, appName: "App", summary: "Long body",
                body: body, actions: [{ identifier: "open", text: actionText }],
                urgency: 1
            }
            const card = makeCard(notif, { compact: true })
            const bodyText = findText(card, body)
            verify(!!bodyText, "body Text exists")
            compare(bodyText.wrapMode, Text.WrapAtWordBoundaryOrAnywhere)
            compare(bodyText.maximumLineCount, 2, "compact body clamps to two lines")
            verify(card.expandable, "overflowing body is expandable")
            const timers = collectTimers(card, [])
            for (let i = 0; i < timers.length; i++)
                verify(timers[i].interval !== 16,
                    "expand animation must not wait on a fixed 16 ms timer")
            const collapsedHeight = card.animatedImplicitHeight
            verify(collapsedHeight > 0, "card has height")

            card.toggleExpanded()
            wait(35)
            const targetHeight = card.targetImplicitHeight
            const midHeight = card.animatedImplicitHeight
            verify(midHeight > collapsedHeight + 0.5, "expand animation started")
            verify(midHeight < targetHeight - 0.5,
                "expand animates through intermediate heights instead of snapping")
            wait(220)
            compare(bodyText.maximumLineCount, 9999, "expanded body has no line cap")
            compare(bodyText.elide, Text.ElideNone, "expanded body is not elided")
            verify(bodyText.lineCount > 2, "all body lines rendered")
            const actionTextItem = findText(card, actionText)
            verify(!!actionTextItem, "action visible after expand")
            verify(actionTextItem.visible, "action row visible")
            const expandedHeight = card.animatedImplicitHeight
            verify(expandedHeight > collapsedHeight, "card grows after expand")

            card.toggleExpanded()
            wait(260)
            compare(card.expanded, false, "card collapses again")
            compare(bodyText.maximumLineCount, 2, "collapsed body clamps back to two lines")
            verify(card.animatedImplicitHeight < expandedHeight - 0.5, "card shrinks after collapse")
            verify(!actionTextItem.visible, "action row hides again when collapsed")
            card.destroy()
        }

        function test_long_unbroken_word_wraps_without_clipping() {
            const url = "https://example.com/" + "x".repeat(200)
            const notif = {
                id: 3, appName: "App", summary: url,
                body: url, actions: [], urgency: 1
            }
            const card = makeCard(notif, { compact: false })
            const summaryText = findText(card, url)
            verify(!!summaryText, "summary exists")
            compare(summaryText.wrapMode, Text.WrapAtWordBoundaryOrAnywhere)
            verify(summaryText.truncated === false, "long URL summary not clipped")
            verify(summaryText.lineCount > 2, "long URL wraps across lines")
            card.destroy()
        }
    }
}
