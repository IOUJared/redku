package host

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// ErrRepoAbsent reports that no Redku package repository is configured. A
// Redku box installs one local package and publishes nothing, so this is always
// the answer; the command stays because the dev deploy probes it.
var ErrRepoAbsent = errors.New("no Redku package repository is configured")

// Repo answers the package-repository probe. Redku has no published channel, so
// `repo channel` always reports absent (exit 4); the upstream verbs that moved
// a box between channels are gone.
func (a *App) Repo(args []string) int {
	if len(args) != 1 || args[0] != "channel" {
		return ExitUsage
	}
	return ExitAbsent
}

// PackageVersion reports the installed version of name, in the package
// manager's own format.
func (a *App) PackageVersion(name string) (string, error) {
	manager, err := a.PackageManager()
	if err != nil {
		return "", err
	}
	version, ok := a.installedVersion(manager, name)
	if !ok {
		return "", ErrRepoAbsent
	}
	return version, nil
}

func (a *App) installedVersion(manager PackageManager, name string) (string, bool) {
	command, args := "pacman", []string{"-Q", name}
	if manager == XBPS {
		command, args = "xbps-query", []string{"-p", "pkgver", name}
	} else if manager == DNF {
		command, args = "rpm", []string{"-q", "--whatprovides", "--qf", "%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n", name}
	}
	result := a.query(command, args...)
	if result.Code != 0 {
		return "", false
	}
	value := strings.TrimSpace(result.Output)
	if manager == DNF {
		value = normalizeRPMEVR(value)
	}
	if manager == Pacman {
		value = strings.TrimSpace(strings.TrimPrefix(value, name+" "))
	} else if manager == XBPS {
		value = strings.TrimSpace(strings.TrimPrefix(value, name+"-"))
	}
	return value, value != ""
}

func commandError(name string, args []string, result Result) error {
	detail := strings.TrimSpace(result.Output)
	if detail == "" {
		detail = fmt.Sprintf("exit %d", result.Code)
	}
	return fmt.Errorf("%s: %s", strings.Join(append([]string{name}, args...), " "), detail)
}

// replaceFile replaces path whole, atomically, at the given mode.
func replaceFile(path, body string, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(filepath.Dir(path), ".redku-repo-*")
	if err != nil {
		return err
	}
	name := tmp.Name()
	defer os.Remove(name)
	if _, err := tmp.WriteString(body); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Chmod(mode); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return os.Rename(name, path)
}
