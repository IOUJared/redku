package doctor

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"ryoku-cli/internal/sys"
	"ryoku-cli/internal/updater"

	wm "ryoku-wm"
)

// swapMaterialize swaps the delivery for the test's own and restores it after.
func swapMaterialize(t *testing.T, fn func() error) {
	t.Helper()
	prev := materializeNow
	materializeNow = fn
	t.Cleanup(func() { materializeNow = prev })
}

// materializeComplete is the layout a healthy box performs: the real
// materialize, then each laid tree's generated config authored from its
// provider. The provider binaries are a packaged-box dependency, so a unit
// test must not need them on PATH; writing the files here is the same bytes
// a login's apply leaves behind.
func materializeComplete() func() error {
	return func() error {
		if err := updater.Materialize(); err != nil {
			return err
		}
		for _, name := range wm.Providers() {
			dir := wm.ConfigDir(name)
			if dir == "" || !sys.Exists(filepath.Join(sys.ConfigHome(), dir)) {
				continue
			}
			for _, rel := range wm.GeneratedConfig(name) {
				d, _, ok := strings.Cut(rel, "/")
				if !ok || d != dir {
					continue
				}
				if err := os.MkdirAll(filepath.Dir(filepath.Join(sys.ConfigHome(), rel)), 0o755); err != nil {
					return err
				}
				if err := os.WriteFile(filepath.Join(sys.ConfigHome(), rel), []byte("// rendered\n"), 0o644); err != nil {
					return err
				}
			}
		}
		return nil
	}
}

// swapSessionLive declares the session live without a live compositor.
func swapSessionLive(t *testing.T, live bool) {
	t.Helper()
	prev := sessionLive
	sessionLive = func() bool { return live }
	t.Cleanup(func() { sessionLive = prev })
}

// swapStartSession keeps a test from restarting the desktop it runs on.
func swapStartSession(t *testing.T, fn func() error) {
	t.Helper()
	prev := startSession
	startSession = fn
	t.Cleanup(func() { startSession = prev })
}

// The reconciler must notice a compositor whose Redku tree is not laid down -- a
// package install leaves it bare, and a switch used to prune it -- lay it with
// the same materialize the installer runs, and start a live session that already
// booted without it.

// configTreeFixture: a packaged base that ships the given provider trees, and an
// empty ~/.config, i.e. a box right after `pacman -S`.
func configTreeFixture(t *testing.T, providers ...string) (home, base string) {
	t.Helper()
	home, base = t.TempDir(), t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, ".config"))
	t.Setenv("XDG_STATE_HOME", filepath.Join(home, ".local", "state"))
	t.Setenv("REDKU_CONFIG_BASE", base)
	t.Setenv("REDKU_SHARE_ROOT", t.TempDir())
	t.Setenv("XDG_PICTURES_DIR", "")
	// REDKU_WM is the seam's own declaration and outranks a live socket in the
	// environment (a developer's session), so each test names the one it means.
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	for _, name := range providers {
		entry := wm.ConfigEntry(name)
		if entry == "" {
			t.Fatalf("no config entry point for %q", name)
		}
		full := filepath.Join(base, entry)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte("-- shipped\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return home, base
}

func laidDown(home, entry string) bool {
	_, err := os.Stat(filepath.Join(home, ".config", entry))
	return err == nil
}

// A checkout box has no packaged base: nothing to compare, nothing to nag about.
func TestReconcileConfigTreeOnACheckoutBoxIsOK(t *testing.T) {
	home, _ := t.TempDir(), t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, ".config"))
	t.Setenv("REDKU_CONFIG_BASE", filepath.Join(home, "no-such-base"))
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	called := false
	swapMaterialize(t, func() error { called = true; return nil })

	if r := reconcileConfigTree(false); r.status != recOK {
		t.Fatalf("status=%s detail=%q, want ok", r.status.label(), r.detail)
	}
	if called {
		t.Fatal("a box with no packaged base must not materialize")
	}
}

// The reported case: a package install, then a session on a bare compositor. The
// check names the live compositor, and the fix lays the tree and brings the
// session up.
func TestReconcileConfigTreeBareLiveSessionIsFixed(t *testing.T) {
	home, _ := configTreeFixture(t, wm.ProviderHyprland)
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	restarts := 0
	swapMaterialize(t, materializeComplete())
	swapStartSession(t, func() error { restarts++; return nil })
	swapSessionLive(t, true)

	r := reconcileConfigTree(true)
	if r.status != recWouldFix {
		t.Fatalf("check: status=%s detail=%q, want would-fix", r.status.label(), r.detail)
	}
	if !strings.Contains(r.detail, wm.ProviderHyprland) {
		t.Errorf("check detail should name the tree, got %q", r.detail)
	}
	if laidDown(home, wm.ConfigEntry(wm.ProviderHyprland)) {
		t.Fatal("check-only must not write")
	}

	if r := reconcileConfigTree(false); r.status != recFixed {
		t.Fatalf("fix: status=%s detail=%q, want fixed", r.status.label(), r.detail)
	}
	if !laidDown(home, wm.ConfigEntry(wm.ProviderHyprland)) {
		t.Fatal("the installed tree should be laid down")
	}
	if restarts != 1 {
		t.Fatalf("a live bare session should be brought up once, got %d", restarts)
	}
}

