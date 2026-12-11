//! QMK/VIA keyboards through `qmk_hid`, and Vial boards through VialRGB over
//! raw HID. Mirrors `qmk.go` exactly, including the 32-byte report payloads.
//!
//! The command and enumeration seams sit behind [`QmkOps`] so tests can stub
//! them the way the Go suite stubbed its package-level variables; production
//! uses [`RealQmk`].

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::clamp_percent;
use super::lightingfx::unpack_rgb;
use super::openrgb::{OrgbDevice, OrgbMode, MODE_HAS_BRIGHTNESS, MODE_HAS_MODE_COLOR};

pub const QMK_PROVIDER: &str = "qmk";
pub const QMK_EFFECT_STATIC: i32 = 1;
pub const QMK_NO_DEVICE_MARKER: &str = "No device found";
pub const QMK_DEFAULT_DEVICE_NAME: &str = "QMK keyboard";
pub const VIAL_PAYLOAD_SIZE: usize = 32;
pub const VIAL_WIRE_SIZE: usize = VIAL_PAYLOAD_SIZE + 1;
pub const VIAL_SOLID_MODE: u32 = 2;

/// The external seams: tool presence, device listing, tool runs, and the
/// Vial hidraw scan.
pub trait QmkOps: Send + Sync {
    fn look_path(&self) -> bool;
    fn list(&self) -> Result<String, String>;
    fn run(&self, args: &[String]) -> Result<(), String>;
    fn vial_paths(&self) -> Vec<PathBuf>;
}

/// Production QMK access: real `qmk_hid`, real sysfs scan.
#[derive(Debug, Clone)]
pub struct RealQmk {
    pub sysfs_root: PathBuf,
    pub device_root: PathBuf,
}

impl Default for RealQmk {
    fn default() -> RealQmk {
        RealQmk {
            sysfs_root: PathBuf::from("/sys"),
            device_root: PathBuf::from("/dev"),
        }
    }
}

impl QmkOps for RealQmk {
    fn look_path(&self) -> bool {
        super::look_path("qmk_hid").is_some()
    }

    fn list(&self) -> Result<String, String> {
        let output = Command::new("qmk_hid")
            .arg("--list")
            .output()
            .map_err(|err| err.to_string())?;
        if !output.status.success() {
            return Err(format!("exit status {}", output.status));
        }
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        Ok(text)
    }

    fn run(&self, args: &[String]) -> Result<(), String> {
        let status = Command::new("qmk_hid")
            .args(args)
            .status()
            .map_err(|err| err.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("exit status {status}"))
        }
    }

    fn vial_paths(&self) -> Vec<PathBuf> {
        find_vial_hid_paths(&self.sysfs_root, &self.device_root)
    }
}

pub fn qmk_installed_with(ops: &dyn QmkOps) -> bool {
    ops.look_path() || !ops.vial_paths().is_empty()
}

pub fn qmk_device_present_with(ops: &dyn QmkOps) -> bool {
    if !ops.vial_paths().is_empty() {
        return true;
    }
    if !ops.look_path() {
        return false;
    }
    let Ok(out) = ops.list() else {
        return false;
    };
    let trimmed = out.trim();
    !trimmed.is_empty() && !out.contains(QMK_NO_DEVICE_MARKER)
}

/// Reading devices never touches the board on an ordinary state read;
/// enumeration only runs from a scan or an apply, exactly like the other
/// providers.
pub fn read_qmk_devices_with(ops: &dyn QmkOps) -> Result<Vec<OrgbDevice>, String> {
    if !qmk_device_present_with(ops) {
        return Ok(Vec::new());
    }
    Ok(vec![qmk_device_view_with(ops)])
}

pub fn qmk_device_view_with(ops: &dyn QmkOps) -> OrgbDevice {
    let static_mode = OrgbMode {
        name: "Static".to_string(),
        value: QMK_EFFECT_STATIC,
        flags: MODE_HAS_MODE_COLOR | MODE_HAS_BRIGHTNESS,
        bri_min: 0,
        bri_max: 100,
        colors_min: 1,
        colors_max: 1,
        bri: 100,
        color_mode: 2, // MODE_COLORS_MODE_SPECIFIC
        colors: vec![0x00FF_FFFF],
        ..OrgbMode::default()
    };
    let location = if ops.vial_paths().is_empty() {
        "qmk_hid"
    } else {
        "VialRGB"
    };
    OrgbDevice {
        provider: QMK_PROVIDER.to_string(),
        device_type: "Keyboard".to_string(),
        name: QMK_DEFAULT_DEVICE_NAME.to_string(),
        vendor: "QMK".to_string(),
        description: "QMK/VIA keyboard".to_string(),
        serial: format!("{QMK_PROVIDER}:keyboard"),
        location: location.to_string(),
        active_mode: 0,
        modes: vec![static_mode],
        ..OrgbDevice::default()
    }
}

