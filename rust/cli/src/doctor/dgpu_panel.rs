//! The discrete GPU idle drain, mirroring
//! `doctor/reconcile_dgpu_panel.go`: on an ASUS MUX laptop set to
//! Discrete mode the internal panel is wired straight to the dGPU,
//! so it can never runtime-suspend and burns ~10 W at idle. It only
//! REPORTS: it never writes the MUX knob, never flips a sysfs
//! value, and never reboots.

use std::collections::HashMap;
use std::path::PathBuf;

/// The slice of sysfs this check looks at, lifted to a value so the
/// decision ([`plan_dgpu_panel`]) is a pure function of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DgpuState {
    pub laptop: bool,
    pub present: bool,
    pub slot: String,
    pub panel_on_dgpu: bool,
    pub dgpu_outputs: Vec<String>,
    pub status: String,
    pub suspended: i64,
    pub watts: f64,
    pub rtd3: String,
    pub holders: Vec<String>,
}

/// One DRM card's identity from its device uevent.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CardInfo {
    pub driver: String,
    pub slot: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ConnectorInfo {
    pub card: String,
    pub output: String,
}

pub(crate) fn gather_dgpu_state() -> DgpuState {
    let mut state = DgpuState {
        laptop: is_laptop(),
        suspended: -1,
        watts: -1.0,
        ..DgpuState::default()
    };
    if !state.laptop {
        return state;
    }
    let cards = drm_cards();
    let Some((dcard, info)) = discrete_card(&cards) else {
        return state;
    };
    state.present = true;
    state.slot = info.slot.clone();
    let connectors = connected_connectors();
    state.panel_on_dgpu = all_connectors_on_dgpu(&dcard, &connectors);
    state.dgpu_outputs = outputs_on_card(&dcard, &connectors);
    state.status = super::report::read_file_safe(&format!(
        "/sys/class/drm/{dcard}/device/power/runtime_status"
    ))
    .trim()
    .to_string();
    if let Ok(n) = super::report::read_file_safe(&format!(
        "/sys/class/drm/{dcard}/device/power/runtime_suspended_time"
    ))
    .trim()
    .parse::<i64>()
    {
        state.suspended = n;
    }
    // Probe only a card confirmed pinned awake: a suspended card
    // must not be woken just to read numbers the report would not
    // print.
    if !dgpu_can_suspend(&state.status, state.suspended) {
        state.watts = dgpu_watts(&dcard, &info.driver);
        state.rtd3 = nvidia_runtime_d3(&info.slot);
        state.holders = dgpu_holders(&dgpu_device_nodes(&info.slot, &info.driver));
    }
    state
}

pub(crate) fn is_laptop() -> bool {
    match std::fs::read_dir("/sys/class/power_supply") {
        Ok(entries) => entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("BAT")),
        Err(_) => false,
    }
}

/// Each real DRM card (cardN, not its cardN-CONNECTOR subdevices) to
/// its driver and PCI slot from the device uevent.
pub(crate) fn drm_cards() -> HashMap<String, CardInfo> {
    drm_cards_at("/sys/class/drm")
}

pub(crate) fn drm_cards_at(root: &str) -> HashMap<String, CardInfo> {
    let mut out = HashMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_card_name(&name) {
            continue;
        }
        let (driver, slot) = parse_uevent(&super::report::read_file_safe(&format!(
            "{root}/{name}/device/uevent"
        )));
        out.insert(name, CardInfo { driver, slot });
    }
    out
}

/// Every DRM connector currently reporting connected, with its card
/// and user-facing output name.
pub(crate) fn connected_connectors() -> Vec<ConnectorInfo> {
    connected_connectors_at("/sys/class/drm")
}

pub(crate) fn connected_connectors_at(root: &str) -> Vec<ConnectorInfo> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(card) = connector_card(&name) else {
            continue;
        };
        if super::report::read_file_safe(&format!("{root}/{name}/status")).trim() == "connected" {
            out.push(ConnectorInfo {
                card: card.clone(),
                output: name
                    .strip_prefix(&format!("{card}-"))
                    .unwrap_or(&name)
                    .to_string(),
            });
        }
    }
    out
}

