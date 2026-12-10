package doctor

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"ryoku-cli/internal/host"
)

func stubDoctorDNF(t *testing.T) {
	t.Helper()
	oldManager := doctorPackageManager
	doctorPackageManager = func() (host.PackageManager, error) { return host.DNF, nil }
	t.Setenv("REDKU_HOST_PKGMGR", "dnf")
	t.Cleanup(func() {
		doctorPackageManager = oldManager
	})
}

func assertNoForeignPackageAdvice(t *testing.T, result recResult) {
	t.Helper()
	text := strings.ToLower(result.detail + " " + result.remedy)
	for _, forbidden := range []string{"pacman", "aur", "limine", "xbps"} {
		if strings.Contains(text, forbidden) {
			t.Errorf("Fedora result mentions %q: %+v", forbidden, result)
		}
	}
}

func TestFedoraSnapperPlanCreatesTheLayoutOnBtrfs(t *testing.T) {
	outcome, _ := planSnapper(snapperState{manager: host.DNF, rootIsBtrfs: true, snapperInstalled: true})
	if outcome != snapperCreate {
		t.Fatalf("outcome = %v, want snapperCreate", outcome)
	}
}

func TestFedoraSnapperProblemsNameSysconfigAndNoForeignTools(t *testing.T) {
	outcome, problems := planSnapper(snapperState{
		manager: host.DNF, rootIsBtrfs: true, configExists: true, snapperInstalled: true,
		snapshotsExists: true, snapshotsIsSubvol: true, snapshotsMode: 0o750,
		confdExists: true, confdContents: `SNAPPER_CONFIGS=""`,
	})
	if outcome != snapperWarnInconsistent || len(problems) != 1 {
		t.Fatalf("outcome = %v, problems = %q", outcome, problems)
	}
	if !strings.Contains(problems[0], "/etc/sysconfig/snapper") {
		t.Fatalf("problem = %q, want the Fedora sysconfig path", problems[0])
	}
	assertNoForeignPackageAdvice(t, recResult{detail: strings.Join(problems, "; ")})
}

func TestFedoraSnapperPlanMovesANestedSnapshotsSubvolume(t *testing.T) {
	outcome, _ := planSnapper(snapperState{
		manager: host.DNF, rootIsBtrfs: true, configExists: true, snapperInstalled: true,
		snapshotsExists: true, snapshotsIsSubvol: true, snapshotsNested: true, snapshotsMode: 0o750,
	})
	if outcome != snapperMoveSnapshots {
		t.Fatalf("outcome = %v, want snapperMoveSnapshots", outcome)
	}
}

func TestFedoraSnapperFlagsSnapshotsMountedFromInsideTheRoot(t *testing.T) {
	outcome, problems := planSnapper(snapperState{
		manager: host.DNF, rootIsBtrfs: true, configExists: true, snapperInstalled: true,
		snapshotsExists: true, snapshotsIsSubvol: true, snapshotsMountedInRoot: true, snapshotsMode: 0o750,
	})
	if outcome != snapperWarnInconsistent || len(problems) != 1 || !strings.Contains(problems[0], "inside the root") {
		t.Fatalf("outcome = %v, problems = %q", outcome, problems)
	}
}

func TestInsideSubvol(t *testing.T) {
	for _, c := range []struct {
		sub, parent string
		want        bool
	}{
		{"/root/.snapshots", "/root", true},
		{"/.snapshots", "/root", false},
		{"/rootfs/.snapshots", "/root", false},
		{"/.snapshots", "/", false},
		{"/.snapshots", "", false},
	} {
		if got := insideSubvol(c.sub, c.parent); got != c.want {
			t.Errorf("insideSubvol(%q, %q) = %v, want %v", c.sub, c.parent, got, c.want)
		}
	}
}

