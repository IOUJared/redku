//! Connections page for the GPUI Hub: Wi-Fi, Ethernet, Bluetooth,
//! Hotspot, VPN and DNS, mirroring `ConnectionsPage.qml` (+ Ethernet/
//! VPN/DNS subtabs and the IP editor). Bluetooth reads through
//! bluetoothctl polling (the GPUI hub has no Quickshell Bluetooth
//! service); pair/power/audio still go through the same redku helper
//! binaries QML spawns.
//!
//! State source: one `daemon_subscribe_snapshot("network")` on open and one
//! after every action (the frame shape is the Go/Rust daemon's network
//! publish: `wifi {present,enabled,connectivity,ssid,strength}`,
//! `accessPoints [{ssid,strength,security,bssid,frequency,band,saved,
//! active,autoconnect}]`, `ethernet [{device,mac,state,speed,ip4,
//! activeUuid,activeName}]`, `ethernetProfiles [{uuid,name,device,
//! autoconnect,active}]`, `dns {provider,servers}`, `wireguard [{uuid,
//! name,active,autoconnect}]`, `vpn [{uuid,name,service,active,
//! connecting,ip4,autoconnect}]`). Reads are defensive: missing or
//! re-homed keys (`wifi.networks`, `wifi.savedNetworks`, `networks`,
//! `name` for `ssid`, 0..1 signal ratios) fall back gracefully.
//!
//! Actions go through `backend::daemon_call` with the daemon's exact
//! method names. The Wi-Fi passphrase travels in the wifiConnect args
//! JSON here: the stdin rule applies to the `redku-hub` backend command,
//! not to a daemon call, whose payload is JSON over the socket.
//!
//! Everything else mirrors QML: the network topic
//! streams live, Wi-Fi profile UUIDs come from the nmcli probe (the
//! frame carries none for access points), the IP revert countdown
//! ticks against its deadline, and WireGuard import browses files.

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, rgba, Context, Div, ElementId, Entity, FontWeight, KeyDownEvent, Render,
    ScrollHandle, Stateful, Subscription, Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::{Submitted, TextField};
use redku_i18n::t;

// Palette matching main.rs.
const ACCENT: u32 = 0x7aa2f7ff;
const ON_ACCENT: u32 = 0x10131aff;
const PAGE_BG: u32 = 0x1a1d24ff;
const CARD_BG: u32 = 0x14161cff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const FAINT: u32 = 0x565f89ff;
const LINE: u32 = 0x2a2e3aff;
const FIELD_BORDER: u32 = 0x3b4252ff;
const ERR: u32 = 0xe06c75ff;

/// The QML profProc probe, verbatim: Wi-Fi profiles by SSID
/// (uuid, autoconnect, timestamp, ssid), hotspots (mode ap) skipped.
const PROFILES_SCRIPT: &str = r#"nmcli -t -f UUID,TYPE connection show | while IFS=: read -r u t; do [ "$t" = 802-11-wireless ] || continue; nmcli -e no -g connection.autoconnect,connection.timestamp,802-11-wireless.mode,802-11-wireless.ssid connection show uuid "$u" | { read -r a; read -r ts; read -r m; IFS= read -r s; [ "$m" = ap ] || printf "%s\t%s\t%s\t%s\n" "$u" "$a" "$ts" "$s"; }; done"#;

/// Parses profProc rows into SSID -> profile UUIDs, most recently
/// used first (QML sorts by timestamp descending, appends in order).
fn parse_profiles(out: &str) -> HashMap<String, Vec<String>> {
    let mut rows: Vec<(String, i64, String)> = Vec::new();
    for line in out.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() >= 4 && !fields[0].is_empty() {
            let ssid = fields[3..].join("\t");
            if !ssid.is_empty() {
                rows.push((
                    fields[0].to_string(),
                    fields[2].parse::<i64>().unwrap_or(0),
                    ssid,
                ));
            }
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.1));
    let mut uuids: HashMap<String, Vec<String>> = HashMap::new();
    for (uuid, _ts, ssid) in rows {
        uuids.entry(ssid).or_default().push(uuid);
    }
    uuids
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Wifi,
    Ethernet,
    Bluetooth,
    Hotspot,
    Vpn,
    Dns,
}

/// One saved connection's IPv4 editing state (ConnectionsIpEditor.qml).
struct IpEditor {
    manual: bool,
    tunnel: bool,
    address: Entity<TextField>,
    gateway: Entity<TextField>,
    dns: Entity<TextField>,
    loaded: bool,
    pending_revert: bool,
    revert_until: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HsField {
    Name,
    Pw,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BtDevice {
    address: String,
    name: String,
    paired: bool,
    connected: bool,
    battery: i64,
}

/// The hotspot refresh script's output lines: state, ssid, psk, iface.
#[derive(Debug, Clone, PartialEq)]
struct HotspotState {
    active: bool,
    name: String,
    pw: String,
    iface: String,
}

fn parse_hotspot_state(out: &str) -> HotspotState {
    let lines: Vec<&str> = out.lines().collect();
    let get = |index: usize| lines.get(index).copied().unwrap_or("").trim().to_string();
    HotspotState {
        active: get(0) == "on",
        name: get(1),
        pw: get(2),
        iface: {
            let iface = get(3);
            if iface.is_empty() {
                "wlan0".to_string()
            } else {
                iface
            }
        },
    }
}

/// One refresh round trip: on/off, credentials, wifi iface (QML's
/// hsStateProc + hsReadProc + Networking wifi device, one script).
const HOTSPOT_REFRESH_SCRIPT: &str = "nmcli -t -f NAME connection show --active | grep -qxF RyokuHotspot && echo on || echo off; nmcli -t -s -g 802-11-wireless.ssid,802-11-wireless-security.psk connection show RyokuHotspot 2>/dev/null; nmcli -t -f DEVICE,TYPE device status | awk -F: '$2==\"wifi\"{print $1; exit}'";

/// 8-char WPA2 password from the unambiguous alphabet (QML generatePw).
fn generate_pw_from(mut seed: u64) -> String {
    const CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut out = String::new();
    for _ in 0..8 {
        // xorshift64*
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        let value = seed.wrapping_mul(0x2545F4914F6CDD1D);
        out.push(CHARS[(value >> 59) as usize % CHARS.len()] as char);
    }
    out
}

fn generate_pw() -> String {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 ^ (std::process::id() as u64) << 32)
        .unwrap_or(0x9E3779B97F4A7C15);
    generate_pw_from(if seed == 0 { 0x9E3779B97F4A7C15 } else { seed })
}

// ── bluetooth subtab (bluetoothctl poll; no daemon topic exists) ───────────

const BT_POLL_SCRIPT: &str = "echo \"POWERED $(bluetoothctl show 2>/dev/null | awk '/Powered:/{print $2}')\"; echo \"DISCOVERING $(bluetoothctl show 2>/dev/null | awk '/Discovering:/{print $2}')\"; bluetoothctl devices 2>/dev/null | while read -r _ addr rest; do echo \"DEV $addr $rest\"; bluetoothctl info \"$addr\" 2>/dev/null | awk -v a=\"$addr\" '/Paired:/{p=$2} /Connected:/{c=$2} /Battery Percentage:/{b=$4} END{gsub(/[()]/,\"\",b); printf \"INFO %s %s %s %s\\n\", a, p, c, b}'; done; rfkill -n -o TYPE,SOFT,HARD list bluetooth 2>/dev/null | awk '$1==\"bluetooth\"{print \"RFKILL\", $2, $3}'";

#[derive(Debug, Clone, Default, PartialEq)]
struct BtPoll {
    has_adapter: bool,
    powered: bool,
    discovering: bool,
    devices: Vec<BtDevice>,
    soft_blocked: bool,
    hard_blocked: bool,
}

fn parse_bt_poll(out: &str) -> BtPoll {
    let mut poll = BtPoll::default();
    let mut pending: std::collections::HashMap<String, BtDevice> = std::collections::HashMap::new();
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("POWERED") => {
                poll.has_adapter = true;
                poll.powered = parts.next() == Some("yes");
            }
            Some("DISCOVERING") => {
                poll.discovering = parts.next() == Some("yes");
            }
            Some("DEV") => {
                let address = parts.next().unwrap_or_default().to_string();
                let name = parts.collect::<Vec<_>>().join(" ");
                if !address.is_empty() {
                    pending.insert(
                        address.clone(),
                        BtDevice {
                            address,
                            name,
                            ..BtDevice::default()
                        },
                    );
                }
            }
            Some("INFO") => {
                let address = parts.next().unwrap_or_default().to_string();
                let paired = parts.next() == Some("yes");
                let connected = parts.next() == Some("yes");
                let battery: i64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(-1);
                if let Some(dev) = pending.get_mut(&address) {
                    dev.paired = paired;
                    dev.connected = connected;
                    dev.battery = battery;
                }
            }
            Some("RFKILL") => {
                if parts.next() == Some("blocked") {
                    poll.soft_blocked = true;
                }
                if parts.next() == Some("blocked") {
                    poll.hard_blocked = true;
                }
            }
            _ => {}
        }
    }
    let mut devices: Vec<BtDevice> = pending.into_values().collect();
    devices.sort_by(|a, b| {
        fn rank(d: &BtDevice) -> u8 {
            if d.connected {
                0
            } else if d.paired {
                1
            } else if !d.name.is_empty() {
                2
            } else {
                3
            }
        }
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    poll.devices = devices;
    poll
}

fn bt_meta(device: &BtDevice) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if device.connected {
        parts.push("connected");
    } else if device.paired {
        parts.push("paired");
    }
    parts.join(" \u{00b7} ")
}

pub struct ConnectionsPage {
    scroll: ScrollHandle,
    tab: Tab,
    snapshot: Value,
    ready: bool,
    load_error: String,
    notice: String,
    notice_error: bool,
    busy: bool,
    /// SSID whose password row is expanded.
    expanded_ssid: Option<String>,
    wifi_pw: Entity<TextField>,
    wifi_user: Entity<TextField>,
    hidden_ssid: Entity<TextField>,
    hidden_pw: Entity<TextField>,
    hidden_open: bool,
    /// SSID armed for Forget (second click confirms).
    forget_armed: Option<String>,
    /// SSID whose IP editor is open.
    wifi_ip_open: Option<String>,
    /// Wi-Fi profile UUIDs by SSID from the nmcli probe (the network
    /// frame carries none for access points), most recent first.
    profile_uuids: HashMap<String, Vec<String>>,
    profiles_probing: bool,
    /// Ethernet profile picked per device name, for a down adapter.
    eth_chosen: HashMap<String, String>,
    ip_editors: HashMap<String, IpEditor>,
    /// Expanded VPN/WireGuard uuid and its `network.vpnGet` result.
    vpn_open: Option<String>,
    vpn_detail: Option<Value>,
    /// `warp-cli status` line, or "" when warp-cli is absent (row hidden).
    warp_status: String,
    wg_export_path: String,
    wg_remove_armed: bool,
    wg_name: Entity<TextField>,
    wg_endpoint: Entity<TextField>,
    wg_allowed: Entity<TextField>,
    wg_keepalive: Entity<TextField>,
    wg_import_path: Entity<TextField>,
    dns_custom: Entity<TextField>,
    dns_custom_open: bool,
    // hotspot subtab (RyokuHotspot NM profile)
    hs_name: String,
    hs_pw: String,
    hs_active: bool,
    hs_busy: bool,
    hs_iface: String,
    hs_edit: Option<HsField>,
    hs_field: Entity<TextField>,
    hs_pw_reveal: bool,
    _hs_submit_sub: Subscription,
    // bluetooth subtab (bluetoothctl poll)
    bt_adapter_on: bool,
    bt_has_adapter: bool,
    bt_discovering: bool,
    bt_devices: Vec<BtDevice>,
    bt_soft_blocked: bool,
    bt_hard_blocked: bool,
    bt_pairing: String,
    bt_failed: String,
    bt_failed_at: Option<std::time::Instant>,
    bt_service_error: String,
    bt_service_error_at: Option<std::time::Instant>,
    bt_scan_deadline: Option<std::time::Instant>,
    bt_poll_next: Option<std::time::Instant>,
    bt_poll_now: bool,
    bt_service_busy: bool,
    bt_mic_known: bool,
    bt_mic_on: bool,
    bt_mic_busy: bool,
}

