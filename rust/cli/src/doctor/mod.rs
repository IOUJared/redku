//! Doctor: the convergent reconcilers, mirroring `ryoku/cli/internal/doctor`
//! package doctor. Idempotent checks (plus a fix where it's safe) for the
//! stateful drift that `redku update` / `redku materialize` can't say
//! declaratively: disk layout, package channel, session bits. Each one
//! returns "ok" if the box already matches, else converges, prints the
//! exact fix, or punts to a human.
//!
//! Whatever can't be fixed gets written down: `redku doctor --report`
//! dumps the findings + system state to one shareable text file.
//!
//! Reconcilers are safe on every update. Retire one once every supported
//! install has run it, so the set stays small instead of piling up like a
//! migration ledger.

pub(crate) mod account_seed;
pub(crate) mod alongside;
pub(crate) mod app_roles;
pub(crate) mod asus_aura;
pub(crate) mod audio_routing;
pub(crate) mod audio_service;
pub(crate) mod backlight;
pub(crate) mod bar_style;
pub(crate) mod boot_guard;
pub(crate) mod boot_rw;
pub(crate) mod boot_space;
pub(crate) mod border_pin;
pub(crate) mod bounded_probe;
pub(crate) mod brand_logo;
pub(crate) mod browser_theme;
pub(crate) mod btrfs_health;
pub(crate) mod clickfinger;
pub(crate) mod compositor_variants;
pub(crate) mod config_tree;
pub(crate) mod conflicting_files;
pub(crate) mod cursor_theme;
pub(crate) mod desktop_store;
pub(crate) mod dev_residue;
pub(crate) mod dgpu_panel;
pub(crate) mod discord_theme;
pub(crate) mod dismissals;
pub(crate) mod display_modes;
pub(crate) mod explain;
pub(crate) mod failed_services;
pub(crate) mod fastfetch;
pub(crate) mod fedora_legacy;
pub(crate) mod fingerprint;
pub(crate) mod flatpak_remote;
pub(crate) mod follow_mouse;
pub(crate) mod frame_bars_style;
pub(crate) mod ghostty;
pub(crate) mod gpu_pin;
pub(crate) mod greeter;
pub(crate) mod gtk_session;
pub(crate) mod hermes_agent;
pub(crate) mod hyprland_config;
pub(crate) mod icon_font;
pub(crate) mod initramfs_hooks;
pub(crate) mod install_reason;
pub(crate) mod kb_layout_code;
pub(crate) mod kepler;
pub(crate) mod kernel_headers;
pub(crate) mod keymap;
pub(crate) mod keyring_policy;
pub(crate) mod launcher_duplicates;
pub(crate) mod launcher_frost;
pub(crate) mod legacy_knobs;
pub(crate) mod limine;
pub(crate) mod limine_entries;
pub(crate) mod limine_images;
pub(crate) mod limine_tree;
pub(crate) mod lockscreen;
pub(crate) mod login_shell;
pub(crate) mod memory;
pub(crate) mod mime_defaults;
pub(crate) mod multilib;
pub(crate) mod nvidia_modeset;
pub(crate) mod nvidia_restart;
pub(crate) mod obsidian;
pub(crate) mod package_channel;
pub(crate) mod pacman_candy;
pub(crate) mod pacman_db;
pub(crate) mod pacman_hooks;
pub(crate) mod pacman_lock;
pub(crate) mod pacnew;
pub(crate) mod paths;
pub(crate) mod phantom_output;
pub(crate) mod portal_routing;
pub(crate) mod portal_session;
pub(crate) mod ppd_amdgpu;
pub(crate) mod provision;
pub(crate) mod qmk;
pub(crate) mod qmlcache;
pub(crate) mod quick_settings_layout;
pub(crate) mod quickshell;
pub(crate) mod reconcile_snapshots;
pub(crate) mod recordings;
pub(crate) mod repo_pointer;
pub(crate) mod report;
pub(crate) mod retired_apps;
pub(crate) mod retired_compositor;
pub(crate) mod retired_hub_advanced;
pub(crate) mod retired_perf_keys;
pub(crate) mod ryogami_removed;
pub(crate) mod ryowalls_removal;
pub(crate) mod screenshot_menu;
pub(crate) mod service_manifest;
pub(crate) mod session_components;
pub(crate) mod session_target;
pub(crate) mod shell_config;
pub(crate) mod shell_daemon;
pub(crate) mod shell_instances;
pub(crate) mod shell_load;
pub(crate) mod shelly;
pub(crate) mod shipped_apps;
pub(crate) mod sidebar_rework;
pub(crate) mod sleep_guard;
pub(crate) mod snapper;
pub(crate) mod snapper_access;
pub(crate) mod snapshots_toplevel;
pub(crate) mod stale_crypt;
pub(crate) mod stale_update_run;
pub(crate) mod swap_subvolume;
pub(crate) mod theme_follow;
pub(crate) mod turnstile;
pub(crate) mod user_context;
pub(crate) mod user_edits;
pub mod verify;
pub(crate) mod vesktop_palette;
pub(crate) mod width_cycle;
pub(crate) mod wifi_bssid_pin;
pub(crate) mod wifi_regdom;
pub(crate) mod wm_plugins;
pub(crate) mod zen_policy;
pub(crate) mod zen_userchrome;
pub(crate) mod zshrc;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use serde::Serialize;

/// Host exit codes doctor compares against (`host.Exit*`).
pub(crate) const EXIT_OK: i32 = 0;
pub(crate) const EXIT_FALSE: i32 = 3;
pub(crate) const EXIT_ABSENT: i32 = 4;
pub(crate) const EXIT_NOT_PROVIDED: i32 = 5;

const REDKU_ISSUES_URL: &str = report::REDKU_ISSUES_URL;

// ---- host seams ---------------------------------------------------------------
//
// Go's package-level stubbable vars (doctorPackageManager and friends)
// become fields of `Hooks`, with the same production behaviour: the env
// overrides the host binary honours win first, then the binary answers.

/// A failed user or system service, mirroring `host.ServiceFailure`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceFailure {
    pub scope: String,
    pub name: String,
}

/// `doctorReconcilers`: the registered checks, in Go's order.
pub(crate) type ReconcilersFn = Rc<dyn Fn(&Hooks) -> Vec<Reconciler>>;
/// `doctorPackageManager`.
pub(crate) type PackageManagerFn = Rc<dyn Fn() -> Result<String, String>>;
/// `doctorInitSystem`.
pub(crate) type InitSystemFn = Rc<dyn Fn() -> Result<String, String>>;
/// `doctorSnapshots`.
pub(crate) type SnapshotsFn = Rc<dyn Fn() -> (bool, String)>;
/// `doctorPackageInstalled`.
pub(crate) type PackageInstalledFn = Rc<dyn Fn(&str) -> bool>;
/// `doctorPackageAvailability`.
pub(crate) type PackageAvailabilityFn = Rc<dyn Fn(&str) -> i32>;
/// `doctorPackageInstall`.
pub(crate) type PackageInstallFn = Rc<dyn Fn(&[String]) -> i32>;
/// AUR package install (`redku-host pkg install --aur <pkg>`).
pub(crate) type AurPackageInstallFn = Rc<dyn Fn(&str) -> i32>;
/// Replace a foreign or stale quickshell with the repository build.
pub(crate) type QuickshellInstallFn = Rc<dyn Fn() -> Result<(), String>>;
/// `doctorInstallAdvice`.
pub(crate) type InstallAdviceFn = Rc<dyn Fn(&[String]) -> String>;
/// `doctorService`.
pub(crate) type ServiceFn = Rc<dyn Fn(&[&str]) -> i32>;
/// `doctorFailedServices`.
pub(crate) type FailedServicesFn = Rc<dyn Fn() -> (Vec<ServiceFailure>, Option<String>)>;
/// `doctorOrphans`.
pub(crate) type OrphansFn = Rc<dyn Fn() -> Result<Vec<String>, String>>;
/// `doctorFindPendingConfig`.
pub(crate) type FindPendingConfigFn = Rc<dyn Fn(&str) -> Vec<String>>;
/// `doctorMaterialSymbolsVisible`.
pub(crate) type MaterialSymbolsVisibleFn = Rc<dyn Fn() -> bool>;
/// `reportPackageVersion`.
pub(crate) type ReportPackageVersionFn = Rc<dyn Fn(&str) -> Option<String>>;
/// `doctorMemoryPaths`.
pub(crate) type MemoryPathsFn = Rc<dyn Fn() -> memory::MemoryPaths>;
/// `doctorEffectiveUID`.
pub(crate) type EuidFn = Rc<dyn Fn() -> u32>;
/// `doctorLookupUser`.
pub(crate) type LookupUserFn = Rc<dyn Fn(&str) -> Result<user_context::DoctorUser, String>>;
/// `doctorCurrentUser`.
pub(crate) type CurrentUserFn = Rc<dyn Fn() -> Result<user_context::DoctorUser, String>>;
/// `accountExists`: whether an account name still resolves.
pub(crate) type AccountExistsFn = Rc<dyn Fn(&str) -> bool>;
/// `runOwnerLive`.
pub(crate) type RunOwnerLiveFn = Rc<dyn Fn(i32) -> bool>;
/// Batched `pkgOwnsFile`: one pacman query for every candidate path.
pub(crate) type PkgOwnsFilesFn = Rc<dyn Fn(&[String]) -> Vec<bool>>;
/// `devPackageOwner`.
pub(crate) type PackageOwnerFn = Rc<dyn Fn(&str) -> String>;
/// `sys.PacmanConf` (a var in Go so tests point it at a temp file).
pub(crate) type PacmanConfFn = Rc<dyn Fn() -> String>;
/// `bootGuardCheckout`.
pub(crate) type BootGuardCheckoutFn = Rc<dyn Fn() -> bool>;
/// `bootGuardShipped`.
pub(crate) type BootGuardShippedFn = Rc<dyn Fn(&str) -> bool>;
/// `bootGuardWritable`.
pub(crate) type BootGuardWritableFn = Rc<dyn Fn() -> bool>;
/// `bootGuardNotice`.
pub(crate) type BootGuardNoticeFn = Rc<dyn Fn() -> Option<crate::updater::bootguard::BootNotice>>;
/// `cutoverLockFree`.
pub(crate) type CutoverLockFreeFn = Rc<dyn Fn() -> bool>;
/// `userUnitActive`.
pub(crate) type UserUnitActiveFn = Rc<dyn Fn(&str) -> bool>;
/// `stopLeakedSleepGuard`.
pub(crate) type StopLeakedSleepGuardFn = Rc<dyn Fn() -> Result<(), String>>;
/// `readDefaultAppCatalog`.
pub(crate) type ReadDefaultAppCatalogFn =
    Rc<dyn Fn() -> Result<Vec<app_roles::AppRoleCatalog>, String>>;
/// `saveDefaultAppStore`.
pub(crate) type SaveDefaultAppStoreFn = Rc<dyn Fn(&[u8]) -> Result<(), String>>;
/// `turnstileCheck`.
pub(crate) type TurnstileCheckFn = Rc<dyn Fn() -> (i32, String)>;
/// `turnstileEnsureUser`.
pub(crate) type TurnstileEnsureUserFn = Rc<dyn Fn() -> i32>;
/// `turnstileEnsureSystem`.
pub(crate) type TurnstileEnsureSystemFn = Rc<dyn Fn() -> Result<(), String>>;
/// `turnstileFixWrappers`.
pub(crate) type TurnstileFixWrappersFn = Rc<dyn Fn() -> i32>;
/// `serviceManifestReconcile`.
pub(crate) type ServiceManifestReconcileFn = Rc<dyn Fn(bool) -> i32>;
/// `serviceManifestSystemCheck`.
pub(crate) type ServiceManifestSystemCheckFn = Rc<dyn Fn() -> i32>;
/// `serviceManifestSystemReconcile`.
pub(crate) type ServiceManifestSystemReconcileFn = Rc<dyn Fn() -> Result<(), String>>;
/// `wm.Detect` (name, live).
pub(crate) type WmDetectFn = Rc<dyn Fn() -> (String, bool)>;
/// `wm.Open().Caps()` as (provider name, portal backend).
pub(crate) type PortalCapsFn = Rc<dyn Fn() -> Option<(String, String)>>;
/// `userUnitMainPID`.
pub(crate) type PortalMainPidFn = Rc<dyn Fn(&str) -> i32>;
/// `sessionStartTicks`.
pub(crate) type SessionStartTicksFn = Rc<dyn Fn() -> Option<u64>>;
/// `portalInterfaceExposed`.
pub(crate) type PortalInterfaceExposedFn = Rc<dyn Fn(&str) -> (bool, bool, bool)>;
/// `accountPasswdPath`.
pub(crate) type AccountPasswdPathFn = Rc<dyn Fn() -> String>;
/// `zshrcTemplatePath`.
pub(crate) type ZshrcTemplatePathFn = Rc<dyn Fn() -> String>;
/// `appInstalledAsDep`.
pub(crate) type PackageInstalledAsDepFn = Rc<dyn Fn(&str) -> bool>;
/// `installShippedApps`.
pub(crate) type InstallShippedAppsFn = Rc<dyn Fn(&[String])>;
/// `markAppsExplicit`.
pub(crate) type MarkAppsExplicitFn = Rc<dyn Fn(&[String])>;
/// `removeRetiredApp`.
pub(crate) type RemoveRetiredAppFn = Rc<dyn Fn(&str) -> Result<(), String>>;
/// `kernelHeadersModulesDir`.
pub(crate) type KernelHeadersModulesDirFn = Rc<dyn Fn() -> String>;
/// `kernelHeadersPackageAvailable`.
pub(crate) type KernelHeaderAvailableFn = Rc<dyn Fn(&str) -> bool>;
/// `retiredCompositorRun`.
pub(crate) type RetiredCompositorRunFn = Rc<dyn Fn(&[&str]) -> Result<(), String>>;
/// `vesktopPaletteInstaller`.
pub(crate) type VesktopPaletteInstallerFn = Rc<dyn Fn() -> String>;
/// `discordClientInstance`.
pub(crate) type DiscordClientInstanceFn = Rc<dyn Fn(&str, &str) -> String>;
/// `flatpakAppInstance`.
pub(crate) type FlatpakAppInstanceFn = Rc<dyn Fn(&str) -> String>;
/// `flatpakPresent`.
pub(crate) type FlatpakPresentFn = Rc<dyn Fn() -> bool>;
/// `flathubConfigured`.
pub(crate) type FlathubConfiguredFn = Rc<dyn Fn() -> bool>;
/// `flathubReachable`.
pub(crate) type FlathubReachableFn = Rc<dyn Fn() -> bool>;
/// `addFlathub`.
pub(crate) type AddFlathubFn = Rc<dyn Fn() -> Result<(), String>>;
/// `zenThemeXPI`.
pub(crate) type ZenThemeXpiFn = Rc<dyn Fn() -> String>;
/// `updater.PlanAccountSeed`.
pub(crate) type AccountSeedPlanFn = Rc<dyn Fn() -> crate::updater::account_seed::AccountSeedPlan>;
/// `updater.ApplyAccountSeed`.
pub(crate) type ApplyAccountSeedFn =
    Rc<dyn Fn(&crate::updater::account_seed::AccountSeedPlan) -> Result<(), String>>;