pub fn qmk_apply_with(ops: &dyn QmkOps, mode: &OrgbMode, brightness: i32) -> Result<(), String> {
    let (mut hue, mut sat) = (0i32, 0i32);
    if let Some(first) = mode.colors.first() {
        let (red, green, blue) = unpack_rgb(*first);
        let (h, s) = rgb_to_hsv255(red, green, blue);
        hue = h as i32;
        sat = s as i32;
    }
    let bri = if brightness >= 0 {
        clamp_percent(brightness)
    } else {
        100
    };

    let paths = ops.vial_paths();
    if !paths.is_empty() {
        let mut errs: Vec<String> = Vec::new();
        for path in &paths {
            if let Err(err) = qmk_write_vial(path, hue as u8, sat as u8, bri) {
                errs.push(err);
            }
        }
        if !errs.is_empty() {
            return Err(errs.join("\n"));
        }
        return Ok(());
    }
    qmk_write_with(ops, mode.value, hue, sat, bri)
}

pub fn qmk_write_with(
    ops: &dyn QmkOps,
    effect: i32,
    hue: i32,
    sat: i32,
    bri: i32,
) -> Result<(), String> {
    let args: Vec<String> = [
        "via",
        "--rgb-effect",
        &effect.to_string(),
        "--rgb-hue",
        &hue.to_string(),
        "--rgb-saturation",
        &sat.to_string(),
        "--rgb-brightness",
        &bri.to_string(),
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    ops.run(&args).map_err(|err| format!("qmk_hid: {err}"))
}

pub fn find_vial_hid_paths(sysfs_root: &Path, device_root: &Path) -> Vec<PathBuf> {
    let class_dir = sysfs_root.join("class").join("hidraw");
    let Ok(entries) = std::fs::read_dir(&class_dir) else {
        return Vec::new();
    };
    let mut names: Vec<std::ffi::OsString> = entries
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with("hidraw"))
        .collect();
    names.sort();
    let mut paths = Vec::new();
    for name in names {
        let device_dir = class_dir.join(&name).join("device");
        let Ok(uevent) = std::fs::read(device_dir.join("uevent")) else {
            continue;
        };
        if !hid_uevent_value(&uevent, "HID_UNIQ").starts_with("vial:") {
            continue;
        }
        let Ok(descriptor) = std::fs::read(device_dir.join("report_descriptor")) else {
            continue;
        };
        if !is_vial_raw_interface(&descriptor) {
            continue;
        }
        paths.push(device_root.join(&name));
    }
    paths
}

pub fn hid_uevent_value(data: &[u8], key: &str) -> String {
    let text = String::from_utf8_lossy(data);
    let prefix = format!("{key}=");
    for line in text.split('\n') {
        if let Some(value) = line.strip_prefix(&prefix) {
            return value.to_string();
        }
    }
    String::new()
}

pub fn is_vial_raw_interface(descriptor: &[u8]) -> bool {
    let mut page: u32 = 0;
    let mut usage_page: u32 = 0;
    let mut usage: u32 = 0;
    let mut have_usage = false;
    let mut i = 0usize;
    while i < descriptor.len() {
        let prefix = descriptor[i];
        if prefix == 0xFE {
            if i + 2 >= descriptor.len() {
                return false;
            }
            i += 3 + (descriptor[i + 1] as usize);
            continue;
        }
        let mut size = (prefix & 3) as usize;
        if size == 3 {
            size = 4;
        }
        if i + 1 + size > descriptor.len() {
            return false;
        }
        let mut value: u32 = 0;
        for j in 0..size {
            value |= (descriptor[i + 1 + j] as u32) << (8 * j);
        }
        let item_type = (prefix >> 2) & 3;
        let tag = prefix >> 4;
        match (item_type, tag) {
            (1, 0) => page = value,
            (2, 0) => {
                usage_page = page;
                usage = value;
                if size == 4 && value > 0xFFFF {
                    usage_page = value >> 16;
                    usage = value & 0xFFFF;
                }
                have_usage = true;
            }
            (0, 10) => {
                if have_usage && usage_page == 0xFF60 && usage == 0x61 {
                    return true;
                }
                have_usage = false;
            }
            (0, _) => have_usage = false,
            _ => {}
        }
        i += 1 + size;
    }
    false
}

