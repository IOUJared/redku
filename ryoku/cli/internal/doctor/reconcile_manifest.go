package doctor

import (
	"encoding/json"
	"fmt"
	"strings"

	"ryoku-cli/internal/host"
	"ryoku-cli/internal/sys"

	i18n "ryoku-i18n"
)

// packageIntegrity answers `redku verify`: does the installed redku-desktop
// package still match the files its package manager wrote? Redku ships one
// local package, so there is no served release to compare against; the honest
// check is the package's own file manifest.
type packageIntegrity struct {
	Package string   `json:"package"`
	Version string   `json:"version"`
	Checked bool     `json:"checked"`
	Missing []string `json:"missing,omitempty"`
	Altered []string `json:"altered,omitempty"`
	Detail  string   `json:"detail,omitempty"`
}

func (r packageIntegrity) clean() bool {
	return r.Checked && len(r.Missing) == 0 && len(r.Altered) == 0
}

// verifyRunOut runs the package manager's file check; a var so tests drive it.
var verifyRunOut = sys.RunOut

// verifyPackage checks the files of name with the host package manager.
func verifyPackage(name string) (packageIntegrity, error) {
	manager, err := doctorPackageManager()
	if err != nil {
		return packageIntegrity{}, err
	}
	report := packageIntegrity{Package: name}
	if version, err := host.Default().PackageVersion(name); err == nil {
		report.Version = version
	}
	switch manager {
	case host.Pacman:
		out, runErr := verifyRunOut("pacman", "-Qkk", name)
		report.Missing, report.Altered, report.Detail = parsePacmanVerify(out)
		report.Checked = runErr == nil || len(report.Missing)+len(report.Altered) > 0
	case host.DNF:
		out, runErr := verifyRunOut("rpm", "-V", name)
		report.Missing, report.Altered, report.Detail = parseRPMVerify(out)
		report.Checked = runErr == nil || len(report.Missing)+len(report.Altered) > 0
	case host.XBPS:
		out, runErr := verifyRunOut("xbps-pkgdb", "-m", "files", name)
		report.Missing, report.Altered, report.Detail = parseXBPSVerify(out)
		report.Checked = runErr == nil || len(report.Missing)+len(report.Altered) > 0
	default:
		report.Detail = i18n.T("this package manager cannot verify installed files")
	}
	if !report.Checked && report.Detail == "" {
		report.Detail = i18n.T("the file check could not run")
	}
	return report, nil
}

// parsePacmanVerify reads `pacman -Qkk` output. A mismatch row is
// "<name>: <path> (<what>)"; the summary row names the totals.
func parsePacmanVerify(out string) (missing, altered []string, detail string) {
	for _, line := range strings.Split(out, "\n") {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		path, reason, ok := strings.Cut(line, " (")
		if !ok {
			if strings.Contains(line, "total files") {
				detail = line
			}
			continue
		}
		path = strings.TrimSpace(path)
		if i := strings.Index(path, ": "); i >= 0 {
			path = path[i+2:]
		}
		reason = strings.TrimSuffix(strings.TrimSpace(reason), ")")
		switch {
		case strings.Contains(reason, "No such file"):
			missing = append(missing, path)
		default:
			altered = append(altered, i18n.Tf("%s (%s)", path, reason))
		}
	}
	return missing, altered, detail
}

// parseRPMVerify reads `rpm -V` output: one row per disagreement, with a
// leading attribute string and "missing" for a vanished file.
func parseRPMVerify(out string) (missing, altered []string, detail string) {
	for _, line := range strings.Split(out, "\n") {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		if strings.HasPrefix(line, "missing") {
			missing = append(missing, strings.TrimSpace(strings.TrimPrefix(line, "missing")))
			continue
		}
		altered = append(altered, line)
	}
	return missing, altered, detail
}

// parseXBPSVerify reads `xbps-pkgdb -m files` output: "<pkg>: <path>: <what>".
func parseXBPSVerify(out string) (missing, altered []string, detail string) {
	for _, line := range strings.Split(out, "\n") {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		fields := strings.SplitN(line, ": ", 3)
		if len(fields) < 3 {
			detail = line
			continue
		}
		path, what := strings.TrimSpace(fields[1]), strings.TrimSpace(fields[2])
		if strings.Contains(strings.ToLower(what), "missing") || strings.Contains(strings.ToLower(what), "not found") {
			missing = append(missing, path)
			continue
		}
		altered = append(altered, i18n.Tf("%s (%s)", path, what))
	}
	return missing, altered, detail
}

// Verify answers `redku verify`: check the installed redku-desktop package's
// files against the package database. It changes nothing, so two machines can
// be compared line by line. --json emits the same report for scripts and the
// Hub.
func Verify(args []string) error {
	asJSON := false
	for _, a := range args {
		switch a {
		case "--json":
			asJSON = true
		case "-h", "--help":
			fmt.Println(i18n.T("Usage: redku verify [--json]\n\n  Check the installed redku-desktop package's files against the package database."))
			return nil
		default:
			return fmt.Errorf(i18n.T("unknown argument: %s (try --help)"), a)
		}
	}
	r, err := verifyPackage("redku-desktop")
	if err != nil {
		return err
	}
	if asJSON {
		b, err := json.MarshalIndent(r, "", "  ")
		if err != nil {
			return err
		}
		fmt.Println(string(b))
		return nil
	}
	if r.Version == "" && !r.Checked {
		fmt.Println("  " + sys.Dim(i18n.T("redku-desktop is not installed here (the desktop runs from a checkout)")))
		return nil
	}
	version := r.Version
	if version == "" {
		version = i18n.T("unknown version")
	}
	fmt.Printf("  %s %s\n", sys.Bold(i18n.T("package")), sys.Dim(i18n.Tf("%s %s", r.Package, version)))
	if len(r.Missing) > 0 {
		fmt.Printf("  %s %s\n", sys.Amber("!"), i18n.Tf("missing (%d)", len(r.Missing)))
		names(r.Missing)
	}
	if len(r.Altered) > 0 {
		fmt.Printf("  %s %s\n", sys.Amber("!"), i18n.Tf("altered (%d)", len(r.Altered)))
		names(r.Altered)
	}
	switch {
	case !r.Checked:
		fmt.Println("  " + sys.Dim(i18n.Tf("%s: %s", i18n.T("not checked"), r.Detail)))
	case r.clean():
		fmt.Println("  " + sys.Green("✓") + " " + i18n.T("every installed file matches the package database"))
	default:
		fmt.Println("      " + sys.Brand("↳ "+i18n.T("reinstall redku-desktop to restore its files")))
	}
	return nil
}

// names prints a package list as wrapped, dimmed continuation rows under its
// section glyph, the way doctor prints a finding's detail. A long list is
// capped so the report stays a summary; `--json` carries the whole set.
func names(pkgs []string) {
	shown := pkgs
	if len(pkgs) > 12 {
		shown = pkgs[:12]
	}
	line := strings.Join(shown, ", ")
	if extra := len(pkgs) - len(shown); extra > 0 {
		line += i18n.Tf(", and %d more", extra)
	}
	fmt.Println(sys.Dim(sys.Wrap(line, sys.TermWidth(), "      ")))
}
