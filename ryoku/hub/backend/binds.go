package main

// binds.lua parsing shared by the readers that still walk the file: the apps
// page maps a launcher role to its shipped chord, and the keybinds conflict
// check needs the same tokenizer. The keybind legend the Hub and cheatsheet draw
// no longer comes from here; the active provider reports it.

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

// bindsPath is the live binds.lua the desktop loads, under the user's config
// home, so a read here matches what the running session binds.
func bindsPath() string {
	base := os.Getenv("XDG_CONFIG_HOME")
	if base == "" {
		base = filepath.Join(os.Getenv("HOME"), ".config")
	}
	return filepath.Join(base, "hypr", "modules", "binds.lua")
}

var (
	reBind = regexp.MustCompile(`hl\.bind\((.*?),\s*(.+)$`)
	reExec = regexp.MustCompile(`exec_cmd\("([^"]*)"`)
)

// resolveKeys: first hl.bind arg -> (display tokens, raw combo). the arg may be
// wrapped in the K() rebind helper (K(mod .. " + Q")); unwrap it first. then it
// is either a quoted key literal ("XF86AudioRaiseVolume") or a Lua concat
// (mod .. " + SHIFT + A"); inside the workspace loop the key/i identifier becomes
// the 1…0 range. the raw combo is what K() keys on at runtime, i.e. the rebind id.
func resolveKeys(arg, loopVar string) ([]string, string) {
	arg = strings.TrimSpace(arg)
	if strings.HasPrefix(arg, "K(") && strings.HasSuffix(arg, ")") {
		arg = strings.TrimSpace(arg[2 : len(arg)-1])
	}
	if strings.HasPrefix(arg, "\"") {
		s := unquote(arg)
		return splitCombo(s), s
	}
	var sb strings.Builder
	for _, p := range strings.Split(arg, "..") {
		p = strings.TrimSpace(p)
		switch {
		case p == "mod":
			sb.WriteString("SUPER")
		case strings.HasPrefix(p, "\""):
			sb.WriteString(unquote(p))
		case p == "key" || p == "i":
			sb.WriteString(loopVar)
		default:
			sb.WriteString(p)
		}
	}
	raw := sb.String()
	return splitCombo(raw), raw
}

func splitCombo(s string) []string {
	var out []string
	for _, p := range strings.Split(s, "+") {
		if p = strings.TrimSpace(p); p != "" {
			out = append(out, prettyKey(p))
		}
	}
	return out
}

func unquote(s string) string {
	s = strings.TrimSpace(s)
	if len(s) >= 2 && strings.HasPrefix(s, "\"") && strings.HasSuffix(s, "\"") {
		return s[1 : len(s)-1]
	}
	return s
}

var keyNames = map[string]string{
	"SUPER":   "Super",
	"SHIFT":   "Shift",
	"ALT":     "Alt",
	"CTRL":    "Ctrl",
	"CONTROL": "Ctrl",
	"Return":  "Enter",
	"comma":   ",",
	"grave":   "\u0060",
	"Left":    "\u2190",
	"Right":   "\u2192",
	"Up":      "\u2191",
	"Down":    "\u2193",

	"mouse:272":  "LMB",
	"mouse:273":  "RMB",
	"mouse_up":   "Scroll \u2191",
	"mouse_down": "Scroll \u2193",

	"XF86AudioRaiseVolume": "Vol +",
	"XF86AudioLowerVolume": "Vol \u2212",
	"XF86AudioMute":        "Mute",
	"XF86AudioPlay":        "Play",
	"XF86AudioPause":       "Pause",
	"XF86AudioNext":        "Next",
	"XF86AudioPrev":        "Prev",
	"XF86TouchpadToggle":   "Touchpad",
	"XF86TouchpadOn":       "Touchpad On",
	"XF86TouchpadOff":      "Touchpad Off",
}

func prettyKey(tok string) string {
	if v, ok := keyNames[tok]; ok {
		return v
	}
	return tok
}
