package doctor

import (
	"os"
	"path/filepath"
	"strings"

	"ryoku-cli/internal/host"
	"ryoku-cli/internal/sys"

	i18n "ryoku-i18n"
)

// ---- reconciler: remove the retired Ryogami wallpaper daemon ----------------
//
// Ryogami, the wallpaper daemon the shell used to drive over ryogami.sock, is
// gone from the tree, and its user unit with it. A box that ran the daemon still
// has the unit under ~/.config/systemd/user, so systemd tries to start the
// missing binary at every login and leaves a failed unit behind. This disables
// and stops the unit best-effort, drops the unit file and its drop-in directory,
// and is done: it never touches ~/.config/ryoku/ryogami.json, whose wallpaper
// directory listing still tells a user where their wallpapers are. Only a unit
// whose ExecStart really is the ryogami daemon is removed, so a hand-written
// unit that merely shares the name is left alone. No-op once clean; idempotent.

const ryogamiUserUnit = "ryogami.service"

var ryogamiRemovalService = func(args []string) int {
	return host.Default().Service(args)
}

// ryogamiUnitPath is the per-user unit file a dev deploy or an older package
// line laid down. The packaged copy lives in /usr/lib/systemd/user and is the
// package manager's to remove.
func ryogamiUnitPath() string {
	return filepath.Join(sys.ConfigHome(), "systemd", "user", ryogamiUserUnit)
}

// unitExecStartRuns reports whether a unit file's ExecStart lines run the named
// program, matching on the executable's base name so /usr/bin/ryogami,
// %h/.local/bin/ryogami and a bare `ryogami` all count. Empty ExecStart= resets
// and the `-`/`@`/`!`/`:`/`+` prefixes systemd allows are handled; a unit with
// no ExecStart at all does not match.
func unitExecStartRuns(raw []byte, program string) bool {
	for _, line := range strings.Split(string(raw), "\n") {
		line = strings.TrimSpace(line)
		rest, ok := strings.CutPrefix(line, "ExecStart=")
		if !ok {
			continue
		}
		fields := strings.Fields(rest)
		if len(fields) == 0 {
			continue
		}
		command := strings.TrimLeft(fields[0], "-@!:+")
		if command != "" && filepath.Base(command) == program {
			return true
		}
	}
	return false
}

func reconcileRyogamiRemoved(checkOnly bool) recResult {
	unit := ryogamiUnitPath()
	if !sys.Exists(unit) {
		return okRes(i18n.T("the retired ryogami wallpaper daemon has no user unit"))
	}
	raw, err := os.ReadFile(unit)
	if err != nil {
		return warnRes(i18n.T("could not read %s (%v); leaving the unit in place"), unit, err).
			withFix(i18n.T("remove %s by hand if it is the retired wallpaper daemon"), unit)
	}
	if !unitExecStartRuns(raw, "ryogami") {
		return okRes(i18n.T("%s does not run the retired ryogami daemon; leaving it alone"), unit)
	}
	if checkOnly {
		return wouldRes(i18n.T("the retired ryogami wallpaper daemon still has a user unit; systemd fails it at every login")).
			withFix(i18n.T("ryoku doctor disables it and removes %s"), unit)
	}
	// Best effort: the unit may already be disabled, stopped, or unknown to a
	// systemd that never saw it.
	_ = ryogamiRemovalService([]string{"--user", "disable", "--now", ryogamiUserUnit})
	if err := os.Remove(unit); err != nil && !os.IsNotExist(err) {
		return failRes(i18n.T("could not remove %s: %v"), unit, err)
	}
	dropIn := unit + ".d"
	if err := os.RemoveAll(dropIn); err != nil {
		return failRes(i18n.T("could not remove %s: %v"), dropIn, err)
	}
	return fixedRes(i18n.T("removed the retired ryogami wallpaper daemon's user unit; ryogami.json left in place"))
}
