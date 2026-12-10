import QtQuick

/**
 * The layer a bar or frame window draws its content into.
 *
 * A bar window spans the output so its surface never resizes, so the content
 * lives in `rest`: a strip of the window's normal thickness pinned against the
 * anchored edge. Callers parent their content into `rest` and map input-mask
 * rects through `maskRect`, which is the identity here.
 */
Item {
    id: root

    // "top" | "bottom" | "left" | "right": the edge the window is anchored to.
    required property string edge
    // The window's thickness away from that edge.
    required property real restThickness

    default property alias content: rest.data
    readonly property alias rest: rest

    readonly property bool horizontal: root.edge === "top" || root.edge === "bottom"
    readonly property real extent: root.restThickness

    function maskRect(x: real, y: real, width: real, height: real): rect {
        return Qt.rect(rest.x + x, rest.y + y, width, height);
    }

    anchors.fill: parent

    Item {
        id: rest
        x: root.edge === "right" ? root.width - root.restThickness : 0
        y: root.edge === "bottom" ? root.height - root.restThickness : 0
        width: root.horizontal ? root.width : root.restThickness
        height: root.horizontal ? root.restThickness : root.height
    }
}
