package main

import (
	"encoding/json"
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

// hyprpaperRunning is a process check: hyprctl's hyprpaper IPC no longer
// matches hyprpaper 0.8's Hyprwire socket (every request answers "invalid
// hyprpaper request"), so painting goes through a config file instead.
func hyprpaperRunning() bool {
	return exec.Command("pgrep", "-x", "hyprpaper").Run() == nil
}

func hyprpaperConf() string { return filepath.Join(stateDir(), "hyprpaper.conf") }

func wallpaperMonitors() []string {
	out, err := exec.Command("hyprctl", "monitors", "-j").Output()
	var names []string
	if err == nil {
		var mons []struct {
			Name string `json:"name"`
		}
		if jerr := json.Unmarshal(out, &mons); jerr == nil {
			for _, m := range mons {
				if m.Name != "" {
					names = append(names, m.Name)
				}
			}
		}
	}
	if len(names) == 0 {
		names = []string{""}
	}
	return names
}

func writeHyprpaperConf(img string) error {
	if err := os.MkdirAll(stateDir(), 0o755); err != nil {
		return err
	}
	var b strings.Builder
	for _, m := range wallpaperMonitors() {
		fmt.Fprintf(&b, "wallpaper {\n    monitor = %s\n    path = %s\n}\n", m, img)
	}
	return os.WriteFile(hyprpaperConf(), []byte(b.String()), 0o644)
}

func spawnHyprpaper() error {
	cmd := exec.Command("hyprpaper")
	if _, err := os.Stat(hyprpaperConf()); err == nil {
		cmd.Args = append(cmd.Args, "-c", hyprpaperConf())
	}
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	cmd.Stdout, cmd.Stderr = nil, nil
	if err := cmd.Start(); err != nil {
		return err
	}
	go cmd.Wait()
	return nil
}

func restartHyprpaper() error {
	// A fresh instance cannot bind the socket while the old one is still
	// exiting, so wait for the process to actually go (SIGKILL as backstop)
	// before spawning its replacement.
	_ = exec.Command("pkill", "-x", "hyprpaper").Run()
	for i := 0; i < 20 && hyprpaperRunning(); i++ {
		time.Sleep(100 * time.Millisecond)
	}
	if hyprpaperRunning() {
		_ = exec.Command("pkill", "-9", "-x", "hyprpaper").Run()
		for i := 0; i < 20 && hyprpaperRunning(); i++ {
			time.Sleep(100 * time.Millisecond)
		}
	}
	return spawnHyprpaper()
}

// ensureHyprpaper starts hyprpaper detached (with the daemon's config when
// one is recorded) and waits for the process. Best effort.
func ensureHyprpaper() {
	if hyprpaperRunning() {
		return
	}
	_ = spawnHyprpaper()
	for i := 0; i < 20; i++ {
		if hyprpaperRunning() {
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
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
	if err := writeWallState(abs); err != nil {
		return "err wallpaper: " + err.Error()
	}
	if err := writeHyprpaperConf(abs); err != nil {
		return "err wallpaper: " + err.Error()
	}
	if err := restartHyprpaper(); err != nil {
		return "err wallpaper: " + err.Error()
	}
	d.scheduleTheme()
	return "ok"
}

// restoreWallpaper repaints the still recorded at the last pick on a fresh
// session by writing the daemon hyprpaper config and restarting it. Best
// effort and silent: no record, or a file that has since moved, means
// "leave it blank and wait for a pick".
func (d *daemon) restoreWallpaper() {
	abs := restorableStill()
	if abs == "" {
		return
	}
	if err := writeHyprpaperConf(abs); err == nil {
		_ = restartHyprpaper()
	}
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