/// `wm.Open().Apply(store)`.
pub(crate) type ProviderApplyFn =
    Rc<dyn Fn(&str) -> Result<redku_wm::protocol::ApplyReport, String>>;
/// `wm.Open().Can(CapPlugins)`.
pub(crate) type ProviderCanPluginsFn = Rc<dyn Fn() -> bool>;
/// `wm.Open().Plugins(args...)`.
pub(crate) type ProviderPluginsFn = Rc<dyn Fn(&[&str]) -> Result<Vec<u8>, String>>;
/// `materializeNow`.
pub(crate) type MaterializeNowFn = Rc<dyn Fn() -> Result<(), String>>;
/// `startSession`.
pub(crate) type StartSessionFn = Rc<dyn Fn() -> Result<(), String>>;
/// `liveShells = liveShellInstances`.
pub(crate) type LiveShellInstancesFn = Rc<dyn Fn() -> Vec<shell_instances::ShellInstance>>;
/// `shellLoadStableWindow`.
pub(crate) type ShellLoadStableWindowFn = Rc<dyn Fn() -> std::time::Duration>;
/// Process age from /proc; `shell_load` measures the crash window from it.
pub(crate) type ShellProcAgeFn = Rc<dyn Fn(i32) -> Option<std::time::Duration>>;
/// The current supervised shell attempt's log text.
pub(crate) type ShellLoadLogFn = Rc<dyn Fn() -> String>;
/// `shellProbeWindow`.
pub(crate) type ShellProbeWindowFn = Rc<dyn Fn() -> std::time::Duration>;
/// `liveInstance` (the compositor's per-session handle).
pub(crate) type WmInstanceFn = Rc<dyn Fn() -> String>;
/// `failedUnits(scope)` / `FailedServicesFor`.
pub(crate) type FailedUnitsByScopeFn = Rc<dyn Fn(&str) -> Vec<String>>;
/// `userUnitLoaded`.
pub(crate) type UserUnitLoadedFn = Rc<dyn Fn(&str) -> bool>;
/// `tpmNvpcrMarked`.
pub(crate) type TpmNvpcrMarkedFn = Rc<dyn Fn() -> bool>;
/// `tpmNvpcrRuleInstalled`.
pub(crate) type TpmNvpcrRuleInstalledFn = Rc<dyn Fn() -> bool>;
/// `tpmNvpcrRetrigger`.
pub(crate) type TpmNvpcrRetriggerFn = Rc<dyn Fn()>;
/// `tpmNvpcrRerun`.
pub(crate) type TpmNvpcrRerunFn = Rc<dyn Fn(&str) -> Result<(), String>>;
/// `wifiRadioPresent`.
pub(crate) type WifiRadioPresentFn = Rc<dyn Fn() -> bool>;
/// `wifiRegdom`.
pub(crate) type WifiRegdomFn = Rc<dyn Fn() -> (String, String, bool)>;
/// `setWifiRegdom`.
pub(crate) type SetWifiRegdomFn = Rc<dyn Fn(&str) -> Result<(), String>>;
/// `wifiRegdomHelperPresent`.
pub(crate) type WifiRegdomHelperPresentFn = Rc<dyn Fn() -> bool>;
/// `wifiLocaleCountry`.
pub(crate) type WifiLocaleCountryFn = Rc<dyn Fn() -> String>;
/// `listPinnedBssidProfiles`.
pub(crate) type ListPinnedBssidProfilesFn =
    Rc<dyn Fn() -> Result<Vec<wifi_bssid_pin::PinnedBssidProfile>, String>>;
/// `unpinBssidProfile`.
pub(crate) type UnpinBssidProfileFn = Rc<dyn Fn(&str) -> Result<(), String>>;
/// `fingerprintModulePath`.
pub(crate) type FingerprintModulePathFn = Rc<dyn Fn() -> String>;
/// `fingerprintReaderPresent`.
pub(crate) type FingerprintReaderPresentFn = Rc<dyn Fn() -> bool>;
/// `fingerprintProviderAvailable`.
pub(crate) type FingerprintProviderAvailableFn = Rc<dyn Fn() -> bool>;
/// `fingerprintInstall`.
pub(crate) type FingerprintInstallFn = Rc<dyn Fn() -> i32>;
/// `fingerprintInstallAdvice`.
pub(crate) type FingerprintInstallAdviceFn = Rc<dyn Fn() -> String>;
/// `fingerprintFailureAdvice`.
pub(crate) type FingerprintFailureAdviceFn = Rc<dyn Fn() -> String>;
/// `gatherDgpuState`.
pub(crate) type GatherDgpuStateFn = Rc<dyn Fn() -> dgpu_panel::DgpuState>;
/// `gatherPpdAmdgpu`'s bus read.
pub(crate) type PpdPowerProfilesStateFn =
    Rc<dyn Fn() -> (String, std::collections::HashMap<String, bool>, bool)>;
/// `gatherMonitors`.
pub(crate) type GatherMonitorsFn = Rc<dyn Fn() -> Vec<redku_wm::protocol::Output>>;
/// `host.Default().Package(["remove", ...])`.
pub(crate) type PackageRemoveFn = Rc<dyn Fn(&[String]) -> i32>;
/// `nvidiaPCIOutput`.
pub(crate) type NvidiaPciOutputFn = Rc<dyn Fn() -> String>;
/// `xbpsPackageList`.
pub(crate) type XbpsPackageListFn = Rc<dyn Fn() -> String>;
/// `restoreKeplerNouveau`.
pub(crate) type RestoreNouveauConfigFn = Rc<dyn Fn() -> Result<(), String>>;
/// `rebuildKeplerNouveau`.
pub(crate) type RebuildKeplerNouveauFn = Rc<dyn Fn() -> Result<(), String>>;
/// `removeKepler580`.
pub(crate) type RemoveKepler580Fn = Rc<dyn Fn(&str) -> Result<(), String>>;
/// The pacman removal command `nvidia_remove_package` runs for Kepler 580xx.
pub(crate) type Kepler580RemoveFn = Rc<dyn Fn() -> Result<(), String>>;
/// `nvidiaModuleDir`.
pub(crate) type NvidiaModuleDirFn = Rc<dyn Fn() -> String>;
/// `nvidiaRestartStatus`.
pub(crate) type NvidiaRestartStatusFn = Rc<dyn Fn() -> crate::updater::update::NvidiaRestartStatus>;
/// `nvidiaPackageInstalled`.
pub(crate) type NvidiaPackageInstalledFn = Rc<dyn Fn(&str) -> bool>;
/// `boxInstalledAt`.
pub(crate) type BoxInstalledAtFn = Rc<dyn Fn() -> Option<std::time::SystemTime>>;
/// `readAsusAuraStatus`.
pub(crate) type AsusAuraStatusFn = Rc<dyn Fn() -> asus_aura::AsusAuraStatus>;
/// `asusProviderAvailable`.
pub(crate) type AsusProviderAvailableFn = Rc<dyn Fn() -> bool>;
/// `installAsusAura`.
pub(crate) type InstallAsusAuraFn = Rc<dyn Fn() -> Result<(), String>>;
/// `startAsusAura`.
pub(crate) type StartAsusAuraFn = Rc<dyn Fn() -> Result<(), String>>;
/// `readQMKStatus`.
pub(crate) type QmkStatusFn = Rc<dyn Fn() -> qmk::QmkStatus>;
/// `qmkProviderAvailable`.
pub(crate) type QmkProviderAvailableFn = Rc<dyn Fn() -> bool>;
/// `installQMK`.
pub(crate) type InstallQmkFn = Rc<dyn Fn() -> Result<(), String>>;
/// `reloadQMKUdev`.
pub(crate) type ReloadQmkUdevFn = Rc<dyn Fn() -> Result<(), String>>;
/// A reconciler's run function (`func(checkOnly bool) recResult`, plus hooks).
pub(crate) type ReconcilerRunFn = Rc<dyn Fn(bool, &Hooks) -> RecResult>;

/// The seams doctor's reconcilers run against. Production defaults talk
/// to `redku-host`; tests stub the fields they exercise.
#[derive(Clone)]
#[allow(dead_code)] // fields the reconciler batches read as they land
pub(crate) struct Hooks {
    pub reconcilers: ReconcilersFn,
    pub package_manager: PackageManagerFn,
    pub init_system: InitSystemFn,
    pub snapshots: SnapshotsFn,
    pub package_installed: PackageInstalledFn,
    pub package_availability: PackageAvailabilityFn,
    pub package_install: PackageInstallFn,
    pub aur_package_install: AurPackageInstallFn,
    pub install_advice: InstallAdviceFn,
    pub service: ServiceFn,
    /// (failures, error): the system-scope failure carries the user ones
    /// Go returns alongside `errSystemServiceHealthUnavailable`.
    pub failed_services: FailedServicesFn,
    pub orphans: OrphansFn,
    pub find_pending_config: FindPendingConfigFn,
    pub material_symbols_visible: MaterialSymbolsVisibleFn,
    pub account_exists: AccountExistsFn,
    pub run_owner_live: RunOwnerLiveFn,
    pub pkg_owns_files: PkgOwnsFilesFn,
    pub package_owner: PackageOwnerFn,
    pub pacman_conf: PacmanConfFn,
    pub boot_guard_checkout: BootGuardCheckoutFn,
    pub boot_guard_shipped: BootGuardShippedFn,
    pub boot_guard_writable: BootGuardWritableFn,
    pub boot_guard_notice: BootGuardNoticeFn,
    pub cutover_lock_free: CutoverLockFreeFn,
    pub user_unit_active: UserUnitActiveFn,
    pub stop_leaked_sleep_guard: StopLeakedSleepGuardFn,
    pub read_default_app_catalog: ReadDefaultAppCatalogFn,
    pub save_default_app_store: SaveDefaultAppStoreFn,
    pub turnstile_check: TurnstileCheckFn,
    pub turnstile_ensure_user: TurnstileEnsureUserFn,
    pub turnstile_ensure_system: TurnstileEnsureSystemFn,
    pub turnstile_fix_wrappers: TurnstileFixWrappersFn,
    pub service_manifest_reconcile: ServiceManifestReconcileFn,
    pub service_manifest_system_check: ServiceManifestSystemCheckFn,
    pub service_manifest_system_reconcile: ServiceManifestSystemReconcileFn,
    pub wm_detect: WmDetectFn,
    pub portal_caps: PortalCapsFn,
    pub portal_main_pid: PortalMainPidFn,
    pub session_start_ticks: SessionStartTicksFn,
    pub portal_interface_exposed: PortalInterfaceExposedFn,
    pub account_passwd_path: AccountPasswdPathFn,
    pub zshrc_template_path: ZshrcTemplatePathFn,
    pub package_installed_as_dep: PackageInstalledAsDepFn,
    pub install_shipped_apps: InstallShippedAppsFn,
    pub mark_apps_explicit: MarkAppsExplicitFn,
    pub remove_retired_app: RemoveRetiredAppFn,
    pub kernel_headers_modules_dir: KernelHeadersModulesDirFn,
    pub kernel_header_available: KernelHeaderAvailableFn,
    pub retired_compositor_run: RetiredCompositorRunFn,
    pub vesktop_palette_installer: VesktopPaletteInstallerFn,
    pub discord_client_instance: DiscordClientInstanceFn,
    pub flatpak_app_instance: FlatpakAppInstanceFn,
    pub flatpak_present: FlatpakPresentFn,
    pub flathub_configured: FlathubConfiguredFn,
    pub flathub_reachable: FlathubReachableFn,
    pub add_flathub: AddFlathubFn,
    pub zen_theme_xpi: ZenThemeXpiFn,
    pub account_seed_plan: AccountSeedPlanFn,
    pub apply_account_seed: ApplyAccountSeedFn,
    pub provider_apply: ProviderApplyFn,
    pub provider_can_plugins: ProviderCanPluginsFn,
    pub provider_plugins: ProviderPluginsFn,
    pub materialize_now: MaterializeNowFn,
    pub start_session: StartSessionFn,
    pub live_shell_instances: LiveShellInstancesFn,
    pub shell_load_stable_window: ShellLoadStableWindowFn,
    pub shell_proc_age: ShellProcAgeFn,
    pub shell_load_log: ShellLoadLogFn,
    pub shell_probe_window: ShellProbeWindowFn,
    pub wm_instance: WmInstanceFn,
    pub failed_units_by_scope: FailedUnitsByScopeFn,
    pub user_unit_loaded: UserUnitLoadedFn,
    pub tpm_nvpcr_marked: TpmNvpcrMarkedFn,
    pub tpm_nvpcr_rule_installed: TpmNvpcrRuleInstalledFn,
    pub tpm_nvpcr_retrigger: TpmNvpcrRetriggerFn,
    pub tpm_nvpcr_rerun: TpmNvpcrRerunFn,
    pub wifi_radio_present: WifiRadioPresentFn,
    pub wifi_regdom: WifiRegdomFn,
    pub set_wifi_regdom: SetWifiRegdomFn,
    pub wifi_regdom_helper_present: WifiRegdomHelperPresentFn,
    pub wifi_locale_country: WifiLocaleCountryFn,
    pub list_pinned_bssid_profiles: ListPinnedBssidProfilesFn,
    pub unpin_bssid_profile: UnpinBssidProfileFn,
    pub fingerprint_module_path: FingerprintModulePathFn,
    pub fingerprint_reader_present: FingerprintReaderPresentFn,
    pub fingerprint_provider_available: FingerprintProviderAvailableFn,
    pub fingerprint_install: FingerprintInstallFn,
    pub fingerprint_install_advice: FingerprintInstallAdviceFn,
    pub fingerprint_failure_advice: FingerprintFailureAdviceFn,
    pub gather_dgpu_state: GatherDgpuStateFn,
    pub ppd_power_profiles_state: PpdPowerProfilesStateFn,
    pub gather_monitors: GatherMonitorsFn,
    pub package_remove: PackageRemoveFn,
    pub quickshell_install: QuickshellInstallFn,
    pub nvidia_pci_output: NvidiaPciOutputFn,
    pub xbps_package_list: XbpsPackageListFn,
    pub restore_nouveau_config: RestoreNouveauConfigFn,
    pub rebuild_kepler_nouveau: RebuildKeplerNouveauFn,
    pub remove_kepler580: RemoveKepler580Fn,
    pub kepler580_remove: Kepler580RemoveFn,
    pub nvidia_module_dir: NvidiaModuleDirFn,
    pub nvidia_restart_status: NvidiaRestartStatusFn,
    pub nvidia_package_installed: NvidiaPackageInstalledFn,
    pub box_installed_at: BoxInstalledAtFn,
    pub asus_aura_status: AsusAuraStatusFn,
    pub asus_provider_available: AsusProviderAvailableFn,
    pub install_asus_aura: InstallAsusAuraFn,
    pub start_asus_aura: StartAsusAuraFn,
    pub qmk_status: QmkStatusFn,
    pub qmk_provider_available_field: QmkProviderAvailableFn,
    pub install_qmk: InstallQmkFn,
    pub reload_qmk_udev: ReloadQmkUdevFn,
    pub report_package_version: ReportPackageVersionFn,
    pub memory_paths: MemoryPathsFn,
    pub euid: EuidFn,
    pub lookup_user: LookupUserFn,
    pub current_user: CurrentUserFn,
    pub resolved_user: Rc<Mutex<Option<user_context::DoctorUser>>>,
}

