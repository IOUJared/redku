package updater

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"ryoku-cli/internal/host"
	"ryoku-cli/internal/limineefi"
	"ryoku-cli/internal/sys"
	i18n "ryoku-i18n"
)

// The boot guard escalates a --system update whose next boots never bring the
// desktop up. The pieces:
//
//   - the update arms it: pendingFile records the versions, snapshot, and
//     current boot, only when redku-desktop actually changed.
//   - the shell daemon records a good boot after its crash window.
//   - redku-boot-guard.service judges the boot that just ended, never the one
//     currently starting. On the second completed boot without a good marker it
//     points the boot menu at the pre-update snapshot and leaves a notice the
//     doctor surfaces. That is the last resort: the packages themselves are not
//     moved back, because this install has no earlier release to move to.
//
// Nothing here needs the user session, so it works when the session is what
// broke.
// The guard's on-disk state. Vars, not consts, so a test can point them at a
// temp dir instead of /var/lib, /boot, and efivarfs.
var (
	pendingFile   = "/var/lib/redku/update-pending.json"
	bootOKDir     = "/var/lib/redku/boot"
	noticeFile    = "/var/lib/redku/boot/notice.json"
	limineConf    = "/boot/limine.conf"
	restoreMarker = "/run/lock/limine-snapper-restore.lock"
	limineEFIVars = limineefi.EFIVarsDir
)

var effectiveUID = os.Geteuid

var (
	readBootID        = bootID
	removePendingFile = os.Remove
)

type pendingUpdate struct {
	From string `json:"from"`
	To   string `json:"to"`
	// Snapshot is the pre-update snapshot the boot menu falls back to.
	Snapshot    string `json:"snapshot,omitempty"`
	ArmedBoot   string `json:"armedBoot"`
	CheckedBoot string `json:"checkedBoot,omitempty"`
	Boots       int    `json:"boots"`
	At          string `json:"at"`
}

// bootNotice is what the doctor shows after the guard acted.
type bootNotice struct {
	Action   string `json:"action"` // snapshot-default, snapshot-failed, snapshot-restored
	From     string `json:"from"`
	To       string `json:"to"`
	Snapshot string `json:"snapshot,omitempty"`
	Detail   string `json:"detail,omitempty"`
	At       string `json:"at"`
}

func bootID() string {
	b, err := os.ReadFile("/proc/sys/kernel/random/boot_id")
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(b))
}

// provenAfter reports whether any session recorded a good boot other than the
// one the update ran in; arming clears older records.
func provenAfter(armedBoot string) bool {
	matches, _ := filepath.Glob(filepath.Join(bootOKDir, "ok-*"))
	for _, match := range matches {
		body, err := os.ReadFile(match)
		if id := strings.TrimSpace(string(body)); err == nil && id != "" && id != armedBoot {
			return true
		}
	}
	return false
}