impl ConnectionsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let hs_field = make_field(cx, t(""), "");
        let hs_submit_sub = cx.subscribe(
            &hs_field,
            |this: &mut Self, _field, _event: &Submitted, cx| {
                this.commit_hotspot_edit(cx);
            },
        );
        let mut page = ConnectionsPage {
            scroll: ScrollHandle::new(),
            tab: Tab::Wifi,
            snapshot: json!({}),
            ready: false,
            load_error: String::new(),
            notice: String::new(),
            notice_error: false,
            busy: false,
            expanded_ssid: None,
            wifi_pw: make_password_field(cx, t("Password"), ""),
            wifi_user: make_field(cx, t("Username"), ""),
            hidden_ssid: make_field(cx, t("Network name (SSID)"), ""),
            hidden_pw: make_password_field(cx, t("Password (blank for open)"), ""),
            hidden_open: false,
            forget_armed: None,
            wifi_ip_open: None,
            profile_uuids: HashMap::new(),
            profiles_probing: false,
            eth_chosen: HashMap::new(),
            ip_editors: HashMap::new(),
            vpn_open: None,
            vpn_detail: None,
            warp_status: String::new(),
            wg_export_path: String::new(),
            wg_remove_armed: false,
            wg_name: make_field(cx, t("tunnel name"), ""),
            wg_endpoint: make_field(cx, t("vpn.example.com:51820"), ""),
            wg_allowed: make_field(cx, t("0.0.0.0/0, ::/0"), ""),
            wg_keepalive: make_field(cx, t("off"), ""),
            wg_import_path: make_field(cx, t("/path/to/tunnel.conf"), ""),
            dns_custom: make_field(cx, t("1.1.1.1, 9.9.9.9"), ""),
            dns_custom_open: false,
            hs_name: "Redku".to_string(),
            hs_pw: String::new(),
            hs_active: false,
            hs_busy: false,
            hs_iface: "wlan0".to_string(),
            hs_edit: None,
            hs_field,
            hs_pw_reveal: false,
            _hs_submit_sub: hs_submit_sub,
            bt_adapter_on: false,
            bt_has_adapter: false,
            bt_discovering: false,
            bt_devices: Vec::new(),
            bt_soft_blocked: false,
            bt_hard_blocked: false,
            bt_pairing: String::new(),
            bt_failed: String::new(),
            bt_failed_at: None,
            bt_service_error: String::new(),
            bt_service_error_at: None,
            bt_scan_deadline: None,
            bt_poll_next: None,
            bt_poll_now: false,
            bt_service_busy: false,
            bt_mic_known: false,
            bt_mic_on: true,
            bt_mic_busy: false,
        };
        let _ = page.refresh(cx);
        // Live network topic (QML NetworkTopic): frames stream in
        // and refresh the snapshot; IP editors keep their drafts.
        crate::live::subscribe_topic(cx, "network", "connections", |this, cx, frame| {
            this.apply_snapshot_frame(cx, frame);
            cx.notify();
        });
        // Revert countdown ticker: expiry clears the pending state
        // and reloads (the daemon has already reverted by then).
        crate::live::poll_ticks_gated(
            cx,
            std::time::Duration::from_millis(250),
            "connections",
            |this, cx| {
                this.tick_revert_countdowns(cx);
            },
        );
        page.refresh_profiles_async(cx);
        page
    }

    // --- hotspot subtab -------------------------------------------------------

    fn refresh_hotspot_async(&mut self, cx: &mut Context<Self>) {
        backend::spawn_work(
            cx,
            || run_capture("sh", &["-c", HOTSPOT_REFRESH_SCRIPT]),
            |this, cx, (_code, out, _err)| {
                let state = parse_hotspot_state(&out);
                this.hs_active = state.active;
                if !state.name.is_empty() {
                    this.hs_name = state.name;
                }
                if !state.pw.is_empty() {
                    this.hs_pw = state.pw;
                }
                this.hs_iface = state.iface;
                cx.notify();
            },
        );
    }

    fn hotspot_apply(&mut self, cx: &mut Context<Self>) {
        if self.hs_busy || self.hs_pw.len() < 8 {
            return;
        }
        self.hs_busy = true;
        let script = "c=\"RyokuHotspot\"; "
            .to_string()
            + "if nmcli -t connection show \"$c\" >/dev/null 2>&1; then "
            + "nmcli connection modify \"$c\" 802-11-wireless.ssid \"$1\" 802-11-wireless-security.key-mgmt wpa-psk 802-11-wireless-security.psk \"$2\"; "
            + "else "
            + "nmcli connection add type wifi ifname \"$3\" con-name \"$c\" autoconnect no 802-11-wireless.ssid \"$1\" 802-11-wireless.mode ap 802-11-wireless-security.key-mgmt wpa-psk 802-11-wireless-security.psk \"$2\" ipv4.method shared; "
            + "fi; "
            + "nmcli connection up \"$c\"";
        let args = vec![
            "-c".to_string(),
            script,
            "sh".to_string(),
            self.hs_name.clone(),
            self.hs_pw.clone(),
            self.hs_iface.clone(),
        ];
        backend::spawn_work(
            cx,
            move || run_capture_vec("sh", &args),
            |this, cx, _result| {
                this.hs_busy = false;
                this.refresh_hotspot_async(cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn hotspot_stop(&mut self, cx: &mut Context<Self>) {
        if self.hs_busy {
            return;
        }
        self.hs_busy = true;
        backend::spawn_work(
            cx,
            || run_capture("nmcli", &["connection", "down", "RyokuHotspot"]),
            |this, cx, _result| {
                this.hs_busy = false;
                this.refresh_hotspot_async(cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn begin_hotspot_edit(&mut self, cx: &mut Context<Self>, field: HsField) {
        if self.hs_edit.is_some() && self.hs_edit != Some(field) {
            self.commit_hotspot_edit(cx);
        }
        let (initial, secret) = match field {
            HsField::Name => (self.hs_name.clone(), false),
            HsField::Pw => (self.hs_pw.clone(), true),
        };
        self.hs_edit = Some(field);
        self.hs_field.update(cx, |tf, _cx| {
            tf.text = initial;
            tf.set_password(secret);
        });
        cx.notify();
    }

    fn commit_hotspot_edit(&mut self, cx: &mut Context<Self>) {
        let Some(field) = self.hs_edit.take() else {
            return;
        };
        let draft = field_text(&self.hs_field, cx);
        match field {
            HsField::Name => {
                if !draft.is_empty() {
                    self.hs_name = draft;
                }
            }
            HsField::Pw => {
                if draft.len() >= 8 {
                    self.hs_pw = draft;
                }
            }
        }
        let was_active = self.hs_active;
        if was_active {
            self.hotspot_apply(cx);
        }
        cx.notify();
    }

    fn cancel_hotspot_edit(&mut self, cx: &mut Context<Self>) {
        self.hs_edit = None;
        cx.notify();
    }

    fn hs_cred_row(
        &self,
        cx: &mut Context<Self>,
        field: HsField,
        label: &str,
        value: &str,
        placeholder: &str,
    ) -> gpui::AnyElement {
        let editing = self.hs_edit == Some(field);
        let secret = field == HsField::Pw;
        let too_short = secret && editing && {
            let draft = field_text(&self.hs_field, cx);
            !draft.is_empty() && draft.len() < 8
        };
        let mut col = div().flex().flex_col().gap_1();
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(44.))
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(if editing { TEXT } else { LINE }))
            .bg(rgba(if editing { CARD_BG } else { PAGE_BG }));
        row = row.child(
            div()
                .text_size(px(13.))
                .text_color(rgba(DIM))
                .child(label.to_string()),
        );
        if editing {
            row = row.child(div().flex_1().child(self.hs_field.clone()));
        } else {
            let shown = if value.is_empty() {
                placeholder.to_string()
            } else if secret && !self.hs_pw_reveal {
                "\u{2022}".repeat(value.len().max(8))
            } else {
                value.to_string()
            };
            let tap_value = value.to_string();
            row = row
                .child(
                    div()
                        .id(("hs-cred-value", if secret { 1u64 } else { 0u64 }))
                        .flex_1()
                        .text_right()
                        .truncate()
                        .font_family(if secret { "monospace" } else { "sans-serif" })
                        .text_size(px(12.))
                        .cursor_pointer()
                        .text_color(rgba(if value.is_empty() { FAINT } else { TEXT }))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            let _ = &tap_value;
                            this.begin_hotspot_edit(cx, field);
                        }))
                        .child(shown),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(FAINT))
                        .child(t("tap to edit")),
                );
            if secret && !value.is_empty() {
                row = row.child(
                    chip(
                        "hs-pw-reveal",
                        if self.hs_pw_reveal { "Hide" } else { "Show" },
                        self.hs_pw_reveal,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.hs_pw_reveal = !this.hs_pw_reveal;
                        cx.notify();
                    })),
                );
            }
        }
        col = col.child(row);
        if too_short {
            col = col.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(FAINT))
                    .child(t("WPA2 needs at least 8 characters")),
            );
        }
        col.into_any()
    }

    fn hotspot_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(
            div()
                .whitespace_normal()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(t("Share this machine's connection as a Wi-Fi hotspot. NetworkManager owns the profile (named RyokuHotspot); changes to the network name or password apply at once when the hotspot is live."))
                .into_any(),
        );
        let status = if self.hs_busy {
            "Working\u{2026}".to_string()
        } else if self.hs_active {
            format!("Active on {}", self.hs_iface)
        } else {
            "Off".to_string()
        };
        rows.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .h(px(76.))
                .px_4()
                .rounded_md()
                .border_1()
                .border_color(rgba(if self.hs_active { TEXT } else { LINE }))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgba(TEXT))
                                .child(t("Hotspot")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgba(if self.hs_active { TEXT } else { DIM }))
                                .child(status),
                        ),
                )
                .child(
                    switch("hs-power", self.hs_active)
                        .opacity(if self.hs_busy { 0.3 } else { 1.0 })
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            if this.hs_busy {
                                return;
                            }
                            if this.hs_active {
                                this.hotspot_stop(cx);
                            } else {
                                if this.hs_pw.len() < 8 {
                                    this.hs_pw = generate_pw();
                                }
                                this.hotspot_apply(cx);
                            }
                        })),
                )
                .into_any(),
        );
        rows.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().size(px(4.)).rounded_full().bg(rgba(TEXT)))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(FAINT))
                        .child(t("DETAILS")),
                )
                .into_any(),
        );
        rows.push(self.hs_cred_row(
            cx,
            HsField::Name,
            "Network name",
            &self.hs_name.clone(),
            "Redku",
        ));
        rows.push(self.hs_cred_row(
            cx,
            HsField::Pw,
            "Password",
            &self.hs_pw.clone(),
            "Tap to set",
        ));
        div().flex().flex_col().gap_4().children(rows).into_any()
    }

    // --- bluetooth subtab -----------------------------------------------------

    fn action_button<F>(
        cx: &mut Context<Self>,
        id: impl Into<ElementId>,
        label: &str,
        primary: bool,
        handler: F,
    ) -> Stateful<Div>
    where
        F: Fn(&mut Self, &mut Context<Self>) + 'static,
    {
        let button = if primary {
            solid_button(id, label)
        } else {
            ghost_button(id, label)
        };
        button.on_click(cx.listener(move |this, _event, _window, cx| handler(this, cx)))
    }

    fn bt_blocked_now(&self) -> bool {
        self.bt_soft_blocked || self.bt_hard_blocked
    }

    fn bt_poll_async(&mut self, cx: &mut Context<Self>) {
        backend::spawn_work(
            cx,
            || {
                let (_c1, poll_out, _e1) = run_capture("sh", &["-c", BT_POLL_SCRIPT]);
                let (mic_code, mic_out, _e2) = run_capture("redku-bt-audio", &["mic"]);
                (poll_out, mic_code, mic_out)
            },
            |this, cx, (poll_out, mic_code, mic_out)| {
                let poll = parse_bt_poll(&poll_out);
                this.bt_has_adapter = poll.has_adapter;
                this.bt_adapter_on = poll.powered;
                this.bt_discovering = poll.discovering;
                this.bt_devices = poll.devices;
                this.bt_soft_blocked = poll.soft_blocked;
                this.bt_hard_blocked = poll.hard_blocked;
                let mic = mic_out.trim();
                this.bt_mic_known = mic_code == 0 && (mic == "on" || mic == "off");
                if this.bt_mic_known {
                    this.bt_mic_on = mic == "on";
                }
                cx.notify();
            },
        );
    }

    fn bt_set_scan(&mut self, cx: &mut Context<Self>, on: bool) {
        if on {
            self.bt_scan_deadline =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(25));
        } else {
            self.bt_scan_deadline = None;
        }
        backend::spawn_work(
            cx,
            move || {
                run_capture(
                    "busctl",
                    &[
                        "call",
                        "org.bluez",
                        "/org/bluez/hci0",
                        "org.bluez.Adapter1",
                        if on {
                            "StartDiscovery"
                        } else {
                            "StopDiscovery"
                        },
                    ],
                )
            },
            |this, cx, _result| {
                this.bt_poll_now = true;
                cx.notify();
            },
        );
    }

    fn bt_stop_scan_async(&mut self, cx: &mut Context<Self>) {
        self.bt_scan_deadline = None;
        backend::spawn_work(
            cx,
            || {
                run_capture(
                    "busctl",
                    &[
                        "call",
                        "org.bluez",
                        "/org/bluez/hci0",
                        "org.bluez.Adapter1",
                        "StopDiscovery",
                    ],
                )
            },
            |_this, _cx, _result| {},
        );
    }

    fn bt_activate(&mut self, cx: &mut Context<Self>, device: &BtDevice) {
        if device.connected {
            let address = device.address.clone();
            backend::spawn_work(
                cx,
                move || run_capture("bluetoothctl", &["disconnect", &address]),
                |this, cx, _result| {
                    this.bt_poll_now = true;
                    cx.notify();
                },
            );
            return;
        }
        self.bt_pair(cx, &device.address.clone());
    }

    fn bt_pair(&mut self, cx: &mut Context<Self>, address: &str) {
        if address.is_empty() || !self.bt_pairing.is_empty() {
            return;
        }
        if self.bt_discovering {
            self.bt_set_scan(cx, false);
        }
        self.bt_pairing = address.to_string();
        self.bt_failed = String::new();
        let address_owned = address.to_string();
        backend::spawn_work(
            cx,
            move || run_capture("redku-bluetooth-link", &[&address_owned]),
            |this, cx, (code, _out, _err)| {
                let had = std::mem::take(&mut this.bt_pairing);
                if code != 0 {
                    this.bt_failed = had;
                    this.bt_failed_at = Some(std::time::Instant::now());
                }
                this.bt_poll_now = true;
                cx.notify();
            },
        );
        cx.notify();
    }

    fn bt_set_power(&mut self, cx: &mut Context<Self>, on: bool) {
        let _ = std::process::Command::new("redku-bluetooth-power")
            .arg(if on { "on" } else { "off" })
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        self.bt_poll_now = true;
        cx.notify();
    }

    fn bt_start_service(&mut self, cx: &mut Context<Self>) {
        if self.bt_service_busy {
            return;
        }
        self.bt_service_busy = true;
        self.bt_service_error = String::new();
        backend::spawn_work(
            cx,
            || {
                run_capture(
                    "pkexec",
                    &[
                        "redku-host",
                        "svc",
                        "--system",
                        "enable",
                        "--now",
                        "bluetooth",
                    ],
                )
            },
            |this, cx, (code, _out, _err)| {
                this.bt_service_busy = false;
                if code != 0 {
                    this.bt_service_error = "Could not start the bluetooth service.".to_string();
                    this.bt_service_error_at = Some(std::time::Instant::now());
                }
                this.bt_poll_now = true;
                cx.notify();
            },
        );
        cx.notify();
    }

    fn bt_set_mic(&mut self, cx: &mut Context<Self>, on: bool) {
        if !self.bt_mic_known || self.bt_mic_busy {
            return;
        }
        self.bt_mic_busy = true;
        backend::spawn_work(
            cx,
            move || run_capture("redku-bt-audio", &["mic", if on { "on" } else { "off" }]),
            |this, cx, _result| {
                this.bt_mic_busy = false;
                this.bt_poll_now = true;
                cx.notify();
            },
        );
        cx.notify();
    }

    fn bluetooth_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let connected_count = self.bt_devices.iter().filter(|d| d.connected).count();
        let known = self.bt_devices.len();
        let status_text = if known == 0 {
            if self.bt_discovering {
                "Scanning\u{2026}".to_string()
            } else {
                "No devices yet".to_string()
            }
        } else if connected_count > 0 {
            format!("{connected_count} connected \u{00b7} {known} known")
        } else {
            format!("{known} known")
        };
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_size(px(16.))
                    .text_color(rgba(if self.bt_adapter_on { TEXT } else { DIM }))
                    .child(t("\u{16d2}")),
            )
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(t("BLUETOOTH")),
            );
        if self.bt_adapter_on {
            header = header.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(status_text),
            );
        }
        header = header.child(div().flex_1());
        if self.bt_adapter_on {
            header = header.child(Self::action_button(
                cx,
                "bt-scan",
                if self.bt_discovering {
                    "Scanning\u{2026}"
                } else {
                    "Scan"
                },
                self.bt_discovering,
                |this, cx| {
                    let on = !this.bt_discovering;
                    this.bt_set_scan(cx, on);
                },
            ));
        }
        if self.bt_has_adapter || self.bt_soft_blocked {
            let on = self.bt_adapter_on;
            header = header.child(switch("bt-power", on).on_click(cx.listener(
                move |this, _event, _window, cx| {
                    this.bt_set_power(cx, !on);
                },
            )));
        }

        let mut col = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .child(div().h(px(1.)).bg(rgba(LINE)));

        if !self.bt_has_adapter || !self.bt_adapter_on || self.bt_devices.is_empty() {
            let big = if self.bt_blocked_now() {
                "Bluetooth is blocked."
            } else if !self.bt_has_adapter {
                "Bluetooth isn't available."
            } else if !self.bt_adapter_on {
                "Bluetooth is off."
            } else if self.bt_discovering {
                "Scanning\u{2026}"
            } else {
                "No devices yet."
            };
            let sub = if self.bt_soft_blocked {
                "The radio is software blocked; the toggle unblocks it."
            } else if self.bt_hard_blocked {
                "The radio is off at the hardware level."
            } else if !self.bt_has_adapter {
                "The bluetooth service (bluez) isn't running."
            } else if !self.bt_adapter_on {
                "Turn the adapter on to see nearby and paired devices."
            } else {
                "Hit Scan to discover nearby devices."
            };
            let mut placeholder = div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .py_8()
                .child(
                    div()
                        .text_size(px(15.))
                        .text_color(rgba(DIM))
                        .child(big.to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child(sub.to_string()),
                );
            if !self.bt_has_adapter && !self.bt_blocked_now() {
                placeholder = placeholder.child(Self::action_button(
                    cx,
                    "bt-start-service",
                    if self.bt_service_busy {
                        "Starting\u{2026}"
                    } else {
                        "Start service"
                    },
                    false,
                    |this, cx| this.bt_start_service(cx),
                ));
            }
            if !self.bt_service_error.is_empty() {
                placeholder = placeholder.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(ERR))
                        .child(self.bt_service_error.clone()),
                );
            }
            col = col.child(placeholder);
        } else {
            for (index, device) in self.bt_devices.iter().enumerate() {
                col = col.child(self.bt_device_tile(cx, index, device));
                if self.bt_failed == device.address && !device.address.is_empty() {
                    col = col.child(
                        div()
                            .pl(px(66.))
                            .text_size(px(11.))
                            .text_color(rgba(ERR))
                            .child(t("Pairing failed")),
                    );
                }
            }
        }

        if self.bt_has_adapter {
            let mic_desc = if !self.bt_mic_known {
                "Needs WirePlumber running and wpctl installed."
            } else if self.bt_mic_on {
                "Sound turns mono while an app uses the mic."
            } else {
                "Headsets stay in stereo; their mic is not offered to apps."
            };
            col = col.child(div().h(px(1.)).bg(rgba(LINE))).child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .opacity(if self.bt_mic_known { 1.0 } else { 0.5 })
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_color(rgba(TEXT))
                                    .child(t("Switch headsets to call mode for the mic")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgba(DIM))
                                    .child(mic_desc.to_string()),
                            ),
                    )
                    .child(switch("bt-mic", self.bt_mic_on).on_click(cx.listener(
                        |this, _event, _window, cx| {
                            let next = !this.bt_mic_on;
                            this.bt_set_mic(cx, next);
                        },
                    ))),
            );
        }
        col.into_any()
    }

    fn bt_device_tile(
        &self,
        cx: &mut Context<Self>,
        index: usize,
        device: &BtDevice,
    ) -> gpui::AnyElement {
        let pairing = !self.bt_pairing.is_empty() && self.bt_pairing == device.address;
        let meta = if pairing {
            "pairing\u{2026}".to_string()
        } else {
            bt_meta(device)
        };
        let mut right = div().flex().flex_row().items_center().gap_2();
        if pairing {
            right = right.child(div().size(px(8.)).rounded_full().bg(rgba(ACCENT)));
        }
        if device.connected && device.battery >= 0 {
            right = right.child(
                div()
                    .px_2()
                    .py_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(LINE))
                    .text_size(px(11.))
                    .text_color(rgba(TEXT))
                    .child(format!("{}%", device.battery.max(0))),
            );
        }
        let activate_device = device.clone();
        if device.connected {
            right = right.child(Self::action_button(
                cx,
                ("bt-disconnect", index as u64),
                "Disconnect",
                false,
                move |this, cx| {
                    let dev = activate_device.clone();
                    this.bt_activate(cx, &dev);
                },
            ));
        } else if !device.paired && !pairing {
            right = right.child(Self::action_button(
                cx,
                ("bt-pair", index as u64),
                "Pair",
                false,
                move |this, cx| {
                    let dev = activate_device.clone();
                    this.bt_activate(cx, &dev);
                },
            ));
        }
        let tile_device = device.clone();
        div()
            .id(("bt-tile", index as u64))
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(64.))
            .px_3()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(if device.connected { TEXT } else { LINE }))
            .bg(rgba(PAGE_BG))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let dev = tile_device.clone();
                this.bt_activate(cx, &dev);
            }))
            .child(
                div()
                    .size(px(40.))
                    .flex_none()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(LINE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(18.))
                    .text_color(rgba(if device.connected { TEXT } else { DIM }))
                    .child(t("\u{16d2}")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .font_weight(if device.connected {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(rgba(TEXT))
                            .child(if device.name.is_empty() {
                                "Unknown".to_string()
                            } else {
                                device.name.clone()
                            }),
                    )
                    .child(div().text_size(px(11.)).text_color(rgba(DIM)).child(meta)),
            )
            .child(right)
            .into_any()
    }

    fn tick_revert_countdowns(&mut self, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        // Bluetooth poll + scan deadline + transient error expiry.
        if self.tab == Tab::Bluetooth {
            if self.bt_poll_now || self.bt_poll_next.is_none_or(|at| now >= at) {
                self.bt_poll_now = false;
                self.bt_poll_next = Some(now + std::time::Duration::from_secs(2));
                self.bt_poll_async(cx);
            }
            if self.bt_discovering && self.bt_scan_deadline.is_some_and(|at| now >= at) {
                self.bt_set_scan(cx, false);
            }
            if self
                .bt_failed_at
                .is_some_and(|at| now.duration_since(at) >= std::time::Duration::from_secs(4))
            {
                self.bt_failed = String::new();
                self.bt_failed_at = None;
            }
            if self
                .bt_service_error_at
                .is_some_and(|at| now.duration_since(at) >= std::time::Duration::from_secs(6))
            {
                self.bt_service_error = String::new();
                self.bt_service_error_at = None;
            }
        }
        let mut expired = false;
        for editor in self.ip_editors.values_mut() {
            if editor.pending_revert {
                if let Some(until) = editor.revert_until {
                    if now >= until {
                        editor.pending_revert = false;
                        editor.revert_until = None;
                        expired = true;
                    }
                }
            }
        }
        if expired {
            let _ = self.refresh(cx);
            cx.notify();
        }
    }

    fn uuids_for(&self, ssid: &str) -> Vec<String> {
        self.profile_uuids.get(ssid).cloned().unwrap_or_default()
    }

    /// The nmcli profile probe (QML profProc), async: fills
    /// profile_uuids so saved Wi-Fi networks get IP editors.
    fn refresh_profiles_async(&mut self, cx: &mut Context<Self>) {
        if self.profiles_probing {
            return;
        }
        self.profiles_probing = true;
        backend::spawn_work(
            cx,
            || {
                std::process::Command::new("sh")
                    .args(["-c", PROFILES_SCRIPT])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                    .unwrap_or_default()
            },
            |this, cx, out| {
                this.profiles_probing = false;
                this.profile_uuids = parse_profiles(&out);
                cx.notify();
            },
        );
    }

    // --- snapshot -----------------------------------------------------------

    /// Reloads the network frame from the daemon. Builds IP editors for the
    /// Ethernet profiles (their box is always shown, as in QML) and for the
    /// currently expanded VPN/WireGuard tunnel.
    fn refresh(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        match backend::daemon_subscribe_snapshot("network") {
            Ok(frame) => {
                self.apply_snapshot_frame(cx, frame);
                self.warp_status = warp_status_now();
                Ok(())
            }
            Err(err) => {
                self.load_error = err.clone();
                Err(err)
            }
        }
    }

    /// Applies one network frame (snapshot read or live stream):
    /// proves the Ethernet/VPN IP editors exist for the profiles
    /// the frame carries.
    fn apply_snapshot_frame(&mut self, cx: &mut Context<Self>, frame: Value) {
        self.snapshot = frame;
        self.ready = true;
        self.load_error.clear();
        let eth_uuids: Vec<String> = self
            .ethernet_profiles()
            .iter()
            .filter_map(|p| str_of(p, "uuid").into())
            .collect();
        for uuid in eth_uuids {
            self.ensure_ip_editor(cx, &uuid, false);
        }
        if let Some(uuid) = self.vpn_open.clone() {
            self.ensure_ip_editor(cx, &uuid, true);
        }
    }

    fn wifi_obj(&self) -> Value {
        self.snapshot.get("wifi").cloned().unwrap_or(json!({}))
    }

    fn wifi_enabled(&self) -> bool {
        bool_of(&self.wifi_obj(), "enabled")
    }

    fn wifi_present(&self) -> bool {
        bool_of(&self.wifi_obj(), "present")
    }

    fn access_points(&self) -> Vec<Value> {
        for path in [
            vec!["accessPoints"],
            vec!["wifi", "accessPoints"],
            vec!["wifi", "networks"],
            vec!["networks"],
        ] {
            let mut cur = &self.snapshot;
            let mut ok = true;
            for key in &path {
                match cur.get(*key) {
                    Some(next) => cur = next,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                if let Some(items) = cur.as_array() {
                    return items.iter().filter(|v| v.is_object()).cloned().collect();
                }
            }
        }
        Vec::new()
    }

    /// Access points, strongest structure first: connected, then saved,
    /// then by signal (the QML list order).
    fn aps_sorted(&self) -> Vec<Value> {
        let mut aps: Vec<Value> = self
            .access_points()
            .into_iter()
            .filter(|ap| !ap_ssid(ap).is_empty())
            .collect();
        aps.sort_by(|a, b| {
            let rank = |ap: &Value| {
                if ap_active(ap) {
                    2
                } else if ap_saved(ap) {
                    1
                } else {
                    0
                }
            };
            rank(b).cmp(&rank(a)).then_with(|| {
                ap_strength(b)
                    .partial_cmp(&ap_strength(a))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        aps
    }

    /// Saved networks from the frame: saved access points (in range), plus
    /// any `savedNetworks` entries the frame carries for out-of-range ones.
    fn saved_networks(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .access_points()
            .into_iter()
            .filter(|ap| ap_saved(ap) || ap_active(ap))
            .collect();
        for key in ["savedNetworks", "wifi.savedNetworks"] {
            let found = if key.contains('.') {
                self.snapshot
                    .get("wifi")
                    .and_then(|w| w.get("savedNetworks"))
                    .cloned()
            } else {
                self.snapshot.get(key).cloned()
            };
            if let Some(items) = found.and_then(|v| v.as_array().cloned()) {
                for item in items {
                    let ssid = ap_ssid(&item);
                    if !ssid.is_empty() && !out.iter().any(|existing| ap_ssid(existing) == ssid) {
                        out.push(item);
                    }
                }
            }
        }
        out
    }

    fn ethernet_devices(&self) -> Vec<Value> {
        array_of(&self.snapshot, "ethernet")
    }

    fn ethernet_profiles(&self) -> Vec<Value> {
        array_of(&self.snapshot, "ethernetProfiles")
    }

    fn profiles_for(&self, device: &str) -> Vec<Value> {
        self.ethernet_profiles()
            .into_iter()
            .filter(|p| {
                let bound = str_of(p, "device");
                bound.is_empty() || bound == device
            })
            .collect()
    }

    fn dns_provider(&self) -> String {
        let provider = self
            .snapshot
            .get("dns")
            .and_then(|dns| dns.get("provider"))
            .and_then(|v| v.as_str())
            .unwrap_or("dhcp")
            .to_string();
        if provider.is_empty() {
            "dhcp".to_string()
        } else {
            provider
        }
    }

    fn dns_servers(&self) -> Vec<String> {
        self.snapshot
            .get("dns")
            .and_then(|dns| dns.get("servers"))
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn wireguard(&self) -> Vec<Value> {
        array_of(&self.snapshot, "wireguard")
    }

    fn vpn_profiles(&self) -> Vec<Value> {
        array_of(&self.snapshot, "vpn")
    }

    // --- actions ------------------------------------------------------------

    fn set_notice(&mut self, text: String, error: bool) {
        self.notice = text;
        self.notice_error = error;
    }

    /// Runs one daemon call, reports its result honestly, then refreshes
    /// the snapshot. A failed refresh is appended, never hidden.
    fn call(&mut self, cx: &mut Context<Self>, method: &str, args: Value, ok_text: &str) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.wg_remove_armed = false;
        let result = backend::daemon_call(method, Some(&args));
        self.busy = false;
        match result {
            Ok(_) => {
                let refresh_note = match self.refresh(cx) {
                    Ok(()) => String::new(),
                    Err(err) => format!(" (state refresh failed: {err})"),
                };
                self.set_notice(format!("{ok_text}{refresh_note}"), false);
            }
            Err(err) => {
                let _ = self.refresh(cx);
                self.set_notice(err, true);
            }
        }
        cx.notify();
    }

    fn refresh_now(&mut self, cx: &mut Context<Self>) {
        match self.refresh(cx) {
            Ok(()) => self.set_notice("State reloaded.".to_string(), false),
            Err(err) => self.set_notice(err, true),
        }
        cx.notify();
    }

    // Wi-Fi
    fn wifi_set_enabled(&mut self, cx: &mut Context<Self>, enabled: bool) {
        self.call(
            cx,
            "network.wifiSetEnabled",
            json!({ "enabled": enabled }),
            if enabled {
                "Wi-Fi turned on."
            } else {
                "Wi-Fi turned off."
            },
        );
    }

    fn wifi_scan(&mut self, cx: &mut Context<Self>) {
        self.call(cx, "network.wifiScan", json!({}), "Scan requested.");
    }

    fn wifi_connect(
        &mut self,
        cx: &mut Context<Self>,
        ssid: &str,
        password: &str,
        bssid: &str,
        hidden: bool,
        enterprise: Option<Value>,
    ) {
        let ok = format!("Connected to {ssid}.");
        let mut args = json!({
            "ssid": ssid,
            "password": password,
            "bssid": bssid,
            "hidden": hidden,
        });
        if let Some(enterprise) = enterprise {
            args["enterprise"] = enterprise;
        }
        self.call(cx, "network.wifiConnect", args, &ok);
        self.expanded_ssid = None;
        set_field_text(&self.wifi_pw.clone(), cx, "");
        set_field_text(&self.wifi_user.clone(), cx, "");
    }

    fn wifi_disconnect(&mut self, cx: &mut Context<Self>) {
        self.call(cx, "network.wifiDisconnect", json!({}), "Disconnected.");
    }

    fn wifi_forget(&mut self, cx: &mut Context<Self>, ssid: &str) {
        if self.forget_armed.as_deref() != Some(ssid) {
            self.forget_armed = Some(ssid.to_string());
            self.set_notice(
                format!("Forget {ssid}? Click Forget again to confirm."),
                false,
            );
            cx.notify();
            return;
        }
        self.forget_armed = None;
        self.call(
            cx,
            "network.wifiForget",
            json!({ "ssid": ssid }),
            &format!("Forgot {ssid}."),
        );
        if self.expanded_ssid.as_deref() == Some(ssid) {
            self.expanded_ssid = None;
        }
    }

    fn wifi_set_autoconnect(&mut self, cx: &mut Context<Self>, ssid: &str, on: bool) {
        self.call(
            cx,
            "network.wifiSetAutoconnect",
            json!({ "ssid": ssid, "autoconnect": on }),
            &format!("Auto-connect {} for {ssid}.", if on { "on" } else { "off" }),
        );
    }

    /// Row activation, QML-style: connected disconnects elsewhere (the row
    /// shows its own Disconnect), saved/open connects directly, secured
    /// unknown expands the password row.
    fn wifi_activate(&mut self, cx: &mut Context<Self>, ap: &Value) {
        let ssid = ap_ssid(ap);
        if self.expanded_ssid.as_deref() == Some(ssid.as_str()) {
            self.expanded_ssid = None;
            cx.notify();
            return;
        }
        if ap_saved(ap) || !ap_secured(ap) {
            self.expanded_ssid = None;
            self.wifi_connect(cx, &ssid, "", &str_of(ap, "bssid"), false, None);
            return;
        }
        set_field_text(&self.wifi_pw.clone(), cx, "");
        self.expanded_ssid = Some(ssid);
        cx.notify();
    }

    // Ethernet
    fn ethernet_connect(&mut self, cx: &mut Context<Self>, device: &str, uuid: &str) {
        self.call(
            cx,
            "network.ethernetConnect",
            json!({ "device": device, "uuid": uuid }),
            &format!("Connecting {device}…"),
        );
    }

    fn ethernet_disconnect(&mut self, cx: &mut Context<Self>, device: &str) {
        self.call(
            cx,
            "network.ethernetDisconnect",
            json!({ "device": device }),
            &format!("Disconnected {device}."),
        );
    }

    fn ethernet_set_autoconnect(&mut self, cx: &mut Context<Self>, uuid: &str, on: bool) {
        self.call(
            cx,
            "network.ethernetSetAutoconnect",
            json!({ "uuid": uuid, "autoconnect": on }),
            "Auto-connect updated.",
        );
    }

    fn ethernet_pick(&mut self, cx: &mut Context<Self>, device: &str, uuid: &str, linked: bool) {
        if linked {
            self.ethernet_connect(cx, device, uuid);
            return;
        }
        self.eth_chosen.insert(device.to_string(), uuid.to_string());
        cx.notify();
    }

    // VPN / WireGuard
    fn wg_set(&mut self, cx: &mut Context<Self>, uuid: &str, on: bool, name: &str) {
        self.call(
            cx,
            if on {
                "network.wgActivate"
            } else {
                "network.wgDeactivate"
            },
            json!({ "uuid": uuid }),
            &format!("{} {name}.", if on { "Connecting" } else { "Disconnected" }),
        );
    }

    fn vpn_set(&mut self, cx: &mut Context<Self>, uuid: &str, on: bool, name: &str) {
        self.call(
            cx,
            if on {
                "network.vpnActivate"
            } else {
                "network.vpnDeactivate"
            },
            json!({ "uuid": uuid }),
            &format!("{} {name}.", if on { "Connecting" } else { "Disconnected" }),
        );
    }

    fn wg_import(&mut self, cx: &mut Context<Self>) {
        let path = field_text(&self.wg_import_path.clone(), cx)
            .trim()
            .to_string();
        if path.is_empty() {
            self.set_notice(
                "Enter the path to a WireGuard .conf file first.".to_string(),
                true,
            );
            cx.notify();
            return;
        }
        self.call(
            cx,
            "network.wgImport",
            json!({ "path": path }),
            "Tunnel imported (switched off).",
        );
        set_field_text(&self.wg_import_path.clone(), cx, "");
    }

    fn wg_delete(&mut self, cx: &mut Context<Self>, uuid: &str) {
        if !self.wg_remove_armed {
            self.wg_remove_armed = true;
            self.set_notice(
                "Remove this tunnel? Click Remove again to confirm.".to_string(),
                false,
            );
            cx.notify();
            return;
        }
        self.wg_remove_armed = false;
        if self.vpn_open.as_deref() == Some(uuid) {
            self.vpn_open = None;
            self.vpn_detail = None;
        }
        self.call(
            cx,
            "network.wgDelete",
            json!({ "uuid": uuid }),
            "Tunnel removed.",
        );
    }

    fn vpn_toggle_detail(&mut self, cx: &mut Context<Self>, uuid: &str) {
        if self.vpn_open.as_deref() == Some(uuid) {
            self.vpn_open = None;
            self.vpn_detail = None;
            self.wg_export_path.clear();
            self.wg_remove_armed = false;
            cx.notify();
            return;
        }
        self.vpn_open = Some(uuid.to_string());
        self.wg_export_path.clear();
        self.wg_remove_armed = false;
        self.load_vpn_detail(cx, uuid, true);
        cx.notify();
    }

    /// `network.vpnGet` for the expanded entry; fills the WireGuard edit
    /// fields from the first peer when asked.
    fn load_vpn_detail(&mut self, cx: &mut Context<Self>, uuid: &str, fill: bool) {
        match backend::daemon_call("network.vpnGet", Some(&json!({ "uuid": uuid }))) {
            Ok(detail) => {
                if fill {
                    if let Some(peer) = detail
                        .get("peers")
                        .and_then(|peers| peers.as_array())
                        .and_then(|peers| peers.first())
                        .cloned()
                    {
                        set_field_text(&self.wg_name.clone(), cx, &str_of(&detail, "name"));
                        set_field_text(&self.wg_endpoint.clone(), cx, &str_of(&peer, "endpoint"));
                        set_field_text(
                            &self.wg_allowed.clone(),
                            cx,
                            &str_list(&peer, "allowedIps").join(", "),
                        );
                        let keepalive = peer.get("keepalive").and_then(|v| v.as_u64()).unwrap_or(0);
                        let keepalive_text = if keepalive == 0 {
                            String::new()
                        } else {
                            keepalive.to_string()
                        };
                        set_field_text(&self.wg_keepalive.clone(), cx, &keepalive_text);
                    }
                }
                self.vpn_detail = Some(detail);
                self.ensure_ip_editor(cx, uuid, true);
            }
            Err(err) => {
                self.vpn_detail = None;
                self.set_notice(err, true);
            }
        }
    }

    fn vpn_set_autoconnect(&mut self, cx: &mut Context<Self>, uuid: &str, on: bool) {
        self.call(
            cx,
            "network.vpnSetAutoconnect",
            json!({ "uuid": uuid, "autoconnect": on }),
            "Auto-connect updated.",
        );
        if self.vpn_open.as_deref() == Some(uuid) {
            self.load_vpn_detail(cx, uuid, false);
        }
    }

    fn wg_save(&mut self, cx: &mut Context<Self>, uuid: &str) {
        let detail = self.vpn_detail.clone().unwrap_or(json!({}));
        let public_key = detail
            .get("peers")
            .and_then(|peers| peers.as_array())
            .and_then(|peers| peers.first())
            .map(|peer| str_of(peer, "publicKey"))
            .unwrap_or_default();
        let name = field_text(&self.wg_name.clone(), cx);
        if name.trim().is_empty() {
            self.set_notice("The tunnel needs a name.".to_string(), true);
            cx.notify();
            return;
        }
        let keepalive_text = field_text(&self.wg_keepalive.clone(), cx);
        let keepalive: u64 = match keepalive_text.trim().parse() {
            Ok(value) => value,
            Err(_) => {
                self.set_notice(
                    "Keepalive is a number of seconds, 0 to turn it off.".to_string(),
                    true,
                );
                cx.notify();
                return;
            }
        };
        let endpoint = field_text(&self.wg_endpoint.clone(), cx);
        let allowed = split_servers(&field_text(&self.wg_allowed.clone(), cx));
        if self.busy {
            return;
        }
        self.busy = true;
        let result = backend::daemon_call(
            "network.wgEdit",
            Some(&json!({
                "uuid": uuid,
                "name": name,
                "publicKey": public_key,
                "endpoint": endpoint.trim(),
                "allowedIps": allowed,
                "keepalive": keepalive,
            })),
        );
        self.busy = false;
        match result {
            Ok(reply) => {
                let _ = self.refresh(cx);
                let text = if reply.get("applied").and_then(|v| v.as_bool()) == Some(false) {
                    "Saved. Reconnect the tunnel to use it."
                } else {
                    "Saved."
                };
                self.set_notice(text.to_string(), false);
                self.load_vpn_detail(cx, uuid, true);
            }
            Err(err) => {
                let _ = self.refresh(cx);
                self.set_notice(err, true);
            }
        }
        cx.notify();
    }

    fn wg_export(&mut self, cx: &mut Context<Self>, uuid: &str) {
        if self.busy {
            return;
        }
        self.busy = true;
        let result = backend::daemon_call("network.wgExport", Some(&json!({ "uuid": uuid })));
        self.busy = false;
        match result {
            Ok(reply) => {
                let path = reply
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if path.is_empty() {
                    self.set_notice("The daemon exported no path.".to_string(), true);
                } else {
                    // QML opens the .conf in the user's editor; do the same.
                    let _ = std::process::Command::new("xdg-open")
                        .arg(&path)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    self.wg_export_path = path;
                    self.set_notice(
                        "Tunnel written out; edit it, then Load changes.".to_string(),
                        false,
                    );
                }
            }
            Err(err) => self.set_notice(err, true),
        }
        cx.notify();
    }

    fn wg_replace(&mut self, cx: &mut Context<Self>, uuid: &str) {
        let path = self.wg_export_path.clone();
        if path.is_empty() || self.busy {
            return;
        }
        self.busy = true;
        let result = backend::daemon_call(
            "network.wgReplace",
            Some(&json!({ "uuid": uuid, "path": path })),
        );
        self.busy = false;
        match result {
            Ok(reply) => {
                self.wg_export_path.clear();
                if let Some(new_uuid) = reply.get("uuid").and_then(|v| v.as_str()) {
                    self.vpn_open = Some(new_uuid.to_string());
                }
                let _ = self.refresh(cx);
                self.set_notice("Tunnel reloaded from its .conf.".to_string(), false);
                if let Some(current) = self.vpn_open.clone() {
                    self.load_vpn_detail(cx, &current, true);
                }
            }
            Err(err) => {
                let _ = self.refresh(cx);
                self.set_notice(err, true);
            }
        }
        cx.notify();
    }

    // DNS
    fn dns_apply(&mut self, cx: &mut Context<Self>, provider: &str, servers: Vec<String>) {
        self.call(
            cx,
            "network.dnsSet",
            json!({ "provider": provider, "servers": servers }),
            &format!("DNS set to {provider}."),
        );
        if provider == "custom" {
            self.dns_custom_open = false;
        }
    }

    fn dns_pick(&mut self, cx: &mut Context<Self>, provider: &str) {
        if provider == "custom" {
            self.dns_custom_open = true;
            if self.dns_provider() != "custom" {
                set_field_text(&self.dns_custom.clone(), cx, "");
            } else {
                set_field_text(&self.dns_custom.clone(), cx, &self.dns_servers().join(", "));
            }
            self.set_notice(String::new(), false);
            cx.notify();
            return;
        }
        self.dns_custom_open = false;
        if provider != self.dns_provider() {
            self.dns_apply(cx, provider, Vec::new());
        }
    }

    // IP editor ---------------------------------------------------------------

    fn ensure_ip_editor(&mut self, cx: &mut Context<Self>, uuid: &str, tunnel: bool) {
        if uuid.is_empty() || self.ip_editors.contains_key(uuid) {
            return;
        }
        let mut editor = IpEditor {
            manual: tunnel,
            tunnel,
            address: make_field(
                cx,
                if tunnel {
                    "10.0.0.2/32"
                } else {
                    "192.168.1.50/24"
                },
                "",
            ),
            gateway: make_field(cx, t("192.168.1.1"), ""),
            dns: make_field(cx, if tunnel { "none" } else { "from the network" }, ""),
            loaded: false,
            pending_revert: false,
            revert_until: None,
        };
        match backend::daemon_call("network.ipGet", Some(&json!({ "uuid": uuid }))) {
            Ok(cfg) => {
                editor.manual =
                    tunnel || cfg.get("method").and_then(|v| v.as_str()) == Some("manual");
                set_field_text(&editor.address.clone(), cx, &str_of(&cfg, "address"));
                set_field_text(&editor.gateway.clone(), cx, &str_of(&cfg, "gateway"));
                set_field_text(&editor.dns.clone(), cx, &str_list(&cfg, "dns").join(", "));
                editor.loaded = true;
            }
            Err(err) => {
                self.set_notice(
                    format!("Could not read this connection's IP settings: {err}"),
                    true,
                );
            }
        }
        self.ip_editors.insert(uuid.to_string(), editor);
    }

    fn ip_reload(&mut self, cx: &mut Context<Self>, uuid: &str) {
        self.ip_editors.remove(uuid);
        let tunnel = self.vpn_open.as_deref() == Some(uuid);
        self.ensure_ip_editor(cx, uuid, tunnel);
        cx.notify();
    }

    fn ip_apply(&mut self, cx: &mut Context<Self>, uuid: &str) {
        let Some(editor) = self.ip_editors.get(uuid) else {
            return;
        };
        let manual = editor.manual;
        let args = json!({
            "uuid": uuid,
            "method": if manual { "manual" } else { "auto" },
            "address": if manual {
                field_text(&editor.address, cx).trim().to_string()
            } else {
                String::new()
            },
            "gateway": if manual {
                field_text(&editor.gateway, cx).trim().to_string()
            } else {
                String::new()
            },
            "dns": split_servers(&field_text(&editor.dns, cx)),
        });
        if self.busy {
            return;
        }
        self.busy = true;
        let result = backend::daemon_call("network.ipSet", Some(&args));
        self.busy = false;
        match result {
            Ok(reply) => {
                let secs = reply
                    .get("revertSeconds")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                if let Some(editor) = self.ip_editors.get_mut(uuid) {
                    editor.pending_revert = secs > 0;
                    editor.revert_until = if secs > 0 {
                        Some(
                            std::time::Instant::now() + std::time::Duration::from_secs(secs as u64),
                        )
                    } else {
                        None
                    };
                }
                let _ = self.refresh(cx);
                self.set_notice(
                    if secs > 0 {
                        format!("New settings apply for {secs}s unless kept — the old ones come back after that.")
                    } else {
                        "IP settings saved.".to_string()
                    },
                    false,
                );
            }
            Err(err) => {
                let _ = self.refresh(cx);
                self.set_notice(err, true);
            }
        }
        cx.notify();
    }

    fn ip_keep(&mut self, cx: &mut Context<Self>, uuid: &str) {
        if self.busy {
            return;
        }
        self.busy = true;
        let result = backend::daemon_call("network.ipConfirm", Some(&json!({ "uuid": uuid })));
        self.busy = false;
        if let Some(editor) = self.ip_editors.get_mut(uuid) {
            editor.pending_revert = false;
            editor.revert_until = None;
        }
        match result {
            Ok(_) => {
                let _ = self.refresh(cx);
                self.set_notice("Settings kept.".to_string(), false);
            }
            Err(err) => {
                let _ = self.refresh(cx);
                self.set_notice(format!("{err} (reloading the saved settings)"), true);
                self.ip_reload(cx, uuid);
            }
        }
        cx.notify();
    }

    fn ip_revert(&mut self, cx: &mut Context<Self>, uuid: &str) {
        if self.busy {
            return;
        }
        self.busy = true;
        let result = backend::daemon_call("network.ipRevert", Some(&json!({ "uuid": uuid })));
        self.busy = false;
        if let Some(editor) = self.ip_editors.get_mut(uuid) {
            editor.pending_revert = false;
            editor.revert_until = None;
        }
        match result {
            Ok(_) => {
                let _ = self.refresh(cx);
                self.set_notice("Previous settings restored.".to_string(), false);
            }
            Err(err) => {
                let _ = self.refresh(cx);
                self.set_notice(err, true);
            }
        }
        cx.notify();
    }

    // --- widgets --------------------------------------------------------------

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().flex().gap_1();
        for (index, (tab, label)) in [
            (Tab::Wifi, "Wi-Fi"),
            (Tab::Ethernet, "Ethernet"),
            (Tab::Bluetooth, "Bluetooth"),
            (Tab::Hotspot, "Hotspot"),
            (Tab::Vpn, "VPN"),
            (Tab::Dns, "DNS"),
        ]
        .iter()
        .enumerate()
        {
            let tab = *tab;
            bar = bar.child(
                chip(("conn-tab", index as u64), label, self.tab == tab).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        if this.tab == Tab::Bluetooth
                            && tab != Tab::Bluetooth
                            && this.bt_discovering
                        {
                            this.bt_stop_scan_async(cx);
                        }
                        this.tab = tab;
                        if tab == Tab::Hotspot {
                            this.refresh_hotspot_async(cx);
                        }
                        if tab == Tab::Bluetooth {
                            this.bt_poll_now = true;
                        }
                        cx.notify();
                    },
                )),
            );
        }
        bar
    }

    fn ip_editor_view(&self, uuid: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(editor) = self.ip_editors.get(uuid) else {
            return div()
                .text_color(rgba(FAINT))
                .child(t("IP settings unavailable."))
                .into_any();
        };
        let uuid_owned = uuid.to_string();
        let mut col = div().flex().flex_col().gap_2();
        if !editor.loaded {
            col = col.child(
                div()
                    .text_color(rgba(FAINT))
                    .child(t("Could not read this connection's IP settings.")),
            );
            let retry_uuid = uuid_owned.clone();
            col = col.child(ghost_button("ip-retry", t("Retry")).on_click(
                cx.listener(move |this, _event, _window, cx| this.ip_reload(cx, &retry_uuid)),
            ));
            return col.into_any();
        }
        if !editor.tunnel {
            let auto_uuid = uuid_owned.clone();
            let manual_uuid = uuid_owned.clone();
            col = col.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(84.))
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("METHOD")),
                    )
                    .child(
                        chip("ip-method-auto", t("Automatic (DHCP)"), !editor.manual).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                if let Some(ed) = this.ip_editors.get_mut(&auto_uuid) {
                                    ed.manual = false;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        chip("ip-method-manual", t("Manual"), editor.manual).on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                if let Some(ed) = this.ip_editors.get_mut(&manual_uuid) {
                                    ed.manual = true;
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        if editor.manual {
            col = col.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(84.))
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("ADDRESS")),
                    )
                    .child(div().w(px(200.)).child(editor.address.clone()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("GATEWAY")),
                    )
                    .child(div().w(px(160.)).child(editor.gateway.clone())),
            );
        }
        let apply_uuid = uuid_owned.clone();
        let mut dns_row = div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(84.))
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(t("DNS")),
            )
            .child(div().flex_1().child(editor.dns.clone()));
        if !editor.pending_revert {
            dns_row = dns_row.child(
                solid_button("ip-apply", if self.busy { "Applying…" } else { "Apply" }).on_click(
                    cx.listener(move |this, _event, _window, cx| {
                        let uuid = apply_uuid.clone();
                        this.ip_apply(cx, &uuid);
                    }),
                ),
            );
        }
        col = col.child(dns_row);
        if editor.pending_revert {
            let keep_uuid = uuid_owned.clone();
            let revert_uuid = uuid_owned.clone();
            col =
                col.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_color(rgba(TEXT)).child(format!(
                                "Keep these settings? They revert in {}s unless kept.",
                                editor
                                    .revert_until
                                    .map(|until| {
                                        until
                                            .saturating_duration_since(std::time::Instant::now())
                                            .as_secs()
                                    })
                                    .unwrap_or(0)
                            )))
                        .child(solid_button("ip-keep", t("Keep")).on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                let uuid = keep_uuid.clone();
                                this.ip_keep(cx, &uuid);
                            },
                        )))
                        .child(ghost_button("ip-revert-now", t("Revert now")).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                let uuid = revert_uuid.clone();
                                this.ip_revert(cx, &uuid);
                            }),
                        )),
                );
        }
        col.into_any()
    }

    // --- tabs -----------------------------------------------------------------

    fn wifi_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut body = div().flex().flex_col().gap_3();
        let enabled = self.wifi_enabled();
        let present = self.wifi_present();
        let connectivity = str_of(&self.wifi_obj(), "connectivity");

        let mut header = div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(div().font_weight(FontWeight::BOLD).child(t("Wi-Fi")))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(if !present {
                                "No Wi-Fi adapter reported.".to_string()
                            } else if enabled {
                                format!("{connectivity} — pick a network to join or leave.")
                            } else {
                                "Wi-Fi is off.".to_string()
                            }),
                    ),
            )
            .child(switch("wifi-radio", enabled).on_click(cx.listener(
                move |this, _event, _window, cx| {
                    let next = !this.wifi_enabled();
                    this.wifi_set_enabled(cx, next);
                },
            )));
        if enabled {
            header = header.child(
                ghost_button("wifi-scan", if self.busy { "Working…" } else { "Scan" })
                    .on_click(cx.listener(|this, _event, _window, cx| this.wifi_scan(cx))),
            );
            let portal = self
                .snapshot
                .get("connection")
                .and_then(|c| c.get("connectivity"))
                .and_then(Value::as_str)
                == Some("portal");
            if portal {
                header = header.child(
                    ghost_button("wifi-portal", t("Open sign-in page")).on_click(cx.listener(
                        |this, _event, _window, cx| {
                            this.call(cx, "network.openPortal", json!({}), "Sign-in page opened.");
                        },
                    )),
                );
            }
        }
        body = body.child(header);

        if !enabled {
            body = body.child(
                div()
                    .text_color(rgba(DIM))
                    .child(t("Turn Wi-Fi on to see networks.")),
            );
        } else {
            let aps = self.aps_sorted();
            if aps.is_empty() {
                let saved = self.saved_networks();
                if saved.is_empty() {
                    body = body.child(
                        div()
                            .py_4()
                            .text_color(rgba(FAINT))
                            .child(t("Searching networks… (Scan again once the radio settles)")),
                    );
                }
            }
            let saved_count = aps
                .iter()
                .filter(|ap| ap_saved(ap) || ap_active(ap))
                .count();
            let mut seen_saved_header = false;
            let mut seen_other_header = false;
            for (index, ap) in aps.iter().enumerate() {
                let saved = ap_saved(ap) || ap_active(ap);
                if saved && !seen_saved_header {
                    seen_saved_header = true;
                    body = body.child(section_label("SAVED"));
                }
                if !saved && !seen_other_header {
                    seen_other_header = true;
                    if saved_count > 0 {
                        body = body.child(section_label("OTHER NETWORKS"));
                    } else if !seen_saved_header {
                        body = body.child(section_label("NETWORKS"));
                    }
                }
                body = body.child(self.wifi_row(index, ap, cx));
            }

            // Saved networks that are out of range but in the frame.
            let in_range: Vec<String> = aps.iter().map(ap_ssid).collect();
            let saved_out = self
                .saved_networks()
                .into_iter()
                .filter(|net| !in_range.contains(&ap_ssid(net)));
            for (offset, net) in saved_out.enumerate() {
                if offset == 0 {
                    body = body.child(section_label("SAVED (OUT OF RANGE)"));
                }
                body = body.child(self.saved_row(1000 + offset, &net, cx));
            }

            // Hidden SSID join.
            let hidden_toggle = ghost_button(
                "wifi-hidden-toggle",
                if self.hidden_open {
                    "Hide hidden join"
                } else {
                    "Join a hidden network"
                },
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.hidden_open = !this.hidden_open;
                cx.notify();
            }));
            body = body.child(hidden_toggle);
            if self.hidden_open {
                let hidden_ssid = self.hidden_ssid.clone();
                let hidden_pw = self.hidden_pw.clone();
                body = body.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().child(hidden_ssid))
                        .child(div().flex_1().child(hidden_pw))
                        .child(solid_button("wifi-hidden-connect", t("Connect")).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                let ssid = field_text(&this.hidden_ssid, cx).trim().to_string();
                                if ssid.is_empty() {
                                    this.set_notice(
                                        "Enter the hidden network's name first.".to_string(),
                                        true,
                                    );
                                    cx.notify();
                                    return;
                                }
                                let pw = field_text(&this.hidden_pw, cx);
                                this.wifi_connect(cx, &ssid, &pw, "", true, None);
                            }),
                        )),
                );
            }
        }
        body.into_any()
    }

    fn wifi_row(&self, index: usize, ap: &Value, cx: &mut Context<Self>) -> gpui::AnyElement {
        let ssid = ap_ssid(ap);
        let active = ap_active(ap);
        let saved = ap_saved(ap) || active;
        let secured = ap_secured(ap);
        let strength = ap_strength(ap);
        let expanded = self.expanded_ssid.as_deref() == Some(ssid.as_str());
        let base = index as u64 * 16;

        let status = if active {
            "Connected".to_string()
        } else if saved {
            if secured {
                "Saved · Secured"
            } else {
                "Saved · Open"
            }
            .to_string()
        } else if secured {
            "Secured".to_string()
        } else {
            "Open".to_string()
        };
        let detail = format!(
            "{} · {} · {}",
            str_of(ap, "band"),
            str_of(ap, "security"),
            str_of(ap, "bssid"),
        )
        .replace(" ·  · ", " · ")
        .trim_matches(|c| c == ' ' || c == '·')
        .to_string();

        let mut card = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(if active { rgba(ACCENT) } else { rgba(LINE) })
            .bg(if active { rgba(ACCENT) } else { rgba(CARD_BG) })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if active { rgba(ON_ACCENT) } else { rgba(TEXT) })
                                    .child(ssid.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(if active { rgba(ON_ACCENT) } else { rgba(DIM) })
                                    .child(status),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(if active { rgba(ON_ACCENT) } else { rgba(FAINT) })
                                    .child(detail),
                            ),
                    )
                    .child(
                        div()
                            .text_color(if active { rgba(ON_ACCENT) } else { rgba(DIM) })
                            .child(format!("{strength}%")),
                    ),
            );

        // Actions under the row.
        let mut actions = div().flex().gap_2().items_center().flex_wrap();
        if active {
            let ssid_owned = ssid.clone();
            actions = actions.child(
                ghost_button(("wifi-disconnect", base), "Disconnect").on_click(
                    cx.listener(move |this, _event, _window, cx| this.wifi_disconnect(cx)),
                ),
            );
            let _ = &ssid_owned;
        } else if saved || !secured {
            let ap_owned = ap.clone();
            actions = actions.child(solid_button(("wifi-connect", base), "Connect").on_click(
                cx.listener(move |this, _event, _window, cx| {
                    let ap = ap_owned.clone();
                    this.wifi_activate(cx, &ap);
                }),
            ));
        } else {
            let ap_owned = ap.clone();
            actions = actions.child(ghost_button(("wifi-join", base), "Join…").on_click(
                cx.listener(move |this, _event, _window, cx| {
                    let ap = ap_owned.clone();
                    this.wifi_activate(cx, &ap);
                }),
            ));
        }

        if saved {
            // Auto-reconnect toggle (On/Off chip, as in QML).
            let autoconnect = bool_of(ap, "autoconnect");
            let ssid_auto_off = ssid.clone();
            let ssid_auto_on = ssid.clone();
            actions = actions.child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("Auto-reconnect")),
                    )
                    .child(
                        chip(("wifi-auto-off", base), t("Off"), !autoconnect).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                let ssid = ssid_auto_off.clone();
                                this.wifi_set_autoconnect(cx, &ssid, false);
                            }),
                        ),
                    )
                    .child(chip(("wifi-auto-on", base), t("On"), autoconnect).on_click(
                        cx.listener(move |this, _event, _window, cx| {
                            let ssid = ssid_auto_on.clone();
                            this.wifi_set_autoconnect(cx, &ssid, true);
                        }),
                    )),
            );
            // Forget (armed two-click).
            let armed = self.forget_armed.as_deref() == Some(ssid.as_str());
            let ssid_owned = ssid.clone();
            actions = actions.child(
                ghost_button(
                    ("wifi-forget", base),
                    if armed { "Confirm · Forget" } else { "Forget" },
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let ssid = ssid_owned.clone();
                    this.wifi_forget(cx, &ssid);
                })),
            );
            // IP settings once the SSID has a saved profile: the
            // frame carries no uuid for access points, so the
            // nmcli probe supplies it (frame uuid as fallback).
            let uuid = self
                .uuids_for(&ssid)
                .into_iter()
                .next()
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| str_of(ap, "uuid"));
            if !uuid.is_empty() {
                let open = self.wifi_ip_open.as_deref() == Some(ssid.as_str());
                let ssid_owned = ssid.clone();
                let uuid_owned = uuid.clone();
                actions = actions.child(
                    ghost_button(
                        ("wifi-ip", base),
                        if open {
                            "IP settings ▴"
                        } else {
                            "IP settings ▾"
                        },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if this.wifi_ip_open.as_deref() == Some(ssid_owned.as_str()) {
                            this.wifi_ip_open = None;
                        } else {
                            this.wifi_ip_open = Some(ssid_owned.clone());
                            this.ensure_ip_editor(cx, &uuid_owned, false);
                        }
                        cx.notify();
                    })),
                );
            }
        }
        card = card.child(actions);

        if self.wifi_ip_open.as_deref() == Some(ssid.as_str()) {
            let uuid = self
                .uuids_for(&ssid)
                .into_iter()
                .next()
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| str_of(ap, "uuid"));
            if !uuid.is_empty() {
                card = card.child(self.ip_editor_view(&uuid, cx));
            }
        }

        if expanded && !saved && secured {
            let ssid_owned = ssid.clone();
            let bssid = str_of(ap, "bssid");
            let pw_field = self.wifi_pw.clone();
            let enterprise = str_of(ap, "security") == "Enterprise";
            let mut join_col = div().flex().flex_col().gap_2();
            if enterprise {
                join_col = join_col.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().child(self.wifi_user.clone())),
                );
            }
            join_col = join_col.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(pw_field))
                    .child(solid_button(("wifi-pw-connect", base), "Connect").on_click(
                        cx.listener(move |this, _event, _window, cx| {
                            let pw = field_text(&this.wifi_pw, cx);
                            if pw.is_empty() {
                                this.set_notice(
                                    "Enter the network password first.".to_string(),
                                    true,
                                );
                                cx.notify();
                                return;
                            }
                            let enterprise = if enterprise {
                                let user = field_text(&this.wifi_user, cx);
                                if user.trim().is_empty() {
                                    this.set_notice(
                                        "Enter your username for this network first.".to_string(),
                                        true,
                                    );
                                    cx.notify();
                                    return;
                                }
                                Some(json!({
                                    "identity": user.trim(),
                                    "method": "",
                                    "phase2": "",
                                    "caCert": "",
                                    "domain": "",
                                }))
                            } else {
                                None
                            };
                            let ssid = ssid_owned.clone();
                            let bssid = bssid.clone();
                            this.wifi_connect(cx, &ssid, &pw, &bssid, false, enterprise);
                        }),
                    )),
            );
            card = card.child(join_col);
        }
        card.into_any()
    }

    fn saved_row(&self, index: usize, net: &Value, cx: &mut Context<Self>) -> gpui::AnyElement {
        let ssid = ap_ssid(net);
        let autoconnect = bool_of(net, "autoconnect");
        let base = index as u64 * 16;
        let ssid_forget = ssid.clone();
        let ssid_auto_off = ssid.clone();
        let ssid_auto_on = ssid.clone();
        let armed = self.forget_armed.as_deref() == Some(ssid.as_str());
        div()
            .flex()
            .gap_2()
            .items_center()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(div().child(ssid.clone()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("Saved · out of range")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("Auto-reconnect")),
                    )
                    .child(
                        chip(("saved-auto-off", base), t("Off"), !autoconnect).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                let ssid = ssid_auto_off.clone();
                                this.wifi_set_autoconnect(cx, &ssid, false);
                            }),
                        ),
                    )
                    .child(
                        chip(("saved-auto-on", base), t("On"), autoconnect).on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                let ssid = ssid_auto_on.clone();
                                this.wifi_set_autoconnect(cx, &ssid, true);
                            },
                        )),
                    ),
            )
            .child(
                ghost_button(
                    ("saved-forget", base),
                    if armed { "Confirm · Forget" } else { "Forget" },
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let ssid = ssid_forget.clone();
                    this.wifi_forget(cx, &ssid);
                })),
            )
            .into_any()
    }

    fn ethernet_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut body = div().flex().flex_col().gap_3();
        let devices = self.ethernet_devices();
        if !self.ready {
            body = body.child(empty_card(
                "ETHERNET",
                "Waiting for the shell daemon…",
                "Wired adapters show here once it answers.",
            ));
        } else if devices.is_empty() {
            body = body.child(empty_card(
                "ETHERNET",
                "No wired adapter",
                "Plug in a cable or a USB Ethernet adapter and it shows here.",
            ));
        }
        for (index, dev) in devices.iter().enumerate() {
            let device = str_of(dev, "device");
            let state = str_of(dev, "state");
            let linked = state == "connected" || state == "connecting";
            let usable = state != "unplugged" && state != "unmanaged";
            let profiles = self.profiles_for(&device);
            let chosen = self
                .eth_chosen
                .get(&device)
                .cloned()
                .unwrap_or_else(|| str_of(dev, "activeUuid"));
            let profile = profiles
                .iter()
                .find(|p| str_of(p, "uuid") == chosen)
                .or_else(|| profiles.first());
            let base = index as u64 * 32;

            let status = match state.as_str() {
                "connected" => {
                    let mut parts = vec![str_of(dev, "activeName")];
                    let speed = dev.get("speed").and_then(|v| v.as_u64()).unwrap_or(0);
                    if speed >= 1000 {
                        parts.push(format!("{} Gb/s", speed as f64 / 1000.0));
                    } else if speed > 0 {
                        parts.push(format!("{speed} Mb/s"));
                    }
                    let ip4 = str_of(dev, "ip4");
                    if !ip4.is_empty() {
                        parts.push(ip4);
                    }
                    parts
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                }
                "connecting" => "Connecting…".to_string(),
                "unplugged" => "No cable".to_string(),
                "unmanaged" => "Not managed by NetworkManager".to_string(),
                _ => "Cable in, not connected".to_string(),
            };

            let mut card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(CARD_BG))
                .child(
                    div().flex().gap_2().items_center().child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().font_weight(FontWeight::BOLD).child(device.clone()))
                            .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(status)),
                    ),
                );

            if usable {
                let device_owned = device.clone();
                let profile_uuid = profile.map(|p| str_of(p, "uuid")).unwrap_or_default();
                let button = if linked {
                    ghost_button(
                        ("eth-link", base),
                        if self.busy {
                            "Working…"
                        } else {
                            "Disconnect"
                        },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let device = device_owned.clone();
                        this.ethernet_disconnect(cx, &device);
                    }))
                } else {
                    solid_button(
                        ("eth-link", base),
                        if self.busy { "Working…" } else { "Connect" },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let device = device_owned.clone();
                        this.ethernet_connect(cx, &device, &profile_uuid);
                    }))
                };
                card = card.child(button);
            }

            if profiles.len() > 1 {
                let mut seg = div().flex().gap_1().items_center().flex_wrap().child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("Profile")),
                );
                for (p_index, p) in profiles.iter().enumerate() {
                    let uuid = str_of(p, "uuid");
                    let name = str_of(p, "name");
                    let selected = profile
                        .map(|current| str_of(current, "uuid") == uuid)
                        .unwrap_or(false);
                    let device_owned = device.clone();
                    seg = seg.child(
                        chip(("eth-profile", base + p_index as u64), &name, selected).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                let device = device_owned.clone();
                                let uuid = uuid.clone();
                                this.ethernet_pick(cx, &device, &uuid, linked);
                            }),
                        ),
                    );
                }
                card = card.child(seg);
            }

            if let Some(profile) = profile {
                let uuid = str_of(profile, "uuid");
                let on = bool_of(profile, "autoconnect");
                let uuid_owned = uuid.clone();
                card = card.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(div().child(t("Auto-connect")))
                                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(
                                    format!(
                                        "Bring {} up whenever a cable is plugged in.",
                                        str_of(profile, "name")
                                    ),
                                )),
                        )
                        .child(switch(("eth-auto", base), on).on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                let uuid = uuid_owned.clone();
                                let next = !bool_of(
                                    &this
                                        .ethernet_profiles()
                                        .into_iter()
                                        .find(|p| str_of(p, "uuid") == uuid)
                                        .unwrap_or(json!({})),
                                    "autoconnect",
                                );
                                this.ethernet_set_autoconnect(cx, &uuid, next);
                            },
                        ))),
                );
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgba(DIM))
                                .child(format!(
                                    "IP settings — Automatic (DHCP) or a fixed address for {}.",
                                    str_of(profile, "name")
                                )),
                        )
                        .child(self.ip_editor_view(&uuid, cx)),
                );
            }
            body = body.child(card);
        }
        body.into_any()
    }

    fn vpn_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut body = div().flex().flex_col().gap_3();

        // WireGuard card.
        let mut wg_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD_BG))
            .child(section_label("WIREGUARD"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().child(t("Add a tunnel")))
                            .child(
                                div().text_size(px(12.)).text_color(rgba(DIM)).child(
                                    "Import the .conf file your VPN provider gives you. It starts switched off.",
                                ),
                            ),
                    )
                    .child(div().w(px(280.)).child(self.wg_import_path.clone()))
                    .child(ghost_button("wg-browse", t("Browse…")).on_click(cx.listener(
                        |_this, _event, _window, cx| {
                            crate::live::prompt_for_files(
                                cx,
                                gpui::PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some("Open WireGuard config".into()),
                                },
                                |this, cx, paths| {
                                    if let Some(path) =
                                        paths.and_then(|mut paths| paths.drain(..).next())
                                    {
                                        set_field_text(
                                            &this.wg_import_path.clone(),
                                            cx,
                                            &path.to_string_lossy(),
                                        );
                                        cx.notify();
                                    }
                                },
                            );
                        },
                    )))
                    .child(solid_button("wg-import", t("Import .conf")).on_click(
                        cx.listener(|this, _event, _window, cx| this.wg_import(cx)),
                    )),
            );
        let tunnels = self.wireguard();
        if self.ready && tunnels.is_empty() {
            wg_card =
                wg_card.child(div().text_color(rgba(DIM)).child(
                    "No tunnels yet — imported tunnels show here and in the bar's VPN menu.",
                ));
        }
        for (index, tunnel) in tunnels.iter().enumerate() {
            wg_card = wg_card.child(self.wg_row(index, tunnel, cx));
        }
        body = body.child(wg_card);

        // VPN (plugin) card.
        let mut vpn_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD_BG))
            .child(section_label("VPN"));
        let profiles = self.vpn_profiles();
        if self.ready && profiles.is_empty() {
            vpn_card = vpn_card.child(
                div()
                    .text_color(rgba(DIM))
                    .child(t("No VPN profiles — OpenVPN and other profiles added through NetworkManager show here.")),
            );
        }
        for (index, profile) in profiles.iter().enumerate() {
            vpn_card = vpn_card.child(self.vpn_row(100 + index, profile, cx));
        }
        if !self.warp_status.is_empty() {
            vpn_card = vpn_card.child(self.warp_row(cx));
        }
        body = body.child(vpn_card);
        body.into_any()
    }

    /// Cloudflare WARP keeps its tunnel outside NetworkManager, so the
    /// daemon never sees it; the row drives warp-cli directly and shows
    /// only while the client is installed.
    fn warp_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let on = warp_is_on(&self.warp_status);
        let desc = if self.busy {
            t("Working\u{2026}").to_string()
        } else {
            self.warp_status.clone()
        };
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child(t("Cloudflare WARP")),
                    )
                    .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(desc)),
            )
            .child(switch(("warp-toggle", 0u64), on).on_click(cx.listener(
                move |this, _event, _window, cx| {
                    this.warp_toggle(cx);
                },
            )))
            .into_any()
    }

    fn warp_toggle(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let on = !warp_is_on(&self.warp_status.clone());
        let result = warp_set_now(on);
        self.busy = false;
        match result {
            Ok(()) => {
                let _ = self.refresh(cx);
                self.set_notice(
                    if on {
                        "Cloudflare WARP turned on.".to_string()
                    } else {
                        "Cloudflare WARP turned off.".to_string()
                    },
                    false,
                );
            }
            Err(err) => {
                self.set_notice(err, true);
            }
        }
        cx.notify();
    }

    fn wg_row(&self, index: usize, tunnel: &Value, cx: &mut Context<Self>) -> gpui::AnyElement {
        let uuid = str_of(tunnel, "uuid");
        let name = str_of(tunnel, "name");
        let active = bool_of(tunnel, "active");
        let autoconnect = bool_of(tunnel, "autoconnect");
        let base = index as u64 * 16;
        let open = self.vpn_open.as_deref() == Some(uuid.as_str());

        let desc = format!(
            "{}{}",
            if active { "Connected" } else { "Off" },
            if autoconnect { " · auto-connect" } else { "" }
        );
        let uuid_toggle = uuid.clone();
        let name_toggle = name.clone();
        let uuid_open = uuid.clone();
        let mut row = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(div().font_weight(FontWeight::BOLD).child(name.clone()))
                        .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(desc)),
                )
                .child(
                    ghost_button(
                        ("wg-settings", base),
                        if open { "Settings ▴" } else { "Settings ▾" },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let uuid = uuid_open.clone();
                        this.vpn_toggle_detail(cx, &uuid);
                    })),
                )
                .child(switch(("wg-toggle", base), active).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        let uuid = uuid_toggle.clone();
                        let name = name_toggle.clone();
                        // Toggle to the opposite of the snapshot state.
                        let on = !this
                            .wireguard()
                            .into_iter()
                            .find(|t| str_of(t, "uuid") == uuid)
                            .map(|t| bool_of(&t, "active"))
                            .unwrap_or(false);
                        this.wg_set(cx, &uuid, on, &name);
                    },
                ))),
        );
        if open {
            row = row.child(self.vpn_detail_view(&uuid, true, cx));
        }
        row.into_any()
    }

    fn vpn_row(&self, index: usize, profile: &Value, cx: &mut Context<Self>) -> gpui::AnyElement {
        let uuid = str_of(profile, "uuid");
        let name = str_of(profile, "name");
        let active = bool_of(profile, "active");
        let connecting = bool_of(profile, "connecting");
        let service = str_of(profile, "service");
        let base = index as u64 * 16;
        let open = self.vpn_open.as_deref() == Some(uuid.as_str());

        let desc = if connecting {
            format!("{service} · Connecting…")
        } else if active {
            let ip4 = str_of(profile, "ip4");
            if ip4.is_empty() {
                format!("{service} · Connected")
            } else {
                format!("{service} · {ip4}")
            }
        } else {
            format!("{service} · Off")
        };
        let uuid_toggle = uuid.clone();
        let name_toggle = name.clone();
        let uuid_open = uuid.clone();
        let mut row = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(div().font_weight(FontWeight::BOLD).child(name.clone()))
                        .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(desc)),
                )
                .child(
                    ghost_button(
                        ("vpn-settings", base),
                        if open { "Settings ▴" } else { "Settings ▾" },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let uuid = uuid_open.clone();
                        this.vpn_toggle_detail(cx, &uuid);
                    })),
                )
                .child(switch(("vpn-toggle", base), active).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        let uuid = uuid_toggle.clone();
                        let name = name_toggle.clone();
                        let on = !this
                            .vpn_profiles()
                            .into_iter()
                            .find(|p| str_of(p, "uuid") == uuid)
                            .map(|p| bool_of(&p, "active"))
                            .unwrap_or(false);
                        this.vpn_set(cx, &uuid, on, &name);
                    },
                ))),
        );
        if open {
            row = row.child(self.vpn_detail_view(&uuid, false, cx));
        }
        row.into_any()
    }

    fn vpn_detail_view(&self, uuid: &str, is_wg: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE));
        let Some(detail) = self.vpn_detail.clone() else {
            return col
                .child(
                    div()
                        .text_color(rgba(FAINT))
                        .child(t("Load the settings to see details.")),
                )
                .into_any();
        };
        let autoconnect = bool_of(&detail, "autoconnect");
        let uuid_owned = uuid.to_string();
        col = col.child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(div().child(t("Auto-connect")))
                .child(switch("vpn-detail-auto", autoconnect).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        let uuid = uuid_owned.clone();
                        let next = !this
                            .vpn_detail
                            .as_ref()
                            .map(|d| bool_of(d, "autoconnect"))
                            .unwrap_or(false);
                        this.vpn_set_autoconnect(cx, &uuid, next);
                    },
                )))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("Connect on its own whenever the network is up.")),
                ),
        );

        if !is_wg {
            let data = detail.get("data").cloned().unwrap_or(json!({}));
            let service = str_of(&detail, "service");
            if !service.is_empty() {
                col = col.child(kv_line("PLUGIN", &service));
            }
            let server = {
                let remote = str_of(&data, "remote");
                if remote.is_empty() {
                    str_of(&data, "gateway")
                } else {
                    remote
                }
            };
            if !server.is_empty() {
                col = col.child(kv_line("SERVER", &server));
            }
            let user = {
                let username = str_of(&data, "username");
                if username.is_empty() {
                    str_of(&data, "user")
                } else {
                    username
                }
            };
            if !user.is_empty() {
                col = col.child(kv_line("USER", &user));
            }
            return col.into_any();
        }

        let iface = str_of(&detail, "interface");
        let listen = detail
            .get("listenPort")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let mut iface_line = iface.clone();
        if listen > 0 {
            iface_line = format!("{iface}  ·  port {listen}");
        }
        if !iface_line.is_empty() {
            col = col.child(kv_line("INTERFACE", &iface_line));
        }
        if bool_of(&detail, "active") {
            let rx = detail.get("rxBytes").and_then(|v| v.as_u64()).unwrap_or(0);
            let tx = detail.get("txBytes").and_then(|v| v.as_u64()).unwrap_or(0);
            col = col.child(kv_line(
                "TRAFFIC",
                &format!("{} received  ·  {} sent", fmt_bytes(rx), fmt_bytes(tx)),
            ));
        }

        // Peer edit form (first peer, as in QML).
        let uuid_save = uuid.to_string();
        col = col
            .child(field_row(t("NAME"), self.wg_name.clone(), 260.))
            .child(field_row(t("ENDPOINT"), self.wg_endpoint.clone(), 260.))
            .child(field_row(t("ALLOWED IPS"), self.wg_allowed.clone(), 360.))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(112.))
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("KEEPALIVE")),
                    )
                    .child(div().w(px(80.)).child(self.wg_keepalive.clone()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("seconds")),
                    )
                    .child(solid_button("wg-save", t("Save")).on_click(cx.listener(
                        move |this, _event, _window, cx| {
                            let uuid = uuid_save.clone();
                            this.wg_save(cx, &uuid);
                        },
                    ))),
            );
        let peer_count = detail
            .get("peers")
            .and_then(|peers| peers.as_array())
            .map(|peers| peers.len())
            .unwrap_or(0);
        if peer_count > 1 {
            col = col.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(format!(
                        "This tunnel has {peer_count} peers; the first is shown. Open the .conf to change the others."
                    )),
            );
        }

        // The tunnel's own address and DNS (tunnel IP editor).
        col = col.child(self.ip_editor_view(uuid, cx));

        // .conf export / replace.
        let uuid_export = uuid.to_string();
        let uuid_replace = uuid.to_string();
        let mut conf_row = div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(112.))
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(t("CONFIG")),
            )
            .child(
                ghost_button("wg-open-conf", t("Open .conf")).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        let uuid = uuid_export.clone();
                        this.wg_export(cx, &uuid);
                    },
                )),
            );
        if !self.wg_export_path.is_empty() {
            conf_row = conf_row.child(solid_button("wg-load-conf", t("Load changes")).on_click(
                cx.listener(move |this, _event, _window, cx| {
                    let uuid = uuid_replace.clone();
                    this.wg_replace(cx, &uuid);
                }),
            ));
        }
        col = col.child(conf_row);
        if !self.wg_export_path.is_empty() {
            col = col
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("Edit the file, save it, then Load changes. It holds the tunnel's private key, so it stays in a folder only you can read and is removed once loaded, or when you log out.")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child(self.wg_export_path.clone()),
                );
        }

        // Remove tunnel (armed two-click).
        let uuid_remove = uuid.to_string();
        col = col.child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(px(112.))
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("TUNNEL")),
                )
                .child(
                    ghost_button(
                        "wg-remove",
                        if self.wg_remove_armed {
                            "Confirm · Remove"
                        } else {
                            "Remove tunnel"
                        },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let uuid = uuid_remove.clone();
                        this.wg_delete(cx, &uuid);
                    })),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("Deletes it from this machine.")),
                ),
        );
        col.into_any()
    }

    fn dns_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let provider = self.dns_provider();
        let shown_provider = if self.dns_custom_open {
            "custom"
        } else {
            provider.as_str()
        };
        let mut seg = div().flex().gap_1().flex_wrap();
        for (index, (key, label)) in [
            ("dhcp", "DHCP"),
            ("cloudflare", "Cloudflare"),
            ("google", "Google"),
            ("custom", "Custom"),
        ]
        .iter()
        .enumerate()
        {
            let key_owned = key.to_string();
            seg = seg.child(
                chip(
                    ("dns-provider", index as u64),
                    label,
                    shown_provider == *key,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let key = key_owned.clone();
                    this.dns_pick(cx, &key);
                })),
            );
        }

        let custom_shown = self.dns_custom_open || provider == "custom";
        let custom_field = self.dns_custom.clone();
        let apply_uuid = "custom".to_string();
        let mut extra = div().flex().flex_col().gap_2();
        if custom_shown {
            extra =
                extra.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(div().child(t("Custom servers")))
                                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(
                                    "IPv4 or IPv6 addresses, separated by spaces or commas.",
                                )),
                        )
                        .child(div().w(px(280.)).child(custom_field))
                        .child(
                            solid_button("dns-apply-custom", t("Apply")).on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    let servers = split_servers(&field_text(&this.dns_custom, cx));
                                    if servers.is_empty() {
                                        this.set_notice(
                                            "Enter at least one DNS server.".to_string(),
                                            true,
                                        );
                                        cx.notify();
                                        return;
                                    }
                                    let _ = &apply_uuid;
                                    this.dns_apply(cx, "custom", servers);
                                },
                            )),
                        ),
                );
        }

        let servers = self.dns_servers();
        let in_use = if !self.ready {
            "Waiting for the shell daemon…".to_string()
        } else if self.busy {
            "Applying…".to_string()
        } else if !servers.is_empty() {
            servers.join("  ")
        } else {
            "The network's own servers (DHCP)".to_string()
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD_BG))
            .child(section_label("DNS"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().child(t("Provider")))
                            .child(
                                div().text_size(px(12.)).text_color(rgba(DIM)).child(
                                    "Where this machine looks up names. DHCP uses the servers the network hands out.",
                                ),
                            ),
                    )
                    .child(seg),
            )
            .child(extra)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().child(t("In use")))
                            .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(in_use)),
                    )
                    .child(ghost_button("dns-clear", t("Clear (use DHCP)")).on_click(
                        cx.listener(|this, _event, _window, cx| {
                            this.dns_custom_open = false;
                            this.dns_apply(cx, "dhcp", Vec::new());
                        }),
                    )),
            )
            .into_any()
    }
}