pub fn qmk_write_vial(path: &Path, hue: u8, saturation: u8, brightness: i32) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    set_nonblock(file.as_raw_fd()).map_err(|err| format!("{}: {err}", path.display()))?;

    let mut info = [0u8; VIAL_PAYLOAD_SIZE];
    info[0] = 0x08;
    info[1] = 0x40;
    write_vial_report(&mut file, &info).map_err(|err| format!("{}: {err}", path.display()))?;

    let timeout_ms = 500;
    match poll_readable(file.as_raw_fd(), timeout_ms) {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!("{}: VialRGB info timed out", path.display()));
        }
        Err(err) => return Err(format!("{}: {err}", path.display())),
    }
    let n = file
        .read(&mut info)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    if n < 5 || info[0] != 0x08 || info[1] != 0x40 || info[4] == 0 {
        return Err(format!("{}: invalid VialRGB info response", path.display()));
    }

    let value = ((clamp_percent(brightness) * (info[4] as i32) + 50) / 100) as u8;
    let mut report = [0u8; VIAL_PAYLOAD_SIZE];
    report[0] = 0x07;
    report[1] = 0x41;
    report[2] = VIAL_SOLID_MODE as u8;
    report[3] = (VIAL_SOLID_MODE >> 8) as u8;
    report[4] = 0;
    report[5] = hue;
    report[6] = saturation;
    report[7] = value;
    write_vial_report(&mut file, &report).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(())
}

