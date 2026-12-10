package sys

import (
	"os"
	"path/filepath"
	"testing"
)

// ReadRelease parses the marker redku-desktop ships; a missing file (a box
// installed before releases were named) reads empty rather than erroring.
func TestReadReleaseParsesTheMarker(t *testing.T) {
	dir := t.TempDir()
	f := filepath.Join(dir, "redku-release")
	if err := os.WriteFile(f, []byte("RELEASE=v0.55.7-beta.19\nNAME=Onogoro\nCHANNEL=stable\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	old := ReleaseFile
	ReleaseFile = f
	defer func() { ReleaseFile = old }()
	r := ReadRelease()
	if r.Release != "v0.55.7-beta.19" || r.Name != "Onogoro" {
		t.Fatalf("release = %+v", r)
	}
	ReleaseFile = filepath.Join(dir, "missing")
	if r := ReadRelease(); r.Release != "" || r.Name != "" {
		t.Fatalf("missing file must read empty, got %+v", r)
	}
}

// WriteRootFile writes a user-writable target in place at the requested mode.
func TestWriteRootFileWritesInPlace(t *testing.T) {
	path := filepath.Join(t.TempDir(), "20-redku.conf")
	if err := WriteRootFile(path, "repository=x\n", "0600"); err != nil {
		t.Fatal(err)
	}
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(b) != "repository=x\n" {
		t.Fatalf("contents = %q", b)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("mode = %o, want 600", info.Mode().Perm())
	}
}