impl Render for ConnectionsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tab {
            Tab::Wifi => self.wifi_tab(cx),
            Tab::Ethernet => self.ethernet_tab(cx),
            Tab::Bluetooth => self.bluetooth_tab(cx),
            Tab::Hotspot => self.hotspot_tab(cx),
            Tab::Vpn => self.vpn_tab(cx),
            Tab::Dns => self.dns_tab(cx),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if this.hs_edit.is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.cancel_hotspot_edit(cx);
                }
            }))
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .child(t("Connections")),
                    )
                    .child(
                        div()
                            .text_color(rgba(DIM))
                            .child(t("Wi-Fi, wired, VPN tunnels and the DNS resolver.")),
                    ),
            )
            .child(self.tab_bar(cx))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        ghost_button("conn-refresh", t("Refresh")).on_click(
                            cx.listener(|this, _event, _window, cx| this.refresh_now(cx)),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(if self.notice_error {
                                rgba(ERR)
                            } else {
                                rgba(DIM)
                            })
                            .child(self.notice.clone()),
                    ),
            )
            .child(
                div()
                    .id("conn-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(if self.ready || self.load_error.is_empty() {
                div().into_any()
            } else {
                div()
                    .text_size(px(12.))
                    .text_color(rgba(ERR))
                    .child(format!(
                        "Shell daemon network state unavailable: {}",
                        self.load_error
                    ))
                    .into_any()
            })
    }
}

