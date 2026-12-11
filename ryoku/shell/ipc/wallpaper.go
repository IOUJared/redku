package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

// wallpaper.go owns the still wallpaper: hyprpaper paints it, and the daemon
// records which file is current so the palette pipeline and every reader of
// $XDG_STATE_HOME/redku-wallpaper agree on what is on screen. The in-shell
// wallpaper renderer and the ryogami daemon are gone; this verb is the only
// writer, and the frame-bar image picker and SUPER+W call it.

// stillExtensions is what hyprpaper can paint. Video wallpapers left with
// ryogami, so a clip is rejected here instead of being handed over and silently
// failing.
var stillExtensions = map[string]bool{
	".jpg": true, ".jpeg": true, ".png": true, ".webp": true,
	".bmp": true, ".gif": true, ".pnm": true,
}

// writeWallState replaces the current-still file atomically: a reader (matugen,
// the overview backdrop, the Hub) never sees a half-written path.
func writeWallState(path string) error {
	dir := stateDir()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	out := wallState()
	tmp, err := os.CreateTemp(dir, "redku-wallpaper-*")
	if err != nil {
		return err
	}
	name := tmp.Name()
	defer os.Remove(name)
	if _, err := tmp.WriteString(path + "\n"); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if err := os.Chmod(name, 0o644); err != nil {
		return err
	}
	return os.Rename(name, out)
}

// hyprpaperRunning asks the compositor whether a hyprpaper instance answers. A
// session that logged in before the daemon was installed has none, and the
// first pick would otherwise look like a failure.
func hyprpaperRunning() bool {
	out, err := exec.Command("hyprctl", "hyprpaper", "listloaded").CombinedOutput()
	if err != nil {
		return false
	}
	return !strings.Contains(strings.ToLower(string(out)), "no such request")
}

// ensureHyprpaper starts hyprpaper detached and waits for its socket. Best
// effort: a missing binary is reported by the caller's next preload.
func ensureHyprpaper() {
	if hyprpaperRunning() {
		return
	}
	cmd := exec.Command("hyprpaper")
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	cmd.Stdout, cmd.Stderr = nil, nil
	if err := cmd.Start(); err != nil {
		return
	}
	go cmd.Wait()
	for i := 0; i < 20; i++ {
		if hyprpaperRunning() {
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
}

func hyprctlHyprpaper(args ...string) error {
	out, err := exec.Command("hyprctl", append([]string{"hyprpaper"}, args...)...).CombinedOutput()
	if err == nil {
		return nil
	}
	msg := strings.TrimSpace(string(out))
	if msg == "" {
		msg = err.Error()
	}
	return fmt.Errorf("%s", msg)
}

// setWallpaper records path as the current still, hands it to hyprpaper on every
// monitor, and nudges the palette worker. It returns "ok" or "err ..." so it can
// answer a socket command directly.
func (d *daemon) setWallpaper(path string) string {
	if path == "" {
		return "err wallpaper: expected set <path>"
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		return "err wallpaper: " + err.Error()
	}
	if !isFile(abs) {
		return "err wallpaper: no such image: " + path
	}
	if !stillExtensions[strings.ToLower(filepath.Ext(abs))] {
		return "err wallpaper: hyprpaper paints stills only (.jpg, .png, .webp, .gif)"
	}
	ensureHyprpaper()
	if err := hyprctlHyprpaper("preload", abs); err != nil {
		return "err wallpaper: preload: " + err.Error()
	}
	// An empty monitor slot means every output: one still for the whole desktop,
	// which is what the picker offers.
	if err := hyprctlHyprpaper("wallpaper", ","+abs); err != nil {
		return "err wallpaper: apply: " + err.Error()
	}
	_ = hyprctlHyprpaper("unload", "unused")
	if err := writeWallState(abs); err != nil {
		return "err wallpaper: " + err.Error()
	}
	d.scheduleTheme()
	return "ok"
}

// restoreWallpaper repaints the still recorded at the last pick on a fresh
// session. hyprpaper keeps no config file and starts with a blank surface, so
// without this a login would sit on the compositor's fallback colour until the
// user picked again. Best effort and silent: no record, no hyprctl, or a file
// that has since moved all mean "leave it blank and wait for a pick".
func (d *daemon) restoreWallpaper() {
	abs := restorableStill()
	if abs == "" {
		return
	}
	ensureHyprpaper()
	_ = hyprctlHyprpaper("preload", abs)
	_ = hyprctlHyprpaper("wallpaper", ","+abs)
}

// restorableStill answers the recorded still worth repainting, or "" when the
// record is absent, empty, or names something hyprpaper cannot paint (a file the
// user moved, or a clip left over from the ryogami era).
func restorableStill() string {
	migrateLegacyWallState()
	data, err := os.ReadFile(wallState())
	if err != nil {
		return ""
	}
	abs := strings.TrimSpace(string(data))
	if abs == "" || !isFile(abs) || !stillExtensions[strings.ToLower(filepath.Ext(abs))] {
		return ""
	}
	return abs
}
