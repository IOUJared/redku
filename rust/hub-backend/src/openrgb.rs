//! The OpenRGB SDK client: one concern, speaking OpenRGB's binary protocol
//! over its local TCP socket (127.0.0.1:6742), so the rest of the lighting
//! code works in structs instead of bytes. Mirrors `openrgb.go` byte-for-byte.
//!
//! The SDK is used rather than the `openrgb` CLI because only the SDK can read
//! a device back: which modes it advertises, which knobs each mode actually
//! has, what it is set to right now, and whether it can store a mode in its
//! own memory.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

pub const ORGB_ADDR: &str = "127.0.0.1:6742";
pub const ORGB_PROTOCOL: u32 = 6;
pub const ORGB_CLIENT: &str = "redku-hub";

// Packet ids (NetworkProtocol.h). Only the ones Redku needs.
pub const PKT_CONTROLLER_COUNT: u32 = 0;
pub const PKT_ACK: u32 = 10;
pub const PKT_CONTROLLER_DATA: u32 = 1;
pub const PKT_PROTOCOL_VERSION: u32 = 40;
pub const PKT_CLIENT_NAME: u32 = 50;
pub const PKT_DEVICE_LIST_UPDATED: u32 = 100;
pub const PKT_UPDATE_LEDS: u32 = 1050;
pub const PKT_UPDATE_ZONE_LEDS: u32 = 1051;
pub const PKT_UPDATE_MODE: u32 = 1101;
pub const PKT_SAVE_MODE: u32 = 1102;

// Mode capability bits (RGBController.h MODE_FLAG_*).
pub const MODE_HAS_SPEED: u32 = 1 << 0;
pub const MODE_HAS_DIR_LR: u32 = 1 << 1;
pub const MODE_HAS_DIR_UD: u32 = 1 << 2;
pub const MODE_HAS_DIR_HV: u32 = 1 << 3;
pub const MODE_HAS_BRIGHTNESS: u32 = 1 << 4;
pub const MODE_HAS_PER_LED_COLOR: u32 = 1 << 5;
pub const MODE_HAS_MODE_COLOR: u32 = 1 << 6;
pub const MODE_MANUAL_SAVE: u32 = 1 << 8;
// Kept for parity with the SDK flag set; no current mode writes through it.
#[allow(dead_code)]
pub const MODE_AUTOMATIC_SAVE: u32 = 1 << 9;

/// One direction value (RGBController.h MODE_DIRECTION_*), by the name the
/// settings store.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrgbDirection {
    pub name: &'static str,
    pub flag: u32,
    pub val: u32,
}

pub static ORGB_DIRECTIONS: &[OrgbDirection] = &[
    OrgbDirection {
        name: "Left",
        flag: MODE_HAS_DIR_LR,
        val: 0,
    },
    OrgbDirection {
        name: "Right",
        flag: MODE_HAS_DIR_LR,
        val: 1,
    },
    OrgbDirection {
        name: "Up",
        flag: MODE_HAS_DIR_UD,
        val: 2,
    },
    OrgbDirection {
        name: "Down",
        flag: MODE_HAS_DIR_UD,
        val: 3,
    },
    OrgbDirection {
        name: "Horizontal",
        flag: MODE_HAS_DIR_HV,
        val: 4,
    },
    OrgbDirection {
        name: "Vertical",
        flag: MODE_HAS_DIR_HV,
        val: 5,
    },
];

/// Device types (RGBController.h device_type), indexed by the wire value.
pub static ORGB_TYPES: &[&str] = &[
    "Motherboard",
    "DRAM",
    "GPU",
    "Cooler",
    "LED Strip",
    "Keyboard",
    "Mouse",
    "Mousemat",
    "Headset",
    "Headset Stand",
    "Gamepad",
    "Light",
    "Speaker",
    "Virtual",
    "Storage",
    "Case",
    "Microphone",
    "Accessory",
    "Keypad",
    "Laptop",
    "Monitor",
    "Unknown",
];

pub fn orgb_type_name(value: i32) -> &'static str {
    if value >= 0 && (value as usize) < ORGB_TYPES.len() {
        ORGB_TYPES[value as usize]
    } else {
        "Unknown"
    }
}

/// One lighting mode as the device describes it. The raw wire fields are kept
/// so a write can echo them back untouched; only the knobs the user actually
/// turned are changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrgbMode {
    pub name: String,
    pub value: i32,
    pub flags: u32,
    pub speed_min: u32,
    pub speed_max: u32,
    pub bri_min: u32,
    pub bri_max: u32,
    pub colors_min: u32,
    pub colors_max: u32,
    pub speed: u32,
    pub bri: u32,
    pub direction: u32,
    pub color_mode: u32,
    pub colors: Vec<u32>,
}

