import QtQuick
import Ryoku.Ui.Singletons
import "Singletons"

Item {
    id: root

    property string styleId: "qsbar"
    property bool selected: false
    readonly property color ink: selected ? Tokens.inkOnBone : Tokens.ink
    readonly property color dim: selected ? Tokens.inkOnBoneDim : Tokens.inkFaint

    scale: selected ? 1.04 : 1
    Behavior on scale {
        NumberAnimation { duration: Motion.move; easing.type: Tokens.ease }
    }

    Canvas {
        id: canvas
        anchors.fill: parent

        onPaint: {
            const c = getContext("2d")
            const w = width
            const h = height
            c.reset()
            c.fillStyle = root.ink
            c.strokeStyle = root.dim
            c.lineWidth = 1

            // the shipped bar: a full-width top strip with its right-hand
            // cluster, over the wallpaper area.
            c.fillRect(7, 6, w - 14, 8)
            for (let i = 0; i < 7; i++)
                c.fillRect(13 + i * ((w - 34) / 7), 20, Math.max(4, (w - 52) / 7), 5)
            c.strokeRect(7, 31, w - 14, h - 37)
        }

        Component.onCompleted: requestPaint()
    }

    onStyleIdChanged: canvas.requestPaint()
    onInkChanged: canvas.requestPaint()
    onDimChanged: canvas.requestPaint()
}