impl Hooks {
    /// Host-command hooks before the pacman local-DB wiring is applied.
    /// `wire_pacman_db` must run immediately after; composite hooks panic
    /// until it does.
    fn base() -> Hooks {
        let hooks = Hooks {
            reconcilers: Rc::new(|hooks: &Hooks| reconcilers(hooks)),
            package_manager: Rc::new(default_package_manager),
            init_system: Rc::new(default_init_system),
            snapshots: Rc::new(default_snapshots),
            package_installed: Rc::new(|name| host_pkg_code(&["installed", name]) == EXIT_OK),
            package_availability: Rc::new(|name| host_pkg_code(&["available", name])),
            package_install: Rc::new(|names| {
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                host_pkg_code_refs(&refs)
            }),
            aur_package_install: Rc::new(run_aur_package_install),
            install_advice: Rc::new(|names| {
                let mut argv: Vec<&str> = vec!["pkg", "advice"];
                argv.extend(names.iter().map(String::as_str));
                match crate::sys::run_out("redku-host", &argv) {
                    Ok(out) => out.trim_end().to_string(),
                    Err(_) => String::new(),
                }
            }),
            service: Rc::new(host_service_code),
            failed_services: Rc::new(default_failed_services),
            orphans: Rc::new(|| {
                crate::sys::run_out("redku-host", &["pkg", "orphans"]).map(|out| {
                    out.lines()
                        .map(|line| line.trim().to_string())
                        .filter(|line| !line.is_empty())
                        .collect()
                })
            }),
            find_pending_config: Rc::new(|pattern| {
                let out = crate::sys::run_out("find", &["/etc", "-type", "f", "-name", pattern])
                    .unwrap_or_default();
                non_empty_lines(&out)
            }),
            material_symbols_visible: Rc::new(|| {
                match crate::sys::run_out(
                    "fc-list",
                    &[":family=Material Symbols Rounded", "family"],
                ) {
                    Ok(out) => out.contains("Material Symbols Rounded"),
                    Err(_) => false,
                }
            }),
            account_exists: Rc::new(|name| {
                match std::process::Command::new("getent")
                    .args(["passwd", name])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                {
                    // getent's "not found" (exit 2) is the only "gone" answer;
                    // anything else (a directory account, a broken NSS) counts
                    // as existing, mirroring Go's accountExists.
                    Ok(status) => status.code() != Some(2),
                    Err(_) => true,
                }
            }),
            run_owner_live: Rc::new(crate::updater::watch::is_update_process),
            pkg_owns_files: Rc::new(conflicting_files::pacman_owns_files),
            package_owner: Rc::new(crate::updater::package_owner),
            pacman_conf: Rc::new(|| "/etc/pacman.conf".to_string()),
            boot_guard_checkout: Rc::new(|| crate::sys::resolve_repo().is_some()),
            boot_guard_shipped: Rc::new(|manager: &str| {
                if manager == "xbps" {
                    crate::sys::exists("/etc/sv/redku-boot-guard")
                } else {
                    crate::sys::exists("/usr/lib/systemd/system/redku-boot-guard.service")
                }
            }),
            boot_guard_writable: Rc::new(boot_guard::boot_ok_writable),
            boot_guard_notice: Rc::new(|| {
                crate::updater::bootguard::boot_notice(
                    &crate::updater::bootguard::BootGuardPaths::production(),
                )
            }),
            cutover_lock_free: Rc::new(sleep_guard::cutover_lock_free),
            user_unit_active: Rc::new(|unit: &str| {
                host_service_code(&["--user", "is-active", unit]) == EXIT_OK
            }),
            stop_leaked_sleep_guard: Rc::new(|| {
                let code =
                    host_service_code(&["--user", "stop", "redku-power-cutover-guard.service"]);
                if code != EXIT_OK {
                    Err(format!("service stop exited {code}"))
                } else {
                    Ok(())
                }
            }),
            read_default_app_catalog: Rc::new(|| {
                let output = std::process::Command::new("redku-hub")
                    .args(["apps"])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|err| err.to_string())?;
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                if !output.status.success() {
                    // Go wraps CombinedOutput's error with the output text.
                    return Err(format!(
                        "redku-hub apps: {}: {}",
                        crate::sys::exit_status_string(&output.status),
                        combined.trim()
                    ));
                }
                serde_json::from_slice(&output.stdout).map_err(|err| err.to_string())
            }),
            save_default_app_store: Rc::new(|data: &[u8]| {
                let text = String::from_utf8_lossy(data).into_owned();
                let output = std::process::Command::new("redku-hub")
                    .args(["desktop", "save", &text])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|err| err.to_string())?;
                if output.status.success() {
                    Ok(())
                } else {
                    let combined = format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    Err(format!(
                        "redku-hub desktop save: {}: {}",
                        crate::sys::exit_status_string(&output.status),
                        combined.trim()
                    ))
                }
            }),
            turnstile_check: Rc::new(|| {
                match std::process::Command::new("redku-host")
                    .args(["session", "check"])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                {
                    Ok(output) => (
                        output.status.code().unwrap_or(-1),
                        String::from_utf8_lossy(&output.stdout).trim().to_string(),
                    ),
                    Err(_) => (-1, String::new()),
                }
            }),
            turnstile_ensure_user: Rc::new(|| host_session_code(&["session", "ensure", "--user"])),
            turnstile_ensure_system: Rc::new(|| {
                crate::sys::sudo(&["redku-host", "session", "ensure", "--system"])
            }),
            turnstile_fix_wrappers: Rc::new(|| host_session_code(&["session", "fix-wrappers"])),
            service_manifest_reconcile: Rc::new(|check_only: bool| {
                if check_only {
                    host_service_code(&["reconcile", "--user", "--check"])
                } else {
                    host_service_code(&["reconcile", "--user"])
                }
            }),
            service_manifest_system_check: Rc::new(|| {
                host_service_code(&["reconcile", "--system", "--check"])
            }),
            service_manifest_system_reconcile: Rc::new(|| {
                crate::sys::sudo(&["redku-host", "svc", "reconcile", "--system"])
            }),
            wm_detect: Rc::new(|| {
                let detected = redku_wm::detect::detect();
                (detected.name, detected.live)
            }),
            portal_caps: Rc::new(|| {
                redku_wm::Client::open()
                    .caps()
                    .ok()
                    .map(|caps| (caps.name, caps.portal_backend))
            }),
            portal_main_pid: Rc::new(|unit: &str| {
                if default_init_system()
                    .map(|init| init != "systemd")
                    .unwrap_or(true)
                {
                    return 0;
                }
                crate::sys::run_out(
                    "systemctl",
                    &["--user", "show", unit, "--property=MainPID", "--value"],
                )
                .ok()
                .and_then(|out| out.trim().parse::<i32>().ok())
                .unwrap_or(0)
            }),
            session_start_ticks: Rc::new(portal_session::session_start_ticks),
            portal_interface_exposed: Rc::new(|iface: &str| {
                let (out, _code, err) = crate::sys::run_out_timeout(
                    "busctl",
                    &[
                        "--user",
                        "introspect",
                        "org.freedesktop.portal.Desktop",
                        "/org/freedesktop/portal/desktop",
                    ],
                    2,
                );
                if err.is_some() && out.trim().is_empty() {
                    // No bus to interrogate: not probeable.
                    return (false, false, false);
                }
                let (exposed, empty) = portal_session::parse_screencast_probe(&out, iface);
                (exposed, empty, true)
            }),
            account_passwd_path: Rc::new(|| "/etc/passwd".to_string()),
            zshrc_template_path: Rc::new(|| "/usr/share/redku/zsh/zshrc".to_string()),
            package_installed_as_dep: Rc::new(|pkg: &str| {
                let manager = default_package_manager().unwrap_or_default();
                if manager == "xbps" {
                    return crate::sys::run_out("xbps-query", &["-p", "automatic-install", pkg])
                        .map(|value| value.trim() == "true")
                        .unwrap_or(false);
                }
                if manager == "dnf" {
                    return crate::sys::run_out(
                        &dnf_command(),
                        &[
                            "repoquery",
                            "-y",
                            "--userinstalled",
                            "--qf",
                            "%{name}\n",
                            pkg,
                        ],
                    )
                    .map(|value| value.trim().is_empty())
                    .unwrap_or(false);
                }
                std::process::Command::new("pacman")
                    .args(["-Qdq", pkg])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false)
            }),
            install_shipped_apps: Rc::new(|pkgs: &[String]| {
                let mut argv: Vec<&str> = vec!["redku-host", "pkg", "install"];
                argv.extend(pkgs.iter().map(String::as_str));
                let _ = crate::sys::sudo(&argv);
            }),
            mark_apps_explicit: Rc::new(|pkgs: &[String]| {
                let mut argv: Vec<&str> = vec!["redku-host", "pkg", "explicit"];
                argv.extend(pkgs.iter().map(String::as_str));
                let _ = crate::sys::sudo(&argv);
            }),
            remove_retired_app: Rc::new(|pkg: &str| {
                crate::sys::sudo(&["redku-host", "pkg", "remove", pkg])
            }),
            kernel_headers_modules_dir: Rc::new(|| "/usr/lib/modules".to_string()),
            kernel_header_available: Rc::new(|name: &str| {
                std::process::Command::new("pacman")
                    .args(["-Si", name])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false)
            }),
            retired_compositor_run: Rc::new(|args: &[&str]| crate::sys::sudo(args)),
            vesktop_palette_installer: Rc::new(|| {
                "/usr/share/redku/palette-bridge/install-integrations.sh".to_string()
            }),
            discord_client_instance: Rc::new(|profile: &str, client: &str| {
                let lock_path = std::path::Path::new(profile).join("SingletonLock");
                let Ok(target) = std::fs::read_link(&lock_path) else {
                    return String::new();
                };
                let target = target.to_string_lossy().into_owned();
                let Some(dash) = target.rfind('-') else {
                    return String::new();
                };
                let pid_text = &target[dash + 1..];
                let proc = format!("/proc/{pid_text}");
                let Ok(cmdline) = std::fs::read(format!("{proc}/cmdline")) else {
                    return String::new();
                };
                let cmdline_lower = String::from_utf8_lossy(&cmdline).to_lowercase();
                if !cmdline_lower.contains(client) {
                    return String::new();
                }
                let Ok(stat) = std::fs::read_to_string(format!("{proc}/stat")) else {
                    return String::new();
                };
                let Some(ticks) = portal_session::parse_start_ticks(&stat) else {
                    return String::new();
                };
                format!("{pid_text}:{ticks}")
            }),
            flatpak_app_instance: Rc::new(|app: &str| {
                let (out, _code, _err) = crate::sys::run_out_timeout(
                    "flatpak",
                    &["ps", "--columns=instance,application"],
                    10,
                );
                for line in out.lines() {
                    let fields: Vec<&str> = line.split_whitespace().collect();
                    if fields.len() == 2 && fields[1] == app {
                        return format!("flatpak:{}", fields[0]);
                    }
                }
                String::new()
            }),
            flatpak_present: Rc::new(|| crate::sys::has("flatpak")),
            flathub_configured: Rc::new(flatpak_remote::flathub_configured),
            flathub_reachable: Rc::new(flatpak_remote::flathub_reachable),
            add_flathub: Rc::new(|| {
                crate::sys::sudo(&[
                    "flatpak",
                    "remote-add",
                    "--if-not-exists",
                    "flathub",
                    "https://flathub.org/repo/flathub.flatpakrepo",
                ])
            }),
            zen_theme_xpi: Rc::new(|| "/usr/share/redku/browser/ryoku-theme.xpi".to_string()),
            account_seed_plan: Rc::new(|| {
                crate::updater::account_seed::plan_account_seed_now(
                    &crate::updater::Hooks::default(),
                )
            }),
            apply_account_seed: Rc::new(|plan| {
                crate::updater::account_seed::apply_account_seed(plan)
            }),
            provider_apply: Rc::new(|store: &str| {
                redku_wm::Client::open()
                    .apply(store)
                    .map_err(|err| err.to_string())
            }),
            provider_can_plugins: Rc::new(|| {
                redku_wm::Client::open().can(redku_wm::protocol::CAP_PLUGINS)
            }),
            provider_plugins: Rc::new(|args: &[&str]| {
                redku_wm::Client::open()
                    .plugins(args)
                    .map_err(|err| err.to_string())
            }),
            materialize_now: Rc::new(crate::updater::materialize::materialize),
            start_session: Rc::new(|| crate::sys::run("redku-power-cutover", &["session-start"])),
            live_shell_instances: Rc::new(shell_instances::live_shell_instances),
            shell_load_stable_window: Rc::new(|| std::time::Duration::from_secs(3)),
            shell_proc_age: Rc::new(shell_instances::proc_age),
            shell_load_log: Rc::new(shell_load::shell_load_log),
            shell_probe_window: Rc::new(|| std::time::Duration::from_secs(20)),
            wm_instance: Rc::new(|| {
                redku_wm::Client::open()
                    .caps()
                    .map(|caps| caps.instance)
                    .unwrap_or_default()
            }),
            failed_units_by_scope: Rc::new(|scope: &str| {
                let init = default_init_system().unwrap_or_default();
                if init == "systemd" {
                    let argv: Vec<&str> = if scope == "--user" {
                        vec!["--user", "--failed", "--no-legend", "--plain"]
                    } else {
                        vec!["--failed", "--no-legend", "--plain"]
                    };
                    return crate::sys::run_out("systemctl", &argv)
                        .map(|out| {
                            out.lines()
                                .filter_map(|line| line.split_whitespace().next())
                                .map(|name| name.to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                }
                crate::sys::run_out("redku-host", &["svc", scope, "failed"])
                    .map(|out| {
                        out.lines()
                            .map(|line| line.trim().to_string())
                            .filter(|line| !line.is_empty())
                            .collect()
                    })
                    .unwrap_or_default()
            }),
            user_unit_loaded: Rc::new(|unit: &str| {
                crate::sys::run_out(
                    "systemctl",
                    &["--user", "show", unit, "--property=LoadState", "--value"],
                )
                .map(|out| out.trim() == "loaded")
                .unwrap_or(false)
            }),
            tpm_nvpcr_marked: Rc::new(|| {
                crate::sys::run_out("udevadm", &["info", "-q", "property", "-n", "/dev/tpmrm0"])
                    .map(|out| out.contains("TPM2_BROKEN_NVPCR=1"))
                    .unwrap_or(false)
            }),
            tpm_nvpcr_rule_installed: Rc::new(|| {
                crate::sys::exists("/usr/lib/udev/rules.d/60-redku-tpm-nvpcr.rules")
            }),
            tpm_nvpcr_retrigger: Rc::new(|| {
                let _ = crate::sys::run_quiet(
                    "sudo",
                    &[
                        "-n",
                        "udevadm",
                        "trigger",
                        "--action=change",
                        "--subsystem-match=tpmrm",
                        "--settle",
                    ],
                );
            }),
            tpm_nvpcr_rerun: Rc::new(|unit: &str| {
                crate::sys::run_quiet("sudo", &["-n", "systemctl", "reset-failed", unit])?;
                // The early setup is condition-skipped once the SRK is
                // published; the measurement units now exit cleanly on
                // a marked TPM.
                if unit == "systemd-tpm2-setup-early.service" {
                    return Ok(());
                }
                crate::sys::run_quiet("sudo", &["-n", "systemctl", "restart", unit])
            }),
            wifi_radio_present: Rc::new(wifi_regdom::wifi_radio_present),
            wifi_regdom: Rc::new(wifi_regdom::wifi_regdom),
            set_wifi_regdom: Rc::new(|country: &str| wifi_regdom::set_wifi_regdom(country)),
            wifi_regdom_helper_present: Rc::new(wifi_regdom::wifi_regdom_helper_present),
            wifi_locale_country: Rc::new(wifi_regdom::wifi_locale_country),
            list_pinned_bssid_profiles: Rc::new(wifi_bssid_pin::list_pinned_bssid_profiles),
            unpin_bssid_profile: Rc::new(wifi_bssid_pin::unpin_bssid_profile),
            fingerprint_module_path: Rc::new(|| {
                "/usr/lib/security/pam_fprintd_grosshack.so".to_string()
            }),
            fingerprint_reader_present: Rc::new(fingerprint::fingerprint_reader_present),
            // Composite hooks are installed only by `wire_pacman_db`, over
            // one snapshot sharing the run's local-DB state. Failing loudly
            // here catches a composite added without wiring instead of
            // silently running against unwired host hooks.
            fingerprint_provider_available: Rc::new(|| panic!("unwired composite hook")),
            fingerprint_install: Rc::new(|| panic!("unwired composite hook")),
            fingerprint_install_advice: Rc::new(|| panic!("unwired composite hook")),
            fingerprint_failure_advice: Rc::new(|| panic!("unwired composite hook")),
            gather_dgpu_state: Rc::new(dgpu_panel::gather_dgpu_state),
            ppd_power_profiles_state: Rc::new(ppd_amdgpu::ppd_power_profiles_state),
            gather_monitors: Rc::new(|| {
                redku_wm::Client::open()
                    .state()
                    .map(|snap| snap.outputs)
                    .unwrap_or_default()
            }),
            package_remove: Rc::new(|names: &[String]| {
                let mut argv: Vec<&str> = vec!["remove"];
                argv.extend(names.iter().map(String::as_str));
                host_pkg_code_refs(&argv)
            }),
            quickshell_install: Rc::new(|| {
                crate::sys::sudo(&["redku-host", "pkg", "install", "quickshell"])
            }),
            nvidia_pci_output: Rc::new(|| crate::sys::run_out("lspci", &[]).unwrap_or_default()),
            xbps_package_list: Rc::new(|| report::capture_out("xbps-query", &["-l"])),
            restore_nouveau_config: Rc::new(|| panic!("unwired composite hook")),
            rebuild_kepler_nouveau: Rc::new(|| panic!("unwired composite hook")),
            remove_kepler580: Rc::new(|_pkg: &str| panic!("unwired composite hook")),
            kepler580_remove: Rc::new(|| crate::sys::sudo(&kepler::kepler580_removal_args())),
            nvidia_module_dir: Rc::new(|| "/sys/module/nvidia".to_string()),
            nvidia_package_installed: Rc::new(|_name: &str| panic!("unwired composite hook")),
            box_installed_at: Rc::new(|| {
                let first = std::fs::read_to_string("/var/log/pacman.log")
                    .ok()
                    .and_then(|body| body.lines().next().map(str::to_string));
                first.and_then(|line| pacnew::parse_pacman_log_stamp(&line))
            }),
            nvidia_restart_status: Rc::new(|| {
                crate::updater::update::detect_nvidia_restart(
                    &|path: &str| std::fs::read_to_string(path).map_err(|e| e.to_string()),
                    &|| crate::sys::run_out("modinfo", &["-F", "version", "nvidia"]),
                )
            }),
            asus_aura_status: Rc::new(|| panic!("unwired composite hook")),
            asus_provider_available: Rc::new(|| panic!("unwired composite hook")),
            install_asus_aura: Rc::new(|| panic!("unwired composite hook")),
            start_asus_aura: Rc::new(|| panic!("unwired composite hook")),
            qmk_status: Rc::new(qmk::probe_qmk_status),
            qmk_provider_available_field: Rc::new(|| panic!("unwired composite hook")),
            install_qmk: Rc::new(|| panic!("unwired composite hook")),
            reload_qmk_udev: Rc::new(qmk::reload_qmk_udev),
            report_package_version: Rc::new(|name| {
                crate::sys::run_out("redku-host", &["pkg", "version", name])
                    .ok()
                    .map(|out| out.trim().to_string())
            }),
            memory_paths: Rc::new(memory::production_memory_paths),
            euid: Rc::new(|| unsafe { libc::geteuid() }),
            lookup_user: Rc::new(user_context::lookup_user),
            current_user: Rc::new(user_context::current_user),
            resolved_user: Rc::new(Mutex::new(None)),
        };
        // Composite hooks stay unwired until `wire_pacman_db` installs every
        // one of them over a single wired snapshot sharing the run's DB.
        hooks
    }
}

