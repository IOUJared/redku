package doctor

import (
	"os"
	"path/filepath"
	"testing"

	"ryoku-cli/internal/host"
)

// Redku ships no ryotunes package and no repository that carries it, so an
// absent app is not a desktop problem and nothing may install it behind the
// user's back.
func TestRyotunesAbsentIsNotReported(t *testing.T) {
	for _, manager := range []host.PackageManager{host.Pacman, host.DNF, host.XBPS} {
		t.Run(string(manager), func(t *testing.T) {
			oldManager := doctorPackageManager
			oldInstalled := doctorPackageInstalled
			oldInstall := doctorPackageInstall
			t.Cleanup(func() {
				doctorPackageManager = oldManager
				doctorPackageInstalled = oldInstalled
				doctorPackageInstall = oldInstall
			})

			home := t.TempDir()
			t.Setenv("HOME", home)
			t.Setenv("XDG_STATE_HOME", t.TempDir())
			t.Setenv("XDG_DATA_HOME", filepath.Join(home, ".local", "share"))
			doctorPackageManager = func() (host.PackageManager, error) { return manager, nil }
			doctorPackageInstalled = func(name string) bool { return name == "redku-desktop" }
			doctorPackageInstall = func(...string) int {
				t.Fatal("an optional app was installed")
				return host.ExitFailure
			}

			for _, checkOnly := range []bool{false, true} {
				result := reconcileRyotunes(checkOnly)
				if result.status == recFixed || result.status == recFailed {
					t.Fatalf("checkOnly=%v: absent ryotunes reported as %s (%q)",
						checkOnly, result.status.label(), result.detail)
				}
			}
		})
	}
}

// A stale launcher left by an old wrapper or a dev build still shadows the app
// once it is installed, so the cleanup runs even while the app is absent.
func TestRyotunesStaleWrapperIsRetiredWhenTheAppIsAbsent(t *testing.T) {
	oldManager := doctorPackageManager
	oldInstalled := doctorPackageInstalled
	t.Cleanup(func() {
		doctorPackageManager = oldManager
		doctorPackageInstalled = oldInstalled
	})

	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("XDG_STATE_HOME", t.TempDir())
	t.Setenv("XDG_DATA_HOME", filepath.Join(home, ".local", "share"))
	doctorPackageManager = func() (host.PackageManager, error) { return host.Pacman, nil }
	doctorPackageInstalled = func(string) bool { return false }

	bin := filepath.Join(home, ".local", "bin", "ryotunes")
	if err := os.MkdirAll(filepath.Dir(bin), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(bin, []byte("#!/usr/bin/env bash\nexec chromium --app=https://music.youtube.com\n"), 0o755); err != nil {
		t.Fatal(err)
	}

	result := reconcileRyotunes(false)
	if result.status != recFixed {
		t.Fatalf("status = %s, detail = %q", result.status.label(), result.detail)
	}
	if _, err := os.Stat(bin); !os.IsNotExist(err) {
		t.Fatalf("stale launcher left in place: %v", err)
	}
}
