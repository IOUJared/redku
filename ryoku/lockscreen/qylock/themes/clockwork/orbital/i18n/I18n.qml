pragma Singleton
import QtQuick

// Quickshell-free I18n for the SDDM greeter (issue #162). The shell's
// Ryoku.Ui.Singletons.I18n imports Quickshell, a plugin the plain
// sddm-greeter-qt6 process cannot load, so importing that module on the login
// screen logged "quickshell-coreplugin not found" on every boot. The greeter
// only needs tr(), so it carries the same English passthrough here without the
// import. The in-session Quickshell lock loads this same theme and uses this
// reader too, so both sides agree.
QtObject {
    id: i18n

    readonly property string lang: "en"
    readonly property bool rtl: false
    readonly property int dir: Qt.LeftToRight

    function tr(s) {
        return s;
    }
}
