pragma ComponentBehavior: Bound

import QtQuick
import Quickshell
import Quickshell.Wayland
import shell.services
import Ryoku.Ui.Singletons

// The lock-key readout (Caps, Num, Scroll, Win, Fn) is a passive top-centre
// overlay on every output, like the keyboard layout readout beside it. The
// shipped panel fades and slides without taking focus, and eased progress
// keeps the window mapped until that exit has finished.
PanelWindow {
    id: win

    required property var modelData

    // These scale terms preserve the shipped panel's compact size while
    // following each output's UI scale.
    readonly property real osdScale: 0.9
    readonly property real us: Tokens.uiScaleFor(modelData ? modelData.name : "")
    readonly property real pad: 20 * win.us
    readonly property real slide: 14 * win.us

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
    WlrLayershell.namespace: "redku-lock-osd"

    anchors.top: true
    margins.top: 24 * win.us

    implicitWidth: 0
    implicitHeight: box.height + win.slide

    OsdSource {
        id: feed
        kind: "lock"
    }

    Rectangle {
        id: box
        visible: true
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        width: content.implicitWidth + win.pad * 2
        height: content.implicitHeight + win.pad - 4
        radius: Theme.radiusWindow
        color: Theme.surface
        border.width: Theme.borderWidth
        border.color: Theme.outline
        opacity: Theme.windowOpacity * win.prog
        antialiasing: true
        transformOrigin: Item.Bottom
        transform: [
            Translate {
                y: -win.prog * win.slide
            },
            Scale {
                origin.x: box.width / 2
                origin.y: box.height
                xScale: win.osdScale
                yScale: win.osdScale
            }
        ]

        LockOsd {
            id: content
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.leftMargin: win.pad
            anchors.rightMargin: win.pad
            us: win.us
            text: feed.label
            icon: feed.iconName
        }
    }

    // The lock readout must not intercept desktop input.
    mask: Region {}
}