fn write_vial_report(file: &mut std::fs::File, report: &[u8]) -> Result<(), String> {
    let mut wire = [0u8; VIAL_WIRE_SIZE];
    wire[1..].copy_from_slice(&report[..VIAL_PAYLOAD_SIZE]);
    let n = file.write(&wire).map_err(|err| err.to_string())?;
    if n != wire.len() {
        return Err(format!("short VialRGB write: {n} of {} bytes", wire.len()));
    }
    Ok(())
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

// SAFETY: these are the kernel's fcntl(2)/poll(2) signatures on Linux; the
// PollFd layout above is the kernel's struct pollfd (fd, events, revents).
extern "C" {
    fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const O_NONBLOCK: i32 = 0o4000;
const POLLIN: i16 = 0x001;

fn set_nonblock(fd: i32) -> Result<(), String> {
    // SAFETY: fd is a live file descriptor owned by the caller for the
    // duration of this call.
    let flags = unsafe { fcntl(fd, F_GETFL, 0) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: same live-descriptor contract as above.
    let result = unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) };
    if result < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

fn poll_readable(fd: i32, timeout_ms: i32) -> Result<bool, String> {
    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: pfd outlives the call and poll only reads/writes its fields.
    let ready = unsafe { poll(&mut pfd, 1, timeout_ms) };
    if ready < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(ready > 0)
}

/// Mirrors Python `colorsys.rgb_to_hsv` scaled to the 0-255 range VIA uses
/// (what omarchy's Framework 16 script computes), returning hue and
/// saturation; value/brightness is carried separately as a percentage.
pub fn rgb_to_hsv255(red: f64, green: f64, blue: f64) -> (u8, u8) {
    let maxc = red.max(green).max(blue);
    let minc = red.min(green).min(blue);
    if maxc == minc {
        return (0, 0);
    }
    let delta = maxc - minc;
    let saturation = delta / maxc;
    let rc = (maxc - red) / delta;
    let gc = (maxc - green) / delta;
    let bc = (maxc - blue) / delta;
    let mut hue = if maxc == red {
        bc - gc
    } else if maxc == green {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    hue = (hue / 6.0) % 1.0;
    if hue < 0.0 {
        hue += 1.0;
    }
    ((hue * 255.0) as u8, (saturation * 255.0) as u8)
}

/// Recording fake for tests: canned presence/listing, recorded runs, canned
/// Vial paths.
#[cfg(test)]
pub(crate) struct FakeQmk {
    pub look: bool,
    pub list_result: Result<String, String>,
    pub vial: Vec<PathBuf>,
    pub runs: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

#[cfg(test)]
impl FakeQmk {
    pub fn new(look: bool, list_result: Result<String, String>, vial: Vec<PathBuf>) -> FakeQmk {
        FakeQmk {
            look,
            list_result,
            vial,
            runs: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    pub fn no_vial(look: bool, list_result: Result<String, String>) -> FakeQmk {
        FakeQmk::new(look, list_result, Vec::new())
    }
}

#[cfg(test)]
impl Default for FakeQmk {
    fn default() -> FakeQmk {
        FakeQmk::no_vial(false, Ok(String::new()))
    }
}

#[cfg(test)]
impl QmkOps for FakeQmk {
    fn look_path(&self) -> bool {
        self.look
    }

    fn list(&self) -> Result<String, String> {
        self.list_result.clone()
    }

    fn run(&self, args: &[String]) -> Result<(), String> {
        self.runs.lock().expect("runs lock").push(args.to_vec());
        Ok(())
    }

    fn vial_paths(&self) -> Vec<PathBuf> {
        self.vial.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::{apply_one_with, providers_for_key, LightingSettings, PROVIDER_QMK};
    use crate::test_support::TempDir;

    // rgbToHSV255 must match Python colorsys.rgb_to_hsv scaled to 0-255 and
    // truncated, since that is the reference omarchy's Framework 16 script
    // uses.
    #[test]
    fn rgb_to_hsv255_matches_colorsys() {
        let cases: &[(&str, f64, f64, f64, u8, u8)] = &[
            ("red", 1.0, 0.0, 0.0, 0, 255),
            ("green", 0.0, 1.0, 0.0, 85, 255),
            ("blue", 0.0, 0.0, 1.0, 170, 255),
            ("cyan", 0.0, 1.0, 1.0, 127, 255),
            ("white", 1.0, 1.0, 1.0, 0, 0),
            ("black", 0.0, 0.0, 0.0, 0, 0),
        ];
        for &(name, r, g, b, want_hue, want_sat) in cases {
            let (hue, sat) = rgb_to_hsv255(r, g, b);
            assert_eq!((hue, sat), (want_hue, want_sat), "{name}");
        }
    }

    #[test]
    fn qmk_device_present() {
        let case = |look: bool, list: Result<String, String>| {
            qmk_device_present_with(&FakeQmk::no_vial(look, list))
        };
        assert!(!case(true, Ok("No device found\n".to_string())));
        assert!(!case(true, Ok(String::new())));
        assert!(!case(true, Err("permission denied".to_string())));
        assert!(case(
            true,
            Ok("32ac:0014  Framework  Laptop 16 Keyboard  0.1.0  FRAK000\n".to_string())
        ));
        assert!(!case(false, Ok("32ac:0014  Framework\n".to_string())));
    }

    #[test]
    fn read_qmk_devices_absent_is_quiet() {
        let ops = FakeQmk::no_vial(false, Ok(String::new()));
        let devices = read_qmk_devices_with(&ops).expect("absence must not be an error");
        assert!(devices.is_empty());
    }

    #[test]
    fn qmk_device_identity_and_routing() {
        let ops = FakeQmk::default();
        let device = qmk_device_view_with(&ops);
        assert_eq!(device.provider, QMK_PROVIDER);
        assert_eq!(device.device_type, "Keyboard");
        assert_eq!(device.modes.len(), 1);
        assert_eq!(device.modes[0].name, "Static");
        assert_eq!(device.modes[0].value, QMK_EFFECT_STATIC);
        let key = crate::lighting::device_key(&device);
        assert_eq!(key, "QMK keyboard#qmk:keyboard");
        assert_eq!(providers_for_key(&key), PROVIDER_QMK);
    }

    // apply_one must drive a QMK device through qmk_hid without an OpenRGB
    // connection, converting the accent to the hue/saturation VIA wants.
    #[test]
    fn apply_one_routes_qmk_to_hid_write() {
        let fake = std::sync::Arc::new(FakeQmk::default());
        let runs_handle = fake.runs.clone();
        let deps = crate::lighting::Deps {
            qmk: fake,
            ..crate::lighting::Deps::real()
        };
        let live = vec![qmk_device_view_with(&FakeQmk::default())];
        let key = crate::lighting::device_key(&live[0]);
        let settings = LightingSettings {
            managed: true,
            mode: "Static".to_string(),
            source: "accent".to_string(),
            brightness: -1,
            speed: -1,
            ..LightingSettings::default()
        };
        apply_one_with(&deps, None, &live, &key, &settings, "#00FF00").expect("applyOne");
        let runs = runs_handle.lock().expect("runs lock");
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0],
            vec![
                "via",
                "--rgb-effect",
                "1",
                "--rgb-hue",
                "85",
                "--rgb-saturation",
                "255",
                "--rgb-brightness",
                "100"
            ]
        );
    }

    #[test]
    fn qmk_apply_honours_brightness() {
        let fake = FakeQmk::default();
        let runs_handle = fake.runs.clone();
        let mode = OrgbMode {
            name: "Static".to_string(),
            value: QMK_EFFECT_STATIC,
            colors: vec![0xFF0000], // blue packed (red low byte)
            ..OrgbMode::default()
        };
        qmk_apply_with(&fake, &mode, 40).expect("qmkApply");
        let runs = runs_handle.lock().expect("runs lock");
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0],
            vec![
                "via",
                "--rgb-effect",
                "1",
                "--rgb-hue",
                "170",
                "--rgb-saturation",
                "255",
                "--rgb-brightness",
                "40"
            ]
        );
    }

    #[test]
    fn qmk_apply_writes_exact_vialrgb_reports() {
        let dir = TempDir::new("qmk-vial");
        let path = dir.path().join("hidraw0");
        let mut fixture = vec![0u8; VIAL_WIRE_SIZE + VIAL_PAYLOAD_SIZE];
        fixture[VIAL_WIRE_SIZE] = 0x08;
        fixture[VIAL_WIRE_SIZE + 1] = 0x40;
        fixture[VIAL_WIRE_SIZE + 4] = 200;
        std::fs::write(&path, &fixture).expect("write fake hidraw");

        let fake = FakeQmk::new(false, Ok(String::new()), vec![path.clone()]);
        let runs_handle = fake.runs.clone();
        let mode = OrgbMode {
            name: "Static".to_string(),
            value: QMK_EFFECT_STATIC,
            colors: vec![0x00FF00],
            ..OrgbMode::default()
        };
        qmk_apply_with(&fake, &mode, 50).expect("qmkApply");
        assert!(
            runs_handle.lock().expect("runs lock").is_empty(),
            "Vial board fell through to qmk_hid"
        );

        let got = std::fs::read(&path).expect("read fake hidraw");
        let want_size = VIAL_WIRE_SIZE * 2 + VIAL_PAYLOAD_SIZE;
        assert_eq!(got.len(), want_size);
        let mut want_info = [0u8; VIAL_WIRE_SIZE];
        want_info[1] = 0x08;
        want_info[2] = 0x40;
        let mut want_set = [0u8; VIAL_WIRE_SIZE];
        want_set[1] = 0x07;
        want_set[2] = 0x41;
        want_set[3] = 0x02;
        want_set[6] = 85;
        want_set[7] = 255;
        want_set[8] = 100;
        assert_eq!(&got[..VIAL_WIRE_SIZE], &want_info[..]);
        let set_offset = VIAL_WIRE_SIZE + VIAL_PAYLOAD_SIZE;
        assert_eq!(&got[set_offset..], &want_set[..]);
    }

    #[test]
    fn find_vial_hid_paths_requires_serial_and_raw_usage() {
        let root = TempDir::new("qmk-sysfs");
        let sysfs = root.path().join("sys");
        let devices = root.path().join("dev");
        let make_device = |name: &str, serial: &str, descriptor: &[u8]| {
            let device = sysfs.join("class").join("hidraw").join(name).join("device");
            std::fs::create_dir_all(&device).expect("device dir");
            std::fs::write(device.join("uevent"), format!("HID_UNIQ={serial}\n")).expect("uevent");
            std::fs::write(device.join("report_descriptor"), descriptor).expect("descriptor");
        };
        let raw: [u8; 8] = [0x06, 0x60, 0xFF, 0x09, 0x61, 0xA1, 0x01, 0xC0];
        make_device("hidraw0", "vial:f64c2b3c", &raw);
        make_device("hidraw1", "ordinary", &raw);
        make_device(
            "hidraw2",
            "vial:not-raw",
            &[0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0],
        );

        let want = vec![devices.join("hidraw0")];
        assert_eq!(find_vial_hid_paths(&sysfs, &devices), want);
    }

    // A QMK keyboard coexists with the other providers' devices in one report.
    #[test]
    fn qmk_keyboard_joins_lighting_devices() {
        let motherboard = OrgbDevice {
            name: "Desktop".to_string(),
            device_type: "Motherboard".to_string(),
            serial: "mb".to_string(),
            ..OrgbDevice::default()
        };
        let mut live = crate::lighting::aura::combine_lighting_devices(&[motherboard], &[]);
        live.push(qmk_device_view_with(&FakeQmk::default()));
        assert_eq!(live.len(), 2);
        assert_eq!(live[1].provider, QMK_PROVIDER);
        assert_eq!(live[1].device_type, "Keyboard");
    }
}
