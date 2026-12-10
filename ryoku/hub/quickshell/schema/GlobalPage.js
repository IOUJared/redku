.pragma library

// Global: the cross-cutting preferences that are not tied to one surface --
// regional formats (dates/numbers/currency), the machine location (weather +
// clock), the shell text size, and the blur and dim the desktop takes behind
// open windows. Every key is a plain shell.json value (src "shell"), so the
// daemon persists and the shell retunes live. These were collected here from
// Desktop (weather, the window blur) and from nowhere at all (text size was
// config-only, with no editor), so each key lives in exactly one page -- no
// overlap.
var rows = [
    {
        "tab": "Region & fonts",
        "group": "REGION",
        "key": "formatLocale",
        "label": "Regional formats",
        "desc": "Dates, numbers and month names use this region.",
        "ctl": "pick",
        "src": "shell",
        // the locales Qt knows, spelled the way Qt spells them (ll_TT). Empty
        // follows the system locale, and the two English variants come first
        // because they are what people actually pick.
        "opts": [
            "", "en_US", "en_GB", "ar_SA", "bn_IN", "cs_CZ", "de_DE", "el_GR",
            "es_ES", "fa_IR", "fi_FI", "fr_FR", "he_IL", "hi_IN", "hu_HU",
            "id_ID", "it_IT", "ja_JP", "ko_KR", "ml_IN", "mr_IN", "nb_NO",
            "nl_NL", "pl_PL", "pt_PT", "pt_BR", "ro_RO", "ru_RU", "sv_SE",
            "ta_IN", "te_IN", "th_TH", "tr_TR", "uk_UA", "vi_VN", "zh_CN",
            "zh_TW"
        ]
    }, {
        "tab": "Region & fonts",
        "group": "REGION",
        "key": "general.clock_format_24_h",
        "label": "24-hour time",
        "desc": "Use 24-hour time everywhere in Redku. Turn off for 12-hour time with AM/PM.",
        "ctl": "sw",
        "src": "shell"
    }, {
        "tab": "Region & fonts",
        "group": "LOCATION",
        "key": "weatherLocation",
        "label": "Location",
        "desc": "Search a city; empty reads it from your IP.",
        "ctl": "location",
        "src": "shell"
    }, {
        "tab": "Region & fonts",
        "group": "LOCATION",
        "key": "timezone",
        "label": "Time zone",
        "desc": "The system clock's time zone; applied live.",
        "ctl": "timezone"
    }, {
        "tab": "Region & fonts",
        "group": "LOCATION",
        "key": "weatherUnit",
        "label": "Temperature units",
        "desc": "Auto follows your locale.",
        "ctl": "seg",
        "src": "shell",
        "opts": ["auto", "celsius", "fahrenheit"]
    }, {
        "tab": "Region & fonts",
        "group": "INTERFACE",
        "key": "showJapaneseGloss",
        "label": "Japanese glosses",
        "desc": "Show Redku's Japanese glosses, decorative text and mark across the desktop. Off keeps English and Latin marks; CJK fonts, language support and your content are unaffected.",
        "ctl": "sw",
        "src": "shell"
    }, {
        "tab": "Region & fonts",
        "group": "FONT",
        "key": "fontFamily",
        "label": "System font",
        "desc": "The proportional face used by the shell and apps.",
        "ctl": "pick",
        "src": "shell",
        "opts": []
    }, {
        "tab": "Region & fonts",
        "group": "FONT",
        "key": "terminalFontFamily",
        "label": "Terminal font",
        "desc": "The monospace face used by terminals and code.",
        "ctl": "pick",
        "src": "shell",
        "opts": []
    }, {
        "tab": "Region & fonts",
        "group": "FONT",
        "key": "fontSize",
        "label": "Font size",
        "desc": "Base text size in points for apps and the terminal.",
        "ctl": "step",
        "src": "shell",
        "lo": 8,
        "hi": 24,
        "unit": " pt"
    }, {
        "tab": "Region & fonts",
        "group": "FONT",
        "key": "fontScale",
        "label": "Interface scale",
        "desc": "Scales the shell surfaces and popouts together.",
        "ctl": "slid",
        "src": "shell",
        "lo": 0.8,
        "hi": 1.5,
        "pct": true
    }, {
        "tab": "Appearance",
        "group": "DESKTOP",
        "key": "deckFrostEnabled",
        "label": "Blur and dim behind windows",
        "desc": "With an app open, the desktop around it blurs and darkens. Turn off to keep it clear.",
        "ctl": "sw",
        "src": "shell",
        "keywords": "frost haze darken dark dim blurry background wallpaper apps open"
    }, {
        "tab": "Appearance",
        "group": "DESKTOP",
        "key": "deckFrost",
        "label": "Blur and dim strength",
        "desc": "How strong the blur and darkening get.",
        "ctl": "slid",
        "src": "shell",
        "lo": 0.0,
        "hi": 1.0,
        "unit": "%",
        "pct": true,
        "when": { "deckFrostEnabled": [true] }
    }
];