impl OrgbMode {
    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    /// The device can store this mode in its own memory, so the look survives
    /// OpenRGB quitting. Automatic-save devices do it without being asked.
    pub fn can_save(&self) -> bool {
        self.has(MODE_MANUAL_SAVE)
    }

    /// Directions the mode advertises, by name.
    pub fn directions(&self) -> Vec<String> {
        ORGB_DIRECTIONS
            .iter()
            .filter(|dir| self.has(dir.flag))
            .map(|dir| dir.name.to_string())
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrgbZone {
    pub name: String,
    pub zone_type: i32,
    pub leds: u32,
    /// First LED index of this zone in the device LED list.
    pub start: u32,
    /// The physical grid, when the device reports one: `map[row*w+col]` is an
    /// LED index (or 0xFFFFFFFF for a gap). It lets an effect travel across a
    /// keyboard instead of along an arbitrary index order.
    pub w: u32,
    pub h: u32,
    pub map: Vec<u32>,
}

/// One controller: its identity, its zones, and every mode it advertises.
/// `index` is its place in the current list; `address` is the value the
/// negotiated protocol uses for requests on this connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrgbDevice {
    pub provider: String,
    pub provider_path: String,
    pub aliases: Vec<String>,
    pub index: i32,
    pub address: u32,
    pub device_type: String,
    pub name: String,
    pub vendor: String,
    pub description: String,
    pub version: String,
    pub serial: String,
    pub location: String,
    pub active_mode: i32,
    pub modes: Vec<OrgbMode>,
    pub zones: Vec<OrgbZone>,
    pub led_count: i32,
}

impl OrgbDevice {
    /// Looks a mode up by name.
    pub fn mode(&self, name: &str) -> Option<(usize, OrgbMode)> {
        self.modes
            .iter()
            .enumerate()
            .find(|(_, mode)| mode.name == name)
            .map(|(idx, mode)| (idx, mode.clone()))
    }

    /// The active mode as an index into `modes`, clamped the way the parser
    /// clamps it (0 when out of range).
    pub fn active_index(&self) -> usize {
        if self.active_mode < 0 || (self.active_mode as usize) >= self.modes.len() {
            0
        } else {
            self.active_mode as usize
        }
    }
}

/// A live SDK connection.
pub struct OrgbConn {
    stream: TcpStream,
    dur: Duration,
    version: u32,
    /// Set when the server announced a changed device list, which is how it
    /// says "detection has finished" after a cold start.
    list_changed: bool,
}

impl OrgbConn {
    /// Connects and completes the handshake: advertise the protocol Redku
    /// speaks, then name the client so the OpenRGB GUI shows who is talking.
    pub fn dial(timeout: Duration) -> Result<OrgbConn, String> {
        let addr: SocketAddr = ORGB_ADDR
            .parse()
            .map_err(|err: std::net::AddrParseError| err.to_string())?;
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|err| err.to_string())?;
        let mut conn = OrgbConn {
            stream,
            dur: timeout,
            version: 0,
            list_changed: false,
        };
        let server_version = conn.negotiate()?;
        conn.version = server_version.min(ORGB_PROTOCOL);
        if conn.version < 5 {
            return Err(format!(
                "openrgb protocol {} is too old; Redku requires protocol 5 or newer",
                conn.version
            ));
        }
        let mut name = ORGB_CLIENT.as_bytes().to_vec();
        name.push(0);
        conn.write_packet(0, PKT_CLIENT_NAME, &name)?;
        Ok(conn)
    }

    #[cfg(test)]
    pub fn from_stream(stream: TcpStream, dur: Duration, version: u32) -> OrgbConn {
        OrgbConn {
            stream,
            dur,
            version,
            list_changed: false,
        }
    }

    pub fn list_changed(&self) -> bool {
        self.list_changed
    }

    /// Advertises Redku's protocol. The server records the lower supported
    /// version while its reply reports the server's own highest version.
    fn negotiate(&mut self) -> Result<u32, String> {
        self.send(0, PKT_PROTOCOL_VERSION, &le_u32(ORGB_PROTOCOL))?;
        let body = self.reply(PKT_PROTOCOL_VERSION)?;
        if body.len() < 4 {
            return Err("openrgb: bad protocol reply".to_string());
        }
        Ok(u32::from_le_bytes([body[0], body[1], body[2], body[3]]))
    }

    /// Waits for the answer to the request just sent, stepping over anything
    /// the server pushes in the meantime. OpenRGB announces a changed device
    /// list unasked, and protocol 6 acknowledges earlier packets after their
    /// replies.
    fn reply(&mut self, want: u32) -> Result<Vec<u8>, String> {
        loop {
            let (_dev, id, body) = self.recv()?;
            if id == want {
                return Ok(body);
            }
            self.observe(id);
        }
    }

    fn write_packet(&mut self, dev: u32, id: u32, body: &[u8]) -> Result<(), String> {
        self.send(dev, id, body)?;
        if self.version < 6 {
            return Ok(());
        }
        self.wait_ack(dev, id)
    }

