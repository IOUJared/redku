local mod = "SUPER"

local K = require("modules.rebind")

local function close_active()
    hl.dispatch(hl.dsp.window.close())
end

-- Windows
hl.bind(K(mod .. " + Q"),         close_active)                                    -- close active window
hl.bind(K(mod .. " + F"),         hl.dsp.window.fullscreen())                      -- fullscreen
hl.bind(K(mod .. " + SHIFT + P"), hl.dsp.window.pin())                             -- pin a floating window
hl.bind(K(mod .. " + A"),         function() hl.dispatch(hl.dsp.window.float({ action = "toggle" })); hl.dispatch(hl.dsp.window.resize({ x = 1000, y = 660, exact = true })); hl.dispatch(hl.dsp.window.center()) end) -- float at 1000x660, centred (press again to tile back)
hl.bind(K(mod .. " + R"),         function() hl.dispatch(hl.dsp.submap("resize")); hl.dispatch(hl.dsp.exec_cmd("hyprctl notify -1 2200 0 'Resize mode: arrows or hjkl resize, Esc exits'")) end) -- resize mode (arrows/hjkl resize, Esc exits)
hl.bind(K(mod .. " + T"),         hl.dsp.group.toggle())                            -- Group windows (tabbed)
hl.bind(K(mod .. " + D"),         hl.dsp.window.fullscreen({ mode = "maximized" })) -- Maximise
hl.bind(K(mod .. " + C"),         hl.dsp.window.center())                           -- Centre
hl.bind(K("ALT + Tab"),           hl.dsp.focus({ last = true }))                    -- Last window
hl.bind(K(mod .. " + P"),         hl.dsp.exec_cmd("redku-monitor toggle"))         -- mirror or extend displays (monitor layout)

-- Directional focus keeps working while a window is maximized or fullscreen.
-- With the default (off) the compositor refuses every direction focus from an
-- FS window: the scrolling layout paints it over the whole workspace, so the
-- neighbour on the tape is unreachable until the state clears. On, a direction
-- move focuses the neighbour and leaves the maximized window maximized.
hl.config({ binds = { movefocus_cycles_fullscreen = true } })

-- A fullscreen cycle cannot cross outputs, so take an adjacent screen first.
local function focus_direction(dir)
    local win = hl.get_active_window()
    local mon = win and win.fullscreen ~= 0 and hl.get_active_monitor() or nil
    if mon then
        local position = type(mon.position) == "table" and mon.position or {}
        local size = type(mon.size) == "table" and mon.size or {}
        local mon_x = mon.x or position.x
        local mon_y = mon.y or position.y
        local mon_width = mon.width or size.width or size.x
        local mon_height = mon.height or size.height or size.y
        if mon_x and mon_y and mon_width and mon_height then
            local x = mon_x + mon_width / 2
            local y = mon_y + mon_height / 2
            if dir == "left" then x = mon_x - 1
            elseif dir == "right" then x = mon_x + mon_width + 1
            elseif dir == "up" then y = mon_y - 1
            else y = mon_y + mon_height + 1 end
            local next_mon = hl.get_monitor_at(x, y)
            if next_mon and next_mon.id ~= mon.id then
                hl.dispatch(hl.dsp.focus({ monitor = dir:sub(1, 1) }))
                return
            end
        end
    end
    hl.dispatch(hl.dsp.focus({ direction = dir }))
end