// ---------------------------------------------------------------------------
// Small shared widgets (palette from main.rs).
// ---------------------------------------------------------------------------

fn solid_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .font_weight(FontWeight::BOLD)
        .bg(rgba(ACCENT))
        .text_color(rgba(ON_ACCENT))
        .child(label.to_string())
}

fn ghost_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .text_color(rgba(DIM))
        .child(label.to_string())
}

/// Toggle switch: accent track + knob when on, dim track when off.
fn switch(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(44.))
        .h(px(24.))
        .rounded_full()
        .cursor_pointer()
        .flex()
        .items_center()
        .px(px(2.))
        .justify_start()
        .bg(if on { rgba(ACCENT) } else { rgba(FIELD_BORDER) })
        .when(on, |this| this.justify_end())
        .child(div().size(px(18.)).rounded_full().bg(rgba(0xffffffff)))
}

fn chip(id: impl Into<ElementId>, label: &str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(if selected {
            rgba(ACCENT)
        } else {
            rgba(FIELD_BORDER)
        })
        .bg(if selected {
            rgba(ACCENT)
        } else {
            rgba(CARD_BG)
        })
        .text_color(if selected { rgba(ON_ACCENT) } else { rgba(DIM) })
        .child(label.to_string())
}

fn section_label(text: &str) -> impl IntoElement {
    div()
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgba(FAINT))
        .pt_2()
        .child(text.to_string())
}