    fn wait_ack(&mut self, dev: u32, want: u32) -> Result<(), String> {
        loop {
            let (got_dev, id, body) = self.recv()?;
            if id != PKT_ACK {
                self.observe(id);
                continue;
            }
            if body.len() < 8 {
                return Err("openrgb: bad acknowledgement".to_string());
            }
            let acked = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
            let status = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            if got_dev != dev || acked != want {
                continue;
            }
            if status != 0 {
                return Err(format!(
                    "openrgb: packet {want} failed with status {status}"
                ));
            }
            return Ok(());
        }
    }

    fn observe(&mut self, id: u32) {
        if id == PKT_DEVICE_LIST_UPDATED {
            self.list_changed = true;
        }
    }

    fn send(&mut self, dev: u32, id: u32, body: &[u8]) -> Result<(), String> {
        let _ = self.stream.set_write_timeout(Some(self.dur));
        let mut packet = Vec::with_capacity(16 + body.len());
        packet.extend_from_slice(b"ORGB");
        packet.extend_from_slice(&le_u32(dev));
        packet.extend_from_slice(&le_u32(id));
        packet.extend_from_slice(&le_u32(body.len() as u32));
        packet.extend_from_slice(body);
        self.stream
            .write_all(&packet)
            .map_err(|err| err.to_string())
    }

    fn recv(&mut self) -> Result<(u32, u32, Vec<u8>), String> {
        let _ = self.stream.set_read_timeout(Some(self.dur));
        let mut head = [0u8; 16];
        self.stream
            .read_exact(&mut head)
            .map_err(|err| err.to_string())?;
        if &head[0..4] != b"ORGB" {
            return Err("openrgb: bad packet magic".to_string());
        }
        let dev = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        let id = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
        let size = u32::from_le_bytes([head[12], head[13], head[14], head[15]]);
        if size > 8 << 20 {
            return Err(format!("openrgb: packet too large ({size} bytes)"));
        }
        let mut body = vec![0u8; size as usize];
        self.stream
            .read_exact(&mut body)
            .map_err(|err| err.to_string())?;
        Ok((dev, id, body))
    }

    /// Enumerates every controller the server has detected.
    pub fn devices(&mut self) -> Result<Vec<OrgbDevice>, String> {
        self.send(0, PKT_CONTROLLER_COUNT, &[])?;
        let body = self.reply(PKT_CONTROLLER_COUNT)?;
        if body.len() < 4 {
            return Err("openrgb: bad controller count reply".to_string());
        }
        let n = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
        if self.version >= 6 && body.len() != 4 + 4 * n {
            return Err("openrgb: bad controller id list".to_string());
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut address = i as u32;
            let mut request = le_u32(self.version).to_vec();
            if self.version >= 6 {
                address = u32::from_le_bytes([
                    body[4 + 4 * i],
                    body[5 + 4 * i],
                    body[6 + 4 * i],
                    body[7 + 4 * i],
                ]);
                request = Vec::new();
            }
            self.send(address, PKT_CONTROLLER_DATA, &request)?;
            let data = self.reply(PKT_CONTROLLER_DATA)?;
            let mut device =
                parse_device(&data, self.version).map_err(|err| format!("device {i}: {err}"))?;
            device.index = i as i32;
            device.address = address;
            out.push(device);
        }
        Ok(out)
    }

    /// Switches the device to mode `idx`, carrying the knobs the caller
    /// changed. Everything else is echoed back exactly as reported.
    pub fn set_mode(
        &mut self,
        device: &OrgbDevice,
        idx: usize,
        mode: &OrgbMode,
    ) -> Result<(), String> {
        self.write_packet(
            device.address,
            PKT_UPDATE_MODE,
            &mode_payload(self.version, idx, mode),
        )
    }

    /// Writes the mode into the device's own memory, so the look survives
    /// OpenRGB (and the machine) shutting down. Only ever called on explicit
    /// request: on a device with onboard profiles this overwrites the stored
    /// one.
    pub fn save_mode(
        &mut self,
        device: &OrgbDevice,
        idx: usize,
        mode: &OrgbMode,
    ) -> Result<(), String> {
        self.write_packet(
            device.address,
            PKT_SAVE_MODE,
            &mode_payload(self.version, idx, mode),
        )
    }

    /// Paints every LED of the device.
    pub fn set_leds(&mut self, device: &OrgbDevice, colors: &[u32]) -> Result<(), String> {
        let mut body = Vec::with_capacity(6 + 4 * colors.len());
        body.extend_from_slice(&le_u32((6 + 4 * colors.len()) as u32));
        body.extend_from_slice(&le_u16(colors.len() as u16));
        for color in colors {
            body.extend_from_slice(&le_u32(*color));
        }
        self.write_packet(device.address, PKT_UPDATE_LEDS, &body)
    }

