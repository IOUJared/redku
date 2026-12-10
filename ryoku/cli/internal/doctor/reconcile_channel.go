package doctor

import (
	"os"
	"path/filepath"
	"strings"

	"ryoku-cli/internal/sys"

	i18n "ryoku-i18n"
)

// reconcileRepoPointer unsticks a box whose update-checkout record broke: it
// converts a symlinked state dir (the retired dev-switch layout) to a real
// directory. Packaged installs carry no pointer, so there is nothing else to
// converge.
func reconcileRepoPointer(checkOnly bool) recResult {
	state := sys.StateDir()
	var actions []string

	if fi, err := os.Lstat(state); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		if checkOnly {
			return wouldRes(i18n.T("the state dir %s is a symlink (retired dev-switch layout); it must be a real directory or the update pointer cannot be recorded"), state).
				withFix("redku doctor")
		}
		if err := desymlinkStateDir(state); err != nil {
			return failRes(i18n.T("could not convert the state dir symlink %s to a directory: %v"), state, err).
				withFix(i18n.T("remove the symlink and recreate %s as a directory by hand"), state)
		}
		actions = append(actions, i18n.T("converted the state dir symlink to a real directory"))
	}

	if len(actions) == 0 {
		return okRes(i18n.T("update-checkout pointer and state dir are healthy"))
	}
	return fixedRes(i18n.T("%s; run `redku update` to advance"), strings.Join(actions, "; "))
}

// desymlinkStateDir turns a symlinked state dir into a real one, migrating the
// (possibly dangling) target's contents so the recorded pointer is not lost.
func desymlinkStateDir(state string) error {
	target, _ := filepath.EvalSymlinks(state)
	if err := os.Remove(state); err != nil {
		return err
	}
	if err := os.MkdirAll(state, 0o755); err != nil {
		return err
	}
	if target == "" || target == state {
		return nil
	}
	entries, err := os.ReadDir(target)
	if err != nil {
		return nil
	}
	for _, e := range entries {
		dst := filepath.Join(state, e.Name())
		if sys.Exists(dst) {
			continue
		}
		_ = sys.Run("cp", "-a", filepath.Join(target, e.Name()), dst)
	}
	return nil
}