func TestSnapshotsFstabLineFollowsTheRootEntry(t *testing.T) {
	fstab := "# comment\n" +
		"UUID=ab / btrfs subvol=root,compress=zstd:1,x-systemd.device-timeout=0 0 0\n" +
		"UUID=cd /boot ext4 defaults 1 2\n"
	want := "UUID=ab /.snapshots btrfs subvol=.snapshots,compress=zstd:1,x-systemd.device-timeout=0 0 0"
	if got := snapshotsFstabLine(fstab); got != want {
		t.Fatalf("line = %q, want %q", got, want)
	}
	if got := snapshotsFstabLine("UUID=ab / btrfs subvolid=256,compress=zstd:1 0 0\n"); got != "" {
		t.Fatalf("root without subvol= gave %q, want none", got)
	}
	if got := snapshotsFstabLine("UUID=ab / ext4 defaults 1 1\n"); got != "" {
		t.Fatalf("ext4 root gave %q, want none", got)
	}
}

func TestFstabMountsIgnoresComments(t *testing.T) {
	fstab := "#UUID=ab /.snapshots btrfs subvol=.snapshots 0 0\nUUID=ab / btrfs subvol=root 0 0\n"
	if fstabMounts(fstab, "/.snapshots") {
		t.Fatal("a commented entry counted as a mount")
	}
	if !fstabMounts(fstab, "/") {
		t.Fatal("the root entry was not found")
	}
}

func TestFedoraBootGuardUsesSystemdUnit(t *testing.T) {
	stubDoctorDNF(t)
	oldInstalled := doctorPackageInstalled
	oldCheckout, oldShipped := bootGuardCheckout, bootGuardShipped
	oldWritable, oldService := bootGuardWritable, doctorService
	doctorPackageInstalled = func(name string) bool { return name == "redku-desktop" }
	bootGuardCheckout = func() bool { return false }
	bootGuardShipped = func(manager host.PackageManager) bool { return manager == host.DNF }
	bootGuardWritable = func() bool { return false }
	doctorService = func(args ...string) int { return host.ExitFalse }
	t.Cleanup(func() {
		doctorPackageInstalled = oldInstalled
		bootGuardCheckout, bootGuardShipped = oldCheckout, oldShipped
		bootGuardWritable, doctorService = oldWritable, oldService
	})

	result := reconcileBootGuard(true)
	if result.status != recWouldFix || !strings.Contains(result.remedy, "systemctl enable redku-boot-guard.service") {
		t.Fatalf("boot guard result = %+v", result)
	}
	assertNoForeignPackageAdvice(t, result)
}

func TestFedoraPendingConfigAndOrphanAdvice(t *testing.T) {
	stubDoctorDNF(t)
	oldFind, oldOrphans := doctorFindPendingConfig, doctorOrphans
	doctorFindPendingConfig = func(pattern string) []string {
		if pattern == "*.rpmnew" {
			return []string{"/etc/example.conf.rpmnew"}
		}
		return nil
	}
	doctorOrphans = func() ([]string, error) { return []string{"unused-package"}, nil }
	t.Cleanup(func() {
		doctorFindPendingConfig, doctorOrphans = oldFind, oldOrphans
	})

	pending := reconcilePacnew(true)
	if pending.status != recWarn || !strings.Contains(pending.detail, ".rpmnew") {
		t.Fatalf("pending result = %+v", pending)
	}
	assertNoForeignPackageAdvice(t, pending)

	orphans := reconcileOrphans(true)
	if orphans.status != recNote || !strings.Contains(orphans.remedy, "autoremove") {
		t.Fatalf("orphan result = %+v", orphans)
	}
	assertNoForeignPackageAdvice(t, orphans)
}