fn empty_card(title: &str, label: &str, desc: &str) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgba(CARD_BG))
        .child(section_label(title))
        .child(div().child(label.to_string()))
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(desc.to_string()),
        )
}

fn kv_line(label: &str, value: &str) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .w(px(112.))
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(label.to_string()),
        )
        .child(div().text_color(rgba(TEXT)).child(value.to_string()))
}

fn field_row(label: &str, field: Entity<TextField>, width: f32) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .w(px(112.))
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(label.to_string()),
        )
        .child(div().w(px(width)).child(field))
}

fn fmt_bytes(n: u64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < units.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

// ---------------------------------------------------------------------------
// Value helpers (defensive reads over the daemon frame).
// ---------------------------------------------------------------------------

/// The status line of `warp-cli status` output: the `Status update:`
/// line when present, else the first line (mirrors the QML VPN page).
fn parse_warp_status(output: &str) -> String {
    let mut first = "";
    for line in output.lines() {
        if first.is_empty() {
            first = line;
        }
        if let Some(rest) = line.strip_prefix("Status update:") {
            return rest.trim().to_string();
        }
    }
    first.trim().to_string()
}

fn warp_is_on(status: &str) -> bool {
    status.starts_with("Connected") || status.starts_with("Connecting")
}

/// Live `warp-cli status`, or "" when warp-cli is not installed.
fn warp_status_now() -> String {
    match std::process::Command::new("warp-cli")
        .args(["status"])
        .output()
    {
        Ok(out) if out.status.success() => parse_warp_status(&String::from_utf8_lossy(&out.stdout)),
        _ => String::new(),
    }
}

/// Runs `warp-cli connect|disconnect`; failure names the last output line.
fn warp_set_now(on: bool) -> Result<(), String> {
    let out = std::process::Command::new("warp-cli")
        .arg(if on { "connect" } else { "disconnect" })
        .output()
        .map_err(|err| err.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&out.stderr).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stdout));
    let last = text.trim().rsplit('\n').next().unwrap_or_default().trim();
    Err(if last.is_empty() {
        "The VPN change failed.".to_string()
    } else {
        last.to_string()
    })
}