func writePendingUpdate(p pendingUpdate) error {
	body, err := json.MarshalIndent(p, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(pendingFile, append(body, '\n'), 0o644)
}

// armBootGuard is called after a --system run's package transactions.
// REDKU_UPDATE_FROM carries the installed redku-desktop version the run read
// before the system lane moved it; the marker is written only when that version
// actually changed.
func armBootGuard(snapshot string) {
	if sys.ResolveRepo() != "" {
		return
	}
	from := strings.TrimSpace(os.Getenv("REDKU_UPDATE_FROM"))
	to := sys.InstalledVersion()
	if from == "" || to == "" || from == to {
		return
	}
	armedBoot := readBootID()
	p := pendingUpdate{
		From:        from,
		To:          to,
		Snapshot:    snapshot,
		ArmedBoot:   armedBoot,
		CheckedBoot: armedBoot,
		At:          time.Now().UTC().Format(time.RFC3339),
	}
	b, _ := json.MarshalIndent(p, "", "  ")
	if matches, _ := filepath.Glob(filepath.Join(bootOKDir, "ok-*")); len(matches) > 0 {
		_ = sys.Sudo(append([]string{"rm", "-f"}, matches...)...)
	}
	if err := sys.WriteRootFile(pendingFile, string(b)+"\n", "0644"); err != nil {
		fmt.Fprintf(os.Stderr, i18n.T("note: boot guard not armed: %v\n"), err)
		return
	}
	progress.logf(i18n.T("Boot guard armed: %s -> %s"), from, to)
}

// BootGuard is `redku boot-guard`, run as root by redku-boot-guard.service.
func BootGuard(args []string) error {
	if effectiveUID() != 0 {
		return fmt.Errorf(i18n.T("redku boot-guard runs as root (redku-boot-guard.service)"))
	}
	if len(args) > 0 {
		switch args[0] {
		case "--disarm":
			return disarmBootGuard(i18n.T("disarmed by hand"))
		case "--restored":
			return restoreBootMenuDefault()
		}
	}
	raw, err := os.ReadFile(pendingFile)
	if err != nil {
		return nil // nothing pending
	}
	var p pendingUpdate
	if err := json.Unmarshal(raw, &p); err != nil {
		_ = os.Remove(pendingFile)
		return nil
	}
	if provenAfter(p.ArmedBoot) {
		fmt.Printf(i18n.T("boot guard: %s came up after the update; disarmed\n"), p.To)
		return disarmBootGuard("")
	}
	current := readBootID()
	previous := p.CheckedBoot
	if previous == "" {
		previous = p.ArmedBoot
	}
	if current == "" || current == previous {
		return nil
	}
	p.CheckedBoot = current
	if previous == "" || previous == p.ArmedBoot {
		return writePendingUpdate(p)
	}
	p.Boots++
	if err := writePendingUpdate(p); err != nil {
		return err
	}
	fmt.Printf(i18n.T("boot guard: boot %d after %s -> %s without the desktop coming up\n"), p.Boots, p.From, p.To)
	if p.Boots < 2 {
		return nil
	}
	// The second failed boot is the last resort: send the boot menu to the
	// pre-update snapshot. There is no earlier release on this install to move
	// the packages back to.
	return pointBootMenuAtSnapshot(p)
}

func disarmBootGuard(why string) error {
	if err := removePendingFile(pendingFile); err != nil && !os.IsNotExist(err) {
		return fmt.Errorf(i18n.T("boot guard: could not disarm: %w"), err)
	}
	if why != "" {
		fmt.Println("boot guard:", why)
	}
	return nil
}

// pointBootMenuAtSnapshot makes the pre-update snapshot the default boot entry
// after two boots failed to bring the desktop up.
func pointBootMenuAtSnapshot(p pendingUpdate) error {
	if updatePackageManager() == host.DNF {
		return grubBootSnapshot(p)
	}
	if p.Snapshot == "" {
		return writeNotice(bootNotice{Action: "snapshot-failed", From: p.From, To: p.To, Detail: "no pre-update snapshot to boot; restore from the Limine Snapshots menu by hand", At: now()})
	}
	raw, err := os.ReadFile(limineConf)
	if err != nil {
		return err
	}
	entry := snapshotEntryPath(string(raw), p.Snapshot)
	if entry == "" {
		return writeNotice(bootNotice{Action: "snapshot-failed", From: p.From, To: p.To, Snapshot: p.Snapshot, Detail: "snapshot " + p.Snapshot + " has no boot entry; restore from the Limine Snapshots menu by hand", At: now()})
	}
	if err := setLimineDefault(raw, entry); err != nil {
		return err
	}
	if err := clearLimineLastBootedEntry(); err != nil {
		return err
	}
	_ = os.Remove(pendingFile)
	return writeNotice(bootNotice{Action: "snapshot-default", From: p.From, To: p.To, Snapshot: p.Snapshot,
		Detail: "two boots failed after the update, so the boot menu now defaults to pre-update snapshot " + p.Snapshot + ". Boot it, then run `sudo limine-snapper-restore` to make it permanent, and `sudo redku boot-guard --disarm` clears this.",
		At:     now()})
}

// grubBootSnapshot sends the next boot, once, to the pre-update snapshot's look
// entry. It never restores unattended: the user sees the system from before
// the update and keeps it with `sudo redku boot-menu restore`, and a boot after
// that one without a decision is back on the updated system.
func grubBootSnapshot(p pendingUpdate) error {
	_ = os.Remove(pendingFile)
	fail := func(detail string) error {
		return writeNotice(bootNotice{Action: "snapshot-failed", From: p.From, To: p.To,
			Snapshot: p.Snapshot, Detail: detail, At: now()})
	}
	if p.Snapshot == "" {
		return fail(i18n.T("no pre-update snapshot to boot; `redku rollback` shows how to recover from another one"))
	}
	if !strings.Contains(readText(snapshotMenuCfg()), " --id redku-snapshot-"+p.Snapshot+" ") {
		return fail(fmt.Sprintf(i18n.T("pre-update snapshot %s is not in the boot menu; `redku rollback %s` shows how to recover"), p.Snapshot, p.Snapshot))
	}
	if err := sys.Run("grub2-reboot", snapshotEntryID(p.Snapshot)); err != nil {
		return fail(fmt.Sprintf(i18n.T("could not send the next boot to snapshot %s: %v; `redku rollback %s` shows how to recover"), p.Snapshot, err, p.Snapshot))
	}
	return writeNotice(bootNotice{Action: "snapshot-default", From: p.From, To: p.To, Snapshot: p.Snapshot,
		Detail: fmt.Sprintf(i18n.T("two boots failed after the update, so the next boot opens pre-update snapshot %s read-only. If it works, `sudo redku boot-menu restore` there keeps it."), p.Snapshot),
		At:     now()})
}

func restoreBootMenuDefault() error {
	if updatePackageManager() == host.DNF {
		return nil
	}
	rawMarker, err := os.ReadFile(restoreMarker)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	if strings.TrimSpace(string(rawMarker)) != "restored" {
		return nil
	}
	raw, err := os.ReadFile(limineConf)
	if err != nil {
		return err
	}
	entry := firstKernelEntryPath(string(raw))
	if entry == "" {
		return errors.New(i18n.T("the Redku Linux menu has no kernel entry"))
	}
	if err := setLimineDefault(raw, entry); err != nil {
		return err
	}
	if err := clearLimineLastBootedEntry(); err != nil {
		return err
	}
	fmt.Printf(i18n.T("boot guard: snapshot restore complete; Limine now defaults to %s\n"), entry)
	return nil
}

func setLimineDefault(raw []byte, entry string) error {
	lines := strings.Split(string(raw), "\n")
	found := false
	for i, line := range lines {
		trimmed := strings.TrimSpace(line)
		if !strings.HasPrefix(trimmed, "default_entry:") {
			continue
		}
		indent := line[:len(line)-len(strings.TrimLeft(line, " \t"))]
		lines[i] = indent + "default_entry: " + entry
		found = true
	}
	if !found {
		return errors.New(i18n.T("Limine config has no default_entry setting"))
	}
	return os.WriteFile(limineConf, []byte(strings.Join(lines, "\n")), 0o644)
}

func clearLimineLastBootedEntry() error {
	return limineefi.ClearLastBootedEntry(limineEFIVars)
}

// snapshotEntryPath follows the generated menu hierarchy so nested snapshot
// entries retain their Redku Linux parent.
func snapshotEntryPath(conf, id string) string {
	want := "subvol=/@snapshots/" + id + "/snapshot"
	var path []string
	for _, raw := range strings.Split(conf, "\n") {
		depth, name, ok := limineEntry(raw)
		if ok {
			if depth <= len(path) {
				path = path[:depth-1]
			}
			if depth != len(path)+1 {
				path = nil
				continue
			}
			path = append(path, name)
			continue
		}
		if !strings.HasPrefix(strings.TrimSpace(raw), "cmdline:") || !strings.Contains(raw, want) {
			continue
		}
		snapshots := -1
		for i, component := range path {
			if limineUnescape(component) == "Snapshots" {
				snapshots = i
				break
			}
		}
		if snapshots < 0 || len(path) != snapshots+3 {
			continue
		}
		if snapshots == 0 || snapshots == 1 && limineUnescape(path[0]) == "Redku Linux" {
			return limineEntryPath(path)
		}
	}
	return ""
}

func firstKernelEntryPath(conf string) string {
	inRyoku := false
	var root string
	for _, raw := range strings.Split(conf, "\n") {
		depth, name, ok := limineEntry(raw)
		if !ok {
			continue
		}
		switch depth {
		case 1:
			inRyoku = limineUnescape(name) == "Redku Linux"
			root = name
		case 2:
			if inRyoku && limineUnescape(name) != "Snapshots" {
				return limineEntryPath([]string{root, name})
			}
		}
	}
	return ""
}

func limineEntry(raw string) (int, string, bool) {
	line := strings.TrimSpace(raw)
	depth := 0
	for depth < len(line) && line[depth] == '/' {
		depth++
	}
	if depth == 0 {
		return 0, "", false
	}
	name := strings.TrimSpace(line[depth:])
	return depth, name, name != ""
}

func limineEntryPath(components []string) string {
	escaped := make([]string, len(components))
	for i, component := range components {
		escaped[i] = limineEscape(limineUnescape(component))
	}
	return strings.Join(escaped, "/")
}

func limineUnescape(name string) string {
	var out strings.Builder
	out.Grow(len(name))
	for i := 0; i < len(name); i++ {
		if name[i] == '\\' && i+1 < len(name) && (name[i+1] == '\\' || name[i+1] == '/' || name[i+1] == '#') {
			i++
		}
		out.WriteByte(name[i])
	}
	return out.String()
}

func limineEscape(name string) string {
	var out strings.Builder
	out.Grow(len(name))
	for i := range len(name) {
		if name[i] == '\\' || name[i] == '/' || name[i] == '#' {
			out.WriteByte('\\')
		}
		out.WriteByte(name[i])
	}
	return out.String()
}

func writeNotice(n bootNotice) error {
	b, _ := json.MarshalIndent(n, "", "  ")
	_ = os.MkdirAll(bootOKDir, 0o1777)
	fmt.Println("boot guard:", n.Action, n.Detail)
	return os.WriteFile(noticeFile, append(b, '\n'), 0o644)
}

func now() string { return time.Now().UTC().Format(time.RFC3339) }

// BootNotice reads the guard's last notice, or nil.
func BootNotice() *bootNotice {
	b, err := os.ReadFile(noticeFile)
	if err != nil {
		return nil
	}
	var n bootNotice
	if json.Unmarshal(b, &n) != nil {
		return nil
	}
	return &n
}
