pragma Singleton
import QtQuick

// The one bar design Redku ships: the QS Bar folder at
// modules/bar/barstyles/qsbar. Every other built-in design and the RyoStore
// style index were removed with the trim, so this singleton only resolves that
// one scene; an old config that still names another id renders the shipped bar
// instead of nothing.
Singleton {
    id: root

    readonly property string shipped: "qsbar"
    readonly property var builtins: ({
        "qsbar": "barstyles/qsbar/Scene.qml"
    })
    // The shipped scene is a builtin: a load error is retried by Frame, and
    // only after the retries are spent does Frame record it here so the painted
    // fallback rail can draw. A new pick clears it.
    property string brokenStyle: ""
    // The Store-owned Gokko canvas was removed with the store; these stay so
    // Frame and the overlay hosts keep one shape.
    readonly property var gokkoWidgets: null
    readonly property bool gokkoReady: false

    function isBuiltin(id) {
        return !!id && root.builtins[id] !== undefined;
    }
    // A frame-family style owns the whole desktop from one host screen and must
    // load even where the user hid the bar. The shipped bar does not.
    function isFrameFamily(id) {
        return false;
    }
    function sceneUrl(id) {
        return root.builtins[root.shipped];
    }
    function fail(id) {
        if (root.isBuiltin(id))
            root.brokenStyle = id;
    }
    function markBroken(id) {
        if (root.isBuiltin(id))
            root.brokenStyle = id;
    }
}