-- Focus and move windows
hl.bind(K(mod .. " + Left"),          function() focus_direction("left") end)       -- focus left
hl.bind(K(mod .. " + Right"),         function() focus_direction("right") end)      -- focus right
hl.bind(K(mod .. " + Up"),            function() focus_direction("up") end)         -- focus up
hl.bind(K(mod .. " + Down"),          function() focus_direction("down") end)       -- focus down
hl.bind(K(mod .. " + SHIFT + Left"),  hl.dsp.window.move({ direction = "left" }))  -- move window left
hl.bind(K(mod .. " + SHIFT + Right"), hl.dsp.window.move({ direction = "right" })) -- move window right
hl.bind(K(mod .. " + SHIFT + Up"),    hl.dsp.window.move({ direction = "up" }))    -- move window up
hl.bind(K(mod .. " + SHIFT + Down"),  hl.dsp.window.move({ direction = "down" }))  -- move window down
hl.bind(K(mod .. " + CTRL + Left"),   hl.dsp.window.resize({ x = -40, y = 0,   relative = true }), { repeating = true }) -- resize window narrower
hl.bind(K(mod .. " + CTRL + Right"),  hl.dsp.window.resize({ x = 40,  y = 0,   relative = true }), { repeating = true }) -- resize window wider
hl.bind(K(mod .. " + CTRL + Up"),     hl.dsp.window.resize({ x = 0,   y = -40, relative = true }), { repeating = true }) -- resize window shorter
hl.bind(K(mod .. " + CTRL + Down"),   hl.dsp.window.resize({ x = 0,   y = 40,  relative = true }), { repeating = true }) -- resize window taller

-- only scrolling has preset column widths; elsewhere a tile right of centre grows leftwards
local function step_width(sign)
    local win = hl.get_active_window()
    local ws = win and win.workspace
    if win and not win.floating and ws and ws.tiled_layout == "scrolling" then
        hl.dispatch(hl.dsp.layout("colresize " .. sign .. "conf"))
        return
    end
    local dx = sign == "+" and 40 or -40
    local mon = win and not win.floating and win.monitor
    if mon and mon.width and type(win.at) == "table" and type(win.size) == "table" then
        local position = type(mon.position) == "table" and mon.position or {}
        local mon_x = mon.x or position.x or 0
        local mon_w = mon.width / (mon.scale or 1)
        if win.at.x + win.size.x / 2 > mon_x + mon_w / 2 then dx = -dx end
    end
    hl.dispatch(hl.dsp.window.resize({ x = dx, y = 0, relative = true }))
end
hl.bind(K(mod .. " + equal"),        function() step_width("+") end, { repeating = true }) -- Grow window
hl.bind(K(mod .. " + minus"),        function() step_width("-") end, { repeating = true }) -- Shrink window
hl.bind(K(mod .. " + bracketleft"),  hl.dsp.window.move({ direction = "left",  group_aware = true }))  -- Merge left
hl.bind(K(mod .. " + bracketright"), hl.dsp.window.move({ direction = "right", group_aware = true }))  -- Merge right

-- Displays (multi-monitor). The l/r/u/d selector picks the monitor in that
-- direction from the focused one.
hl.bind(K(mod .. " + ALT + Left"),          hl.dsp.focus({ monitor = "l" }))          -- Focus screen left
hl.bind(K(mod .. " + ALT + Right"),         hl.dsp.focus({ monitor = "r" }))          -- Focus screen right
hl.bind(K(mod .. " + ALT + Up"),            hl.dsp.focus({ monitor = "u" }))          -- Focus screen up
hl.bind(K(mod .. " + ALT + Down"),          hl.dsp.focus({ monitor = "d" }))          -- Focus screen down
hl.bind(K(mod .. " + ALT + SHIFT + Left"),  hl.dsp.window.move({ monitor = "l" }))    -- Send window to screen left
hl.bind(K(mod .. " + ALT + SHIFT + Right"), hl.dsp.window.move({ monitor = "r" }))    -- Send window to screen right
hl.bind(K(mod .. " + ALT + SHIFT + Up"),    hl.dsp.window.move({ monitor = "u" }))    -- Send window to screen up
hl.bind(K(mod .. " + ALT + SHIFT + Down"),  hl.dsp.window.move({ monitor = "d" }))    -- Send window to screen down
hl.bind(K(mod .. " + CTRL + ALT + Left"),   hl.dsp.workspace.move({ monitor = "l" })) -- Send workspace to screen left
hl.bind(K(mod .. " + CTRL + ALT + Right"),  hl.dsp.workspace.move({ monitor = "r" })) -- Send workspace to screen right
hl.bind(K(mod .. " + CTRL + ALT + Up"),     hl.dsp.workspace.move({ monitor = "u" })) -- Send workspace to screen up
hl.bind(K(mod .. " + CTRL + ALT + Down"),   hl.dsp.workspace.move({ monitor = "d" })) -- Send workspace to screen down