/// The card-only view used by the AMD PPD check.
pub(crate) fn connected_connector_cards() -> Vec<String> {
    connected_connectors()
        .into_iter()
        .map(|connector| connector.card)
        .collect()
}

/// Whether a DRM entry is a card node (card + digits), not a
/// cardN-CONNECTOR subdevice or a renderD/controlD node. Pure.
pub(crate) fn is_card_name(name: &str) -> bool {
    let Some(digits) = name.strip_prefix("card") else {
        return false;
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// The card a DRM connector belongs to (cardN-eDP-1 -> cardN), or
/// None when name is a card node itself or not a connector at all.
pub(crate) fn connector_card(name: &str) -> Option<String> {
    let (prefix, _) = name.split_once('-')?;
    is_card_name(prefix).then(|| prefix.to_string())
}

/// DRIVER and PCI_SLOT_NAME out of a DRM card's device uevent body.
/// Pure.
pub(crate) fn parse_uevent(body: &str) -> (String, String) {
    let (mut driver, mut slot) = (String::new(), String::new());
    for line in body.lines() {
        if let Some(value) = line.strip_prefix("DRIVER=") {
            driver = value.to_string();
        } else if let Some(value) = line.strip_prefix("PCI_SLOT_NAME=") {
            slot = value.to_string();
        }
    }
    (driver, slot)
}

/// The discrete GPU out of the DRM cards. NVIDIA (nvidia/nouveau)
/// is the verified discrete class; an amdgpu/i915 iGPU is never
/// mistaken for one. Pure over its input.
pub(crate) fn discrete_card(cards: &HashMap<String, CardInfo>) -> Option<(String, CardInfo)> {
    cards
        .iter()
        .find(|(_, info)| info.driver == "nvidia" || info.driver == "nouveau")
        .map(|(name, info)| (name.clone(), info.clone()))
}

/// Whether every connected connector belongs to the discrete GPU's
/// card. False with no connected connector.
pub(crate) fn all_connectors_on_dgpu(dgpu_card: &str, connected: &[ConnectorInfo]) -> bool {
    !connected.is_empty()
        && connected
            .iter()
            .all(|connector| connector.card == dgpu_card)
}

pub(crate) fn outputs_on_card(card: &str, connected: &[ConnectorInfo]) -> Vec<String> {
    connected
        .iter()
        .filter(|connector| connector.card == card)
        .map(|connector| connector.output.clone())
        .collect()
}

/// Whether the discrete GPU can runtime-suspend: asleep now, or
/// some time asleep since boot (or that time unreadable as != 0 in
/// the Go gate). Pure.
pub(crate) fn dgpu_can_suspend(status: &str, suspended: i64) -> bool {
    status == "suspended" || suspended != 0
}

/// The discrete GPU's current draw in watts, -1 when no source
/// answers. Prefers hwmon power1_average (microwatts); for NVIDIA
/// falls back to nvidia-smi power.draw under a hard timeout.
fn dgpu_watts(card: &str, driver: &str) -> f64 {
    let pattern = format!("/sys/class/drm/{card}/device/hwmon/hwmon*/power1_average");
    let matches = super::conflicting_files::glob_paths(&pattern);
    if let Some(first) = matches.first() {
        if let Ok(uw) = super::report::read_file_safe(first).trim().parse::<i64>() {
            if uw > 0 {
                return uw as f64 / 1e6;
            }
        }
    }
    if driver == "nvidia" && crate::sys::look_path("nvidia-smi").is_some() {
        let (out, code, err) = crate::sys::run_out_timeout(
            "nvidia-smi",
            &["--query-gpu=power.draw", "--format=csv,noheader,nounits"],
            3,
        );
        if err.is_none() && code == 0 {
            if let Ok(w) = out
                .trim()
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .parse::<f64>()
            {
                return w;
            }
        }
    }
    -1.0
}

/// The device files whose being held open keeps the discrete GPU
/// powered up.
fn dgpu_device_nodes(slot: &str, driver: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if !slot.is_empty() {
        for suffix in ["card", "render"] {
            let by_path = format!("/dev/dri/by-path/pci-{slot}-{suffix}");
            if let Ok(resolved) = std::fs::canonicalize(&by_path) {
                out.push(resolved);
            }
        }
    }
    if driver == "nvidia" || driver == "nouveau" {
        for node in super::conflicting_files::glob_paths("/dev/nvidia*") {
            let path = PathBuf::from(&node);
            if std::fs::metadata(&path)
                .map(|info| !info.is_dir())
                .unwrap_or(false)
            {
                out.push(path);
            }
        }
    }
    out
}

/// Processes holding one of those nodes open, deduplicated and
/// sorted.
fn dgpu_holders(nodes: &[PathBuf]) -> Vec<String> {
    if nodes.is_empty() {
        return Vec::new();
    }
    let want: std::collections::HashSet<String> = nodes
        .iter()
        .map(|node| node.to_string_lossy().into_owned())
        .collect();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for proc_entry in procs.flatten() {
        let name = proc_entry.file_name().to_string_lossy().into_owned();
        if name.parse::<i32>().is_err() {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(format!("/proc/{name}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            if !want.contains(&target.to_string_lossy().into_owned()) {
                continue;
            }
            let comm = super::report::read_file_safe(&format!("/proc/{name}/comm"))
                .trim()
                .to_string();
            if !comm.is_empty() && seen.insert(comm.clone()) {
                out.push(comm);
            }
            break;
        }
    }
    out.sort();
    out
}

fn nvidia_runtime_d3(slot: &str) -> String {
    if slot.is_empty() {
        return String::new();
    }
    parse_runtime_d3(&super::report::read_file_safe(&format!(
        "/proc/driver/nvidia/gpus/{slot}/power"
    )))
}

/// The "Runtime D3 status" value out of that procfs body. Pure.
pub(crate) fn parse_runtime_d3(body: &str) -> String {
    const KEY: &str = "Runtime D3 status:";
    for line in body.lines() {
        if let Some((_, value)) = line.split_once(KEY) {
            return value.trim().to_string();
        }
    }
    String::new()
}

/// Whether the driver says runtime D3 is off. An unreadable status
/// is not treated as off.
pub(crate) fn rtd3_off(value: &str) -> bool {
    !value.is_empty() && !value.starts_with("Enabled")
}

fn dgpu_mux_fix() -> String {
    redku_i18n::t("switch the hardware MUX to hybrid so the panel routes through the iGPU and the dGPU can runtime-suspend: `redku-gpu-mux set hybrid`, then reboot. This is a display-routing change that needs a reboot, so doctor never applies it automatically. If you chose Performance graphics mode, this draw is the intended cost of running everything on the discrete GPU.").to_string()
}

fn dgpu_rtd3_off_fix(hooks: &super::Hooks) -> String {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "dnf" => redku_i18n::t("the NVIDIA driver reports runtime D3 power management off for this card, so it can never power down. Enable fine-grained control with `NVreg_DynamicPowerManagement=0x02` in a /etc/modprobe.d/nvidia.conf `options nvidia` line, rebuild the initramfs with `sudo dracut --regenerate-all --force`, and reboot.").to_string(),
        Ok(manager) if manager == "xbps" => redku_i18n::t("the NVIDIA driver reports runtime D3 power management off for this card, so it can never power down. Enable fine-grained control with `NVreg_DynamicPowerManagement=0x02` in a /etc/modprobe.d/nvidia.conf `options nvidia` line, then rebuild the dracut initramfs with XBPS (`sudo xbps-reconfigure -f <kernel package>`) or directly (`sudo dracut --regenerate-all --force`), and reboot.").to_string(),
        _ => redku_i18n::t("the NVIDIA driver reports runtime D3 power management off for this card, so it can never power down. Enable fine-grained control with `NVreg_DynamicPowerManagement=0x02` in a /etc/modprobe.d/nvidia.conf `options nvidia` line, rebuild the initramfs (`sudo mkinitcpio -P`), and reboot.").to_string(),
    }
}

fn dgpu_held_fix() -> String {
    redku_i18n::t("runtime D3 is enabled yet the card has never slept, so something is genuinely keeping it busy. NVIDIA documents the blockers as driving a display or a running CUDA application: check for an attached external display on the dGPU and for a CUDA/compute process. The processes listed are the ones with the card open, which is a lead rather than proof, since fine-grained mode tolerates an idle open device.").to_string()
}

fn dgpu_never_suspended_detail(state: &DgpuState) -> String {
    let holders = state.holders.join(", ");
    if rtd3_off(&state.rtd3) {
        if state.watts >= 0.0 {
            return redku_i18n::tf(
                "the discrete GPU does not drive the panel yet has never runtime-suspended and is drawing %s W: the driver reports runtime D3 %s",
                &[&format!("{:.1}", state.watts), &quoted(&state.rtd3)],
            );
        }
        return redku_i18n::tf(
            "the discrete GPU does not drive the panel yet has never runtime-suspended: the driver reports runtime D3 %s",
            &[&quoted(&state.rtd3)],
        );
    }
    if state.watts >= 0.0 {
        if !holders.is_empty() {
            return redku_i18n::tf(
                "the discrete GPU does not drive the panel yet has never runtime-suspended and is drawing %s W, with the card open in %s",
                &[&format!("{:.1}", state.watts), &holders],
            );
        }
        return redku_i18n::tf(
            "the discrete GPU does not drive the panel yet has never runtime-suspended and is drawing %s W",
            &[&format!("{:.1}", state.watts)],
        );
    }
    if !holders.is_empty() {
        return redku_i18n::tf(
            "the discrete GPU does not drive the panel yet has never runtime-suspended, with the card open in %s",
            &[&holders],
        );
    }
    redku_i18n::t("the discrete GPU does not drive the panel yet has never runtime-suspended")
        .to_string()
}

fn dgpu_output_detail(state: &DgpuState) -> String {
    let outputs = state.dgpu_outputs.join(", ");
    let plural = if state.dgpu_outputs.len() == 1 {
        "that display is"
    } else {
        "those displays are"
    };
    if state.watts >= 0.0 {
        return redku_i18n::tf(
            &format!("the discrete GPU is driving %s and drawing %s W; it cannot runtime-suspend while {plural} attached"),
            &[&outputs, &format!("{:.1}", state.watts)],
        );
    }
    redku_i18n::tf(
        &format!(
            "the discrete GPU is driving %s; it cannot runtime-suspend while {plural} attached"
        ),
        &[&outputs],
    )
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

/// Turns observed state into a result. Pure apart from the hooks'
/// package manager read in the rtd3-off remedy.
pub(crate) fn plan_dgpu_panel(state: &DgpuState, hooks: &super::Hooks) -> super::RecResult {
    if !state.laptop {
        return super::ok_res(redku_i18n::t(
            "desktop: no internal panel a discrete GPU could pin awake",
        ));
    }
    if !state.present {
        return super::ok_res(redku_i18n::t("single-GPU laptop: no discrete GPU to idle"));
    }
    if !state.panel_on_dgpu {
        if dgpu_can_suspend(&state.status, state.suspended) {
            return super::ok_res(redku_i18n::t(
                "the internal panel is driven by the integrated GPU and the discrete GPU can runtime-suspend",
            ));
        }
        if !state.dgpu_outputs.is_empty() {
            return super::ok_res(dgpu_output_detail(state));
        }
        // The MUX is already right, so the panel is not what pins
        // the card.
        let detail = dgpu_never_suspended_detail(state);
        if rtd3_off(&state.rtd3) {
            return super::note_res(detail).with_fix(dgpu_rtd3_off_fix(hooks));
        }
        return super::note_res(detail).with_fix(dgpu_held_fix());
    }
    if dgpu_can_suspend(&state.status, state.suspended) {
        return super::ok_res(redku_i18n::t(
            "the discrete GPU drives the panel but can still runtime-suspend, so it is not pinned awake",
        ));
    }
    let slot = if state.slot.is_empty() {
        String::new()
    } else {
        format!(" ({})", state.slot)
    };
    if state.watts >= 0.0 {
        return super::note_res(redku_i18n::tf(
            &format!("the internal panel is wired to the discrete GPU{slot}, so it can never runtime-suspend and is drawing %s W, running hot at idle instead of powering down"),
            &[&format!("{:.1}", state.watts)],
        ))
        .with_fix(dgpu_mux_fix());
    }
    super::note_res(redku_i18n::tf(
        &format!("the internal panel is wired to the discrete GPU{slot}, so it can never runtime-suspend and stays awake burning power and running hot at idle instead of powering down"),
        &[&""],
    ))
    .with_fix(dgpu_mux_fix())
}

pub(crate) fn reconcile_dgpu_panel(_check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let state = (hooks.gather_dgpu_state)();
    plan_dgpu_panel(&state, hooks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn hooks() -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            ..super::super::Hooks::default()
        }
    }

    fn base() -> DgpuState {
        DgpuState {
            laptop: true,
            present: true,
            slot: "0000:01:00.0".to_string(),
            panel_on_dgpu: false,
            dgpu_outputs: Vec::new(),
            status: "active".to_string(),
            suspended: 0,
            watts: -1.0,
            rtd3: String::new(),
            holders: Vec::new(),
        }
    }

    #[test]
    fn plan_dgpu_panel_cases() {
        let hooks = hooks();
        // Desktop: silent.
        let mut state = base();
        state.laptop = false;
        let result = plan_dgpu_panel(&state, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Single GPU: silent.
        let mut state = base();
        state.present = false;
        let result = plan_dgpu_panel(&state, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Panel on iGPU, dGPU can suspend: healthy.
        let mut state = base();
        state.status = "suspended".to_string();
        let result = plan_dgpu_panel(&state, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Panel on dGPU, pinned awake: note with MUX remedy.
        let mut state = base();
        state.panel_on_dgpu = true;
        state.watts = 12.5;
        let result = plan_dgpu_panel(&state, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.detail.contains("12.5 W"), "{result:?}");
        assert!(
            result.remedy.contains("redku-gpu-mux set hybrid"),
            "{result:?}"
        );

        // Panel on dGPU but can suspend: ok.
        let mut state = base();
        state.panel_on_dgpu = true;
        state.suspended = 42;
        let result = plan_dgpu_panel(&state, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // MUX right, card never slept, holders named.
        let mut state = base();
        state.holders = vec!["Hyprland".to_string()];
        let result = plan_dgpu_panel(&state, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(
            result.detail.contains("never runtime-suspended"),
            "{result:?}"
        );
        assert!(result.detail.contains("Hyprland"), "{result:?}");
    }

    #[test]
    fn pure_helpers_cases() {
        assert!(is_card_name("card0"));
        assert!(is_card_name("card12"));
        assert!(!is_card_name("card0-eDP-1"));
        assert!(!is_card_name("renderD128"));
        assert_eq!(connector_card("card1-HDMI-A-1").as_deref(), Some("card1"));
        assert_eq!(connector_card("card0"), None);
        let (driver, slot) = parse_uevent("DRIVER=nvidia\nPCI_SLOT_NAME=0000:01:00.0\nOTHER=x\n");
        assert_eq!(driver, "nvidia");
        assert_eq!(slot, "0000:01:00.0");
        assert!(dgpu_can_suspend("suspended", 0));
        assert!(dgpu_can_suspend("active", 5));
        assert!(!dgpu_can_suspend("active", 0));
        assert_eq!(
            parse_runtime_d3("Runtime D3 status: Enabled (fine-grained)\n"),
            "Enabled (fine-grained)"
        );
        assert!(rtd3_off("Disabled"));
        assert!(!rtd3_off("Enabled (fine-grained)"));
        assert!(!rtd3_off(""));
    }
}
