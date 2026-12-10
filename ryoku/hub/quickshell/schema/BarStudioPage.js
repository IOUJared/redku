.pragma library

// Bar Studio renders its own cards from BarStudioPage.qml, so this schema exists
// only to feed the Hub's global search (Hub.qml searchIndex). The page carries
// the shipped bar style and the QS Bar settings handoff, whose layout, widgets
// and form are arranged in QS Bar Settings; no searchable rows are left.
var rows = [];