impl Default for Hooks {
    fn default() -> Hooks {
        let manager_cache: Rc<RefCell<Option<Result<String, String>>>> =
            Rc::new(RefCell::new(None));
        let pacman_db = Rc::new(RefCell::new(pacman_db::PacmanDb::default()));
        let pci_cache: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let mut hooks = Hooks::base();
        wire_pacman_db(&mut hooks, pacman_db, manager_cache, pci_cache);
        hooks
    }
}

/// Replaces the package-related hooks with in-process local-DB probes and
/// wraps every package-mutating hook with snapshot invalidation. Kept as one
/// function so `Hooks::default` and tests exercise the same wiring.
fn wire_pacman_db(
    hooks: &mut Hooks,
    pacman_db: Rc<RefCell<pacman_db::PacmanDb>>,
    manager_cache: Rc<RefCell<Option<Result<String, String>>>>,
    pci_cache: Rc<RefCell<Option<String>>>,
) {
    let fallback_installed = Rc::clone(&hooks.package_installed);
    let fallback_owner = Rc::clone(&hooks.package_owner);
    let fallback_dep = Rc::clone(&hooks.package_installed_as_dep);
    let fallback_version = Rc::clone(&hooks.report_package_version);
    let original_package_install = Rc::clone(&hooks.package_install);
    let original_aur_package_install = Rc::clone(&hooks.aur_package_install);
    let original_install_shipped_apps = Rc::clone(&hooks.install_shipped_apps);
    let original_mark_apps_explicit = Rc::clone(&hooks.mark_apps_explicit);
    let original_remove_retired_app = Rc::clone(&hooks.remove_retired_app);
    let original_retired_compositor_run = Rc::clone(&hooks.retired_compositor_run);
    let original_package_remove = Rc::clone(&hooks.package_remove);
    let original_kepler580_remove = Rc::clone(&hooks.kepler580_remove);
    let original_quickshell_install = Rc::clone(&hooks.quickshell_install);

    hooks.package_manager = {
        let cache = Rc::clone(&manager_cache);
        Rc::new(move || cached_manager(&cache))
    };
    let pacman_host = {
        let cache = Rc::clone(&manager_cache);
        Rc::new(move || {
            cached_manager(&cache)
                .map(|manager| manager == "pacman")
                .unwrap_or(false)
        })
    };
    hooks.package_installed = {
        let db = Rc::clone(&pacman_db);
        let host = Rc::clone(&pacman_host);
        Rc::new(move |name| {
            if host() {
                if let pacman_db::Answer::Value(answer) = db.borrow_mut().installed(name) {
                    return answer;
                }
            }
            fallback_installed(name)
        })
    };
    hooks.package_install = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |names| with_pacman_db_invalidation(&db, || original_package_install(names)))
    };
    hooks.aur_package_install = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |pkg| with_pacman_db_invalidation(&db, || original_aur_package_install(pkg)))
    };
    hooks.package_owner = {
        let db = Rc::clone(&pacman_db);
        let host = Rc::clone(&pacman_host);
        Rc::new(move |path: &str| {
            if host() {
                match db.borrow_mut().owner(path) {
                    pacman_db::Answer::Value(owner) => return owner,
                    pacman_db::Answer::Unavailable => return conflicting_files::pacman_owner(path),
                }
            }
            fallback_owner(path)
        })
    };
    hooks.package_installed_as_dep = {
        let db = Rc::clone(&pacman_db);
        let host = Rc::clone(&pacman_host);
        Rc::new(move |pkg: &str| {
            if host() {
                if let pacman_db::Answer::Value(answer) = db.borrow_mut().installed_as_dep(pkg) {
                    return answer;
                }
            }
            fallback_dep(pkg)
        })
    };
    hooks.install_shipped_apps = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |pkgs: &[String]| {
            with_pacman_db_invalidation(&db, || original_install_shipped_apps(pkgs))
        })
    };
    hooks.mark_apps_explicit = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |pkgs: &[String]| {
            with_pacman_db_invalidation(&db, || original_mark_apps_explicit(pkgs))
        })
    };
    hooks.remove_retired_app = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |pkg: &str| {
            with_pacman_db_invalidation(&db, || original_remove_retired_app(pkg))
        })
    };
    hooks.retired_compositor_run = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |args: &[&str]| {
            with_pacman_db_invalidation(&db, || original_retired_compositor_run(args))
        })
    };
    hooks.package_remove = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move |names: &[String]| {
            with_pacman_db_invalidation(&db, || original_package_remove(names))
        })
    };
    hooks.kepler580_remove = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move || with_pacman_db_invalidation(&db, || original_kepler580_remove()))
    };
    hooks.quickshell_install = {
        let db = Rc::clone(&pacman_db);
        Rc::new(move || with_pacman_db_invalidation(&db, || original_quickshell_install()))
    };
    hooks.nvidia_pci_output = {
        let cache = Rc::clone(&pci_cache);
        Rc::new(move || {
            if let Some(cached) = cache.borrow().as_ref() {
                return cached.clone();
            }
            let output = crate::sys::run_out("lspci", &[]).unwrap_or_default();
            *cache.borrow_mut() = Some(output.clone());
            output
        })
    };
    hooks.nvidia_package_installed = {
        let db = Rc::clone(&pacman_db);
        let cache = Rc::clone(&manager_cache);
        Rc::new(move |name: &str| {
            // nvidiaPackageManager falls back to pacman when the host
            // cannot name its manager.
            let pacman = cached_manager(&cache)
                .map(|manager| manager == "pacman")
                .unwrap_or(true);
            if pacman {
                if let pacman_db::Answer::Value(answer) = db.borrow_mut().installed(name) {
                    return answer;
                }
                return crate::sys::pkg_installed(name);
            }
            host_pkg_code(&["installed", name]) == EXIT_OK
        })
    };
    hooks.report_package_version = {
        let db = Rc::clone(&pacman_db);
        let cache = Rc::clone(&manager_cache);
        Rc::new(move |name| {
            let pacman = cached_manager(&cache)
                .map(|manager| manager == "pacman")
                .unwrap_or(false);
            if pacman {
                match db.borrow_mut().version(name) {
                    pacman_db::Answer::Value(version) => return version,
                    pacman_db::Answer::Unavailable => {}
                }
            }
            fallback_version(name)
        })
    };

    // One wired snapshot for every composite hook (`fingerprint_install`,
    // `install_qmk`, `install_asus_aura`, `remove_kepler580`, the status
    // probes). They used to build a fresh `Hooks::default()` per call, which
    // opened a second pacman DB snapshot that no mutation invalidation ever
    // touched. They now share the run's DB, and each mutating entry point
    // also invalidates explicitly around the whole operation.
    let wired = hooks.clone();
    hooks.fingerprint_provider_available = {
        let wired = wired.clone();
        Rc::new(move || fingerprint::fingerprint_provider_available(&wired))
    };
    hooks.fingerprint_install = {
        let db = Rc::clone(&pacman_db);
        let wired = wired.clone();
        Rc::new(move || {
            with_pacman_db_invalidation(&db, || fingerprint::fingerprint_install(&wired))
        })
    };
    hooks.fingerprint_install_advice = {
        let wired = wired.clone();
        Rc::new(move || fingerprint::fingerprint_install_advice(&wired))
    };
    hooks.fingerprint_failure_advice = {
        let wired = wired.clone();
        Rc::new(move || fingerprint::fingerprint_failure_advice(&wired))
    };
    hooks.restore_nouveau_config = {
        let wired = wired.clone();
        Rc::new(move || nvidia_modeset::restore_nouveau_config(&wired))
    };
    hooks.rebuild_kepler_nouveau = {
        let wired = wired.clone();
        Rc::new(move || nvidia_modeset::rebuild_initramfs(&wired))
    };
    hooks.remove_kepler580 = {
        let db = Rc::clone(&pacman_db);
        let wired = wired.clone();
        Rc::new(move |pkg: &str| {
            with_pacman_db_invalidation(&db, || kepler::nvidia_remove_package(&wired, pkg))
        })
    };
    hooks.asus_aura_status = {
        let wired = wired.clone();
        Rc::new(move || asus_aura::probe_asus_aura_status(&wired))
    };
    hooks.asus_provider_available = {
        let wired = wired.clone();
        Rc::new(move || asus_aura::asus_provider_available(&wired))
    };
    hooks.install_asus_aura = {
        let db = Rc::clone(&pacman_db);
        let wired = wired.clone();
        Rc::new(move || with_pacman_db_invalidation(&db, || asus_aura::install_asus_aura(&wired)))
    };
    hooks.start_asus_aura = {
        let wired = wired.clone();
        Rc::new(move || asus_aura::start_asus_aura(&wired))
    };
    hooks.qmk_provider_available_field = {
        let wired = wired.clone();
        Rc::new(move || qmk::qmk_provider_available(&wired))
    };
    hooks.install_qmk = {
        let db = Rc::clone(&pacman_db);
        let wired = wired.clone();
        Rc::new(move || with_pacman_db_invalidation(&db, || qmk::install_qmk(&wired)))
    };
}

