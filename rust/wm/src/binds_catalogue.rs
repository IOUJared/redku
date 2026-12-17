// The shipped Redku bind catalogue, generated from the Go wm binds table.
// Order is legend order; do not sort.

use super::CatalogBind;

pub static CATALOGUE: &[CatalogBind] = &[
    CatalogBind {
        id: "window.close",
        category: "Windows",
        label: "Close window",
        hint: "Close the focused window",
        chord: "SUPER + Q",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "window.fullscreen",
        category: "Windows",
        label: "Fullscreen",
        hint: "Toggle fullscreen on the focused window",
        chord: "SUPER + F",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "window.float",
        category: "Windows",
        label: "Float or tile",
        hint: "Float the window, or tile it back",
        chord: "SUPER + A",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "window.pin",
        category: "Windows",
        label: "Pin window",
        hint: "Keep a floating window on every workspace",
        chord: "SUPER + SHIFT + P",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "window.resize",
        category: "Windows",
        label: "Resize mode",
        hint: "Resize from the keyboard: arrows or hjkl, Esc exits",
        chord: "SUPER + R",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "window.presetHeight",
        category: "Windows",
        label: "Step window height",
        hint: "Cycle the window through its preset heights",
        chord: "SUPER + SHIFT + R",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.tabbed",
        category: "Windows",
        label: "Group windows (tabbed)",
        hint: "Stack the column into tabs, one window showing at a time",
        chord: "SUPER + T",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.maximize",
        category: "Windows",
        label: "Maximise",
        hint: "Fill the screen width, keeping gaps and bar",
        chord: "SUPER + D",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.center",
        category: "Windows",
        label: "Centre",
        hint: "Centre the focused window on screen",
        chord: "SUPER + C",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "window.focusPrevious",
        category: "Windows",
        label: "Last window",
        hint: "Switch to the previously focused window",
        chord: "ALT + Tab",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "focus.left",
        category: "Focus",
        label: "Focus left",
        hint: "",
        chord: "SUPER + Left",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "focus.right",
        category: "Focus",
        label: "Focus right",
        hint: "",
        chord: "SUPER + Right",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "focus.up",
        category: "Focus",
        label: "Focus up",
        hint: "",
        chord: "SUPER + Up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "focus.down",
        category: "Focus",
        label: "Focus down",
        hint: "",
        chord: "SUPER + Down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.first",
        category: "Focus",
        label: "First column",
        hint: "Jump to the first column of the workspace",
        chord: "SUPER + Home",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.last",
        category: "Focus",
        label: "Last column",
        hint: "Jump to the last column",
        chord: "SUPER + End",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "move.left",
        category: "Move",
        label: "Move window left",
        hint: "",
        chord: "SUPER + SHIFT + Left",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "move.right",
        category: "Move",
        label: "Move window right",
        hint: "",
        chord: "SUPER + SHIFT + Right",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "move.up",
        category: "Move",
        label: "Move window up",
        hint: "",
        chord: "SUPER + SHIFT + Up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "move.down",
        category: "Move",
        label: "Move window down",
        hint: "",
        chord: "SUPER + SHIFT + Down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.mergeLeft",
        category: "Move",
        label: "Merge left",
        hint: "Pull the window into the column or group on the left, or out of its own",
        chord: "SUPER + bracketleft",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "column.mergeRight",
        category: "Move",
        label: "Merge right",
        hint: "Pull the window into the column or group on the right, or out of its own",
        chord: "SUPER + bracketright",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.narrower",
        category: "Resize",
        label: "Narrower",
        hint: "",
        chord: "SUPER + CTRL + Left",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.wider",
        category: "Resize",
        label: "Wider",
        hint: "",
        chord: "SUPER + CTRL + Right",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.shorter",
        category: "Resize",
        label: "Shorter",
        hint: "",
        chord: "SUPER + CTRL + Up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.taller",
        category: "Resize",
        label: "Taller",
        hint: "",
        chord: "SUPER + CTRL + Down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.resetHeight",
        category: "Resize",
        label: "Reset height",
        hint: "Give the window its automatic height back",
        chord: "SUPER + CTRL + R",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.grow",
        category: "Resize",
        label: "Grow window",
        hint: "Step a scrolling column to its next preset width, or widen the window",
        chord: "SUPER + equal",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "resize.shrink",
        category: "Resize",
        label: "Shrink window",
        hint: "Step a scrolling column to its previous preset width, or narrow the window",
        chord: "SUPER + minus",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.focus",
        category: "Workspaces",
        label: "Workspace 1 to 10",
        hint: "Focus that workspace on this screen",
        chord: "SUPER + {n}",
        kind: "wm",
        family: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.moveWindow",
        category: "Workspaces",
        label: "Send window to workspace",
        hint: "Move the window to that workspace and follow it",
        chord: "SUPER + ALT + {n}",
        kind: "wm",
        family: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.moveWindowSilent",
        category: "Workspaces",
        label: "Send window quietly",
        hint: "Move the window there and stay here",
        chord: "SUPER + SHIFT + {n}",
        kind: "wm",
        family: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.focus.numpad",
        category: "Workspaces",
        label: "Workspace 1 to 10, number pad",
        hint: "Focus that workspace from the number pad",
        chord: "SUPER + KP_{n}",
        kind: "wm",
        family: true,
        numpad: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.moveWindow.numpad",
        category: "Workspaces",
        label: "Send window, number pad",
        hint: "",
        chord: "SUPER + ALT + KP_{n}",
        kind: "wm",
        family: true,
        numpad: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.moveWindowSilent.numpad",
        category: "Workspaces",
        label: "Send window quietly, number pad",
        hint: "",
        chord: "SUPER + SHIFT + KP_{n}",
        kind: "wm",
        family: true,
        numpad: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.prev",
        category: "Workspaces",
        label: "Previous workspace",
        hint: "",
        chord: "SUPER + Prior",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.next",
        category: "Workspaces",
        label: "Next workspace",
        hint: "",
        chord: "SUPER + Next",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.prevWheel",
        category: "Workspaces",
        label: "Previous workspace, wheel",
        hint: "",
        chord: "SUPER + mouse_up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.nextWheel",
        category: "Workspaces",
        label: "Next workspace, wheel",
        hint: "",
        chord: "SUPER + mouse_down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.moveWindowPrev",
        category: "Workspaces",
        label: "Send window to previous",
        hint: "Move the window one workspace up",
        chord: "SUPER + SHIFT + Prior",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.moveWindowNext",
        category: "Workspaces",
        label: "Send window to next",
        hint: "Move the window one workspace down",
        chord: "SUPER + SHIFT + Next",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.reorderUp",
        category: "Workspaces",
        label: "Reorder workspace up",
        hint: "Swap this workspace with the one above it",
        chord: "SUPER + CTRL + Prior",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.reorderDown",
        category: "Workspaces",
        label: "Reorder workspace down",
        hint: "Swap this workspace with the one below it",
        chord: "SUPER + CTRL + Next",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.hideWindow",
        category: "Workspaces",
        label: "Hide window",
        hint: "Tuck the window into the scratchpad; press again on it to bring it back",
        chord: "SUPER + H",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.scratchpad",
        category: "Workspaces",
        label: "Scratchpad",
        hint: "Show or hide the scratchpad",
        chord: "SUPER + ALT + H",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.overview",
        category: "Workspaces",
        label: "Overview",
        hint: "Live previews of every workspace",
        chord: "SUPER + Tab",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "workspace.overviewDesktops",
        category: "Workspaces",
        label: "Overview by desktop",
        hint: "Step through desktops, blocks of ten workspaces, inside the overview",
        chord: "SUPER + ALT + Tab",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.focus.left",
        category: "Displays",
        label: "Focus screen left",
        hint: "",
        chord: "SUPER + ALT + Left",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.focus.right",
        category: "Displays",
        label: "Focus screen right",
        hint: "",
        chord: "SUPER + ALT + Right",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.focus.up",
        category: "Displays",
        label: "Focus screen up",
        hint: "",
        chord: "SUPER + ALT + Up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.focus.down",
        category: "Displays",
        label: "Focus screen down",
        hint: "",
        chord: "SUPER + ALT + Down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWindow.left",
        category: "Displays",
        label: "Send window to screen left",
        hint: "",
        chord: "SUPER + ALT + SHIFT + Left",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWindow.right",
        category: "Displays",
        label: "Send window to screen right",
        hint: "",
        chord: "SUPER + ALT + SHIFT + Right",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWindow.up",
        category: "Displays",
        label: "Send window to screen up",
        hint: "",
        chord: "SUPER + ALT + SHIFT + Up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWindow.down",
        category: "Displays",
        label: "Send window to screen down",
        hint: "",
        chord: "SUPER + ALT + SHIFT + Down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWorkspace.left",
        category: "Displays",
        label: "Send workspace to screen left",
        hint: "Move the whole workspace to the screen on the left",
        chord: "SUPER + CTRL + ALT + Left",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWorkspace.right",
        category: "Displays",
        label: "Send workspace to screen right",
        hint: "Move the whole workspace to the screen on the right",
        chord: "SUPER + CTRL + ALT + Right",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWorkspace.up",
        category: "Displays",
        label: "Send workspace to screen up",
        hint: "Move the whole workspace to the screen above",
        chord: "SUPER + CTRL + ALT + Up",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.moveWorkspace.down",
        category: "Displays",
        label: "Send workspace to screen down",
        hint: "Move the whole workspace to the screen below",
        chord: "SUPER + CTRL + ALT + Down",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "display.cycle",
        category: "Displays",
        label: "Mirror or extend displays",
        hint: "Cycle internal only, external only, both",
        chord: "SUPER + P",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.terminal",
        category: "Apps",
        label: "Terminal",
        hint: "",
        chord: "SUPER + Return",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.files",
        category: "Apps",
        label: "Files",
        hint: "",
        chord: "SUPER + E",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.browser",
        category: "Apps",
        label: "Browser",
        hint: "",
        chord: "SUPER + B",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.editor",
        category: "Apps",
        label: "Editor",
        hint: "",
        chord: "SUPER + N",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.notes",
        category: "Apps",
        label: "Notes",
        hint: "",
        chord: "SUPER + O",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.yazi",
        category: "Apps",
        label: "Yazi",
        hint: "Terminal file manager",
        chord: "SUPER + ALT + E",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "app.ryotunes",
        category: "Apps",
        label: "Ryotunes",
        hint: "Music player; a second press focuses it",
        chord: "SUPER + J",
        kind: "app",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.launcher",
        category: "Shell",
        label: "App launcher",
        hint: "",
        chord: "SUPER + Space",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.cheatsheet",
        category: "Shell",
        label: "Kit",
        hint: "Press again to close",
        chord: "SUPER + K",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.lock",
        category: "Shell",
        label: "Lock the screen",
        hint: "",
        chord: "SUPER + L",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.quicksettings",
        category: "Shell",
        label: "Quick settings",
        hint: "Power, logout, restart, shutdown, wifi",
        chord: "SUPER + Escape",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.wallpaper",
        category: "Shell",
        label: "Wallpaper picker",
        hint: "",
        chord: "SUPER + W",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.clipboard",
        category: "Shell",
        label: "Clipboard",
        hint: "",
        chord: "SUPER + V",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.voice",
        category: "Shell",
        label: "Voice typing",
        hint: "Speech to text; tap again to stop",
        chord: "SUPER + grave",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.settings",
        category: "Shell",
        label: "Redku settings",
        hint: "",
        chord: "SUPER + comma",
        kind: "shell",
        no_disable: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.screenshot",
        category: "Shell",
        label: "Capture",
        hint: "Screenshot and recording",
        chord: "SUPER + SHIFT + S",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.screenshotPrint",
        category: "Shell",
        label: "Screenshot",
        hint: "",
        chord: "Print",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.screenshotMonitor",
        category: "Shell",
        label: "Screenshot, whole screen",
        hint: "",
        chord: "SHIFT + Print",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.colorPicker",
        category: "Shell",
        label: "Pick a colour",
        hint: "",
        chord: "SUPER + SHIFT + C",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.restartAudio",
        category: "Shell",
        label: "Recover audio",
        hint: "When sound stops coming back",
        chord: "SUPER + SHIFT + A",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "shell.inhibitShortcuts",
        category: "Shell",
        label: "Pass shortcuts to the app",
        hint: "The focused app receives every shortcut until pressed again",
        chord: "SUPER + SHIFT + Escape",
        kind: "shell",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.volumeUp",
        category: "Media",
        label: "Volume up",
        hint: "",
        chord: "XF86AudioRaiseVolume",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.volumeDown",
        category: "Media",
        label: "Volume down",
        hint: "",
        chord: "XF86AudioLowerVolume",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.mute",
        category: "Media",
        label: "Mute",
        hint: "",
        chord: "XF86AudioMute",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.micMute",
        category: "Media",
        label: "Mute microphone",
        hint: "",
        chord: "XF86AudioMicMute",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.play",
        category: "Media",
        label: "Play or pause",
        hint: "",
        chord: "XF86AudioPlay",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.pause",
        category: "Media",
        label: "Pause",
        hint: "",
        chord: "XF86AudioPause",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.next",
        category: "Media",
        label: "Next track",
        hint: "",
        chord: "XF86AudioNext",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "media.prev",
        category: "Media",
        label: "Previous track",
        hint: "",
        chord: "XF86AudioPrev",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "hardware.brightnessUp",
        category: "Hardware",
        label: "Brightness up",
        hint: "",
        chord: "XF86MonBrightnessUp",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "hardware.brightnessDown",
        category: "Hardware",
        label: "Brightness down",
        hint: "",
        chord: "XF86MonBrightnessDown",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "hardware.touchpadToggle",
        category: "Hardware",
        label: "Toggle touchpad",
        hint: "",
        chord: "XF86TouchpadToggle",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "hardware.touchpadOn",
        category: "Hardware",
        label: "Touchpad on",
        hint: "",
        chord: "XF86TouchpadOn",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "hardware.touchpadOff",
        category: "Hardware",
        label: "Touchpad off",
        hint: "",
        chord: "XF86TouchpadOff",
        kind: "shell",
        locked: true,
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "mouse.move",
        category: "Mouse",
        label: "Move window with the mouse",
        hint: "",
        chord: "SUPER + mouse:272",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
    CatalogBind {
        id: "mouse.resize",
        category: "Mouse",
        label: "Resize window with the mouse",
        hint: "",
        chord: "SUPER + mouse:273",
        kind: "wm",
        ..CatalogBind::PLAIN
    },
];