    /// Paints one zone, for a device whose zones the user coloured apart.
    pub fn set_zone_leds(
        &mut self,
        device: &OrgbDevice,
        zone: usize,
        colors: &[u32],
    ) -> Result<(), String> {
        let mut body = Vec::with_capacity(10 + 4 * colors.len());
        body.extend_from_slice(&le_u32((10 + 4 * colors.len()) as u32));
        body.extend_from_slice(&le_u32(zone as u32));
        body.extend_from_slice(&le_u16(colors.len() as u16));
        for color in colors {
            body.extend_from_slice(&le_u32(*color));
        }
        self.write_packet(device.address, PKT_UPDATE_ZONE_LEDS, &body)
    }
}

/// Serialises one mode in the negotiated controller-description layout,
/// prefixed with the packet's own length.
pub fn mode_payload(protocol: u32, idx: usize, mode: &OrgbMode) -> Vec<u8> {
    let mut body = Vec::with_capacity(64);
    body.extend_from_slice(&le_u32(idx as u32));
    body.extend_from_slice(&orgb_string(&mode.name));
    if protocol < 6 {
        body.extend_from_slice(&le_u32(mode.value as u32));
    }
    for value in [
        mode.flags,
        mode.speed_min,
        mode.speed_max,
        mode.bri_min,
        mode.bri_max,
        mode.colors_min,
        mode.colors_max,
        mode.speed,
        mode.bri,
        mode.direction,
        mode.color_mode,
    ] {
        body.extend_from_slice(&le_u32(value));
    }
    body.extend_from_slice(&le_u16(mode.colors.len() as u16));
    for color in &mode.colors {
        body.extend_from_slice(&le_u32(*color));
    }
    let mut out = le_u32((body.len() + 4) as u32).to_vec();
    out.extend_from_slice(&body);
    out
}

/// Reads one controller description in the negotiated wire layout.
pub fn parse_device(bytes: &[u8], protocol: u32) -> Result<OrgbDevice, String> {
    let mut reader = Reader::new(bytes);
    let size = reader.u32();
    if size as usize != bytes.len() {
        return Err(format!("size {size} does not match {} bytes", bytes.len()));
    }
    let mut device = OrgbDevice {
        device_type: orgb_type_name(reader.i32()).to_string(),
        name: reader.string16(),
        vendor: reader.string16(),
        description: reader.string16(),
        version: reader.string16(),
        serial: reader.string16(),
        location: reader.string16(),
        ..OrgbDevice::default()
    };

    let mode_count = reader.u16() as usize;
    device.active_mode = reader.i32();
    for _ in 0..mode_count {
        device.modes.push(parse_mode(&mut reader, protocol));
    }

    let mut start: u32 = 0;
    for _ in 0..reader.u16() {
        let mut zone = OrgbZone {
            name: reader.string16(),
            zone_type: reader.i32(),
            ..OrgbZone::default()
        };
        reader.u32(); // minimum LED count
        reader.u32(); // maximum LED count
        zone.leds = reader.u32();
        let matrix_size = reader.u16();
        let (height, width, map) = reader.matrix(matrix_size, true);
        zone.h = height;
        zone.w = width;
        zone.map = map;
        for _ in 0..reader.u16() {
            reader.string16();
            reader.i32();
            reader.u32();
            reader.u32();
            if protocol >= 6 {
                let matrix_size = reader.u16();
                reader.matrix(matrix_size, false);
                reader.u32();
            }
        }
        reader.u32(); // zone flags
        if protocol >= 6 {
            reader.i32(); // active zone mode
            for _ in 0..reader.u16() {
                parse_mode(&mut reader, protocol);
            }
            reader.string16(); // display name
        }
        zone.start = start;
        start += zone.leds;
        device.zones.push(zone);
    }

    device.led_count = reader.u16() as i32;
    for _ in 0..device.led_count {
        reader.string16();
        if protocol < 6 {
            reader.u32();
        }
    }
    for _ in 0..reader.u16() {
        reader.u32(); // current LED colour
    }
    for _ in 0..reader.u16() {
        reader.string16(); // alternate LED name
    }
    reader.u32(); // controller flags
    if protocol >= 6 {
        reader.string16(); // display name
        reader.string32(); // device-specific configuration
    }
    if let Some(err) = &reader.err {
        return Err(err.clone());
    }
    if reader.i != bytes.len() {
        return Err(format!(
            "controller description has {} trailing bytes",
            bytes.len() - reader.i
        ));
    }
    if device.active_mode < 0 || (device.active_mode as usize) >= device.modes.len() {
        device.active_mode = 0;
    }
    Ok(device)
}

