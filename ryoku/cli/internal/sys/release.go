package sys

import (
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

// PacmanConf is where a [redku] stanza would live; a var so tests point it at a
// fixture.
var PacmanConf = "/etc/pacman.conf"

// ReleaseFile is the pacman-owned marker redku-desktop ships naming the
// release a box runs; a var for tests.
var ReleaseFile = "/etc/redku-release"

// PacmanSyncDir holds pacman's cached sync dbs; a var so tests point it at a
// fixture and never touch the real one.
var PacmanSyncDir = "/var/lib/pacman/sync"

// WriteRootFile replaces path whole with contents at the given mode. A target
// whose directory we can write (a user-owned file, a test fixture under a temp
// dir) is written in place; only a root-owned path like /etc falls back to
// sudo install. The in-place path keeps writers hermetic under a temp
// PacmanConf and never shells out to sudo in a unit test.
func WriteRootFile(path, contents, mode string) error {
	if writableDir(filepath.Dir(path)) {
		return WriteFileAtomic(path, contents, fileMode(mode))
	}
	tmp, err := os.CreateTemp("", "redku-root-*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.WriteString(contents); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return Run("sudo", "install", "-D", "-m", mode, "-o", "root", "-g", "root", tmp.Name(), path)
}

// writableDir reports whether the current process can create a file in dir (a
// user-owned config dir or a test temp dir); a root-owned dir like /etc returns
// false so the caller escalates.
func writableDir(dir string) bool {
	f, err := os.CreateTemp(dir, ".redku-probe-*")
	if err != nil {
		return false
	}
	name := f.Name()
	f.Close()
	_ = os.Remove(name)
	return true
}

// fileMode parses an octal mode string ("0644") for the in-place writer,
// defaulting to 0644 for anything unparseable.
func fileMode(mode string) os.FileMode {
	if m, err := strconv.ParseUint(mode, 8, 32); err == nil {
		return os.FileMode(m)
	}
	return 0o644
}

// Release is /etc/redku-release: the named state a box runs, shipped by
// redku-desktop.
type Release struct {
	Release string // the release marker
	Name    string // the line's name
}

// ReadRelease parses ReleaseFile; every field is "" when the file is absent
// (a box installed before releases were named; the next update carries it).
func ReadRelease() Release {
	var r Release
	b, err := os.ReadFile(ReleaseFile)
	if err != nil {
		return r
	}
	for _, line := range strings.Split(string(b), "\n") {
		k, v, ok := strings.Cut(strings.TrimSpace(line), "=")
		if !ok {
			continue
		}
		v = strings.Trim(strings.TrimSpace(v), `"`)
		switch strings.TrimSpace(k) {
		case "RELEASE":
			r.Release = v
		case "NAME":
			r.Name = v
		}
	}
	return r
}