/// Runs a package-mutating operation and drops the local DB snapshot even if
/// the operation failed: pacman may have committed part of the transaction,
/// and a later probe must see whatever the DB now holds.
fn with_pacman_db_invalidation<T>(
    db: &Rc<RefCell<pacman_db::PacmanDb>>,
    operation: impl FnOnce() -> T,
) -> T {
    let result = operation();
    db.borrow_mut().invalidate();
    result
}

#[cfg(test)]
pub(crate) struct ScopedCwd {
    previous: std::path::PathBuf,
}

#[cfg(test)]
impl ScopedCwd {
    /// Changes the process working directory and restores it on drop, for
    /// tests that pin pacman's CWD-relative path semantics. Callers hold
    /// `crate::sys::testenv::env_lock()`.
    pub(crate) fn set(path: &std::path::Path) -> ScopedCwd {
        let previous = std::env::current_dir().expect("current dir");
        std::env::set_current_dir(path).expect("set current dir");
        ScopedCwd { previous }
    }
}

#[cfg(test)]
impl Drop for ScopedCwd {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

#[cfg(test)]
impl Hooks {
    /// Production wiring against a fixture local database, for end-to-end
    /// reconciler tests without touching the host DB. `configure` replaces
    /// the underlying command closures *before* `wire_pacman_db` wraps them,
    /// so tests exercise the real production invalidation wrapper rather
    /// than bypassing it.
    pub(crate) fn with_pacman_db_configured(
        root: &std::path::Path,
        configure: impl FnOnce(&mut Hooks),
    ) -> Hooks {
        let manager_cache: Rc<RefCell<Option<Result<String, String>>>> =
            Rc::new(RefCell::new(Some(Ok("pacman".to_string()))));
        let pacman_db = Rc::new(RefCell::new(pacman_db::PacmanDb::at(root)));
        let pci_cache: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(Some(String::new())));
        let mut hooks = Hooks::base();
        configure(&mut hooks);
        wire_pacman_db(&mut hooks, pacman_db, manager_cache, pci_cache);
        hooks
    }
}

fn host_pkg_code(args: &[&str]) -> i32 {
    host_pkg_code_refs(args)
}

fn host_pkg_code_refs(args: &[&str]) -> i32 {
    let mut argv: Vec<&str> = vec!["pkg"];
    argv.extend_from_slice(args);
    host_code(&argv)
}

/// `redku-host pkg install --aur <pkg>`, the AUR lane used for packages
/// such as pam-fprint-grosshack and qmk-hid.
fn run_aur_package_install(pkg: &str) -> i32 {
    match std::process::Command::new("redku-host")
        .args(["pkg", "install", "--aur", pkg])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.code().unwrap_or(-1),
        Err(_) => 1,
    }
}

fn host_service_code(args: &[&str]) -> i32 {
    let mut argv: Vec<&str> = vec!["svc"];
    argv.extend_from_slice(args);
    host_code(&argv)
}

fn host_session_code(args: &[&str]) -> i32 {
    host_code(args)
}

fn host_code(argv: &[&str]) -> i32 {
    match std::process::Command::new("redku-host")
        .args(argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.code().unwrap_or(-1),
        Err(_) => 1,
    }
}

/// One package-manager detection per doctor run: the probe spawns
/// `redku-host pkgmgr`, and the manager cannot change mid-run.
fn cached_manager(cache: &RefCell<Option<Result<String, String>>>) -> Result<String, String> {
    if let Some(value) = cache.borrow().as_ref() {
        return value.clone();
    }
    let value = default_package_manager();
    *cache.borrow_mut() = Some(value.clone());
    value
}

/// The host package manager (`host.Default().PackageManager`): the env
/// override wins, then the binary answers.
fn default_package_manager() -> Result<String, String> {
    if let Ok(manager) = std::env::var("REDKU_HOST_PKGMGR") {
        let manager = manager.trim();
        if !manager.is_empty() {
            if matches!(manager, "pacman" | "xbps" | "dnf") {
                return Ok(manager.to_string());
            }
            return Err(redku_i18n::tf(
                "invalid REDKU_HOST_PKGMGR %s",
                &[&format!("\"{manager}\"")],
            ));
        }
    }
    match crate::sys::run_out("redku-host", &["pkgmgr"]) {
        Ok(out) => {
            let manager = out.trim();
            if matches!(manager, "pacman" | "xbps" | "dnf") {
                Ok(manager.to_string())
            } else if manager.is_empty() {
                Err("no supported package manager found".to_string())
            } else {
                Err(format!("no supported package manager found: {manager}"))
            }
        }
        Err(err) => Err(err),
    }
}

/// The host init system (`host.Default().Init`): the env override wins,
/// then the systemd runtime dir decides.
fn default_init_system() -> Result<String, String> {
    if let Ok(init) = std::env::var("REDKU_HOST_INIT") {
        let init = init.trim();
        if !init.is_empty() {
            if matches!(init, "systemd" | "runit") {
                return Ok(init.to_string());
            }
            return Err(redku_i18n::tf(
                "invalid REDKU_HOST_INIT %s",
                &[&format!("\"{init}\"")],
            ));
        }
    }
    if std::fs::metadata("/run/systemd/system")
        .map(|info| info.is_dir())
        .unwrap_or(false)
    {
        Ok("systemd".to_string())
    } else {
        Ok("runit".to_string())
    }
}

/// Whether the host provides Redku's snapper safety net, mirroring
/// `host.Default().Snapshots`.
fn default_snapshots() -> (bool, String) {
    let manager = match default_package_manager() {
        Ok(manager) => manager,
        Err(_) => {
            return (
                false,
                redku_i18n::t(
                    "Snapshots are not available on this host, so updates cannot be rolled back.",
                )
                .to_string(),
            );
        }
    };
    if !matches!(manager.as_str(), "pacman" | "xbps" | "dnf") {
        return (
            false,
            redku_i18n::t(
                "Snapshots are not available on this host, so updates cannot be rolled back.",
            )
            .to_string(),
        );
    }
    if let Some(preview) = snapshot_preview() {
        return (
            false,
            redku_i18n::tf(
                "This boot runs %s read-only and keeps its changes in RAM. Run `sudo redku boot-menu restore` to make it the system, or reboot to go back.",
                &[&snapshot_label(&preview)],
            ),
        );
    }
    (true, String::new())
}

fn snapshot_preview() -> Option<String> {
    let data = std::fs::read_to_string("/proc/cmdline").ok()?;
    for field in data.split_whitespace() {
        if let Some(value) = field.strip_prefix("rd.redku.preview=") {
            return Some(value.to_string());
        }
    }
    None
}

fn snapshot_label(path: &str) -> String {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.len() == 3 && parts[0] == ".snapshots" && parts[2] == "snapshot" {
        return redku_i18n::tf("snapshot %s", &[&parts[1]]);
    }
    path.to_string()
}

/// Failed services in both scopes, mirroring Go's `failedServices`: the
/// user scope through the host seam, the system scope through
/// `sudo -n redku-host svc --system failed`, whose failure keeps the
/// user list and reports the sentinel message.
fn default_failed_services() -> (Vec<ServiceFailure>, Option<String>) {
    let mut user_failures: Vec<ServiceFailure> = Vec::new();
    let init = default_init_system().unwrap_or_default();
    if init == "systemd" {
        match std::process::Command::new("systemctl")
            .args(["--user", "--failed", "--no-legend", "--plain"])
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    if let Some(name) = line.split_whitespace().next() {
                        user_failures.push(ServiceFailure {
                            scope: "--user".to_string(),
                            name: name.to_string(),
                        });
                    }
                }
            }
            Ok(output) => {
                return (
                    Vec::new(),
                    Some(format!(
                        "list failed user services: systemctl exited {}",
                        output.status.code().unwrap_or(-1)
                    )),
                );
            }
            Err(err) => return (Vec::new(), Some(err.to_string())),
        }
    } else {
        match crate::sys::run_out("redku-host", &["svc", "--user", "failed"]) {
            Ok(out) => {
                for name in non_empty_lines(&out) {
                    user_failures.push(ServiceFailure {
                        scope: "--user".to_string(),
                        name: name.trim().to_string(),
                    });
                }
            }
            Err(err) => return (Vec::new(), Some(err)),
        }
    }

    let host_bin =
        std::env::var("REDKU_HOST_BIN").unwrap_or_else(|_| "/usr/bin/redku-host".to_string());
    let host_bin = if host_bin.is_empty() {
        "/usr/bin/redku-host".to_string()
    } else {
        host_bin
    };
    match crate::sys::run_out("sudo", &["-n", &host_bin, "svc", "--system", "failed"]) {
        Err(_) => (
            user_failures,
            Some("system service health unavailable".to_string()),
        ),
        Ok(out) => {
            let mut failures: Vec<ServiceFailure> = non_empty_lines(&out)
                .into_iter()
                .map(|name| ServiceFailure {
                    scope: "--system".to_string(),
                    name: name.trim().to_string(),
                })
                .collect();
            failures.extend(user_failures);
            (failures, None)
        }
    }
}

/// Names the account doctor grants access to a root resource, read from
/// the environment so it holds whether doctor runs as the user or sudo.
/// Mirrors `doctorUser`.
#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn doctor_user() -> String {
    if let Ok(user) = std::env::var("USER") {
        if !user.is_empty() {
            return user;
        }
    }
    std::env::var("LOGNAME").unwrap_or_default()
}

