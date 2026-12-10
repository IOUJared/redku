pragma ComponentBehavior: Bound

import QtQuick
import Quickshell
import Quickshell.Wayland
import shell.services
import Ryoku.Ui.Singletons

// One passive overlay per output and kind. The shipped window spans the
// desktop hole, centres its panel and rests it just above the bottom edge.
// Its eased progress keeps the surface mapped until the slide-out has finished.
PanelWindow {
    id: win

    required property var modelData
    required property string kind

    // Logical sizes follow this output's UI scale.
    readonly property real us: Tokens.uiScaleFor(modelData ? modelData.name : "")
    readonly property real pad: 16 * win.us
    readonly property real osdScale: 1
    readonly property real slide: 18 * win.us

    property real prog: feed.flashing ? 1 : 0
    Behavior on prog {
        NumberAnimation {
            duration: Motion.effects
            easing.type: Easing.OutCubic
        }
    }

    screen: modelData
    visible: (feed.flashing || win.prog > 0.01) && !Config.styleOwnsFeedback
    color: "transparent"
    exclusionMode: ExclusionMode.Normal
    exclusiveZone: 0
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "redku-osd"

    anchors.bottom: true
    margins.bottom: 24 * win.osdScale * win.us

    implicitWidth: 0
    implicitHeight: box.height * win.osdScale + win.slide * win.osdScale

    OsdSource {
        id: feed
        kind: win.kind
    }

    Rectangle {
        id: box
        visible: true
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        width: osd.implicitWidth + win.pad * 2
        height: osd.implicitHeight + win.pad * 2
        radius: Theme.radiusWindow * win.us
        color: Theme.surface
        opacity: Theme.windowOpacity * win.prog
        border.width: Theme.borderWidth
        border.color: Theme.outline
        antialiasing: true
        scale: win.osdScale
        transformOrigin: Item.Bottom
        transform: Translate { y: -win.prog * win.slide * win.osdScale }

        Osd {
            id: osd
            anchors.fill: parent
            anchors.margins: win.pad
            kind: win.kind
            us: win.us
            value: feed.value
            maxValue: feed.maxValue
            muted: feed.muted
            iconName: feed.iconName
        }
    }

    // This readout is passive and must never consume a pointer press.
    mask: Region {}
}
