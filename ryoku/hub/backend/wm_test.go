package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	wm "ryoku-wm"
)

func TestWMListIncludesUnavailableReason(t *testing.T) {
	providers := wm.Providers()
	if len(providers) == 0 {
		t.Fatal("no window-manager provider")
	}
	pkg := wmPackage(providers[0])
	const reason = "This desktop is not packaged for this host yet."

	bin := t.TempDir()
	host := `#!/bin/sh
case "$1:$2:$3" in
  "pkg:available:$REDKU_TEST_AVAILABLE_PACKAGE") exit 0 ;;
  "pkg:why:$REDKU_TEST_UNAVAILABLE_PACKAGE") printf '%s\n' "$REDKU_TEST_UNAVAILABLE_REASON"; exit 0 ;;
  *) exit 1 ;;
esac
`
	if err := os.WriteFile(filepath.Join(bin, "redku-host"), []byte(host), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin)
	t.Setenv("REDKU_TEST_UNAVAILABLE_PACKAGE", pkg)
	t.Setenv("REDKU_TEST_UNAVAILABLE_REASON", reason)

	row := func(t *testing.T) wmProvider {
		t.Helper()
		var listErr error
		out := captureStdout(t, func() { listErr = wmList() })
		if listErr != nil {
			t.Fatal(listErr)
		}
		var rows []wmProvider
		if err := json.Unmarshal([]byte(out), &rows); err != nil {
			t.Fatalf("decode wm list: %v\n%s", err, out)
		}
		for _, r := range rows {
			if r.Package == pkg {
				return r
			}
		}
		t.Fatalf("provider row for %q missing in %s", pkg, out)
		return wmProvider{}
	}

	// The host has no package for the one provider: it stays listed as a target,
	// with the host's reason, but cannot be selected.
	t.Setenv("REDKU_TEST_AVAILABLE_PACKAGE", "redku-desktop-absent")
	unavailable := row(t)
	if unavailable.Available {
		t.Fatalf("unavailable provider %q marked available", unavailable.Name)
	}
	if unavailable.Selectable {
		t.Fatalf("unavailable, undeployed provider %q marked selectable", unavailable.Name)
	}
	if unavailable.Reason != reason {
		t.Fatalf("unavailable provider reason = %q, want %q", unavailable.Reason, reason)
	}

	// A published package makes the same row selectable with no reason.
	t.Setenv("REDKU_TEST_AVAILABLE_PACKAGE", pkg)
	available := row(t)
	if !available.Available {
		t.Fatalf("available provider %q marked unavailable", available.Name)
	}
	if !available.Selectable {
		t.Fatalf("available provider %q marked unselectable", available.Name)
	}
	if available.Reason != "" {
		t.Fatalf("available provider reason = %q, want empty", available.Reason)
	}
}

func TestWMSelectableAcceptsPackageOrDeployment(t *testing.T) {
	tests := []struct {
		name             string
		packageAvailable bool
		deployed         bool
		want             bool
	}{
		{name: "published package", packageAvailable: true, want: true},
		{name: "checkout deployment", deployed: true, want: true},
		{name: "package and deployment", packageAvailable: true, deployed: true, want: true},
		{name: "neither", want: false},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			if got := wmSelectable(tt.packageAvailable, tt.deployed); got != tt.want {
				t.Fatalf("wmSelectable(%t, %t) = %t, want %t", tt.packageAvailable, tt.deployed, got, tt.want)
			}
		})
	}
}
