pragma Singleton
import QtQuick
import Quickshell

// The one UI string lookup, shared by every Redku surface (Hub, shell, apps,
// the wallpaper picker). Redku ships English only: `tr` returns the string it
// was given, so a label reads exactly as it is written in the code that
// displays it, and wrapping one is free.
//
// `lang`, `rtl` and `dir` stay because a surface roots its layout on them; with
// one language shipped they are constants and nothing mirrors. Brand kana
// (力, 描画, seals) are never wrapped, so they stay put.
Singleton {
    id: i18n

    readonly property string lang: "en"
    readonly property bool rtl: false
    readonly property int dir: Qt.LeftToRight

    function tr(s) {
        return s;
    }
}