-- Apps
hl.bind(K(mod .. " + Return"),    hl.dsp.exec_cmd("redku-app terminal"))           -- terminal
hl.bind(K(mod .. " + E"),         hl.dsp.exec_cmd("redku-app files"))              -- file manager
hl.bind(K(mod .. " + B"),         hl.dsp.exec_cmd("redku-app browser"))            -- browser
hl.bind(K(mod .. " + N"),         hl.dsp.exec_cmd("redku-app editor"))             -- editor
hl.bind(K(mod .. " + O"),         hl.dsp.exec_cmd("redku-app notes"))              -- notes
hl.bind(K(mod .. " + ALT + E"),   hl.dsp.exec_cmd("kitty -e yazi"))               -- yazi file manager
hl.bind(K(mod .. " + J"),         hl.dsp.exec_cmd("ryotunes"))                     -- open Ryotunes (single-instance: a second press focuses it)

-- Shell surfaces and tools. These exec the Rust daemon client instead of
-- hl.dsp.global("redku:*"): a global shortcut only reaches a client after
-- Quickshell has loaded and registered its GlobalShortcut objects, so a
-- press in the first second after login was dropped by the compositor. The
-- daemon client retries the socket while the user service is starting and
-- the daemon topics hold a press until shell-ui attaches.
hl.bind(K(mod .. " + Space"),     hl.dsp.exec_cmd("redku-shell launcher"))          -- open the app launcher
hl.bind(K(mod .. " + K"),         hl.dsp.exec_cmd("redku-shell cheatsheet"))          -- Kit, or the bar style's own cheatsheet
hl.bind(K(mod .. " + L"),         hl.dsp.exec_cmd("redku-shell lock"))             -- lock the screen
hl.bind(K(mod .. " + Escape"),    hl.dsp.exec_cmd("redku-shell power"), { dont_inhibit = true }) -- power menu: lock, logout, restart, shutdown (falls back to the Hub when shell-ui is off)
hl.bind(K(mod .. " + W"),         hl.dsp.exec_cmd("redku-shell wallpaper"))     -- wallpaper picker: the bar's image picker; hyprpaper paints the still
hl.bind(K(mod .. " + V"),         hl.dsp.exec_cmd("redku-shell clipboard")) -- clipboard
hl.bind(K(mod .. " + Tab"),       hl.dsp.exec_cmd("redku-shell overview")) -- workspace overview (expo: live previews, drag windows between workspaces, cycle)
hl.bind(K(mod .. " + ALT + Tab"), hl.dsp.exec_cmd("redku-shell overview")) -- workspace overview, stepping desktops (Alt+Tab again inside cycles desktops)
hl.bind(K(mod .. " + grave"),     hl.dsp.exec_cmd("redku-shell voice"))             -- voice typing: speech-to-text with a mic wave (tap again to stop)
hl.bind(K(mod .. " + comma"),     hl.dsp.exec_cmd("redku-shell hub open"))      -- settings: always the Hub, whatever the shell state
hl.bind(K(mod .. " + SHIFT + S"), hl.dsp.exec_cmd("redku-cmd-ryoshot")) -- screenshot: capture, annotate and beautify
hl.bind(K(mod .. " + SHIFT + C"), hl.dsp.exec_cmd("hyprpicker -a"))                 -- pick a color

-- Move/resize with the mouse
hl.bind(K(mod .. " + mouse:272"), hl.dsp.window.drag(),   { mouse = true })
hl.bind(K(mod .. " + mouse:273"), hl.dsp.window.resize(), { mouse = true })