func TestFedoraNvidiaStaysOnNouveauWithManualRPMFusionAdvice(t *testing.T) {
	stubDoctorDNF(t)
	oldManager, oldPCI, oldModule := nvidiaPackageManager, nvidiaPCIOutput, nvidiaModuleDir
	nvidiaPackageManager = func() host.PackageManager { return host.DNF }
	nvidiaPCIOutput = func() string { return "NVIDIA Corporation AD107M" }
	nvidiaModuleDir = filepath.Join(t.TempDir(), "nvidia")
	t.Cleanup(func() {
		nvidiaPackageManager, nvidiaPCIOutput, nvidiaModuleDir = oldManager, oldPCI, oldModule
	})

	if pkg := nvidia580Package(); pkg != "akmod-nvidia" {
		t.Fatalf("Fedora NVIDIA package = %q", pkg)
	}
	result := reconcileNvidiaModeset(true)
	if result.status != recNote || !strings.Contains(result.detail, "Nouveau") ||
		!strings.Contains(result.remedy, "RPM Fusion") || !strings.Contains(result.remedy, "akmod-nvidia") ||
		!strings.Contains(result.remedy, "dracut --regenerate-all --force") {
		t.Fatalf("NVIDIA result = %+v", result)
	}
	assertNoForeignPackageAdvice(t, result)

	detail := nvidiaMissingModuleDetail(host.DNF)
	if !strings.Contains(detail, "keeps Nouveau active") ||
		strings.Contains(detail, "nvidia-open") || strings.Contains(detail, "mkinitcpio") || strings.Contains(detail, "pacman") {
		t.Fatalf("Fedora missing-module detail = %q", detail)
	}

	bin := t.TempDir()
	log := bin + "/sudo.log"
	if err := os.WriteFile(bin+"/sudo", []byte("#!/bin/sh\nprintf '%s\\n' \"$*\" >\"$NVIDIA_TEST_LOG\"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("NVIDIA_TEST_LOG", log)
	t.Setenv("PATH", bin+":"+os.Getenv("PATH"))
	if err := rebuildInitramfs(); err != nil {
		t.Fatalf("Fedora initramfs rebuild: %v", err)
	}
	body, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.TrimSpace(string(body)); got != "dracut --regenerate-all --force" {
		t.Fatalf("Fedora initramfs command = %q", got)
	}
}

func TestFedoraBootReconcilersSkipWithoutForeignBootAdvice(t *testing.T) {
	stubDoctorDNF(t)
	for name, reconcile := range map[string]func(bool) recResult{
		"boot space":        reconcileBootSpace,
		"GPU image trim":    reconcileInitramfsGPUTrim,
		"console key image": reconcileInitramfsConsoleKeys,
		"boot menu":         reconcileLimineLayout,
	} {
		t.Run(name, func(t *testing.T) {
			result := reconcile(true)
			if result.status != recOK {
				t.Fatalf("result = %+v", result)
			}
			assertNoForeignPackageAdvice(t, result)
		})
	}
}

func TestFedoraShippedAppQueryAcceptsRepositoryKeys(t *testing.T) {
	stubDoctorDNF(t)
	argsPath := t.TempDir() + "/dnf-args"
	t.Setenv("DNF_ARGS", argsPath)
	script := `printf '%s\n' "$@" > "$DNF_ARGS"`
	stubPath(t, map[string]string{"dnf": script, "dnf5": script})

	if !appInstalledAsDep("example-app") {
		t.Fatal("an app absent from --userinstalled should be treated as automatic")
	}
	raw, err := os.ReadFile(argsPath)
	if err != nil {
		t.Fatal(err)
	}
	const want = "repoquery\n-y\n--userinstalled\n--qf\n%{name}\n\nexample-app\n"
	if string(raw) != want {
		t.Fatalf("dnf repoquery args = %q, want %q", raw, want)
	}
}

func TestFedoraShippedAppQueryIgnoresDNF4BlankRows(t *testing.T) {
	stubDoctorDNF(t)
	script := `printf 'example-app\n\n'`
	stubPath(t, map[string]string{"dnf": script, "dnf5": script})

	if appInstalledAsDep("example-app") {
		t.Fatal("a user-installed app must not be classified as automatic")
	}
}

func TestFedoraShippedAppsSkipUnavailablePackages(t *testing.T) {
	stubDoctorDNF(t)
	isolateProvisioned(t)
	oldInstalled, oldDep := appInstalled, appInstalledAsDep
	oldInstall, oldExplicit := installShippedApps, markAppsExplicit
	oldAvailability := doctorPackageAvailability
	appInstalled = func(string) bool { return true }
	appInstalledAsDep = func(string) bool { return false }
	doctorPackageAvailability = func(pkg string) int {
		switch pkg {
		case "blesh", "waifu2x-ncnn-vulkan", "songrec":
			return host.ExitNotProvided
		default:
			return host.ExitOK
		}
	}
	installShippedApps = func(pkgs []string) { t.Fatalf("installed unavailable packages: %v", pkgs) }
	markAppsExplicit = func(pkgs []string) { t.Fatalf("changed ownership unexpectedly: %v", pkgs) }
	for _, app := range shippedApps() {
		recordProvisioned(app.pkg)
	}
	t.Cleanup(func() {
		appInstalled, appInstalledAsDep = oldInstalled, oldDep
		installShippedApps, markAppsExplicit = oldInstall, oldExplicit
		doctorPackageAvailability = oldAvailability
	})

	result := reconcileShippedApps(true)
	if result.status != recNote || strings.Contains(result.detail, "would install") {
		t.Fatalf("unavailable shipped-app result = %+v", result)
	}
	for _, pkg := range []string{"blesh", "waifu2x-ncnn-vulkan", "songrec"} {
		if !strings.Contains(result.detail, pkg) {
			t.Errorf("unavailable result does not name %s: %s", pkg, result.detail)
		}
	}
}

func TestFedoraShippedAndRetiredAppsUseNativePackageAdvice(t *testing.T) {
	stubDoctorDNF(t)
	isolateProvisioned(t)
	oldInstalled, oldDep := appInstalled, appInstalledAsDep
	oldInstall, oldExplicit := installShippedApps, markAppsExplicit
	oldAvailability := doctorPackageAvailability
	oldRetiredInstalled, oldRetiredRemove := retiredAppInstalled, removeRetiredApp
	appInstalled = func(string) bool { return false }
	appInstalledAsDep = func(string) bool { return false }
	doctorPackageAvailability = func(string) int { return host.ExitOK }
	installShippedApps = func(pkgs []string) { t.Fatalf("check mode installed %v", pkgs) }
	markAppsExplicit = func(pkgs []string) { t.Fatalf("check mode changed ownership of %v", pkgs) }
	retiredAppInstalled = func(pkg string) bool { return pkg == "ryomotion" }
	removeRetiredApp = func(string) error { t.Fatal("check mode removed a package"); return nil }
	t.Cleanup(func() {
		appInstalled, appInstalledAsDep = oldInstalled, oldDep
		installShippedApps, markAppsExplicit = oldInstall, oldExplicit
		doctorPackageAvailability = oldAvailability
		retiredAppInstalled, removeRetiredApp = oldRetiredInstalled, oldRetiredRemove
	})

	shipped := reconcileShippedApps(true)
	if shipped.status != recWouldFix || !strings.Contains(shipped.detail, "would install") {
		t.Fatalf("shipped apps result = %+v", shipped)
	}
	assertNoForeignPackageAdvice(t, shipped)

	retired := reconcileRetiredApps(true)
	if retired.status != recWouldFix || !strings.Contains(retired.remedy, "remove -y ryomotion") {
		t.Fatalf("retired app result = %+v", retired)
	}
	assertNoForeignPackageAdvice(t, retired)
}

func TestFedoraNvidiaAdviceFollowsTheLoadedModule(t *testing.T) {
	stubDoctorDNF(t)
	oldManager, oldPCI, oldInstalled, oldModule := nvidiaPackageManager, nvidiaPCIOutput, nvidiaPackageInstalled, nvidiaModuleDir
	nvidiaPackageManager = func() host.PackageManager { return host.DNF }
	nvidiaPCIOutput = func() string { return "NVIDIA Corporation AD107M" }
	nvidiaPackageInstalled = func(name string) bool { return name == "akmod-nvidia" }
	nvidiaModuleDir = filepath.Join(t.TempDir(), "nvidia")
	t.Cleanup(func() {
		nvidiaPackageManager, nvidiaPCIOutput, nvidiaPackageInstalled, nvidiaModuleDir = oldManager, oldPCI, oldInstalled, oldModule
	})

	if result := reconcileNvidiaModeset(true); result.status != recNote || !strings.Contains(result.remedy, "dracut") {
		t.Fatalf("an installed but unloaded driver lost its setup advice: %+v", result)
	}
	if err := os.Mkdir(nvidiaModuleDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if result := reconcileNvidiaModeset(true); result.status != recOK || result.remedy != "" {
		t.Fatalf("a loaded proprietary driver was reported as Nouveau: %+v", result)
	}
}