func TestReconcileConfigTreeReportsGuardedSessionStartFailure(t *testing.T) {
	_, _ = configTreeFixture(t, wm.ProviderHyprland)
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	swapMaterialize(t, materializeComplete())
	swapStartSession(t, func() error { return errors.New("sleep guard unavailable") })
	swapSessionLive(t, true)

	r := reconcileConfigTree(false)
	if r.status != recFailed {
		t.Fatalf("status=%s detail=%q, want failed", r.status.label(), r.detail)
	}
	if !strings.Contains(r.detail, "sleep guard unavailable") {
		t.Fatalf("failure detail did not preserve startup error: %q", r.detail)
	}
}

// A base that ships no provider tree leaves nothing to lay, and the check stays
// quiet rather than nagging about a desktop that is not installed.
func TestReconcileConfigTreeWithNoShippedTreeIsOK(t *testing.T) {
	configTreeFixture(t) // no provider trees in the base
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	swapMaterialize(t, materializeComplete())

	r := reconcileConfigTree(false)
	if r.status != recOK {
		t.Fatalf("status=%s detail=%q, want ok", r.status.label(), r.detail)
	}
}

// A tree the base cannot produce is a failure with the real cause, never a silent
// "fixed": the entry point is what proves the layout.
func TestReconcileConfigTreeEntryPointMissingAfterMaterializeFails(t *testing.T) {
	_, base := configTreeFixture(t, wm.ProviderHyprland)
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	// the base claims the dir but ships no entry point
	if err := os.Remove(filepath.Join(base, wm.ConfigEntry(wm.ProviderHyprland))); err != nil {
		t.Fatal(err)
	}
	swapMaterialize(t, materializeComplete())
	swapStartSession(t, func() error { t.Fatal("a session that is still bare must not be reported as started"); return nil })

	r := reconcileConfigTree(false)
	if r.status != recFailed {
		t.Fatalf("status=%s detail=%q, want failed", r.status.label(), r.detail)
	}
	if !strings.Contains(r.detail, wm.ProviderHyprland) {
		t.Fatalf("failure should name the compositor, got %q", r.detail)
	}
}

// A laid tree that never got its generated includes is the fresh-install #331:
// hyprland.lua is there, its hard-included settings.lua/rebinds.lua are not, so
// the compositor refuses its own config at first login. The check must name it as
// a gap and the fix must render the includes.
func TestReconcileConfigTreeHealsALaidTreeMissingGeneratedIncludes(t *testing.T) {
	home, _ := configTreeFixture(t, wm.ProviderHyprland)
	t.Setenv("REDKU_WM", wm.ProviderHyprland)
	swapSessionLive(t, false)
	dir := filepath.Join(home, ".config", wm.ConfigDir(wm.ProviderHyprland))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "hyprland.lua"), []byte("require(\"settings\")\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	materialized := 0
	swapMaterialize(t, func() error {
		materialized++
		for _, leaf := range []string{"settings.lua", "settings_window.lua", "rebinds.lua"} {
			if err := os.WriteFile(filepath.Join(dir, leaf), []byte("// rendered\n"), 0o644); err != nil {
				return err
			}
		}
		return nil
	})

	if r := reconcileConfigTree(true); r.status != recWouldFix {
		t.Fatalf("check: status=%s detail=%q, want would-fix for the missing includes", r.status.label(), r.detail)
	}
	if _, err := os.Stat(filepath.Join(dir, "settings.lua")); !os.IsNotExist(err) {
		t.Fatal("check-only must not render the includes")
	}

	if r := reconcileConfigTree(false); r.status != recFixed {
		t.Fatalf("fix: status=%s detail=%q, want fixed", r.status.label(), r.detail)
	}
	if materialized != 1 {
		t.Fatalf("the fix must run materialize once, got %d", materialized)
	}
	for _, leaf := range []string{"settings.lua", "settings_window.lua", "rebinds.lua"} {
		if !laidDown(home, filepath.Join(wm.ConfigDir(wm.ProviderHyprland), leaf)) {
			t.Fatalf("the generated include %s must be laid by the fix", leaf)
		}
	}
	if r := reconcileConfigTree(true); r.status != recOK {
		t.Fatalf("after the heal, status=%s detail=%q, want ok", r.status.label(), r.detail)
	}
}
