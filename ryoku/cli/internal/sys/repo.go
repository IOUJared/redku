package sys

import (
	"os"
	"path/filepath"
	"strings"

	wm "ryoku-wm"
)

// repoPathFile records where the live-mirror checkout sits. The deployed
// `redku` binary lives on PATH with no path back to the repo, so the dev
// deploy (ryoku/shell/deploy.sh) writes the checkout root here.
func repoPathFile() string { return filepath.Join(StateDir(), "repo") }

func recordedRepo() string {
	b, err := os.ReadFile(repoPathFile())
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(b))
}

// ResolveRepo returns the Redku checkout root to track, or "" when there is
// none (a packaged install). REDKU_REPO wins (so `redku deploy` and tests can
// point it explicitly); else the path the last deploy recorded. Anything that
// is not a git work tree is ignored.
func ResolveRepo() string {
	for _, p := range []string{strings.TrimSpace(os.Getenv("REDKU_REPO")), recordedRepo()} {
		if p == "" {
			continue
		}
		if _, err := RunOut("git", "-C", p, "rev-parse", "--git-dir"); err == nil {
			return p
		}
	}
	// Fallback to the ~/ryoku-arch clone for a lost or broken recorded pointer,
	// but only when the box still opts into source tracking (a recorded
	// REDKU_CHANNEL): a box migrated onto packages leaves the clone on disk
	// deliberately and must never have it resurrected as the update source.
	if TrackedChannel() == "" {
		return ""
	}
	track := filepath.Join(Home(), "ryoku-arch")
	if _, err := RunOut("git", "-C", track, "rev-parse", "--git-dir"); err == nil {
		if url, e := RunOut("git", "-C", track, "remote", "get-url", "origin"); e == nil && strings.Contains(url, "ryoku-arch") {
			return track
		}
	}
	return ""
}

// TrackedChannel is the update channel `redku track` recorded in
// ~/.config/environment.d/redku.conf (a REDKU_CHANNEL=<branch> line), or "" when
// absent. environment.d is read into the session only at the next login, so the
// live REDKU_CHANNEL is unset on a just-switched box; reading the file keeps the
// CLI on the tracked channel without waiting for a relogin.
func TrackedChannel() string {
	b, err := os.ReadFile(filepath.Join(ConfigHome(), "environment.d", "redku.conf"))
	if err != nil {
		return ""
	}
	for _, line := range strings.Split(string(b), "\n") {
		line = strings.TrimSpace(line)
		if strings.HasPrefix(line, "REDKU_CHANNEL=") {
			return strings.TrimSpace(strings.TrimPrefix(line, "REDKU_CHANNEL="))
		}
	}
	return ""
}

// SourceTracked reports whether this box takes its updates from a source
// checkout rather than packages: an explicit REDKU_REPO, a recorded repo
// pointer (deploy.sh), or a tracked REDKU_CHANNEL in environment.d
// (bin/ryoku-track). `redku track <channel>` migrates such a box onto packages.
func SourceTracked() bool {
	if strings.TrimSpace(os.Getenv("REDKU_REPO")) != "" {
		return true
	}
	if recordedRepo() != "" {
		return true
	}
	return TrackedChannel() != ""
}

// RetireSourceTracking stops a box taking its updates from a source checkout:
// it drops the recorded repo pointer and the REDKU_CHANNEL line from both
// environment.d and the compositor's user config. The ~/ryoku-arch clone is left on disk (the
// user's data); ResolveRepo's fallback is gated on the tracked channel this
// clears, so the clone is not re-adopted. Clearing the running session env is
// the caller's job: it needs a live user manager this package must not assume.
func RetireSourceTracking() error {
	if err := os.Remove(repoPathFile()); err != nil && !os.IsNotExist(err) {
		return err
	}
	if err := dropEnvChannel(filepath.Join(ConfigHome(), "environment.d", "redku.conf")); err != nil {
		return err
	}
	dir := wm.ConfigDir(wm.Detect().Name)
	if dir == "" {
		return nil
	}
	return dropLuaChannel(filepath.Join(ConfigHome(), dir, "user.lua"))
}

// dropEnvChannel removes the REDKU_CHANNEL= line from an environment.d file,
// deleting the file when that leaves it empty (bin/ryoku-track writes nothing
// else into it). Absent file: nothing to do.
func dropEnvChannel(path string) error {
	b, err := os.ReadFile(path)
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return err
	}
	var kept []string
	for _, line := range strings.Split(string(b), "\n") {
		if strings.HasPrefix(strings.TrimSpace(line), "REDKU_CHANNEL=") {
			continue
		}
		kept = append(kept, line)
	}
	if strings.TrimSpace(strings.Join(kept, "\n")) == "" {
		return os.Remove(path)
	}
	return os.WriteFile(path, []byte(strings.Join(kept, "\n")), 0o644)
}

// dropLuaChannel removes the hl.env("REDKU_CHANNEL", ...) line bin/ryoku-track
// appends to the compositor's user config, leaving the rest of the user's file intact.
func dropLuaChannel(path string) error {
	b, err := os.ReadFile(path)
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return err
	}
	var kept []string
	for _, line := range strings.Split(string(b), "\n") {
		if strings.Contains(line, `hl.env("REDKU_CHANNEL"`) {
			continue
		}
		kept = append(kept, line)
	}
	return os.WriteFile(path, []byte(strings.Join(kept, "\n")), 0o644)
}
