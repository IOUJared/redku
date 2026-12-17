import QtQuick
import shell.services
import Ryoku.Ui.Singletons

Item {
    id: root

    property real us: 1
    property string text: ""
    property string icon: ""

    // The glyphs LockKeys names (OsdFeed.lockIcon), drawn as text like the
    // keyboard readout's mark; an unknown icon shows no glyph rather than one
    // that describes the wrong key.
    readonly property string glyph: {
        switch (icon) {
        case "caps-lock": return "⇪";
        case "num-lock": return "#";
        case "scroll-lock": return "↕";
        case "win-lock": return "⊞";
        case "fn-lock": return "ƒ";
        default: return "";
        }
    }

    implicitWidth: content.implicitWidth
    implicitHeight: content.implicitHeight

    Row {
        id: content

        anchors.centerIn: parent
        spacing: 8 * root.us

        Text {
            visible: root.glyph !== ""
            text: root.glyph + " "
            color: Theme.onSurface

            font.pixelSize: 20 * root.us
            font.family: Theme.mono

            anchors.verticalCenter: parent.verticalCenter
        }

        Text {
            text: root.text
            color: Theme.onSurface

            font.family: Theme.mono
            font.pixelSize: Theme.fontMd * root.us

            verticalAlignment: Text.AlignVCenter
            anchors.verticalCenter: parent.verticalCenter
        }
    }
}
