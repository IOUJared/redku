pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import Ryoku.Ui
import Ryoku.Ui.Singletons

// Bar Studio (DESKTOP). Redku ships one bar design, the QS Bar folder at
// modules/bar/barstyles/qsbar, and the shell draws it on every monitor. The bar
// arranges its own layout, widgets and form in QS Bar Settings (the bar logo
// opens it, or the OPEN QS BAR SETTINGS card here); this page names the design
// Redku draws and keeps a read-only summary of its lanes.
Item {
    id: page
    property var hub

    // ── QS Bar layout summary ─────────────────────────────────────────────────
    // The QS Bar's layout, widgets and form are arranged in QS Bar Settings
    // (the bar logo opens it, or `redku-shell bar settings`). This page keeps
    // only a read-only summary of the order, watched off shell.json so it tracks a
    // move made from the panel or the CLI without a Hub reload.
    property var qsbarLayout: ({})
    readonly property string qsbarLayoutSummary: {
        const layout = page.qsbarLayout || ({});
        const lane = a => Array.isArray(a) ? a.join(" \u00b7 ") : "";
        const lanes = [lane(layout.left), lane(layout.center), lane(layout.right)].filter(s => s.length > 0);
        return lanes.join("  |  ");
    }
    FileView {
        id: shellJsonFile
        path: (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config")) + "/redku/shell.json"
        watchChanges: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: {
            try {
                const cfg = JSON.parse(shellJsonFile.text() || "{}");
                page.qsbarLayout = (cfg.qsbar && cfg.qsbar.layout) ? cfg.qsbar.layout : ({});
            } catch (e) {
                page.qsbarLayout = ({});
            }
        }
    }
    function openQsBarSettings() {
        Quickshell.execDetached(["redku-shell", "bar", "settings"]);
    }

    // ── head: the eyebrow band, the title, the blurb ─────────────────────────
    Column {
        id: head
        anchors.top: parent.top
        // the head sits on the body's grid: full body width from the left, so
        // the title starts over the first card column instead of floating centred
        x: 0
        width: page.width - 14
        // the register row sits off the title: a rule over a 32px
        // title needs more than the gap between two lines of body text
        spacing: Tokens.s3

        Item {
            width: parent.width
            height: 14
            Row {
                // the register row holds a fixed box, so the rule and the seal keep
                // their distance from the title on every page
                height: Tokens.s5
                id: ebrow
                spacing: Tokens.s2
                anchors.verticalCenter: parent.verticalCenter
                Rectangle { width: 16; height: 1; color: Tokens.ink; anchors.verticalCenter: parent.verticalCenter }
                Text {
                    text: UiPreferences.brandMark("力"); color: Tokens.ink; font.family: Tokens.jp
                    font.pixelSize: 11; anchors.verticalCenter: parent.verticalCenter
                }
                Text {
                    text: I18n.tr("DESKTOP"); color: Tokens.inkMuted; font.family: Tokens.ui
                    font.pixelSize: 9; font.weight: Font.Medium; font.letterSpacing: Tokens.trackMark
                    anchors.verticalCenter: parent.verticalCenter
                }
            }
            Rectangle {
                anchors { left: ebrow.right; right: crossMark.left; verticalCenter: parent.verticalCenter }
                anchors.leftMargin: Tokens.s3; anchors.rightMargin: Tokens.s3
                height: 1; color: Tokens.lineSoft
            }
            Text {
                id: crossMark
                anchors { right: slashMark.left; rightMargin: Tokens.s2; verticalCenter: parent.verticalCenter }
                text: "+"; color: Tokens.inkFaint
                font.family: Tokens.mono; font.pixelSize: 10
            }
            Text {
                id: slashMark
                anchors { right: parent.right; verticalCenter: parent.verticalCenter }
                text: "///"; color: Tokens.inkFaint
                font.family: Tokens.mono; font.pixelSize: 10
            }
        }
        Text {
            text: I18n.tr("Bar Studio")
            color: Tokens.ink
            font.family: Tokens.display
            font.pixelSize: Tokens.fTitle
        }
        Text {
            width: parent.width
            text: I18n.tr("The bar the desktop draws, and where it is arranged.")
            color: Tokens.inkMuted
            font.family: Tokens.ui
            font.pixelSize: Tokens.fBody
            wrapMode: Text.WordWrap
        }
    }

    // ── the sheet: BAR STYLE and QS BAR in one scroll ────────────────────────
    Flickable {
        id: flick
        anchors { left: parent.left; right: parent.right; top: head.bottom; bottom: parent.bottom; topMargin: Tokens.s5 }
        contentWidth: width
        contentHeight: Math.max(col.height, flick.height)
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollRail { policy: ScrollBar.AsNeeded }
        WheelScroll { }

        CardColumns {

        id: col
            // a body of cards fills the measure and splits into balanced columns
            width: flick.width - 14
            spacing: Tokens.s5
            fillTo: flick.height

            // ── BAR STYLE: the one design Redku ships ────────────────────────
            SettingCard {
                id: styleSect
                width: col.colWidth
                title: I18n.tr("BAR STYLE")

                SettingRow {
                    anchors.left: parent.left
                    anchors.right: parent.right
                    label: I18n.tr("QS Bar")
                    desc: I18n.tr("The bar Redku ships. An old config that names another style renders this one.")
                    source: "shell.json"
                    value: I18n.tr("SHIPPED")
                }
            }

            // ── QS BAR: its layout, widgets and form live in QS Bar Settings
            SettingCard {
                id: qsbarSect
                width: col.colWidth
                title: I18n.tr("QS BAR")
                kana: "帯"

                Item {
                    width: parent.width
                    height: qsbarBody.height + Tokens.s3 + Tokens.s4
                    Column {
                        id: qsbarBody
                        anchors { left: parent.left; right: parent.right; top: parent.top }
                        anchors.leftMargin: Tokens.s4; anchors.rightMargin: Tokens.s4; anchors.topMargin: Tokens.s3
                        spacing: Tokens.s3
                        Text {
                            width: parent.width
                            text: I18n.tr("The QS Bar arranges its own layout, widgets and form in QS Bar Settings. The bar logo opens it, or the button below.")
                            color: Tokens.inkMuted
                            font.family: Tokens.ui
                            font.pixelSize: Tokens.fBody
                            wrapMode: Text.WordWrap
                        }
                        Text {
                            width: parent.width
                            visible: page.qsbarLayoutSummary.length > 0
                            text: page.qsbarLayoutSummary
                            color: Tokens.inkDim
                            font.family: Tokens.mono
                            font.pixelSize: Tokens.fSmall
                            wrapMode: Text.WordWrap
                        }
                        Btn {
                            text: I18n.tr("OPEN QS BAR SETTINGS")
                            onAct: page.openQsBarSettings()
                        }
                    }
                }
            }
        }
    }

}
