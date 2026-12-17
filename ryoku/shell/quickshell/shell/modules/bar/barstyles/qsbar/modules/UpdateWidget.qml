import QtQuick
import Quickshell
import Quickshell.Io
import Ryoku.Ui.Singletons
import shell.services

// One-click update glyph next to the clock. The daemon runs the background check
// and streams it on the "updates" topic (via the Updates service), so this only
// renders it: hovering shows the distribution's pending packages, clicking
// starts the update running detached, right-click forces a re-check.
Item {
    id: rootMod
    required property var root
    readonly property color contentColor: root.widgetContentColor("G8", root.seal)

    readonly property bool updateAvailable: Updates.available
    readonly property int pending: Updates.systemPending
    readonly property var packages: Updates.packages

    readonly property int tooltipPackageLimit: 8

    visible: updateAvailable
    implicitWidth: updateAvailable ? 20 : 0
    implicitHeight: 28

    readonly property string tooltipText: {
        if (!updateAvailable) return I18n.tr("Everything is up to date")
        var lines = []
        if (pending > 0) {
            lines.push((pending === 1 ? I18n.tr("%1 package") : I18n.tr("%1 packages")).arg(pending))
            var shown = Math.min(packages.length, tooltipPackageLimit)
            for (var i = 0; i < shown; i++) {
                var p = packages[i]
                var name = String(p.name || "").trim()
                lines.push(p.new ? name + "  " + (p.old || "") + " → " + p.new : name)
            }
            if (packages.length > shown)
                lines.push(I18n.tr("+%1 more").arg(packages.length - shown))
        }
        lines.push("")
        lines.push(I18n.tr("Click to update"))
        return lines.join("\n")
    }

    Connections {
        target: rootMod.root
        function onUpdateRefreshTickChanged() { Updates.check() }
    }

    // The system packages are the only lane this box has, so the glyph hands the
    // run to a terminal: sudo asks for the password there, and the steps stay
    // readable while they happen. The shell wrapper keeps the window open
    // after the updater exits (success or failure) so the result stays
    // readable instead of the window vanishing like a crash.
    function startUpdate() {
        Spawn.runApp(["kitty", "-e", "sh", "-c",
            "redku update --system; rc=$?; echo; echo \"redku update exited $rc - press Enter to close\"; read -r _"],
            { label: "Redku update" })
    }

    IconText {
        anchors.centerIn: parent
        text: "\uE627"   // sync
        color: rootMod.contentColor
        font.pixelSize: 15
    }

    TooltipMixin { id: tip; root: rootMod.root; owner: rootMod; text: rootMod.tooltipText }

    MouseArea {
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        onEntered: tip.show()
        onExited:  tip.hide()
        onClicked: function(mouse) {
            tip.hide()
            if (mouse.button === Qt.RightButton) {
                Updates.check()
                return
            }
            rootMod.startUpdate()
        }
    }
}