-- Workspaces. Super+N focuses the Nth workspace OF THE CURRENT DESKTOP (a
-- desktop is a block of 10 workspace ids; see the overview and the neutral
-- redku-workspace command). On desktop 2, Super+3 -> ws13, never ws3, so each
-- desktop keeps its own 1..10 and windows never jump desktops. The command
-- also pulls the target to the monitor under the cursor, so the keys drive
-- whichever screen the mouse is on. Super+Alt+N sends the active window to that
-- slot, staying on this desktop. The package installs redku-workspace as the
-- provider's workspace verb (same binary, one process, direct socket dispatch),
-- so this file names no compositor.
local ws_helper = "redku-workspace"

hl.bind(K(mod .. " + H"),          hl.dsp.exec_cmd(ws_helper .. " hide"))          -- hide the focused window in the scratchpad (press again on it to bring it back)
-- Through the helper, not toggle_special directly: hiding the scratchpad has to
-- hand keyboard focus back to a visible window, or the next bar panel to close
-- refocuses the hidden one and pops the scratchpad open with it.
hl.bind(K(mod .. " + ALT + H"),    hl.dsp.exec_cmd(ws_helper .. " scratch"))       -- show or hide the scratchpad (special workspace)
hl.bind(K(mod .. " + mouse_up"),   hl.dsp.focus({ workspace = "r-1" }))            -- previous workspace
hl.bind(K(mod .. " + mouse_down"), hl.dsp.focus({ workspace = "r+1" }))            -- next workspace
hl.bind(K(mod .. " + Prior"),         hl.dsp.focus({ workspace = "r-1" }))            -- Previous workspace
hl.bind(K(mod .. " + Next"),          hl.dsp.focus({ workspace = "r+1" }))            -- Next workspace
hl.bind(K(mod .. " + SHIFT + Prior"), hl.dsp.window.move({ workspace = "r-1" }))      -- Send window to previous
hl.bind(K(mod .. " + SHIFT + Next"),  hl.dsp.window.move({ workspace = "r+1" }))      -- Send window to next
-- The number pad drives the same per-desktop workspaces. Each digit is bound
-- twice: on KP_<n> (the keysym with NumLock on) and on the navigation keysym
-- the same key sends with NumLock off, so the shortcut fires either way.
local kp_off = { "KP_End", "KP_Down", "KP_Next", "KP_Left", "KP_Begin", "KP_Right", "KP_Home", "KP_Up", "KP_Prior", "KP_Insert" }
for i = 1, 10 do
    local key = i % 10 -- 10 maps to the 0 key
    hl.bind(K(mod .. " + " .. key),             hl.dsp.exec_cmd(ws_helper .. " focus " .. i))       -- focus workspace 1-10 on this desktop
    hl.bind(K(mod .. " + ALT + " .. key),       hl.dsp.exec_cmd(ws_helper .. " move " .. i))        -- move window to workspace 1-10 on this desktop
    hl.bind(K(mod .. " + SHIFT + " .. key),     hl.dsp.exec_cmd(ws_helper .. " movesilent " .. i))  -- move window silently to workspace 1-10 on this desktop
    hl.bind(K(mod .. " + KP_" .. key),          hl.dsp.exec_cmd(ws_helper .. " focus " .. i))       -- focus workspace 1-10, number pad
    hl.bind(K(mod .. " + ALT + KP_" .. key),    hl.dsp.exec_cmd(ws_helper .. " move " .. i))        -- move window to workspace 1-10, number pad
    hl.bind(K(mod .. " + SHIFT + KP_" .. key),  hl.dsp.exec_cmd(ws_helper .. " movesilent " .. i))  -- move window quietly to workspace 1-10, number pad
    hl.bind(K(mod .. " + " .. kp_off[i]),         hl.dsp.exec_cmd(ws_helper .. " focus " .. i))       -- focus workspace 1-10, number pad NumLock off
    hl.bind(K(mod .. " + ALT + " .. kp_off[i]),   hl.dsp.exec_cmd(ws_helper .. " move " .. i))        -- move window to workspace 1-10, number pad NumLock off
    hl.bind(K(mod .. " + SHIFT + " .. kp_off[i]), hl.dsp.exec_cmd(ws_helper .. " movesilent " .. i))  -- move window quietly to workspace 1-10, number pad NumLock off
