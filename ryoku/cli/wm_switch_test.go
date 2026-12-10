package main

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"ryoku-cli/internal/updater"
)

func installFakeWmHost(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	logPath := filepath.Join(dir, "calls")
	body := `#!/bin/sh
printf '%s\n' "$*" >> "$REDKU_HOST_LOG"
case "$2" in
  available)
    [ "$REDKU_HOST_AVAILABLE" = "1" ]
    ;;
  why)
    if [ -n "$REDKU_HOST_REASON" ]; then
      printf '%s\n' "$REDKU_HOST_REASON"
      exit 0
    fi
    exit 3
    ;;
  installed)
    exit 0
    ;;
  *)
    exit 64
    ;;
esac
`
	if err := os.WriteFile(filepath.Join(dir, "redku-host"), []byte(body), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("REDKU_HOST_LOG", logPath)
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	return logPath
}

func TestTargetPackageAvailabilityReportsHostReason(t *testing.T) {
	logPath := installFakeWmHost(t)
	reason := "Redku's Hyprland needs GCC 15 and Void still ships GCC 14."
	t.Setenv("REDKU_HOST_AVAILABLE", "0")
	t.Setenv("REDKU_HOST_REASON", reason)

	err := targetPackageAvailability("hyprland", "redku-desktop-hyprland")
	if err == nil {
		t.Fatal("unavailable target was accepted")
	}
	if !strings.Contains(err.Error(), reason) {
		t.Fatalf("refusal = %q, want host reason %q", err, reason)
	}
	calls, readErr := os.ReadFile(logPath)
	if readErr != nil {
		t.Fatal(readErr)
	}
	want := "pkg available redku-desktop-hyprland\npkg why redku-desktop-hyprland\n"
	if string(calls) != want {
		t.Fatalf("host calls = %q, want %q", calls, want)
	}
}

func TestWmSwitchPackageChecksAndInstallUseHostSeam(t *testing.T) {
	logPath := installFakeWmHost(t)
	t.Setenv("REDKU_HOST_AVAILABLE", "1")

	if err := targetPackageAvailability("hyprland", "redku-desktop-hyprland"); err != nil {
		t.Fatalf("available target refused: %v", err)
	}
	if !packageInstalled("redku-desktop-current") {
		t.Fatal("host-installed package was not detected")
	}
	calls, err := os.ReadFile(logPath)
	if err != nil {
		t.Fatal(err)
	}
	wantCalls := "pkg available redku-desktop-hyprland\npkg installed redku-desktop-current\n"
	if string(calls) != wantCalls {
		t.Fatalf("host calls = %q, want %q", calls, wantCalls)
	}
	wantInstall := []string{
		"redku-host", "pkg", "install", "--overwrite", updater.RyokuOverwriteGlob, "redku-desktop-hyprland",
	}
	if got := wmSwitchInstallArgs("redku-desktop-hyprland"); !reflect.DeepEqual(got, wantInstall) {
		t.Fatalf("switch install = %q, want %q", got, wantInstall)
	}
}
