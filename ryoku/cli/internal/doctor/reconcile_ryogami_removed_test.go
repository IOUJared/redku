package doctor

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// TestReconcileRyogamiRemoved seeds a box that still carries the retired
// wallpaper daemon's user unit and its dev drop-in, and proves the reconciler
// disables and removes both while leaving the user's ryogami.json alone.
func TestReconcileRyogamiRemoved(t *testing.T) {
	root := t.TempDir()
	config := filepath.Join(root, ".config")
	t.Setenv("HOME", root)
	t.Setenv("XDG_CONFIG_HOME", config)

	unit := filepath.Join(config, "systemd", "user", ryogamiUserUnit)
	dropIn := filepath.Join(unit+".d", "ryoku-dev-bin.conf")
	store := filepath.Join(config, "redku", "ryogami.json")

	calls := recordRyogamiRemovalCalls(t)

	// A box that never had the daemon is a no-op.
	if r := reconcileRyogamiRemoved(false); r.status != recOK {
		t.Fatalf("clean box: status=%s detail=%q, want ok", r.status.label(), r.detail)
	}
	if len(*calls) != 0 {
		t.Fatalf("a clean box called the service seam: %v", *calls)
	}

	writeFile(t, unit, "[Unit]\nDescription=Ryogami wallpaper daemon\n\n[Service]\nExecStart=/usr/bin/ryogami daemon\n")
	writeFile(t, dropIn, "[Service]\nExecStart=\nExecStart=%h/.local/bin/ryogami daemon\n")
	writeFile(t, store, `{"paths":{"wallpaper":"/home/user/Pictures/Wallpapers"}}`)

	// checkOnly reports the drift without touching anything.
	if r := reconcileRyogamiRemoved(true); r.status != recWouldFix {
		t.Fatalf("checkOnly: status=%s detail=%q, want would-fix", r.status.label(), r.detail)
	}
	if !pathExists(unit) || !pathExists(dropIn) {
		t.Fatal("checkOnly removed the unit")
	}
	if len(*calls) != 0 {
		t.Fatalf("checkOnly called the service seam: %v", *calls)
	}

	if r := reconcileRyogamiRemoved(false); r.status != recFixed {
		t.Fatalf("apply: status=%s detail=%q, want fixed", r.status.label(), r.detail)
	}
	want := strings.Join([]string{"--user", "disable", "--now", ryogamiUserUnit}, " ")
	if got := *calls; len(got) != 1 || got[0] != want {
		t.Fatalf("service calls = %v, want [%s]", got, want)
	}
	if pathExists(unit) {
		t.Fatal("the retired unit survived")
	}
	if pathExists(filepath.Dir(dropIn)) {
		t.Fatal("the drop-in directory survived")
	}
	if !pathExists(store) {
		t.Fatal("ryogami.json must stay: it still lists the user's wallpapers")
	}

	// Second pass is a no-op.
	*calls = nil
	if r := reconcileRyogamiRemoved(false); r.status != recOK {
		t.Fatalf("second pass: status=%s detail=%q, want ok", r.status.label(), r.detail)
	}
	if len(*calls) != 0 {
		t.Fatalf("second pass called the service seam: %v", *calls)
	}
}

// TestReconcileRyogamiRemovedLeavesForeignUnit keeps a unit that merely shares
// the name: only a unit whose ExecStart runs the ryogami daemon is residue.
func TestReconcileRyogamiRemovedLeavesForeignUnit(t *testing.T) {
	config := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", config)

	unit := filepath.Join(config, "systemd", "user", ryogamiUserUnit)
	writeFile(t, unit, "[Service]\nExecStart=/usr/bin/my-wallpaper-shim --serve\n")
	calls := recordRyogamiRemovalCalls(t)

	if r := reconcileRyogamiRemoved(false); r.status != recOK {
		t.Fatalf("foreign unit: status=%s detail=%q, want ok", r.status.label(), r.detail)
	}
	if !pathExists(unit) {
		t.Fatal("a unit that is not the retired daemon was removed")
	}
	if len(*calls) != 0 {
		t.Fatalf("a foreign unit was disabled: %v", *calls)
	}
}

func TestUnitExecStartRuns(t *testing.T) {
	cases := []struct {
		name string
		unit string
		want bool
	}{
		{"absolute path", "[Service]\nExecStart=/usr/bin/ryogami daemon\n", true},
		{"bare name", "[Service]\nExecStart=ryogami\n", true},
		{"home specifier", "[Service]\nExecStart=%h/.local/bin/ryogami --serve\n", true},
		{"failure prefix", "[Service]\nExecStart=-/usr/bin/ryogami daemon\n", true},
		{"after an empty reset", "[Service]\nExecStart=\nExecStart=/opt/ryogami/ryogami\n", true},
		{"another program", "[Service]\nExecStart=/usr/bin/awww-daemon\n", false},
		{"prefix only", "[Service]\nExecStart=/usr/bin/ryogami-renderer\n", false},
		{"no exec", "[Service]\nEnvironment=RYOGAMI_X=1\n", false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := unitExecStartRuns([]byte(c.unit), "ryogami"); got != c.want {
				t.Fatalf("unitExecStartRuns = %t, want %t", got, c.want)
			}
		})
	}
}

// recordRyogamiRemovalCalls stubs the service seam and returns the calls it saw.
func recordRyogamiRemovalCalls(t *testing.T) *[]string {
	t.Helper()
	old := ryogamiRemovalService
	t.Cleanup(func() { ryogamiRemovalService = old })
	calls := &[]string{}
	ryogamiRemovalService = func(args []string) int {
		*calls = append(*calls, strings.Join(args, " "))
		return 0
	}
	return calls
}

func pathExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}
