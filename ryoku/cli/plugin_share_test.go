package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// a plugin with files of each kind export must carry: entry points, a script,
// a README and assets.
func writeShareablePlugin(t *testing.T) string {
	t.Helper()
	dir := writePlugin(t, `{
  "id": "vpn", "name": "VPN", "version": "1.0.0",
  "author": "someone <someone@example.com>",
  "description": "Shows whether a VPN is up. Click to toggle it.",
  "tags": ["vpn", "network"],
  "hosts": ["topbarGlyph"],
  "defaults": { "host": "topbarGlyph", "icon": "vpn_lock" },
  "entryPoints": { "main": "service/Main.qml", "content": "content/Widget.qml" }
}`, "service/Main.qml", "content/Widget.qml", "content/Row.qml", "README.md", "assets/preview-widget.png")
	script := filepath.Join(dir, "bin", "ryoku-vpn-probe")
	if err := os.MkdirAll(filepath.Dir(script), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(script, []byte("#!/bin/sh\nnmcli\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	return dir
}

func TestExportCopiesTheInstalledTree(t *testing.T) {
	src := writeShareablePlugin(t)
	t.Setenv("RYOKU_PLUGINS_DIR", filepath.Dir(src))
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	// the dev dir is keyed by folder name, so the plugin must sit under its id
	idDir := filepath.Join(filepath.Dir(src), "vpn")
	if err := os.Rename(src, idDir); err != nil {
		t.Fatal(err)
	}
	dest := filepath.Join(t.TempDir(), "out")
	got, err := exportPlugin("vpn", dest)
	if err != nil {
		t.Fatal(err)
	}
	if got != dest {
		t.Fatalf("dest = %q", got)
	}
	for _, f := range []string{"manifest.json", "content/Widget.qml", "bin/ryoku-vpn-probe", "assets/preview-widget.png", "README.md"} {
		if _, err := os.Stat(filepath.Join(dest, f)); err != nil {
			t.Fatalf("%s missing after export", f)
		}
	}
	// a second export into the same folder refuses instead of mixing trees
	if _, err := exportPlugin("vpn", dest); err == nil || !strings.Contains(err.Error(), "already holds a plugin") {
		t.Fatalf("second export = %v, want a refusal", err)
	}
}

func TestExportRefusesSymlinks(t *testing.T) {
	src := writeShareablePlugin(t)
	t.Setenv("RYOKU_PLUGINS_DIR", filepath.Dir(src))
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	idDir := filepath.Join(filepath.Dir(src), "vpn")
	if err := os.Rename(src, idDir); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("/etc/passwd", filepath.Join(idDir, "sneaky")); err != nil {
		t.Skipf("symlink not supported here: %v", err)
	}
	// validateManifest refuses the tree before export copies anything
	if _, err := exportPlugin("vpn", filepath.Join(t.TempDir(), "out")); err == nil || !strings.Contains(err.Error(), "symlink") {
		t.Fatalf("export = %v, want a symlink refusal", err)
	}
}

func TestSplitAuthor(t *testing.T) {
	cases := map[string][2]string{
		"neur0map <hello@ryoku.dev>": {"neur0map", "hello@ryoku.dev"},
		"Jane Doe":                   {"Jane Doe", "jane-doe@users.noreply.github.com"},
		"":                           {"ryoku", "ryoku@users.noreply.github.com"},
		"<x@y.z>":                    {"ryoku", "x@y.z"},
	}
	for in, want := range cases {
		n, m := splitAuthor(in)
		if n != want[0] || m != want[1] {
			t.Errorf("%q -> %q %q, want %q %q", in, n, m, want[0], want[1])
		}
	}
}
