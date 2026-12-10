package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// writePlugin lays a plugin tree under a fresh temp dir: manifest.json plus the
// named entry files, each with placeholder content. It returns the dir.
func writePlugin(t *testing.T, manifestJSON string, files ...string) string {
	t.Helper()
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "manifest.json"), []byte(manifestJSON), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, f := range files {
		p := filepath.Join(dir, f)
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte("// placeholder\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return dir
}

// a well-formed manifest with both entry points present.
const goodManifest = `{
  "id": "weathercard",
  "name": "Weather Card",
  "version": "1.2.0",
  "hosts": ["topbarGlyph", "framePopout"],
  "entryPoints": { "main": "service/Main.qml", "content": "content/Widget.qml" }
}`

func TestValidateManifestGood(t *testing.T) {
	dir := writePlugin(t, goodManifest, "service/Main.qml", "content/Widget.qml")
	m, err := validateManifest(dir, map[string]bool{"clock": true})
	if err != nil {
		t.Fatalf("valid manifest rejected: %v", err)
	}
	if m.ID != "weathercard" || m.Version != "1.2.0" {
		t.Fatalf("parsed %+v", m)
	}
}

func TestValidateManifestRejections(t *testing.T) {
	reserved := map[string]bool{"clock": true, "launcher": true}
	cases := []struct {
		name     string
		manifest string
		files    []string
		want     string
	}{
		{
			name: "reserved id",
			manifest: `{"id":"clock","name":"Impostor","version":"1.0.0",
				"hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml", "content/Widget.qml"},
			want:  "reserved",
		},
		{
			name: "missing entry point file",
			manifest: `{"id":"noentry","name":"No Entry","version":"1.0.0",
				"hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml"}, // content missing
			want:  "does not exist",
		},
		{
			name: "escaping entry point",
			manifest: `{"id":"escape","name":"Escape","version":"1.0.0",
				"hosts":["topbarGlyph"],"entryPoints":{"main":"../outside.qml","content":"content/Widget.qml"}}`,
			files: []string{"content/Widget.qml"},
			want:  "relative path",
		},
		{
			name: "bad host",
			manifest: `{"id":"badhost","name":"Bad Host","version":"1.0.0",
				"hosts":["islandGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml", "content/Widget.qml"},
			want:  "unknown host",
		},
		{
			// The desktop-widget and sidebar hosts went with their surfaces, so
			// a manifest that still names one has nowhere to mount.
			name: "retired host",
			manifest: `{"id":"retiredhost","name":"Retired Host","version":"1.0.0",
				"hosts":["desktopWidget"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml", "content/Widget.qml"},
			want:  "unknown host",
		},
		{
			name: "no hosts",
			manifest: `{"id":"nohost","name":"No Host","version":"1.0.0",
				"hosts":[],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml", "content/Widget.qml"},
			want:  "no hosts",
		},
		{
			name: "bad id",
			manifest: `{"id":"Bad Id","name":"Bad","version":"1.0.0",
				"hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml", "content/Widget.qml"},
			want:  "lowercase",
		},
		{
			name: "missing version",
			manifest: `{"id":"nover","name":"No Ver",
				"hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`,
			files: []string{"service/Main.qml", "content/Widget.qml"},
			want:  "version",
		},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			dir := writePlugin(t, c.manifest, c.files...)
			_, err := validateManifest(dir, reserved)
			if err == nil {
				t.Fatalf("want error containing %q, got nil", c.want)
			}
			if !strings.Contains(err.Error(), c.want) {
				t.Fatalf("error %q, want substring %q", err, c.want)
			}
		})
	}
}

// TestValidateManifestSymlink rejects a plugin that ships a symlink anywhere in
// its tree.
func TestValidateManifestSymlink(t *testing.T) {
	dir := writePlugin(t, goodManifest, "service/Main.qml", "content/Widget.qml")
	if err := os.Symlink("/etc/passwd", filepath.Join(dir, "content", "sneaky.qml")); err != nil {
		t.Skipf("symlink not supported here: %v", err)
	}
	_, err := validateManifest(dir, map[string]bool{})
	if err == nil || !strings.Contains(err.Error(), "symlink") {
		t.Fatalf("symlink must be rejected, got %v", err)
	}
}

// TestSafeRel pins the relative-path guard entry-point validation relies on.
func TestSafeRel(t *testing.T) {
	good := []string{"a.qml", "service/Main.qml", "./x/y.qml"}
	bad := []string{"", "/abs/path.qml", "../escape.qml", "a/../../b.qml"}
	for _, p := range good {
		if !safeRel(p) {
			t.Errorf("safeRel(%q) = false, want true", p)
		}
	}
	for _, p := range bad {
		if safeRel(p) {
			t.Errorf("safeRel(%q) = true, want false", p)
		}
	}
}

// TestReservedIDsFallback checks that with no catalogue file the built-in id set
// is still reserved, so a manifest can never claim one before the catalogue
// ships.
func TestReservedIDsFallback(t *testing.T) {
	t.Setenv("REDKU_CONFIG_BASE", t.TempDir()) // empty: no widgets.json
	r := reservedIDs()
	for _, id := range []string{"clock", "launcher", "cputemp", "ai"} {
		if !r[id] {
			t.Errorf("built-in id %q not reserved in the fallback set", id)
		}
	}
	if r["totally-made-up"] {
		t.Error("a non-built-in id must not be reserved")
	}
}

// TestPluginListRows merges an installed plugin and a dev override with the
// plugins.json placement, marking each row's source.
func TestPluginListRows(t *testing.T) {
	data := t.TempDir()
	cfg := t.TempDir()
	devRoot := t.TempDir()
	t.Setenv("XDG_DATA_HOME", data)
	t.Setenv("XDG_CONFIG_HOME", cfg)
	t.Setenv("REDKU_PLUGINS_DIR", devRoot)

	// An installed plugin: its manifest under the install root.
	pdir := filepath.Join(data, "redku", "plugins", "weathercard")
	if err := os.MkdirAll(pdir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(pdir, "manifest.json"), []byte(goodManifest), 0o644); err != nil {
		t.Fatal(err)
	}

	// A dev-override plugin under REDKU_PLUGINS_DIR.
	ddir := filepath.Join(devRoot, "devcard")
	if err := os.MkdirAll(ddir, 0o755); err != nil {
		t.Fatal(err)
	}
	devManifest := `{"id":"devcard","name":"Dev Card","version":"9.9.9","hosts":["topbarGlyph"],
		"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}`
	if err := os.WriteFile(filepath.Join(ddir, "manifest.json"), []byte(devManifest), 0o644); err != nil {
		t.Fatal(err)
	}

	redku := filepath.Join(cfg, "redku")
	if err := os.MkdirAll(redku, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(redku, "plugins.json"),
		[]byte(`{"weathercard":{"enabled":true,"host":"topbarGlyph"}}`), 0o644); err != nil {
		t.Fatal(err)
	}

	rows := pluginListRows()
	byID := map[string]pluginRow{}
	for _, r := range rows {
		byID[r.ID] = r
	}
	installed, ok := byID["weathercard"]
	if !ok {
		t.Fatalf("installed plugin missing from list: %+v", rows)
	}
	if installed.Source != "installed" || installed.Version != "1.2.0" || !installed.Enabled || installed.Host != "topbarGlyph" {
		t.Fatalf("installed row = %+v", installed)
	}
	if installed.Dir != pdir {
		t.Fatalf("installed dir = %q, want %q", installed.Dir, pdir)
	}
	dev, ok := byID["devcard"]
	if !ok {
		t.Fatalf("dev plugin missing from list: %+v", rows)
	}
	if dev.Source != "dev" || dev.Version != "9.9.9" || dev.Dir != ddir {
		t.Fatalf("dev row = %+v", dev)
	}
	if len(rows) != 2 {
		t.Fatalf("want 2 rows, got %d: %+v", len(rows), rows)
	}
}

// TestPluginListDevShadowsInstalled checks a dev override shadows an installed
// copy of the same id, listed once and marked dev, as discover.sh loads it.
func TestPluginListDevShadowsInstalled(t *testing.T) {
	data := t.TempDir()
	cfg := t.TempDir()
	devRoot := t.TempDir()
	t.Setenv("XDG_DATA_HOME", data)
	t.Setenv("XDG_CONFIG_HOME", cfg)
	t.Setenv("REDKU_PLUGINS_DIR", devRoot)

	pdir := filepath.Join(data, "redku", "plugins", "dup")
	if err := os.MkdirAll(pdir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(pdir, "manifest.json"),
		[]byte(`{"id":"dup","name":"Dup","version":"1.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"a","content":"b"}}`), 0o644); err != nil {
		t.Fatal(err)
	}
	ddir := filepath.Join(devRoot, "dup")
	if err := os.MkdirAll(ddir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(ddir, "manifest.json"),
		[]byte(`{"id":"dup","name":"Dup","version":"2.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"a","content":"b"}}`), 0o644); err != nil {
		t.Fatal(err)
	}
	rows := pluginListRows()
	if len(rows) != 1 {
		t.Fatalf("want one row, got %+v", rows)
	}
	if rows[0].Source != "dev" || rows[0].Version != "2.0.0" {
		t.Fatalf("dev override must win: %+v", rows[0])
	}
}

// TestInstallAndRemovePlugin covers the direct install path: the validated tree
// lands in the install root and list/remove see it.
func TestInstallAndRemovePlugin(t *testing.T) {
	data := t.TempDir()
	t.Setenv("XDG_DATA_HOME", data)
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("REDKU_PLUGINS_DIR", "")

	src := writePlugin(t, goodManifest, "service/Main.qml", "content/Widget.qml")
	if err := installPluginTree(src, "weathercard"); err != nil {
		t.Fatal(err)
	}
	dir := filepath.Join(data, "redku", "plugins", "weathercard")
	if _, err := os.Stat(filepath.Join(dir, "manifest.json")); err != nil {
		t.Fatalf("installed tree missing: %v", err)
	}
	rows := pluginListRows()
	if len(rows) != 1 || rows[0].ID != "weathercard" || rows[0].Source != "installed" {
		t.Fatalf("list after install = %+v", rows)
	}
	if err := cmdPluginRemove([]string{"weathercard"}); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(dir); !os.IsNotExist(err) {
		t.Fatalf("install root survived remove: %v", err)
	}
}
