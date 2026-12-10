local K = require("modules.rebind")

hl.bind(K("Print"), hl.dsp.exec_cmd("redku-cmd-ryoshot"))
hl.bind(K("SHIFT + Print"), hl.dsp.exec_cmd("env RYOSHOT_MODE=monitor redku-cmd-ryoshot"))