end

-- Media and volume keys. The daemon owns the grid (audio.volumeStep,
-- snap, BOOST cap from audio.boost/qsbar.audioBoost in shell.json):
-- off = safe 100% cap, on = 150%. redku-volume stays for direct callers.
hl.bind(K("XF86AudioRaiseVolume"), hl.dsp.exec_cmd("redku-shell audio up"),   { locked = true, repeating = true }) -- raise the volume
hl.bind(K("XF86AudioLowerVolume"), hl.dsp.exec_cmd("redku-shell audio down"), { locked = true, repeating = true }) -- lower the volume
hl.bind(K("XF86AudioMute"),        hl.dsp.exec_cmd("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle"),     { locked = true })
hl.bind(K("XF86AudioMicMute"),     hl.dsp.exec_cmd("wpctl set-mute @DEFAULT_AUDIO_SOURCE@ toggle"),   { locked = true })
-- headphones send both keys for one tap (redku-media drops the echo) and pause when taken off
hl.bind(K("XF86AudioPlay"),        hl.dsp.exec_cmd("redku-media play-pause"),                         { locked = true })
hl.bind(K("XF86AudioPause"),       hl.dsp.exec_cmd("redku-media pause"),                              { locked = true })
hl.bind(K("XF86AudioNext"),        hl.dsp.exec_cmd("playerctl next"),                                 { locked = true })
hl.bind(K("XF86AudioPrev"),        hl.dsp.exec_cmd("playerctl previous"),                             { locked = true })
hl.bind(K(mod .. " + SHIFT + A"), hl.dsp.exec_cmd("redku-restart-audio")) -- recover audio when sound stops coming back

-- Brightness keys (laptop backlight + external DDC monitors)
hl.bind(K("XF86MonBrightnessUp"),   hl.dsp.exec_cmd("redku-cmd-brightness +5"), { locked = true, repeating = true }) -- raise screen brightness
hl.bind(K("XF86MonBrightnessDown"), hl.dsp.exec_cmd("redku-cmd-brightness -5"), { locked = true, repeating = true }) -- lower screen brightness

-- Lock keys. The bind never consumes the key, so the xkb lock (and the
-- keyboard's own LED) still changes exactly as before; the shell reads the
-- state the key just set and shows its pop-up. It fires on the press: a
-- release bind does not run for Caps Lock. Scroll Lock is read from its LED,
-- and Fn/Win Lock have no key to bind at all: the shell watches their LEDs
-- where the keyboard exposes one. The call is an IPC exec rather than a
-- global shortcut, so it still works after the shell restarts.
hl.bind("Caps_Lock",   hl.dsp.exec_cmd("redku-shell osd lock caps"),   { locked = true, non_consuming = true, ignore_mods = true }) -- pop-up: Caps Lock on/off
hl.bind("Num_Lock",    hl.dsp.exec_cmd("redku-shell osd lock num"),    { locked = true, non_consuming = true, ignore_mods = true }) -- pop-up: Num Lock on/off
hl.bind("Scroll_Lock", hl.dsp.exec_cmd("redku-shell osd lock scroll"), { locked = true, non_consuming = true, ignore_mods = true }) -- pop-up: Scroll Lock on/off

-- Touchpad lock (the FN touchpad key), through the window-manager seam
hl.bind(K("XF86TouchpadToggle"), hl.dsp.exec_cmd("redku wm act input.touchpad toggle"), { locked = true }) -- toggle the touchpad
hl.bind(K("XF86TouchpadOn"),     hl.dsp.exec_cmd("redku wm act input.touchpad on"),     { locked = true }) -- enable the touchpad
hl.bind(K("XF86TouchpadOff"),    hl.dsp.exec_cmd("redku wm act input.touchpad off"),    { locked = true }) -- disable the touchpad
