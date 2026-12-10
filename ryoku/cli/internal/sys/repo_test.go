package sys

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

// gitInitCheckout makes a git work tree at dir so ResolveRepo accepts it.
func gitInitCheckout(t *testing.T, dir string) {
	t.Helper()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	run := func(args ...string) {
		cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
		cmd.Env = append(os.Environ(), "GIT_CONFIG_GLOBAL=/dev/null", "GIT_CONFIG_SYSTEM=/dev/null")
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	run("init")
}

// ResolveRepo reads the checkout the dev deploy recorded, and ignores a pointer
// that is not a git work tree (a packaged install records nothing).
func TestResolveRepoReadsRecordedPointer(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("REDKU_REPO", "")
	t.Setenv("XDG_STATE_HOME", filepath.Join(home, ".local", "state"))

	if got := ResolveRepo(); got != "" {
		t.Fatalf("ResolveRepo without a pointer = %q, want empty", got)
	}

	clone := filepath.Join(home, "checkout")
	gitInitCheckout(t, clone)
	if err := os.MkdirAll(StateDir(), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(StateDir(), "repo"), []byte(clone+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := ResolveRepo(); got != clone {
		t.Fatalf("ResolveRepo = %q, want %q", got, clone)
	}

	if err := os.WriteFile(filepath.Join(StateDir(), "repo"), []byte(filepath.Join(home, "not-a-tree")+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := ResolveRepo(); got != "" {
		t.Fatalf("ResolveRepo on a non-checkout = %q, want empty", got)
	}
}

// REDKU_REPO wins over the recorded pointer.
func TestResolveRepoPrefersEnv(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("XDG_STATE_HOME", filepath.Join(home, ".local", "state"))

	explicit := filepath.Join(home, "explicit")
	gitInitCheckout(t, explicit)
	t.Setenv("REDKU_REPO", explicit)

	if got := ResolveRepo(); got != explicit {
		t.Fatalf("ResolveRepo = %q, want %q", got, explicit)
	}
}
