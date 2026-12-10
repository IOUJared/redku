package doctor

import (
	"bytes"
	"os"
	"path/filepath"
	"testing"

	"ryoku-cli/internal/host"
	"ryoku-cli/internal/sys"
)

// localPackageBox points the channel check at a throwaway pacman.conf on a
// pacman host with redku-desktop installed, the shape of a real Redku box.
func localPackageBox(t *testing.T, conf string) string {
	t.Helper()
	oldManager, oldHas, oldInstalled := doctorPackageManager, hasPacman, doctorPackageInstalled
	oldConf := sys.PacmanConf
	t.Cleanup(func() {
		doctorPackageManager = oldManager
		hasPacman = oldHas
		doctorPackageInstalled = oldInstalled
		sys.PacmanConf = oldConf
	})
	doctorPackageManager = func() (host.PackageManager, error) { return host.Pacman, nil }
	hasPacman = func() bool { return true }
	doctorPackageInstalled = func(name string) bool { return name == "redku-desktop" }

	path := filepath.Join(t.TempDir(), "pacman.conf")
	if err := os.WriteFile(path, []byte(conf), 0o644); err != nil {
		t.Fatal(err)
	}
	sys.PacmanConf = path
	return path
}

const localPacmanConf = "[options]\nILoveCandy\n\n[core]\nServer = https://example.invalid/$repo/os/$arch\n"

// Redku installs as a local package. There is no repository to converge, so the
// doctor must report the fact and never write a [redku] stanza into a pacman
// config that has none.
func TestLocalPackageChannelAddsNoRepository(t *testing.T) {
	path := localPackageBox(t, localPacmanConf)

	for _, checkOnly := range []bool{true, false} {
		result := reconcileRyokuChannel(checkOnly)
		if result.status != recNote {
			t.Fatalf("checkOnly=%v: status = %v, want a note: %+v", checkOnly, result.status, result)
		}
	}
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, []byte(localPacmanConf)) {
		t.Fatalf("doctor rewrote pacman.conf:\n%s", got)
	}
}

// A repository stanza inherited from upstream points at a server this fork never
// publishes, so a package sync fails on it. The check names it and still leaves
// the file alone.
func TestLocalPackageChannelNamesAStrayRepository(t *testing.T) {
	conf := localPacmanConf + "\n[redku]\nSigLevel = Required\nServer = https://repo.ryoku.dev/stable/$arch\n"
	path := localPackageBox(t, conf)

	result := reconcileRyokuChannel(false)
	if result.status != recWarn {
		t.Fatalf("status = %v, want a warning: %+v", result.status, result)
	}
	if result.remedy == "" {
		t.Fatalf("a stray repo needs a fix hint: %+v", result)
	}
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, []byte(conf)) {
		t.Fatalf("doctor rewrote pacman.conf:\n%s", got)
	}
}

// A repo named like the upstream one but not at a line start is not a stanza:
// "[redku-testing]" must not trip the warning.
func TestLocalPackageChannelIgnoresOtherSections(t *testing.T) {
	path := localPackageBox(t, localPacmanConf+"\n[redku-testing]\nServer = https://example.invalid/$arch\n")

	if result := reconcileRyokuChannel(false); result.status != recNote {
		t.Fatalf("status = %v, want a note: %+v", result.status, result)
	}
	if got, _ := os.ReadFile(path); !bytes.Contains(got, []byte("[redku-testing]")) {
		t.Fatal("doctor dropped a section it does not own")
	}
}