fn parse_mode(reader: &mut Reader, protocol: u32) -> OrgbMode {
    let mut mode = OrgbMode {
        name: reader.string16(),
        ..OrgbMode::default()
    };
    if protocol < 6 {
        mode.value = reader.i32();
    }
    mode.flags = reader.u32();
    mode.speed_min = reader.u32();
    mode.speed_max = reader.u32();
    mode.bri_min = reader.u32();
    mode.bri_max = reader.u32();
    mode.colors_min = reader.u32();
    mode.colors_max = reader.u32();
    mode.speed = reader.u32();
    mode.bri = reader.u32();
    mode.direction = reader.u32();
    mode.color_mode = reader.u32();
    for _ in 0..reader.u16() {
        mode.colors.push(reader.u32());
    }
    mode
}

/// A little-endian cursor over a controller description. A short buffer
/// records an error instead of panicking, so a protocol change degrades to
/// "device unreadable" rather than taking the Hub down.
pub struct Reader<'a> {
    bytes: &'a [u8],
    i: usize,
    err: Option<String>,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader {
            bytes,
            i: 0,
            err: None,
        }
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        if self.err.is_some() {
            return vec![0u8; n];
        }
        if n > self.bytes.len().saturating_sub(self.i) {
            self.err = Some("unexpected EOF".to_string());
            return vec![0u8; n];
        }
        let out = self.bytes[self.i..self.i + n].to_vec();
        self.i += n;
        out
    }

    pub fn u16(&mut self) -> u16 {
        let b = self.take(2);
        u16::from_le_bytes([b[0], b[1]])
    }

    pub fn u32(&mut self) -> u32 {
        let b = self.take(4);
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    pub fn i32(&mut self) -> i32 {
        self.u32() as i32
    }

    pub fn string16(&mut self) -> String {
        let n = self.u16() as usize;
        self.string(n)
    }

    pub fn string32(&mut self) -> String {
        let n = self.u32();
        if (n as u64) > (self.bytes.len() as u64) {
            self.err = Some("unexpected EOF".to_string());
            return String::new();
        }
        self.string(n as usize)
    }

    pub fn string(&mut self, n: usize) -> String {
        if n == 0 {
            return String::new();
        }
        let bytes = self.take(n);
        if self.err.is_some() {
            return String::new();
        }
        if bytes[n - 1] != 0 {
            self.err = Some("openrgb: unterminated string".to_string());
            return String::new();
        }
        String::from_utf8_lossy(&bytes[..n - 1]).into_owned()
    }

    pub fn matrix(&mut self, size: u16, keep: bool) -> (u32, u32, Vec<u32>) {
        if size == 0 {
            return (0, 0, Vec::new());
        }
        let start = self.i;
        let height = self.u32();
        let width = self.u32();
        let count = (height as u64) * (width as u64);
        if count > ((self.bytes.len().saturating_sub(self.i) / 4) as u64) {
            self.err = Some("unexpected EOF".to_string());
            return (0, 0, Vec::new());
        }
        let mut values = Vec::new();
        if keep {
            values = Vec::with_capacity(count as usize);
            for _ in 0..count {
                values.push(self.u32());
            }
        } else {
            self.i += (count as usize) * 4;
        }
        if self.err.is_none() && self.i - start != (size as usize) {
            self.err = Some(format!(
                "openrgb: matrix declares {size} bytes, used {}",
                self.i - start
            ));
        }
        (height, width, values)
    }
}

pub fn le_u16(value: u16) -> [u8; 2] {
    value.to_le_bytes()
}