fn str_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn bool_of(value: &Value, key: &str) -> bool {
    value.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn array_of(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter(|v| v.is_object()).cloned().collect())
        .unwrap_or_default()
}

fn str_list(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Splits a free-form server/IP list on spaces and commas (QML `servers()`).
fn split_servers(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn ap_ssid(ap: &Value) -> String {
    let ssid = str_of(ap, "ssid");
    if ssid.is_empty() {
        str_of(ap, "name")
    } else {
        ssid
    }
}

fn ap_saved(ap: &Value) -> bool {
    bool_of(ap, "saved")
}

fn ap_active(ap: &Value) -> bool {
    bool_of(ap, "active") || bool_of(ap, "connected")
}

fn ap_secured(ap: &Value) -> bool {
    let security = str_of(ap, "security");
    !security.is_empty() && security != "--" && security != "None"
}

/// Signal strength as a 0..100 percentage (the daemon sends 0..100; a
/// 0..1 ratio, if one ever appears, is scaled).
fn ap_strength(ap: &Value) -> f64 {
    let raw = ap
        .get("strength")
        .and_then(|v| v.as_f64())
        .unwrap_or_else(|| {
            ap.get("signalStrength")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        });
    if raw > 0.0 && raw <= 1.0 {
        raw * 100.0
    } else {
        raw
    }
}

// ---------------------------------------------------------------------------
// TextField plumbing (as in page_lists.rs).
// ---------------------------------------------------------------------------

fn run_capture(program: &str, args: &[&str]) -> (i32, String, String) {
    match std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

fn run_capture_vec(program: &str, args: &[String]) -> (i32, String, String) {
    match std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

fn make_field<V: 'static>(
    cx: &mut Context<V>,
    placeholder: &str,
    initial: &str,
) -> Entity<TextField> {
    let field = cx.new(|cx| TextField::new(cx, placeholder));
    if !initial.is_empty() {
        field.update(cx, |field, _cx| field.text = initial.to_string());
    }
    field
}

fn make_password_field<V: 'static>(
    cx: &mut Context<V>,
    placeholder: &str,
    initial: &str,
) -> Entity<TextField> {
    let field = cx.new(|cx| TextField::new_password(cx, placeholder));
    if !initial.is_empty() {
        field.update(cx, |field, _cx| field.text = initial.to_string());
    }
    field
}

fn field_text<V: 'static>(field: &Entity<TextField>, cx: &mut Context<V>) -> String {
    field.read(cx).text.clone()
}

fn set_field_text<V: 'static>(field: &Entity<TextField>, cx: &mut Context<V>, text: &str) {
    field.update(cx, |field, _cx| field.text = text.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_status_parses_status_update_line() {
        assert_eq!(
            parse_warp_status("Status update: Connected\nNetwork: warp\n"),
            "Connected"
        );
        assert_eq!(parse_warp_status("Disconnected\n"), "Disconnected");
        assert_eq!(parse_warp_status(""), "");
        assert!(warp_is_on("Connected"));
        assert!(warp_is_on("Connecting"));
        assert!(!warp_is_on("Disconnected"));
        assert!(!warp_is_on(""));
    }

    #[test]
    fn parse_profiles_groups_by_ssid_recent_first() {
        let out = "uuid-old\tyes\t100\tHomeNet\nuuid-new\tyes\t200\tHomeNet\nuuid-cafe\tno\t50\tCafe WiFi\n";
        let parsed = parse_profiles(out);
        assert_eq!(
            parsed.get("HomeNet").cloned(),
            Some(vec!["uuid-new".to_string(), "uuid-old".to_string()])
        );
        assert_eq!(
            parsed.get("Cafe WiFi").cloned(),
            Some(vec!["uuid-cafe".to_string()])
        );
        assert!(parse_profiles("").is_empty());
        assert!(parse_profiles("garbage line\n").is_empty());
    }

    #[test]
    fn parse_profiles_ssid_may_contain_tab() {
        let out = "uuid-1\tyes\t100\tMy\tNet\n";
        let parsed = parse_profiles(out);
        assert_eq!(
            parsed.get("My\tNet").cloned(),
            Some(vec!["uuid-1".to_string()])
        );
    }
}

#[cfg(test)]
mod hotspot_bt_tests {
    use super::*;

    #[test]
    fn hotspot_state_parses_refresh_output() {
        let state = parse_hotspot_state("on\nMyNet\nsecretpw\nwlan1\n");
        assert!(state.active);
        assert_eq!(state.name, "MyNet");
        assert_eq!(state.pw, "secretpw");
        assert_eq!(state.iface, "wlan1");
        let off = parse_hotspot_state("off\n\n\n");
        assert!(!off.active);
        assert_eq!(off.iface, "wlan0");
    }

    #[test]
    fn generate_pw_shape() {
        for seed in [1u64, 42, 0xDEADBEEF, 123456789] {
            let pw = generate_pw_from(seed);
            assert_eq!(pw.len(), 8, "seed {seed}");
            assert!(
                pw.chars().all(|c| !"0O1lI".contains(c)),
                "ambiguous char in {pw}"
            );
        }
        assert_ne!(generate_pw_from(1), generate_pw_from(2));
    }

    #[test]
    fn bt_poll_parses_and_sorts() {
        let out = "POWERED yes\nDISCOVERING no\nDEV AA:BB Mouse\nINFO AA:BB yes yes 90\nDEV CC:DD\nINFO CC:DD no no \nRFKILL blocked unblocked\n";
        let poll = parse_bt_poll(out);
        assert!(poll.has_adapter && poll.powered && !poll.discovering);
        assert!(poll.soft_blocked && !poll.hard_blocked);
        assert_eq!(poll.devices.len(), 2);
        // connected sorts first
        assert_eq!(poll.devices[0].address, "AA:BB");
        assert!(poll.devices[0].connected && poll.devices[0].paired);
        assert_eq!(poll.devices[0].battery, 90);
        assert_eq!(poll.devices[0].name, "Mouse");
        assert_eq!(bt_meta(&poll.devices[0]), "connected");
        assert_eq!(bt_meta(&poll.devices[1]), "");
        let none = parse_bt_poll("No default controller available\n");
        assert!(!none.has_adapter && none.devices.is_empty());
    }
}
