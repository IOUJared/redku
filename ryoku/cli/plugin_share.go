package main

import (
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"ryoku-cli/internal/sys"
	i18n "ryoku-i18n"
)

// plugin_share.go is the way a widget leaves a desktop: `ryoku plugin export`
// copies an installed plugin into a folder you can hand to someone or commit
// to your own repo. It never executes anything from the plugin.

// exportRoot is where exports land: the user's Documents dir when the desktop
// names one, else the home dir, under ryoku-plugins/.
func exportRoot() string {
	if out, err := sys.RunOut("xdg-user-dir", "DOCUMENTS"); err == nil {
		if d := strings.TrimSpace(out); d != "" && d != sys.Home() && sys.Exists(d) {
			return filepath.Join(d, "ryoku-plugins")
		}
	}
	return filepath.Join(sys.Home(), "ryoku-plugins")
}

// installedPluginDir is the directory an installed plugin loads from: a dev
// override first (as discover.sh resolves it), else the install root.
func installedPluginDir(id string) (string, error) {
	for _, r := range pluginListRows() {
		if r.ID == id {
			return r.Dir, nil
		}
	}
	return "", fmt.Errorf(i18n.T("plugin %q is not installed (ryoku plugin list)"), id)
}

func cmdPluginExport(args []string) error {
	id, to := "", ""
	for i := 0; i < len(args); i++ {
		switch {
		case args[i] == "--to":
			i++
			if i >= len(args) {
				return fmt.Errorf(i18n.T("--to needs a directory"))
			}
			to = args[i]
		case strings.HasPrefix(args[i], "-"):
			return fmt.Errorf(i18n.T("unknown flag %q"), args[i])
		default:
			if id != "" {
				return fmt.Errorf(i18n.T("give one plugin id"))
			}
			id = args[i]
		}
	}
	if id == "" {
		return fmt.Errorf(i18n.T("usage: ryoku plugin export <id> [--to <dir>]"))
	}
	dest, err := exportPlugin(id, to)
	if err != nil {
		return err
	}
	fmt.Printf("%s %s -> %s\n", sys.Green(i18n.T("exported")), id, dest)
	return nil
}

// exportPlugin copies an installed plugin to dest (default under exportRoot).
func exportPlugin(id, dest string) (string, error) {
	src, err := installedPluginDir(id)
	if err != nil {
		return "", err
	}
	if _, err := validateManifest(src, map[string]bool{}); err != nil {
		return "", fmt.Errorf(i18n.T("installed plugin %q: %v"), id, err)
	}
	if dest == "" {
		dest = filepath.Join(exportRoot(), id)
	}
	if sys.Exists(filepath.Join(dest, "manifest.json")) {
		return "", fmt.Errorf(i18n.T("%s already holds a plugin; export to another folder"), dest)
	}
	if err := copyPluginTree(src, dest); err != nil {
		return "", err
	}
	return dest, nil
}

// copyPluginTree copies every regular file under src to dest, skipping git
// metadata. Symlinks are refused: the install rules refuse them too, and a
// symlink is how a plugin would reach outside its own folder.
func copyPluginTree(src, dest string) error {
	if err := os.MkdirAll(dest, 0o755); err != nil {
		return err
	}
	return filepath.WalkDir(src, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(src, path)
		if rel == "." {
			return nil
		}
		if d.IsDir() {
			if d.Name() == ".git" {
				return filepath.SkipDir
			}
			return os.MkdirAll(filepath.Join(dest, rel), 0o755)
		}
		if d.Type()&fs.ModeSymlink != 0 {
			return fmt.Errorf(i18n.T("symlink in plugin tree: %s"), rel)
		}
		return sys.CopyFile(path, filepath.Join(dest, rel))
	})
}

// gitCommitAs commits with the plugin author as the identity when git has none
// configured (a fresh desktop rarely does), so the commit carries the author's
// own name; a configured identity wins.
func gitCommitAs(dir, author, subject string) error {
	args := []string{}
	if _, err := gitOut(dir, "config", "user.name"); err != nil {
		name, mail := splitAuthor(author)
		args = append(args, "-c", "user.name="+name, "-c", "user.email="+mail)
	}
	return gitIn(dir, append(args, "commit", "-q", "-m", subject)...)
}

// splitAuthor reads the manifest's `Name <mail>` form; either half may be
// missing, and both fall back to something git accepts.
func splitAuthor(author string) (string, string) {
	name, mail := strings.TrimSpace(author), ""
	if i := strings.Index(name, "<"); i >= 0 {
		mail = strings.Trim(strings.TrimSpace(name[i:]), "<>")
		name = strings.TrimSpace(name[:i])
	}
	if name == "" {
		name = "ryoku"
	}
	if mail == "" {
		mail = strings.ToLower(strings.ReplaceAll(name, " ", "-")) + "@users.noreply.github.com"
	}
	return name, mail
}

func gitIn(dir string, args ...string) error {
	cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	return cmd.Run()
}

func gitOut(dir string, args ...string) (string, error) {
	out, err := exec.Command("git", append([]string{"-C", dir}, args...)...).CombinedOutput()
	return strings.TrimSpace(string(out)), err
}