/// Whether a process with this exact name is running (`pgrep -x`).
pub(crate) fn process_running(name: &str) -> bool {
    std::process::Command::new("pgrep")
        .args(["-x", name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// The dnf frontend binary this host uses (`host.DNFCommand`): dnf5
/// when present, else dnf.
pub(crate) fn dnf_command() -> String {
    if crate::sys::look_path("dnf5").is_some() {
        "dnf5".to_string()
    } else {
        "dnf".to_string()
    }
}

pub(crate) fn has_pacman(hooks: &Hooks) -> bool {
    matches!((hooks.package_manager)(), Ok(manager) if manager == "pacman")
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn xbps_host(hooks: &Hooks) -> bool {
    matches!((hooks.package_manager)(), Ok(manager) if manager == "xbps")
}

pub(crate) fn dnf_host(hooks: &Hooks) -> bool {
    matches!((hooks.package_manager)(), Ok(manager) if manager == "dnf")
}

/// `(note, false)` when pacman does not apply here, mirroring `pacmanHost`.
pub(crate) fn pacman_host(subject: &str, hooks: &Hooks) -> (Option<RecResult>, bool) {
    if !has_pacman(hooks) {
        return (
            Some(note_res(redku_i18n::tf(
                "%s is not applicable on this host",
                &[&subject],
            ))),
            false,
        );
    }
    (None, true)
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn doctor_package_unavailable(hooks: &Hooks, manager: &str, name: &str) -> bool {
    manager != "pacman" && (hooks.package_availability)(name) == EXIT_NOT_PROVIDED
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn system_service_enabled(hooks: &Hooks, name: &str) -> bool {
    (hooks.service)(&["--system", "is-enabled", name]) == EXIT_OK
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn run_system_service(hooks: &Hooks, args: &[&str]) -> Result<(), String> {
    let host_bin =
        std::env::var("REDKU_HOST_BIN").unwrap_or_else(|_| "/usr/bin/redku-host".to_string());
    let host_bin = if host_bin.is_empty() {
        "/usr/bin/redku-host".to_string()
    } else {
        host_bin
    };
    if xbps_host(hooks) {
        let mut argv: Vec<&str> = vec![&host_bin, "svc", "--system"];
        argv.extend_from_slice(args);
        crate::sys::sudo(&argv)
    } else {
        let mut argv: Vec<&str> = vec!["systemctl"];
        argv.extend_from_slice(args);
        crate::sys::sudo(&argv)
    }
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn system_service_enable_advice(hooks: &Hooks, name: &str, now: bool) -> String {
    if xbps_host(hooks) {
        if now {
            return redku_i18n::tf("sudo redku-host svc --system enable --now %s", &[&name]);
        }
        return redku_i18n::tf("sudo redku-host svc --system enable %s", &[&name]);
    }
    if now {
        return redku_i18n::tf("sudo systemctl enable --now %s", &[&name]);
    }
    redku_i18n::tf("sudo systemctl enable %s", &[&name])
}

pub(crate) fn doctor_memory_paths(hooks: &Hooks) -> memory::MemoryPaths {
    (hooks.memory_paths)()
}

pub(crate) fn non_empty_lines(s: &str) -> Vec<String> {
    s.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.to_string())
        .collect()
}

// ---- results ------------------------------------------------------------------

#[allow(dead_code)] // variants the reconciler batches construct
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecStatus {
    Ok,
    Note,
    Fixed,
    WouldFix,
    Warn,
    Failed,
    Dismissed,
}

impl RecStatus {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            RecStatus::Ok => "ok",
            RecStatus::Note => "note",
            RecStatus::Fixed => "fixed",
            RecStatus::WouldFix => "todo",
            RecStatus::Warn => "warn",
            RecStatus::Failed => "fail",
            RecStatus::Dismissed => "dismissed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecResult {
    pub status: RecStatus,
    pub detail: String,
    pub remedy: String,
}

#[allow(dead_code)] // builder the reconciler batches use
impl RecResult {
    pub(crate) fn with_fix(mut self, remedy: impl Into<String>) -> RecResult {
        self.remedy = remedy.into();
        self
    }
}

fn rec(status: RecStatus, detail: impl Into<String>) -> RecResult {
    RecResult {
        status,
        detail: detail.into(),
        remedy: String::new(),
    }
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn ok_res(detail: impl Into<String>) -> RecResult {
    rec(RecStatus::Ok, detail)
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn fixed_res(detail: impl Into<String>) -> RecResult {
    rec(RecStatus::Fixed, detail)
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn would_res(detail: impl Into<String>) -> RecResult {
    rec(RecStatus::WouldFix, detail)
}

pub(crate) fn warn_res(detail: impl Into<String>) -> RecResult {
    rec(RecStatus::Warn, detail)
}

pub(crate) fn fail_res(detail: impl Into<String>) -> RecResult {
    rec(RecStatus::Failed, detail)
}

pub(crate) fn note_res(detail: impl Into<String>) -> RecResult {
    rec(RecStatus::Note, detail)
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn inspection_res(permission_only: bool, detail: impl Into<String>) -> RecResult {
    if permission_only {
        note_res(detail)
    } else {
        warn_res(detail)
    }
}

/// One registered check: a display name and its reconciler.
#[derive(Clone)]
pub(crate) struct Reconciler {
    pub name: String,
    pub run: ReconcilerRunFn,
}

#[derive(Debug, Clone)]
pub(crate) struct Finding {
    pub name: String,
    pub res: RecResult,
}

/// Text bound for the terminal, split by stream.
#[derive(Debug, Default, Clone)]
pub(crate) struct DoctorOutput {
    pub stdout: String,
    pub stderr: String,
}

impl DoctorOutput {
    fn print(&self) {
        print!("{}", self.stdout);
        eprint!("{}", self.stderr);
    }
}

/// The registry, in Go's order. Entries land here as each reconciler
/// ports; the conditional Fedora/non-Fedora head follows the same shape.
pub(crate) fn reconcilers(hooks: &Hooks) -> Vec<Reconciler> {
    let fedora = dnf_host(hooks);
    let mut checks: Vec<Reconciler> = Vec::new();
    let push = |name: &str, run: ReconcilerRunFn, checks: &mut Vec<Reconciler>| {
        checks.push(Reconciler {
            name: redku_i18n::t(name).to_string(),
            run,
        });
    };
    if fedora {
        push(
            "earlier Fedora boot-menu leftovers",
            Rc::new(fedora_legacy::reconcile_fedora_legacy_boot),
            &mut checks,
        );
    }
    if !fedora {
        push(
            "swap kept out of snapshots",
            Rc::new(swap_subvolume::reconcile_swap_subvolume),
            &mut checks,
        );
    }
    push(
        "snapper configuration",
        Rc::new(snapper::reconcile_snapper),
        &mut checks,
    );
    push(
        "snapshot read access",
        Rc::new(snapper_access::reconcile_snapper_access),
        &mut checks,
    );
    push(
        "snapshot cleanup",
        Rc::new(reconcile_snapshots::reconcile_snapper_cleanup),
        &mut checks,
    );
    if !fedora {
        push(
            "limine boot menu layout",
            Rc::new(limine::reconcile_limine_layout),
            &mut checks,
        );
        push(
            "limine boot entry",
            Rc::new(limine::reconcile_limine_boot_entry),
            &mut checks,
        );
        push(
            "alongside boot entry",
            Rc::new(alongside::reconcile_alongside_boot_entry),
            &mut checks,
        );
        push(
            "limine UKI boot tree",
            Rc::new(limine_tree::reconcile_limine_uki_tree),
            &mut checks,
        );
        push(
            "installer pacman hook masks",
            Rc::new(pacman_hooks::reconcile_installer_pacman_hooks),
            &mut checks,
        );
        push(
            "limine kernel boot images",
            Rc::new(limine_images::reconcile_limine_kernel_images),
            &mut checks,
        );
        push(
            "boot menu dead entries",
            Rc::new(limine_entries::reconcile_limine_dead_entries),
            &mut checks,
        );
        push(
            "boot partition headroom",
            Rc::new(boot_space::reconcile_boot_space),
            &mut checks,
        );
        push(
            "boot volume writability",
            Rc::new(boot_rw::reconcile_boot_rw),
            &mut checks,
        );
        push(
            "initramfs GPU trim",
            Rc::new(initramfs_hooks::reconcile_initramfs_gpu_trim),
            &mut checks,
        );
        push(
            "initramfs console keys",
            Rc::new(initramfs_hooks::reconcile_initramfs_console_keys),
            &mut checks,
        );
        push(
            "limine autoboot",
            Rc::new(limine_tree::reconcile_limine_autoboot),
            &mut checks,
        );
        push(
            "limine snapshot sync",
            Rc::new(limine_tree::reconcile_limine_os_name),
            &mut checks,
        );
        push(
            "updatedb snapshot prune",
            Rc::new(reconcile_snapshots::reconcile_updatedb_prune),
            &mut checks,
        );
        push(
            "pacman database lock",
            Rc::new(pacman_lock::reconcile_pacman_lock),
            &mut checks,
        );
        push(
            "pacman progress bar",
            Rc::new(pacman_candy::reconcile_pacman_candy),
            &mut checks,
        );
        push(
            "multilib repository",
            Rc::new(multilib::reconcile_multilib_repo),
            &mut checks,
        );
        push(
            "conflicting Redku files",
            Rc::new(conflicting_files::reconcile_conflicting_redku_files),
            &mut checks,
        );
    }
    push(
        "stale update run-state",
        Rc::new(stale_update_run::reconcile_stale_update_run),
        &mut checks,
    );
    push(
        "leaked update sleep guard",
        Rc::new(sleep_guard::reconcile_leaked_sleep_guard),
        &mut checks,
    );
    push(
        "stale install crypt mapper",
        Rc::new(stale_crypt::reconcile_stale_crypt_mapper),
        &mut checks,
    );
    push(
        "redku package channel",
        Rc::new(package_channel::reconcile_redku_channel),
        &mut checks,
    );
    push(
        "boot guard",
        Rc::new(boot_guard::reconcile_boot_guard),
        &mut checks,
    );
    push(
        "update checkout pointer",
        Rc::new(repo_pointer::reconcile_repo_pointer),
        &mut checks,
    );
    push(
        "stale dev residue",
        Rc::new(dev_residue::reconcile_dev_residue),
        &mut checks,
    );
    push(
        "desktop settings store",
        Rc::new(desktop_store::reconcile_desktop_store),
        &mut checks,
    );
    push(
        "default app aliases",
        Rc::new(app_roles::reconcile_default_app_aliases),
        &mut checks,
    );
    push(
        "clickfinger default",
        Rc::new(clickfinger::reconcile_clickfinger_default),
        &mut checks,
    );
    push(
        "quick settings layout",
        Rc::new(quick_settings_layout::reconcile_quick_settings_layout),
        &mut checks,
    );
    push(
        "retired performance look switches",
        Rc::new(retired_perf_keys::reconcile_retired_perf_keys),
        &mut checks,
    );
    push(
        "retired Hub Advanced switch",
        Rc::new(retired_hub_advanced::reconcile_retired_hub_advanced),
        &mut checks,
    );
    push(
        "retired cursor keys",
        Rc::new(desktop_store::reconcile_retired_cursor_leaf),
        &mut checks,
    );
    push(
        "session target units",
        Rc::new(session_target::reconcile_session_target),
        &mut checks,
    );
    push(
        "Turnstile session bus",
        Rc::new(turnstile::reconcile_turnstile),
        &mut checks,
    );
    push(
        "user service activation",
        Rc::new(service_manifest::reconcile_service_manifest),
        &mut checks,
    );
    push(
        "desktop session components",
        Rc::new(session_components::reconcile_session_components),
        &mut checks,
    );
    push(
        "desktop portal routing",
        Rc::new(portal_routing::reconcile_portal_routing),
        &mut checks,
    );
    push(
        "desktop portal session",
        Rc::new(portal_session::reconcile_portal_session),
        &mut checks,
    );
    push(
        "audio service health",
        Rc::new(audio_service::reconcile_audio_service),
        &mut checks,
    );
    push(
        "audio playback routing",
        Rc::new(audio_routing::reconcile_audio_routing),
        &mut checks,
    );
    push(
        "keyboard layout code",
        Rc::new(kb_layout_code::reconcile_kb_layout_code),
        &mut checks,
    );
    push(
        "keyboard layout",
        Rc::new(keymap::reconcile_keymap),
        &mut checks,
    );
    push(
        "keyboard layout detection",
        Rc::new(keymap::reconcile_keyboard_seed),
        &mut checks,
    );
    push(
        "in-session lockscreen",
        Rc::new(lockscreen::reconcile_lockscreen),
        &mut checks,
    );
    push(
        "cursor theme",
        Rc::new(cursor_theme::reconcile_cursor_theme),
        &mut checks,
    );
    push(
        "GTK session theme",
        Rc::new(gtk_session::reconcile_gtk_session),
        &mut checks,
    );
    // dev residue, desktop store, app aliases, clickfinger, cursor
    // keys, session units, portal and audio reconcilers land in the
    // following batches.
    push(
        "Material Symbols icon font",
        Rc::new(icon_font::reconcile_icon_font),
        &mut checks,
    );
    push(
        "frame bar style name",
        Rc::new(frame_bars_style::reconcile_frame_bars_style),
        &mut checks,
    );
    push(
        "shell config schema",
        Rc::new(shell_config::reconcile_shell_config),
        &mut checks,
    );
    push(
        "login shell source",
        Rc::new(login_shell::reconcile_login_shell),
        &mut checks,
    );
    push(
        "zsh login config",
        Rc::new(zshrc::reconcile_zshrc),
        &mut checks,
    );
    push(
        "shell style knobs",
        Rc::new(legacy_knobs::reconcile_legacy_style_knobs),
        &mut checks,
    );
    push(
        "bar style",
        Rc::new(bar_style::reconcile_bar_style),
        &mut checks,
    );
    push(
        "retired shell menus",
        Rc::new(screenshot_menu::reconcile_retired_menus),
        &mut checks,
    );
    push(
        "window width cycle",
        Rc::new(width_cycle::reconcile_width_cycle),
        &mut checks,
    );
    push(
        "ryowalls app leftovers",
        Rc::new(ryowalls_removal::reconcile_ryowalls_removal),
        &mut checks,
    );
    push(
        "retired ryogami daemon",
        Rc::new(ryogami_removed::reconcile_ryogami_removed),
        &mut checks,
    );
    push(
        "duplicate launcher entries",
        Rc::new(launcher_duplicates::reconcile_launcher_duplicates),
        &mut checks,
    );
    push(
        "quick-settings capture tab",
        Rc::new(screenshot_menu::reconcile_capture_module),
        &mut checks,
    );
    push(
        "retired sidebar settings",
        Rc::new(sidebar_rework::reconcile_sidebar_rework),
        &mut checks,
    );
    push(
        "shipped app packages",
        Rc::new(shipped_apps::reconcile_shipped_apps),
        &mut checks,
    );
    push(
        "kernel header packages",
        Rc::new(kernel_headers::reconcile_kernel_headers),
        &mut checks,
    );
    push(
        "retired app packages",
        Rc::new(retired_apps::reconcile_retired_apps),
        &mut checks,
    );
    push(
        "retired compositor",
        Rc::new(retired_compositor::reconcile_retired_compositor),
        &mut checks,
    );
    push(
        "ghostty theme include",
        Rc::new(ghostty::reconcile_ghostty),
        &mut checks,
    );
    push(
        "obsidian palette snippet",
        Rc::new(obsidian::reconcile_obsidian_snippet),
        &mut checks,
    );
    push(
        "Vesktop palette preservation",
        Rc::new(vesktop_palette::reconcile_vesktop_palette),
        &mut checks,
    );
    push(
        "Redku Discord theme",
        Rc::new(discord_theme::reconcile_discord_theme),
        &mut checks,
    );
    push(
        "flatpak app channel",
        Rc::new(flatpak_remote::reconcile_flatpak_remote),
        &mut checks,
    );
    push(
        "Shelly Flatpak support",
        Rc::new(shelly::reconcile_shelly_flatpak),
        &mut checks,
    );
    push(
        "browser theme host",
        Rc::new(browser_theme::reconcile_browser_theme),
        &mut checks,
    );
    push(
        "zen browser policy",
        Rc::new(zen_policy::reconcile_zen_policy),
        &mut checks,
    );
    push(
        "zen browser animations",
        Rc::new(zen_userchrome::reconcile_zen_user_chrome),
        &mut checks,
    );
    push(
        "launcher local-frost default",
        Rc::new(launcher_frost::reconcile_launcher_local_frost_default),
        &mut checks,
    );
    push(
        "user edits overlay",
        Rc::new(user_edits::reconcile_user_edits),
        &mut checks,
    );
    push(
        "default app map",
        Rc::new(mime_defaults::reconcile_mime_defaults),
        &mut checks,
    );
    push(
        "keyring unlock policy",
        Rc::new(keyring_policy::reconcile_keyring),
        &mut checks,
    );
    push(
        "SDDM greeter theme",
        Rc::new(greeter::reconcile_greeter_theme),
        &mut checks,
    );
    push(
        "SDDM greeter display server",
        Rc::new(greeter::reconcile_greeter_display_server),
        &mut checks,
    );
    push(
        "login screen cursor",
        Rc::new(greeter::reconcile_greeter_cursor),
        &mut checks,
    );
    push(
        "fastfetch readout emblem",
        Rc::new(fastfetch::reconcile_fastfetch_emblem),
        &mut checks,
    );
    push(
        "rice fastfetch emblem",
        Rc::new(fastfetch::reconcile_rice_emblem),
        &mut checks,
    );
    push(
        "fastfetch OS line",
        Rc::new(fastfetch::reconcile_fastfetch_os_line),
        &mut checks,
    );
    push(
        "brand mark image",
        Rc::new(brand_logo::reconcile_brand_logo),
        &mut checks,
    );
    push(
        "this account's Redku files",
        Rc::new(account_seed::reconcile_account_seed),
        &mut checks,
    );
    push(
        "Hyprland config integrity",
        Rc::new(hyprland_config::reconcile_hyprland_config),
        &mut checks,
    );
    push(
        "window manager plugin builds",
        Rc::new(wm_plugins::reconcile_wm_plugins),
        &mut checks,
    );
    push(
        "stale window-border pin",
        Rc::new(border_pin::reconcile_border_pin),
        &mut checks,
    );
    push(
        "orphaned theme.lua",
        Rc::new(hyprland_config::reconcile_theme_lua),
        &mut checks,
    );
    push(
        "follow-mouse default",
        Rc::new(follow_mouse::reconcile_follow_mouse_default),
        &mut checks,
    );
    push(
        "follow-wallpaper default",
        Rc::new(theme_follow::reconcile_theme_follow_default),
        &mut checks,
    );
    push(
        "quickshell runtime",
        Rc::new(quickshell::reconcile_quickshell),
        &mut checks,
    );
    push(
        "quickshell QML cache",
        Rc::new(qmlcache::reconcile_qml_cache),
        &mut checks,
    );
    push(
        "compositor desktop variants",
        Rc::new(compositor_variants::reconcile_compositor_variants),
        &mut checks,
    );
    push(
        "compositor config tree",
        Rc::new(config_tree::reconcile_config_tree),
        &mut checks,
    );
    push(
        "desktop loads",
        Rc::new(shell_load::reconcile_shell_load),
        &mut checks,
    );
    push(
        "redku shell daemon",
        Rc::new(shell_daemon::reconcile_shell_daemon),
        &mut checks,
    );
    push(
        "duplicate desktop instances",
        Rc::new(shell_instances::reconcile_shell_instances),
        &mut checks,
    );
    push(
        "hermes agent",
        Rc::new(hermes_agent::reconcile_hermes_agent),
        &mut checks,
    );
    push(
        "recordings directory",
        Rc::new(recordings::reconcile_recordings_dir),
        &mut checks,
    );
    push(
        "memory pressure",
        Rc::new(memory::reconcile_memory_health),
        &mut checks,
    );
    push(
        "failed services",
        Rc::new(failed_services::reconcile_failed_units),
        &mut checks,
    );
    push(
        "btrfs device health",
        Rc::new(btrfs_health::reconcile_btrfs_health),
        &mut checks,
    );
    push(
        "wireless regulatory domain",
        Rc::new(wifi_regdom::reconcile_wifi_regdom),
        &mut checks,
    );
    push(
        "Wi-Fi access-point pins",
        Rc::new(wifi_bssid_pin::reconcile_wifi_bssid_pin),
        &mut checks,
    );
    // ASUS Aura, QMK/VIA and display backlight land in the next batch.
    push(
        "ASUS Aura lighting provider",
        Rc::new(asus_aura::reconcile_asus_aura),
        &mut checks,
    );
    push(
        "QMK/VIA keyboard lighting provider",
        Rc::new(qmk::reconcile_qmk),
        &mut checks,
    );
    push(
        "display backlight",
        Rc::new(backlight::reconcile_backlight),
        &mut checks,
    );
    push(
        "discrete GPU idle drain",
        Rc::new(dgpu_panel::reconcile_dgpu_panel),
        &mut checks,
    );
    push(
        "stale GPU render pin",
        Rc::new(gpu_pin::reconcile_gpu_pin),
        &mut checks,
    );
    push(
        "render pin vs panel driver",
        Rc::new(gpu_pin::reconcile_render_pin_panel),
        &mut checks,
    );
    push(
        "power profiles vs AMD GPU",
        Rc::new(ppd_amdgpu::reconcile_ppd_amdgpu),
        &mut checks,
    );
    push(
        "display resolution",
        Rc::new(display_modes::reconcile_display_modes),
        &mut checks,
    );
    push(
        "phantom Wayland output",
        Rc::new(phantom_output::reconcile_phantom_output),
        &mut checks,
    );
    push(
        "fingerprint unlock module",
        Rc::new(fingerprint::reconcile_fingerprint_module),
        &mut checks,
    );
    push(
        "Kepler NVIDIA recovery",
        Rc::new(kepler::reconcile_kepler_nvidia),
        &mut checks,
    );
    push(
        "NVIDIA boot reliability",
        Rc::new(nvidia_modeset::reconcile_nvidia_modeset),
        &mut checks,
    );
    push(
        "NVIDIA update guard hook",
        Rc::new(nvidia_modeset::reconcile_nvidia_guard_hook),
        &mut checks,
    );
    push(
        "NVIDIA sleep units",
        Rc::new(nvidia_modeset::reconcile_nvidia_sleep_units),
        &mut checks,
    );
    push(
        pacnew::pending_config_check_name(hooks),
        Rc::new(pacnew::reconcile_pacnew),
        &mut checks,
    );
    push(
        "package install reasons",
        Rc::new(install_reason::reconcile_install_reason),
        &mut checks,
    );
    push(
        "orphaned packages",
        Rc::new(pacnew::reconcile_orphans),
        &mut checks,
    );
    if let Some(restart) = nvidia_restart::nvidia_restart_check(hooks) {
        checks.push(restart);
    }
    checks
}

pub(crate) fn run_reconcilers(check_only: bool, hooks: &Hooks) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    let saved = match dismissals::load_dismissals() {
        Ok(saved) => saved,
        Err(err) => {
            out.push(Finding {
                name: redku_i18n::t("doctor dismissals").to_string(),
                res: fail_res(redku_i18n::tf("read dismissals: %v", &[&err])),
            });
            dismissals::Dismissals::new()
        }
    };
    for reconciler in (hooks.reconcilers)(hooks) {
        let name = reconciler.name.clone();
        out.push(Finding {
            name,
            res: dismissals::run_with_dismissals(&reconciler, check_only, &saved, hooks),
        });
    }
    out
}

// ---- rendering ----------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct RenderedFindings {
    pub stdout: String,
    pub stderr: String,
    pub warns: i32,
    pub fails: i32,
}

/// One line per finding (+ its remedy), rendered per stream. Without
/// verbose, only non-ok lines surface — a healthy box is quiet.
pub(crate) fn render_findings(findings: &[Finding], verbose: bool) -> RenderedFindings {
    let width = crate::sys::term_width();
    let mut rendered = RenderedFindings::default();
    let mut printed = 0;
    for finding in findings {
        match finding.res.status {
            RecStatus::Warn => rendered.warns += 1,
            RecStatus::Failed => rendered.fails += 1,
            _ => {}
        }
        if !verbose
            && matches!(
                finding.res.status,
                RecStatus::Ok | RecStatus::Note | RecStatus::Dismissed
            )
        {
            continue;
        }
        printed += 1;
        let to_stderr = matches!(finding.res.status, RecStatus::Warn | RecStatus::Failed);
        let buffer = if to_stderr {
            &mut rendered.stderr
        } else {
            &mut rendered.stdout
        };
        buffer.push_str(&format!(
            "  {} {}\n",
            status_glyph(finding.res.status),
            status_name(finding)
        ));
        if !finding.res.detail.is_empty() {
            buffer.push_str(&format!(
                "{}\n",
                detail_style(
                    finding.res.status,
                    &crate::sys::wrap(&finding.res.detail, width, "      ")
                )
            ));
        }
        if !finding.res.remedy.is_empty()
            && matches!(
                finding.res.status,
                RecStatus::WouldFix | RecStatus::Warn | RecStatus::Failed | RecStatus::Note
            )
        {
            buffer.push_str(&format!(
                "{}\n",
                crate::sys::brand(&crate::sys::wrap(
                    &format!("↳ {}", finding.res.remedy),
                    width,
                    "      "
                ))
            ));
        }
    }
    if printed == 0 {
        rendered.stdout.push_str(&format!(
            "  {} {}\n",
            crate::sys::green("✓"),
            redku_i18n::t("all checks passed")
        ));
    }
    rendered
}

fn status_glyph(status: RecStatus) -> String {
    match status {
        RecStatus::Ok | RecStatus::Fixed => crate::sys::green("✓"),
        RecStatus::Note | RecStatus::Dismissed => crate::sys::dim("·"),
        RecStatus::WouldFix => crate::sys::amber("›"),
        RecStatus::Warn => crate::sys::amber("!"),
        RecStatus::Failed => crate::sys::red("✗"),
    }
}

fn status_name(finding: &Finding) -> String {
    if matches!(finding.res.status, RecStatus::Ok | RecStatus::Note) {
        return finding.name.clone();
    }
    let mut name = crate::sys::bold(&finding.name);
    if finding.res.status == RecStatus::Fixed {
        name.push_str(&crate::sys::dim(&format!(" {}", redku_i18n::t("(fixed)"))));
    }
    if finding.res.status == RecStatus::Dismissed {
        name.push_str(&crate::sys::dim(&format!(
            " {}",
            redku_i18n::t("(dismissed)")
        )));
    }
    name
}

fn detail_style(status: RecStatus, text: &str) -> String {
    if matches!(
        status,
        RecStatus::Ok | RecStatus::Fixed | RecStatus::Note | RecStatus::Dismissed
    ) {
        crate::sys::dim(text)
    } else {
        text.to_string()
    }
}

// ---- entry point ---------------------------------------------------------------

fn doctor_usage() -> String {
    let mut usage = redku_i18n::tf(
        "Usage: redku doctor [--check] [--verbose] [--report [file]] [--explain]\n\n  (no args)        check, and apply the safe automatic fixes\n  --check, -n      report what is wrong without changing anything\n  --verbose, -v    also list the checks that passed and advisory notes\n  --report [file]  write a shareable diagnostic report for the maintainers\n                   (default: %s)\n  --explain        ask your cloud model (Groq/OpenRouter) to reason over the report\n  --json           emit findings as JSON (read-only; powers the Hub System Check)\n",
        &[&report::report_path("")],
    );
    usage.push_str(
        redku_i18n::t(
            "\n  --dismiss <name>  dismiss a current warn or todo by its full check name\n  --restore <name>  restore a dismissed check\n  --dismissed       list saved dismissals (also accepts --json)\n  Dismissals expire when the status, detail or remedy changes beyond whitespace.\n",
        ),
    );
    usage
}

/// Check, apply the safe fixes; on anything it can't fix, write a
/// maintainer report so the user always has something to share. Mirrors
/// `doctor.Run`.
pub(crate) fn run(args: &[String], hooks: &Hooks) -> Result<(), String> {
    let mut check_only = false;
    let mut want_report = false;
    let mut want_explain = false;
    let mut want_json = false;
    let mut verbose_flag = false;
    let mut report_to = String::new();
    let mut dismiss_action = String::new();
    let mut dismiss_name = String::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--check" | "-n" | "--dry-run" => check_only = true,
            "--report" => {
                want_report = true;
                if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                    report_to = args[i + 1].clone();
                    i += 1;
                }
            }
            "--explain" => want_explain = true,
            "--verbose" | "-v" => verbose_flag = true,
            "--json" => want_json = true,
            "--dismiss" | "--restore" | "--dismissed" => {
                if !dismiss_action.is_empty() {
                    return Err(redku_i18n::t("choose only one dismissal action").to_string());
                }
                dismiss_action = arg.trim_start_matches("--").to_string();
                if arg.as_str() == "--dismissed" {
                    dismiss_action = "list".to_string();
                } else {
                    if i + 1 >= args.len()
                        || args[i + 1].starts_with('-')
                        || args[i + 1].trim().is_empty()
                    {
                        return Err(redku_i18n::tf("%s requires a check name", &[&arg]));
                    }
                    i += 1;
                    dismiss_name = args[i].clone();
                }
            }
            "-h" | "--help" => {
                print!("{}", doctor_usage());
                return Ok(());
            }
            other => {
                return Err(redku_i18n::tf(
                    "unknown argument: %s (try --help)",
                    &[&other],
                ));
            }
        }
        i += 1;
    }

    if !dismiss_action.is_empty() {
        if check_only
            || want_report
            || want_explain
            || verbose_flag
            || (want_json && dismiss_action != "list")
        {
            return Err(redku_i18n::t(
                "dismissal actions cannot be combined with diagnostic flags",
            )
            .to_string());
        }
        user_context::configure_doctor_user(hooks, dismiss_action == "list")?;
        let checks = if dismiss_action == "dismiss" {
            (hooks.reconcilers)(hooks)
        } else {
            Vec::new()
        };
        let out = dismissals::manage_dismissals(
            &dismiss_action,
            &dismiss_name,
            &checks,
            want_json,
            hooks,
        )?;
        out.print();
        return Ok(());
    }

    // Read-only modes never mutate; show_all also lists ok + advisory notes.
    let read_only = check_only || want_report || want_explain || want_json;
    let show_all = read_only || verbose_flag;
    user_context::configure_doctor_user(hooks, read_only)?;
    let findings = run_reconcilers(read_only, hooks);
    if want_json {
        println!("{}", emit_findings_json(&findings)?);
        return Ok(());
    }
    let rendered = render_findings(&findings, show_all);
    let warns = rendered.warns;
    let fails = rendered.fails;
    print!("{}", rendered.stdout);
    eprint!("{}", rendered.stderr);

    if want_explain {
        let out = explain::explain_findings(&findings, hooks)?;
        out.print();
        return Ok(());
    }

    if want_report {
        let path = report::write_report(&report_to, &findings, hooks)
            .map_err(|err| redku_i18n::tf("writing report: %v", &[&err]))?;
        print!(
            "\n  {} diagnostic report written to {}\n",
            crate::sys::brand("➜"),
            path
        );
        println!(
            "    {}",
            crate::sys::dim(&redku_i18n::tf(
                "share it with the maintainers: %s",
                &[&REDKU_ISSUES_URL]
            ))
        );
        return Ok(());
    }

    // Couldn't fix everything: surface the AI option + a saved report so
    // the user always has a next step and a file to share.
    if warns + fails > 0 {
        let path = report::write_report("", &findings, hooks).unwrap_or_default();
        let noun = if warns + fails > 1 {
            redku_i18n::t("issues")
        } else {
            redku_i18n::t("issue")
        };
        eprintln!(
            "\n  {} {}",
            crate::sys::brand("➜"),
            crate::sys::bold(&redku_i18n::tf("found %d %s", &[&(warns + fails), &noun]))
        );
        eprintln!(
            "    {}  {}",
            crate::sys::brand("redku doctor --explain"),
            crate::sys::dim("AI diagnosis and a suggested fix")
        );
        if !path.is_empty() {
            eprintln!(
                "    {}",
                crate::sys::dim(&redku_i18n::tf("report saved: %s", &[&path]))
            );
        }
    }
    if fails > 0 {
        return Err(redku_i18n::tf("%d check(s) failed", &[&fails]));
    }
    Ok(())
}

// ---- JSON -----------------------------------------------------------------------

#[derive(Serialize)]
struct FindingJson {
    name: String,
    status: String,
    detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    remedy: String,
}

/// The machine-readable findings shape `redku doctor --json` emits so
/// the Hub can render a System Check without parsing the human output.
pub(crate) fn emit_findings_json(findings: &[Finding]) -> Result<String, String> {
    let out: Vec<FindingJson> = findings
        .iter()
        .map(|finding| FindingJson {
            name: finding.name.clone(),
            status: finding.res.status.label().to_string(),
            detail: finding.res.detail.clone(),
            remedy: finding.res.remedy.clone(),
        })
        .collect();
    // Go's MarshalIndent HTML-escapes <, > and &; serde_json does not.
    serde_json::to_string_pretty(&out)
        .map(|body| {
            body.replace('<', "\\u003c")
                .replace('>', "\\u003e")
                .replace('&', "\\u0026")
        })
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    fn test_hooks() -> Hooks {
        Hooks {
            euid: Rc::new(|| 1000),
            ..Hooks::default()
        }
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn run_rejects_bad_argument_combinations() {
        let _lock = env_lock();
        let home = temp_dir("doctor-run-home");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            (
                "XDG_STATE_HOME",
                &home.join(".local/state").to_string_lossy(),
            ),
        ]);
        let hooks = test_hooks();

        let err = run(&args(&["--dismiss"]), &hooks).unwrap_err();
        assert!(err.contains("requires a check name"), "{err}");

        let err = run(&args(&["--dismissed", "--restore", "check"]), &hooks).unwrap_err();
        assert!(err.contains("choose only one dismissal action"), "{err}");

        for invalid in [
            vec!["--dismiss", "check", "--json"],
            vec!["--dismissed", "--report"],
            vec!["--dismiss", "check", "--check"],
            vec!["--restore", "check", "-v"],
        ] {
            let err = run(&args(&invalid), &hooks).unwrap_err();
            assert!(
                err.contains("cannot be combined"),
                "{invalid:?} accepted as a dismissal combination: {err}"
            );
        }

        let err = run(&args(&["--bogus"]), &hooks).unwrap_err();
        assert!(err.contains("unknown argument: --bogus"), "{err}");

        let err = run(&args(&["--dismiss", ""]), &hooks).unwrap_err();
        assert!(err.contains("requires a check name"), "{err}");
    }

    #[test]
    fn render_findings_streams_and_counts() {
        let findings = vec![
            Finding {
                name: "healthy".into(),
                res: ok_res("fine"),
            },
            Finding {
                name: "advisory".into(),
                res: note_res("fyi").with_fix("optional"),
            },
            Finding {
                name: "fixed one".into(),
                res: fixed_res("done"),
            },
            Finding {
                name: "todo one".into(),
                res: would_res("later"),
            },
            Finding {
                name: "warned".into(),
                res: warn_res("careful").with_fix("do x"),
            },
            Finding {
                name: "broken".into(),
                res: fail_res("nope"),
            },
            Finding {
                name: "gone".into(),
                res: RecResult {
                    status: RecStatus::Dismissed,
                    detail: "x".into(),
                    remedy: String::new(),
                },
            },
        ];
        let quiet = render_findings(&findings, false);
        assert_eq!(quiet.warns, 1);
        assert_eq!(quiet.fails, 1);
        assert!(quiet.stdout.contains("(fixed)"), "{}", quiet.stdout);
        assert!(quiet.stdout.contains("todo one"), "{}", quiet.stdout);
        assert!(!quiet.stdout.contains("healthy"), "{}", quiet.stdout);
        assert!(!quiet.stdout.contains("advisory"), "{}", quiet.stdout);
        assert!(quiet.stderr.contains("warned"), "{}", quiet.stderr);
        assert!(quiet.stderr.contains("↳ do x"), "{}", quiet.stderr);
        assert!(quiet.stderr.contains("broken"), "{}", quiet.stderr);

        let verbose = render_findings(&findings, true);
        assert!(verbose.stdout.contains("healthy"), "{}", verbose.stdout);
        assert!(verbose.stdout.contains("(dismissed)"), "{}", verbose.stdout);

        let all_ok = render_findings(
            &[Finding {
                name: "healthy".into(),
                res: ok_res("fine"),
            }],
            false,
        );
        assert!(
            all_ok.stdout.contains("all checks passed"),
            "{}",
            all_ok.stdout
        );
        assert_eq!(all_ok.warns + all_ok.fails, 0);
    }

    #[test]
    fn emit_findings_json_shape() {
        assert_eq!(emit_findings_json(&[]).unwrap(), "[]");
        let findings = vec![
            Finding {
                name: "broken".into(),
                res: fail_res("nope <x>").with_fix("fix it"),
            },
            Finding {
                name: "healthy".into(),
                res: ok_res("fine"),
            },
        ];
        let json = emit_findings_json(&findings).unwrap();
        // Go's MarshalIndent HTML-escapes angle brackets.
        assert!(json.contains("\\u003cx\\u003e"), "{json}");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        let array = parsed.as_array().unwrap();
        assert_eq!(array[0]["name"], "broken");
        assert_eq!(array[0]["status"], "fail");
        assert_eq!(array[0]["remedy"], "fix it");
        assert_eq!(array[1]["status"], "ok");
        assert!(array[1].get("remedy").is_none(), "{parsed}");
    }

    #[test]
    fn status_labels_match_go() {
        assert_eq!(RecStatus::Ok.label(), "ok");
        assert_eq!(RecStatus::Note.label(), "note");
        assert_eq!(RecStatus::Fixed.label(), "fixed");
        assert_eq!(RecStatus::WouldFix.label(), "todo");
        assert_eq!(RecStatus::Warn.label(), "warn");
        assert_eq!(RecStatus::Failed.label(), "fail");
        assert_eq!(RecStatus::Dismissed.label(), "dismissed");
    }

    #[test]
    fn inspection_res_switches_on_permission_only() {
        assert_eq!(inspection_res(true, "x").status, RecStatus::Note);
        assert_eq!(inspection_res(false, "x").status, RecStatus::Warn);
    }

    #[test]
    fn doctor_user_prefers_user_env() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("USER", "desktop"), ("LOGNAME", "other")]);
        assert_eq!(doctor_user(), "desktop");
        let _guard = EnvGuard::set(&[("USER", ""), ("LOGNAME", "other")]);
        assert_eq!(doctor_user(), "other");
    }

    #[test]
    fn system_service_enable_advice_by_host() {
        let systemd_hooks = Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            ..Hooks::default()
        };
        assert_eq!(
            system_service_enable_advice(&systemd_hooks, "x.service", true),
            "sudo systemctl enable --now x.service"
        );
        assert_eq!(
            system_service_enable_advice(&systemd_hooks, "x.service", false),
            "sudo systemctl enable x.service"
        );
        let xbps_hooks = Hooks {
            package_manager: Rc::new(|| Ok("xbps".to_string())),
            ..Hooks::default()
        };
        assert_eq!(
            system_service_enable_advice(&xbps_hooks, "x.service", true),
            "sudo redku-host svc --system enable --now x.service"
        );
    }

    #[test]
    fn with_pacman_db_invalidation_reloads_desc_changes_that_leave_dir_mtime_alone() {
        let root = temp_dir("doctor-pacman-invalidate");
        let pkg = root.join("demo-1-1");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("desc"),
            "%NAME%\ndemo\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
        )
        .unwrap();
        std::fs::write(pkg.join("files"), "%FILES%\nusr/bin/demo\n").unwrap();
        let db = Rc::new(std::cell::RefCell::new(pacman_db::PacmanDb::at(&root)));
        assert_eq!(
            db.borrow_mut().installed_as_dep("demo"),
            pacman_db::Answer::Value(false)
        );
        // Simulate mark_apps_explicit rewriting %REASON%; the local DB
        // directory mtime does not change, so only the post-mutation
        // invalidation can make the next probe see the new state.
        with_pacman_db_invalidation(&db, || {
            std::fs::write(
                pkg.join("desc"),
                "%NAME%\ndemo\n\n%VERSION%\n1-1\n\n%REASON%\n1\n",
            )
            .unwrap();
        });
        assert_eq!(
            db.borrow_mut().installed_as_dep("demo"),
            pacman_db::Answer::Value(true)
        );
    }
    fn write_db_package_reason(root: &std::path::Path, name: &str, reason: &str) {
        let dir = root.join(format!("{name}-1-1"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("desc"),
            format!("%NAME%\n{name}\n\n%VERSION%\n1-1\n\n%REASON%\n{reason}\n"),
        )
        .unwrap();
        std::fs::write(dir.join("files"), format!("%FILES%\nusr/bin/{name}\n")).unwrap();
    }

    fn preserve_root_mtime(root: &std::path::Path, change: impl FnOnce()) {
        let before = std::fs::metadata(root)
            .and_then(|meta| meta.modified())
            .unwrap();
        change();
        std::fs::File::open(root)
            .unwrap()
            .set_modified(before)
            .unwrap();
        assert_eq!(
            std::fs::metadata(root)
                .and_then(|meta| meta.modified())
                .unwrap(),
            before,
            "fixture failed to preserve local DB directory mtime"
        );
    }

    fn add_package_preserving_root_mtime(root: &std::path::Path, name: &str) {
        preserve_root_mtime(root, || write_db_package_reason(root, name, "0"));
    }

    fn remove_package_preserving_root_mtime(root: &std::path::Path, name: &str) {
        preserve_root_mtime(root, || {
            std::fs::remove_dir_all(root.join(format!("{name}-1-1"))).unwrap();
        });
    }

    fn install_hook_scenario(
        label: &str,
        pkg: &str,
        configure: impl FnOnce(&mut Hooks, std::path::PathBuf),
        invoke: impl FnOnce(&Hooks),
    ) {
        let root = temp_dir(label);
        // Keep a valid local DB present so probes never fall back to the
        // host commands.
        write_db_package_reason(&root, "sentinel", "0");
        let cfg_root = root.clone();
        let hooks = Hooks::with_pacman_db_configured(&root, move |hooks| {
            configure(hooks, cfg_root);
        });
        assert!(
            !(hooks.package_installed)(pkg),
            "{label}: package present before mutation"
        );
        invoke(&hooks);
        assert!(
            (hooks.package_installed)(pkg),
            "{label}: mutation did not invalidate the shared local DB snapshot"
        );
    }

    fn remove_hook_scenario(
        label: &str,
        pkg: &str,
        configure: impl FnOnce(&mut Hooks, std::path::PathBuf),
        invoke: impl FnOnce(&Hooks),
    ) {
        let root = temp_dir(label);
        write_db_package_reason(&root, pkg, "0");
        let cfg_root = root.clone();
        let hooks = Hooks::with_pacman_db_configured(&root, move |hooks| {
            configure(hooks, cfg_root);
        });
        assert!(
            (hooks.package_installed)(pkg),
            "{label}: package missing before mutation"
        );
        invoke(&hooks);
        assert!(
            !(hooks.package_installed)(pkg),
            "{label}: removal did not invalidate the shared local DB snapshot"
        );
    }

    #[test]
    fn production_wiring_explicitly_invalidates_every_pacman_mutating_hook() {
        // Desc-only change (root mtime unchanged): only explicit invalidation
        // can refresh `%REASON%`.
        let root = temp_dir("doctor-wire-mark-explicit");
        write_db_package_reason(&root, "demo", "0");
        let cfg_root = root.clone();
        let hooks = Hooks::with_pacman_db_configured(&root, move |hooks| {
            hooks.mark_apps_explicit = Rc::new(move |_pkgs: &[String]| {
                std::fs::write(
                    cfg_root.join("demo-1-1").join("desc"),
                    "%NAME%\ndemo\n\n%VERSION%\n1-1\n\n%REASON%\n1\n",
                )
                .unwrap();
            });
        });
        assert!(
            !(hooks.package_installed_as_dep)("demo"),
            "fixture snapshot did not prime"
        );
        (hooks.mark_apps_explicit)(&["demo".to_string()]);
        assert!(
            (hooks.package_installed_as_dep)("demo"),
            "mark_apps_explicit wrapper did not invalidate"
        );

        install_hook_scenario(
            "doctor-wire-package-install",
            "pkg-install",
            |hooks, root| {
                hooks.package_install = Rc::new(move |names: &[String]| {
                    for name in names {
                        add_package_preserving_root_mtime(&root, name);
                    }
                    EXIT_OK
                });
            },
            |hooks| {
                assert_eq!(
                    (hooks.package_install)(&["pkg-install".to_string()]),
                    EXIT_OK
                );
            },
        );
        install_hook_scenario(
            "doctor-wire-aur-install",
            "pkg-aur",
            |hooks, root| {
                hooks.aur_package_install = Rc::new(move |name: &str| {
                    add_package_preserving_root_mtime(&root, name);
                    EXIT_OK
                });
            },
            |hooks| {
                assert_eq!((hooks.aur_package_install)("pkg-aur"), EXIT_OK);
            },
        );
        install_hook_scenario(
            "doctor-wire-shipped-apps",
            "pkg-shipped",
            |hooks, root| {
                hooks.install_shipped_apps = Rc::new(move |pkgs: &[String]| {
                    for name in pkgs {
                        add_package_preserving_root_mtime(&root, name);
                    }
                });
            },
            |hooks| {
                (hooks.install_shipped_apps)(&["pkg-shipped".to_string()]);
            },
        );
        remove_hook_scenario(
            "doctor-wire-package-remove",
            "pkg-remove",
            |hooks, root| {
                hooks.package_remove = Rc::new(move |names: &[String]| {
                    for name in names {
                        remove_package_preserving_root_mtime(&root, name);
                    }
                    EXIT_OK
                });
            },
            |hooks| {
                assert_eq!((hooks.package_remove)(&["pkg-remove".to_string()]), EXIT_OK);
            },
        );
        remove_hook_scenario(
            "doctor-wire-retired-app",
            "ryomotion",
            |hooks, root| {
                hooks.remove_retired_app = Rc::new(move |name: &str| {
                    remove_package_preserving_root_mtime(&root, name);
                    Ok(())
                });
            },
            |hooks| {
                (hooks.remove_retired_app)("ryomotion").unwrap();
            },
        );
        remove_hook_scenario(
            "doctor-wire-retired-compositor",
            "redku-desktop-mango",
            |hooks, root| {
                hooks.retired_compositor_run = Rc::new(move |args: &[&str]| {
                    remove_package_preserving_root_mtime(
                        &root,
                        args.last().copied().unwrap_or("redku-desktop-mango"),
                    );
                    Ok(())
                });
            },
            |hooks| {
                (hooks.retired_compositor_run)(&["pacman", "-Rdd", "redku-desktop-mango"]).unwrap();
            },
        );
        install_hook_scenario(
            "doctor-wire-quickshell",
            "quickshell",
            |hooks, root| {
                hooks.quickshell_install = Rc::new(move || {
                    add_package_preserving_root_mtime(&root, "quickshell");
                    Ok(())
                });
            },
            |hooks| {
                (hooks.quickshell_install)().unwrap();
            },
        );
        // Composite hooks run on the shared wired snapshot, not a fresh
        // `Hooks::default()` DB:
        install_hook_scenario(
            "doctor-wire-fingerprint",
            "pam-fprint-grosshack",
            |hooks, root| {
                hooks.aur_package_install = Rc::new(move |name: &str| {
                    add_package_preserving_root_mtime(&root, name);
                    EXIT_OK
                });
            },
            |hooks| {
                assert_eq!((hooks.fingerprint_install)(), EXIT_OK);
            },
        );
        install_hook_scenario(
            "doctor-wire-qmk",
            "qmk-hid",
            |hooks, root| {
                hooks.aur_package_install = Rc::new(move |name: &str| {
                    add_package_preserving_root_mtime(&root, name);
                    EXIT_OK
                });
            },
            |hooks| {
                (hooks.install_qmk)().unwrap();
            },
        );
        install_hook_scenario(
            "doctor-wire-asus-aura",
            "asusctl",
            |hooks, root| {
                hooks.package_install = Rc::new(move |names: &[String]| {
                    for name in names {
                        add_package_preserving_root_mtime(&root, name);
                    }
                    EXIT_OK
                });
            },
            |hooks| {
                (hooks.install_asus_aura)().unwrap();
            },
        );
        remove_hook_scenario(
            "doctor-wire-kepler580",
            "nvidia-580xx-dkms",
            |hooks, root| {
                hooks.kepler580_remove = Rc::new(move || {
                    remove_package_preserving_root_mtime(&root, "nvidia-580xx-dkms");
                    Ok(())
                });
            },
            |hooks| {
                (hooks.remove_kepler580)("nvidia-580xx-dkms").unwrap();
            },
        );
    }
}
