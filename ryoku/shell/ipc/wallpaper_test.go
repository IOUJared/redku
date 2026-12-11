package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// fakeHyprctl puts a stub hyprctl on PATH that records its argv and answers the
// way a session with hyprpaper running does.
func fakeHyprctl(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	log := filepath.Join(dir, "calls")
	script := "#!/bin/sh\n" +
		"if [ \"$1\" = monitors ]; then echo '[{\"name\":\"DP-1\"},{\"name\":\"DP-2\"}]'; exit 0; fi\n" +
		"printf '%s\\n' \"$*\" >> " + log + "\n" +
		"exit 0\n"
	if err := os.WriteFile(filepath.Join(dir, "hyprctl"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	for _, tool := range []string{"hyprpaper", "pkill"} {
		s := "#!/bin/sh\nprintf '%s %s\\n' \"" + tool + "\" \"$*\" >> " + log + "\nexit 0\n"
		if err := os.WriteFile(filepath.Join(dir, tool), []byte(s), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	// pgrep must not find a real hyprpaper on the developer's desktop.
	if err := os.WriteFile(filepath.Join(dir, "pgrep"), []byte("#!/bin/sh\nexit 1\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	return log
}

func readCalls(t *testing.T, path string) []string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		return nil
	}
	return strings.Split(strings.TrimSpace(string(b)), "\n")
}

func TestSetWallpaperPaintsAndRecords(t *testing.T) {
	log := fakeHyprctl(t)
	state := t.TempDir()
	t.Setenv("XDG_STATE_HOME", state)
	img := filepath.Join(t.TempDir(), "ridge.webp")
	if err := os.WriteFile(img, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}

	d := &daemon{paintSig: make(chan struct{}, 1)}
	if got := d.setWallpaper(img); got != "ok" {
		t.Fatalf("setWallpaper = %q, want ok", got)
	}

	got, err := os.ReadFile(filepath.Join(state, "redku-wallpaper"))
	if err != nil {
		t.Fatalf("state file: %v", err)
	}
	if strings.TrimSpace(string(got)) != img {
		t.Fatalf("state = %q, want %q", got, img)
	}

	conf, err := os.ReadFile(filepath.Join(state, "hyprpaper.conf"))
	if err != nil {
		t.Fatalf("hyprpaper conf: %v", err)
	}
	wantConf := "wallpaper {\n    monitor = DP-1\n    path = " + img + "\n}\n" +
		"wallpaper {\n    monitor = DP-2\n    path = " + img + "\n}\n"
	if string(conf) != wantConf {
		t.Fatalf("hyprpaper conf = %q, want %q", conf, wantConf)
	}
	// The hyprpaper spawn is detached; poll briefly for its log line.
	var calls []string
	for i := 0; i < 100; i++ {
		calls = readCalls(t, log)
		if len(calls) >= 2 {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	want := []string{"pkill -x hyprpaper", "hyprpaper -c " + filepath.Join(state, "hyprpaper.conf")}
	if len(calls) != len(want) {
		t.Fatalf("calls = %q, want %q", calls, want)
	}
	for i := range want {
		if calls[i] != want[i] {
			t.Fatalf("call %d = %q, want %q", i, calls[i], want[i])
		}
	}

	select {
	case <-d.paintSig:
	default:
		t.Fatal("setWallpaper did not nudge the palette worker")
	}
}

func TestSetWallpaperRejectsNonStill(t *testing.T) {
	fakeHyprctl(t)
	t.Setenv("XDG_STATE_HOME", t.TempDir())
	d := &daemon{paintSig: make(chan struct{}, 1)}

	dir := t.TempDir()
	clip := filepath.Join(dir, "loop.mp4")
	if err := os.WriteFile(clip, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, path, want string
	}{
		{"video", clip, "stills only"},
		{"missing", filepath.Join(dir, "gone.png"), "no such image"},
		{"empty", "", "expected set <path>"},
	} {
		got := d.setWallpaper(tc.path)
		if !strings.HasPrefix(got, "err ") || !strings.Contains(got, tc.want) {
			t.Errorf("%s: setWallpaper = %q, want err containing %q", tc.name, got, tc.want)
		}
	}
	if _, err := os.Stat(filepath.Join(stateDir(), "redku-wallpaper")); !os.IsNotExist(err) {
		t.Fatal("a rejected pick wrote the state file")
	}
	if _, err := os.Stat(filepath.Join(stateDir(), "hyprpaper.conf")); !os.IsNotExist(err) {
		t.Fatal("a rejected pick wrote the hyprpaper conf")
	}
}

func TestRestorableStillMigratesLegacyState(t *testing.T) {
	state := t.TempDir()
	t.Setenv("XDG_STATE_HOME", state)
	img := filepath.Join(t.TempDir(), "legacy.png")
	if err := os.WriteFile(img, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(state, "ryoku-wallpaper"), []byte(img+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := restorableStill(); got != img {
		t.Fatalf("restorableStill = %q, want %q", got, img)
	}
	got, err := os.ReadFile(filepath.Join(state, "redku-wallpaper"))
	if err != nil {
		t.Fatalf("migrated state file: %v", err)
	}
	if strings.TrimSpace(string(got)) != img {
		t.Fatalf("migrated state = %q, want %q", got, img)
	}
	// A current record wins and is never overwritten by the legacy file.
	img2 := filepath.Join(t.TempDir(), "current.png")
	if err := os.WriteFile(img2, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(state, "redku-wallpaper"), []byte(img2+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := restorableStill(); got != img2 {
		t.Fatalf("restorableStill after current write = %q, want %q", got, img2)
	}
}

func TestDispatchWallpaper(t *testing.T) {
	log := fakeHyprctl(t)
	t.Setenv("XDG_STATE_HOME", t.TempDir())
	img := filepath.Join(t.TempDir(), "a b.png") // a path with a space survives the join
	if err := os.WriteFile(img, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	d := &daemon{paintSig: make(chan struct{}, 1)}

	if got := d.dispatch("wallpaper set " + img); got != "ok" {
		t.Fatalf("dispatch(wallpaper set) = %q, want ok", got)
	}
	spawned := false
	for i := 0; i < 100 && !spawned; i++ {
		for _, c := range readCalls(t, log) {
			if strings.HasPrefix(c, "hyprpaper -c ") {
				spawned = true
			}
		}
		if !spawned {
			time.Sleep(10 * time.Millisecond)
		}
	}
	if !spawned {
		t.Fatalf("hyprpaper spawn missing from calls = %q", readCalls(t, log))
	}
	conf, err := os.ReadFile(filepath.Join(stateDir(), "hyprpaper.conf"))
	if err != nil {
		t.Fatalf("hyprpaper conf: %v", err)
	}
	if !strings.Contains(string(conf), img) {
		t.Fatalf("hyprpaper conf = %q, want it to mention %q", conf, img)
	}
	if got := d.dispatch("wallpaper take"); !strings.HasPrefix(got, "err wallpaper:") {
		t.Fatalf("dispatch(wallpaper take) = %q, want rejection", got)
	}
}

// TestRestorableStill covers the login repaint guard: only a real file with a
// still extension on the record comes back, so a fresh box (no record), a moved
// file, and a leftover video all leave hyprpaper alone.
func TestRestorableStill(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("XDG_STATE_HOME", dir)

	if got := restorableStill(); got != "" {
		t.Fatalf("no record: got %q, want empty", got)
	}

	still := filepath.Join(dir, "wall.png")
	if err := os.WriteFile(still, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	clip := filepath.Join(dir, "wall.mp4")
	if err := os.WriteFile(clip, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	write := func(v string) {
		t.Helper()
		if err := writeWallState(v); err != nil {
			t.Fatal(err)
		}
	}

	write(still)
	if got := restorableStill(); got != still {
		t.Fatalf("still: got %q, want %q", got, still)
	}

	write(clip)
	if got := restorableStill(); got != "" {
		t.Fatalf("video: got %q, want empty", got)
	}

	write(filepath.Join(dir, "gone.png"))
	if got := restorableStill(); got != "" {
		t.Fatalf("missing file: got %q, want empty", got)
	}

	write("")
	if got := restorableStill(); got != "" {
		t.Fatalf("empty record: got %q, want empty", got)
	}
}