pub fn le_u32(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

pub fn orgb_string(text: &str) -> Vec<u8> {
    let mut out = le_u16((text.len() + 1) as u16).to_vec();
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    out
}

#[cfg(test)]
pub(crate) mod test_fixtures {
    use super::*;

    /// A device description built the way the SDK sends one: a per-LED Direct
    /// mode, a mode-specific Static, an effect with speed and direction, and
    /// two zones (protocol 5 layout, as in the Go fixture builder).
    pub fn fixture_device() -> OrgbDevice {
        let mut bytes: Vec<u8> = Vec::new();
        let mut add = |parts: &[&[u8]]| {
            for part in parts {
                bytes.extend_from_slice(part);
            }
        };
        // Four-byte immediates live long enough via temporaries bound here.
        let type_keyboard = le_u32(5);
        add(&[&type_keyboard]);
        add(&[
            &orgb_string("Test Board"),
            &orgb_string("Vendor"),
            &orgb_string("A test board"),
            &orgb_string("1.0"),
            &orgb_string("SN123"),
            &orgb_string("HID: /dev/hidraw9"),
        ]);
        let three_modes = le_u16(3);
        let active_zero = le_u32(0);
        add(&[&three_modes, &active_zero]);
        let modes = [
            OrgbMode {
                name: "Direct".to_string(),
                value: 255,
                flags: MODE_HAS_PER_LED_COLOR | MODE_HAS_BRIGHTNESS,
                bri_max: 3,
                bri: 3,
                color_mode: 1,
                ..OrgbMode::default()
            },
            OrgbMode {
                name: "Static".to_string(),
                value: 0,
                flags: MODE_HAS_MODE_COLOR | MODE_HAS_BRIGHTNESS | MODE_MANUAL_SAVE,
                bri_max: 3,
                bri: 2,
                colors_min: 1,
                colors_max: 1,
                color_mode: 2,
                colors: vec![0],
                ..OrgbMode::default()
            },
            OrgbMode {
                name: "Wave".to_string(),
                value: 3,
                flags: MODE_HAS_SPEED | MODE_HAS_DIR_LR | MODE_HAS_DIR_UD,
                speed_min: 245,
                speed_max: 225,
                speed: 235,
                ..OrgbMode::default()
            },
        ];
        for mode in &modes {
            let fields: Vec<[u8; 4]> = [
                mode.value as u32,
                mode.flags,
                mode.speed_min,
                mode.speed_max,
                mode.bri_min,
                mode.bri_max,
                mode.colors_min,
                mode.colors_max,
                mode.speed,
                mode.bri,
                mode.direction,
                mode.color_mode,
            ]
            .iter()
            .map(|value| le_u32(*value))
            .collect();
            add(&[&orgb_string(&mode.name)]);
            for field in &fields {
                add(&[field]);
            }
            let count = le_u16(mode.colors.len() as u16);
            add(&[&count]);
            for color in &mode.colors {
                let bytes4 = le_u32(*color);
                add(&[&bytes4]);
            }
        }
        let two_zones = le_u16(2);
        add(&[&two_zones]);
        for (name, zone_type, min_leds, max_leds, leds) in [
            ("Keys", 2u32, 4u32, 4u32, 4u32),
            ("Logo", 0u32, 1u32, 1u32, 1u32),
        ] {
            let fields: Vec<[u8; 4]> = [zone_type, min_leds, max_leds, leds]
                .iter()
                .map(|v| le_u32(*v))
                .collect();
            let zero16: Vec<[u8; 2]> = vec![le_u16(0), le_u16(0)];
            let zero32 = le_u32(0);
            add(&[&orgb_string(name)]);
            for field in &fields {
                add(&[field]);
            }
            for field in &zero16 {
                add(&[field]);
            }
            add(&[&zero32]);
        }
        let five_leds = le_u16(5);
        add(&[&five_leds]);
        for name in ["A", "B", "C", "D", "Logo"] {
            let zero = le_u32(0);
            add(&[&orgb_string(name), &zero]);
        }
        let zero16 = le_u16(0);
        let one = le_u32(1);
        add(&[&zero16, &zero16, &one]);

        let mut full = le_u32((bytes.len() + 4) as u32).to_vec();
        full.extend_from_slice(&bytes);
        parse_device(&full, 5).expect("parse fixture device")
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::fixture_device;
    use super::*;
    use std::io::{Read, Write as IoWrite};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::Duration;

    const FIXTURE_V5_HEX: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ryoku/hub/backend/testdata/openrgb-v5-controller.hex"
    ));
    const FIXTURE_V6_HEX: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ryoku/hub/backend/testdata/openrgb-v6-controller.hex"
    ));

    fn hex_decode(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        assert_eq!(digits.len() % 2, 0, "hex fixture has odd length");
        let mut out = Vec::with_capacity(digits.len() / 2);
        let mut i = 0;
        while i < digits.len() {
            let hi = (digits[i] as char).to_digit(16).expect("hex digit") as u8;
            let lo = (digits[i + 1] as char).to_digit(16).expect("hex digit") as u8;
            out.push((hi << 4) | lo);
            i += 2;
        }
        out
    }

    fn hex_encode(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn fixture_controller(protocol: u32) -> (Vec<u8>, OrgbDevice) {
        let text = match protocol {
            5 => std::str::from_utf8(FIXTURE_V5_HEX)
                .expect("v5 fixture utf8")
                .trim(),
            _ => std::str::from_utf8(FIXTURE_V6_HEX)
                .expect("v6 fixture utf8")
                .trim(),
        };
        let data = hex_decode(text);
        let device = parse_device(&data, protocol)
            .unwrap_or_else(|err| panic!("parse protocol {protocol} fixture: {err}"));
        (data, device)
    }

    #[test]
    fn parse_device_reads_capabilities() {
        let d = fixture_device();
        assert_eq!(d.name, "Test Board");
        assert_eq!(d.vendor, "Vendor");
        assert_eq!(d.serial, "SN123");
        assert_eq!(d.device_type, "Keyboard");
        assert_eq!(d.modes.len(), 3);
        assert_eq!(d.zones.len(), 2);
        assert_eq!(d.led_count, 5);
        assert_eq!(d.zones[1].start, 4);
        assert_eq!(d.zones[1].leds, 1);

        let (_, direct) = d.mode("Direct").expect("Direct mode");
        assert!(direct.has(MODE_HAS_PER_LED_COLOR));
        assert!(!direct.can_save());
        let (_, static_mode) = d.mode("Static").expect("Static mode");
        assert!(static_mode.can_save());
        assert_eq!(static_mode.colors_max, 1);
        let (_, wave) = d.mode("Wave").expect("Wave mode");
        let directions = wave.directions();
        assert_eq!(directions.len(), 4);
        assert_eq!(directions[0], "Left");
        assert_eq!(directions[3], "Down");
        assert!(!wave.directions().is_empty());
        assert!(static_mode.directions().is_empty());
    }

    #[test]
    fn parse_device_rejects_truncated() {
        assert!(parse_device(&le_u32(4), 5).is_err());
        let mut full = le_u32(64).to_vec();
        full.extend_from_slice(&[0u8; 8]);
        assert!(parse_device(&full, 5).is_err());
    }

    #[test]
    fn mode_payload_round_trips() {
        let d = fixture_device();
        let (idx, mut mode) = d.mode("Static").expect("Static mode");
        mode.colors = vec![0x0056F2]; // packed R=F2 G=56 B=00
        mode.bri = 1;

        let payload = mode_payload(5, idx, &mode);
        let mut r = Reader::new(&payload);
        assert_eq!(r.u32() as usize, payload.len());
        assert_eq!(r.u32() as usize, idx);
        assert_eq!(r.string16(), "Static");
        assert_eq!(r.i32(), mode.value);
        for want in [
            mode.flags,
            mode.speed_min,
            mode.speed_max,
            mode.bri_min,
            mode.bri_max,
            mode.colors_min,
            mode.colors_max,
            mode.speed,
            mode.bri,
            mode.direction,
            mode.color_mode,
        ] {
            assert_eq!(r.u32(), want);
        }
        assert_eq!(r.u16(), 1);
        assert_eq!(r.u32(), 0x0056F2);
        assert!(r.err.is_none());
        assert_eq!(r.i, payload.len());
    }

    #[test]
    fn controller_fixtures_parse_and_encode() {
        let cases: &[(u32, usize, &str)] = &[
            (5, 620, "43000000000000000700446972656374000000000020000000000000000000000000000000000000000000000000000000000000000000000000000000010000000000"),
            (6, 1220, "3f0000000000000007004469726563740020000000000000000000000000000000000000000000000000000000000000000000000000000000010000000000"),
        ];
        for &(protocol, size, payload_hex) in cases {
            let (raw, device) = fixture_controller(protocol);
            assert_eq!(raw.len(), size, "v{protocol} fixture length");
            assert_eq!(device.name, "Distro Debug Keyboard");
            assert_eq!(device.serial, "Debug Keyboard Serial String");
            assert_eq!(device.modes.len(), 1);
            assert_eq!(device.modes[0].name, "Direct");
            assert_eq!(device.zones.len(), 2);
            assert_eq!(device.zones[0].leds, 1);
            assert_eq!(device.zones[1].leds, 10);
            assert_eq!(device.zones[1].start, 1);
            assert_eq!(device.led_count, 11);
            let want = hex_decode(payload_hex);
            let got = mode_payload(protocol, 0, &device.modes[0]);
            assert_eq!(got, want, "v{protocol} mode payload");
        }
    }

    struct WirePacket {
        device: u32,
        id: u32,
        body: Vec<u8>,
    }

    fn read_wire_packet(stream: &mut TcpStream) -> Result<WirePacket, String> {
        let mut header = [0u8; 16];
        stream
            .read_exact(&mut header)
            .map_err(|err| err.to_string())?;
        if &header[0..4] != b"ORGB" {
            return Err(format!(
                "bad magic {:?}",
                String::from_utf8_lossy(&header[0..4])
            ));
        }
        let device = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let id = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
        let size = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
        let mut body = vec![0u8; size as usize];
        stream
            .read_exact(&mut body)
            .map_err(|err| err.to_string())?;
        Ok(WirePacket { device, id, body })
    }

    fn wire_bytes(device: u32, id: u32, body: &[u8]) -> Vec<u8> {
        let mut packet = Vec::with_capacity(16 + body.len());
        packet.extend_from_slice(b"ORGB");
        packet.extend_from_slice(&le_u32(device));
        packet.extend_from_slice(&le_u32(id));
        packet.extend_from_slice(&le_u32(body.len() as u32));
        packet.extend_from_slice(body);
        packet
    }

    fn capture_write<F>(protocol: u32, run: F) -> WirePacket
    where
        F: FnOnce(&mut OrgbConn) -> Result<(), String>,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let (sender, receiver) = mpsc::channel();
        let _server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let packet = read_wire_packet(&mut stream).expect("server read");
            if protocol >= 6 {
                let mut stale = le_u32(PKT_CONTROLLER_COUNT).to_vec();
                stale.extend_from_slice(&le_u32(0));
                let mut ack = le_u32(packet.id).to_vec();
                ack.extend_from_slice(&le_u32(0));
                let mut both = wire_bytes(0, PKT_ACK, &stale);
                both.extend_from_slice(&wire_bytes(packet.device, PKT_ACK, &ack));
                stream.write_all(&both).expect("server ack");
            }
            sender
                .send(WirePacket {
                    device: packet.device,
                    id: packet.id,
                    body: packet.body,
                })
                .expect("send packet");
        });
        let stream = TcpStream::connect(addr).expect("connect test client");
        let mut conn = OrgbConn::from_stream(stream, Duration::from_secs(1), protocol);
        run(&mut conn).expect("write");
        receiver.recv().expect("captured packet")
    }

    #[test]
    fn writes_use_negotiated_device_address() {
        for protocol in [5u32, 6u32] {
            let fixture_text = match protocol {
                5 => std::str::from_utf8(FIXTURE_V5_HEX)
                    .expect("v5 fixture")
                    .trim(),
                _ => std::str::from_utf8(FIXTURE_V6_HEX)
                    .expect("v6 fixture")
                    .trim(),
            };
            let fixture = hex_decode(fixture_text);
            let mut want_address = 0u32;
            let mut count = le_u32(1).to_vec();
            if protocol >= 6 {
                want_address = 37;
                count.extend_from_slice(&le_u32(want_address));
            }

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
            let addr = listener.local_addr().expect("listener addr");
            let (sender, receiver) = mpsc::channel();
            let fixture_for_server = fixture.clone();
            let count_for_server = count.clone();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                read_wire_packet(&mut stream).expect("count request");
                stream
                    .write_all(&wire_bytes(0, PKT_CONTROLLER_COUNT, &count_for_server))
                    .expect("count reply");
                let data = read_wire_packet(&mut stream).expect("data request");
                stream
                    .write_all(&wire_bytes(
                        want_address,
                        PKT_CONTROLLER_DATA,
                        &fixture_for_server,
                    ))
                    .expect("data reply");
                let update = read_wire_packet(&mut stream).expect("update packet");
                if protocol >= 6 {
                    let mut ack = le_u32(update.id).to_vec();
                    ack.extend_from_slice(&le_u32(0));
                    stream
                        .write_all(&wire_bytes(update.device, PKT_ACK, &ack))
                        .expect("update ack");
                }
                sender
                    .send((data.device, data.id, data.body, update.device, update.id))
                    .expect("send result");
            });
            let stream = TcpStream::connect(addr).expect("connect test client");
            let mut conn = OrgbConn::from_stream(stream, Duration::from_secs(1), protocol);
            let devices = conn.devices().expect("enumerate devices");
            assert_eq!(devices.len(), 1);
            assert_eq!(devices[0].index, 0);
            assert_eq!(devices[0].address, want_address);
            conn.set_mode(&devices[0].clone(), 0, &devices[0].modes[0].clone())
                .expect("set mode");
            let (data_device, data_id, data_body, update_device, update_id) =
                receiver.recv().expect("server result");
            server.join().expect("join server");
            assert_eq!((data_device, data_id), (want_address, PKT_CONTROLLER_DATA));
            if protocol < 6 {
                assert_eq!(data_body, le_u32(5).to_vec());
            } else {
                assert!(data_body.is_empty());
            }
            assert_eq!((update_device, update_id), (want_address, PKT_UPDATE_MODE));
        }
    }

    #[test]
    fn led_and_zone_payloads() {
        let device = OrgbDevice {
            address: 9,
            ..OrgbDevice::default()
        };
        let leds = capture_write(6, |conn| conn.set_leds(&device.clone(), &[0x112233]));
        assert_eq!(hex_encode(&leds.body), "0a000000010033221100");
        let zone = capture_write(6, |conn| {
            conn.set_zone_leds(&device.clone(), 3, &[0x112233, 0x445566])
        });
        assert_eq!(
            hex_encode(&zone.body),
            "120000000300000002003322110066554400"
        );
    }

    #[test]
    fn reply_skips_acknowledgement_for_another_packet() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut ack = le_u32(PKT_CLIENT_NAME).to_vec();
            ack.extend_from_slice(&le_u32(0));
            let mut packets = wire_bytes(0, PKT_ACK, &ack);
            packets.extend_from_slice(&wire_bytes(0, PKT_CONTROLLER_COUNT, &le_u32(3)));
            stream.write_all(&packets).expect("server packets");
        });
        let stream = TcpStream::connect(addr).expect("connect test client");
        let mut conn = OrgbConn::from_stream(stream, Duration::from_secs(1), 6);
        let body = conn.reply(PKT_CONTROLLER_COUNT).expect("reply");
        server.join().expect("join server");
        assert_eq!(body.len(), 4);
        assert_eq!(u32::from_le_bytes([body[0], body[1], body[2], body[3]]), 3);
    }
}
