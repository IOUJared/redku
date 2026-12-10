// The system-action catalog: each entry is a command the launcher can fire,
// wired to a real Redku helper (redku-shell, redku-cmd-*). Data only,
// so the set is validated in a node test and the provider stays a thin mapper.
// `exec` is an argv array run with execDetached. Categories group the action-mode
// tabs (System / Appearance / Tools / Media / Settings). An optional `caps` names
// a window-manager capability the action needs; the provider hides the entry on a
// compositor that lacks it (a tool that is not even installed there).

var CATALOG = [
    { id: "lock-screen",      name: "Lock Screen",        category: "System",     icon: "lock",        exec: ["redku-shell", "lock"] },
    { id: "open-clipboard",   name: "Clipboard History",  category: "System",     icon: "clipboard",   exec: ["redku-shell", "clipboard"] },
    { id: "open-sysinfo",     name: "System Info",        category: "System",     icon: "info",        exec: ["redku-shell", "quicksettings"] },
    { id: "open-toolkit",     name: "Control Deck",       category: "System",     icon: "grid",        exec: ["redku-shell", "quicksettings"] },
    { id: "toggle-caffeine",  name: "Keep Awake",         category: "System",     icon: "coffee",      exec: ["redku-cmd-caffeine"] },
    { id: "toggle-game-mode", name: "Game Mode",          category: "System",     icon: "gamepad",     exec: ["redku-cmd-game-mode"], caps: "liveConfigEval" },
    { id: "mirror-displays",  name: "Mirror Displays",    category: "System",     icon: "monitor",     exec: ["redku-monitor", "toggle"], caps: "outputMirror" },

    { id: "pick-wallpaper",   name: "Wallpaper Picker",   category: "Appearance", icon: "image-multi", exec: ["redku-shell", "wallpaper"] },
    { id: "toggle-nightlight",name: "Night Light",        category: "Appearance", icon: "moon",        exec: ["redku-cmd-nightlight"], caps: "nightLight" },

    { id: "screenshot",       name: "Screenshot",         category: "Tools",      icon: "camera",      exec: ["redku-cmd-ryoshot"] },
    { id: "screen-record",    name: "Screen Record",      category: "Tools",      icon: "video",       exec: ["redku-shell", "record"] },
    { id: "color-picker",     name: "Color Picker",       category: "Tools",      icon: "eyedropper",  exec: ["redku-cmd-color-picker"] },
    { id: "ocr",              name: "OCR Text Grab",      category: "Tools",      icon: "text-scan",   exec: ["redku-cmd-ocr"] },
    { id: "qr-scan",          name: "Scan QR Code",       category: "Tools",      icon: "qr",          exec: ["redku-cmd-qr-scan"] },
    { id: "google-lens",      name: "Google Lens",        category: "Tools",      icon: "image-search",exec: ["redku-cmd-google-lens"] },

    { id: "media-play-pause", name: "Play / Pause",       category: "Media",      icon: "play",        exec: ["playerctl", "play-pause"] },
    { id: "media-next",       name: "Next Track",         category: "Media",      icon: "skip-next",   exec: ["playerctl", "next"] },
    { id: "media-previous",   name: "Previous Track",     category: "Media",      icon: "skip-prev",   exec: ["playerctl", "previous"] },
    { id: "recognize-music",  name: "Recognize Music",    category: "Media",      icon: "music",       exec: ["redku-cmd-songrec"] },

    { id: "open-settings",    name: "Redku Settings",     category: "Settings",   icon: "settings",    exec: ["sh", "-c", "flock -n -o /tmp/redku-hub.lock qs -c hub"] },
    { id: "keybind-legend",   name: "Keybind Reference",  category: "Settings",   icon: "keyboard",    exec: ["sh", "-c", "flock -n -o /tmp/redku-keys.lock qs -c keys"] },
    { id: "reload-shell",     name: "Reload Shell",       category: "Settings",   icon: "refresh",     exec: ["redku-shell", "reload"] }
];

var CATEGORIES = ["All", "System", "Appearance", "Tools", "Media", "Settings"];

// Validate the catalog: unique ids, required fields, a known category, and a
// non-empty exec argv. Returns an array of problem strings (empty = valid).
function validate(catalog) {
    var problems = [];
    var seen = {};
    var cats = {};
    for (var i = 1; i < CATEGORIES.length; i++) cats[CATEGORIES[i]] = true;
    for (var j = 0; j < catalog.length; j++) {
        var a = catalog[j];
        if (!a.id) { problems.push("entry " + j + " missing id"); continue; }
        if (seen[a.id]) problems.push("duplicate id: " + a.id);
        seen[a.id] = true;
        if (!a.name) problems.push(a.id + " missing name");
        if (!cats[a.category]) problems.push(a.id + " has unknown category: " + a.category);
        if (!Array.isArray(a.exec) || a.exec.length === 0) problems.push(a.id + " has empty exec");
    }
    return problems;
}

if (typeof module !== "undefined" && module.exports) {
    module.exports = { CATALOG, CATEGORIES, validate };
}
