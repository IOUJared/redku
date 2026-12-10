package updater

import (
	"os"
	"path/filepath"
	"testing"
)

// Every test in this package runs against a throwaway runtime and state dir:
// the run-state, the answer and secret channels and the update log all live
// there, and a test reaching the developer's real ones leaves the Hub showing
// a phantom update.
func TestMain(m *testing.M) {
	dir, err := os.MkdirTemp("", "redku-updater-test-")
	if err != nil {
		panic(err)
	}
	os.Setenv("XDG_RUNTIME_DIR", dir)
	os.Setenv("XDG_STATE_HOME", dir)
	os.Setenv("REDKU_UPDATE_UI", "")
	// Materialize also seeds the account, and HOME is the developer's here
	os.Setenv("REDKU_SHARE_ROOT", dir)
	os.Unsetenv("REDKU_SYSTEM_RICES_DIR")
	accountRepo = func() string { return "" }
	code := m.Run()
	os.RemoveAll(dir)
	os.Exit(code)
}

// writeFile writes body at path, creating parent directories.
func writeFile(t *testing.T, path, body string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(body), 0o644); err != nil {
		t.Fatal(err)
	}
}
