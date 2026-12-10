import QtQuick
import Ryoku.Ui
import Ryoku.Ui.Singletons
import "Singletons"

Item {
    id: root

    signal runCommand(var argv)

    Column {
        id: page
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        spacing: Tokens.s5

        PageTitle {
            id: heading
            width: parent.width
            title: I18n.tr("Make it yours")
            description: I18n.tr("Wallpaper colours retune the whole desktop.")
        }

        Row {
            id: cards
            width: parent.width
            height: Math.min(390, Math.max(320,
                root.height - heading.implicitHeight - page.spacing))
            spacing: Tokens.s4

            Rectangle {
                width: parent.width
                height: parent.height
                radius: Tokens.radius
                color: Tokens.paperLift
                border.width: Tokens.border
                border.color: Tokens.line

                Ticks { anchors.margins: Tokens.s3 }

                Column {
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.verticalCenter: parent.verticalCenter
                    anchors.leftMargin: Tokens.s5
                    anchors.rightMargin: Tokens.s5
                    spacing: Tokens.s4

                    Text {
                        width: parent.width
                        text: I18n.tr("Wallpaper")
                        color: Tokens.ink
                        font.family: Tokens.display
                        font.pixelSize: Tokens.fValue
                        font.weight: Font.DemiBold
                        wrapMode: Text.WordWrap
                    }

                    Text {
                        width: parent.width
                        text: I18n.tr("Choose a picture. Redku follows its colours automatically.")
                        color: Tokens.inkDim
                        font.family: Tokens.ui
                        font.pixelSize: Tokens.fSmall
                        wrapMode: Text.WordWrap
                        lineHeight: 1.25
                    }

                    Keycap {
                        id: wallpaperKey
                        text: I18n.tr("Super + W")
                        us: 0.72
                        width: implicitWidth
                        height: implicitHeight
                        layer.enabled: false
                        dark: !Tokens.light
                        motionEnabled: !Motion.reduce
                    }

                    Btn {
                        text: I18n.tr("Choose wallpaper")
                        primary: true
                        onAct: {
                            wallpaperKey.pulse++
                            root.runCommand(["redku-shell", "wallpaper"])
                        }
                    }
                }
            }
        }
    }
}
