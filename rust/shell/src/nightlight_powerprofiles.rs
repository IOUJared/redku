//! Power-profile provider integration (powerprofiles.go): reads the
//! active profile and ordered list over the system bus, streams them on
//! the `powerprofiles` topic, and exposes the same over control calls.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use zbus::zvariant::OwnedValue;
use zbus::Connection;

use crate::daemon::Daemon;
use crate::nightlight::{
    config_dir, perf_flag, perf_flag_default, read_power_state, state_dir, write_json_file,
};
use crate::topics::StateTopic;

pub const PP_BUS_NAME: &str = "org.freedesktop.UPower.PowerProfiles";
pub const PP_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub const PP_IFACE: &str = "org.freedesktop.UPower.PowerProfiles";
pub const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
pub const PP_SAVER: &str = "power-saver";
pub const SEED_PROFILE: &str = "balanced";
pub const AUTO_SWITCH_WINDOW: Duration = Duration::from_secs(6);
pub const RESTORE_REASSERT_WINDOW: Duration = Duration::from_secs(12);

#[zbus::export::async_trait::async_trait]
pub trait PpOps: Send + Sync {
    async fn active_profile(&self) -> String;
    async fn profiles(&self) -> Option<Vec<String>>;
    async fn set_profile_prop(&self, name: &str) -> Result<(), String>;
}

pub struct ZbusPpOps {
    conn: Mutex<Option<Connection>>,
}

impl ZbusPpOps {
    pub fn new() -> ZbusPpOps {
        ZbusPpOps {
            conn: Mutex::new(None),
        }
    }

    async fn connection(&self) -> Result<Connection, String> {
        if let Some(c) = self.conn.lock().unwrap().clone() {
            return Ok(c);
        }
        let c = Connection::system().await.map_err(|e| e.to_string())?;
        *self.conn.lock().unwrap() = Some(c.clone());
        Ok(c)
    }

    pub async fn connect(&self) -> Result<Connection, String> {
        self.connection().await
    }
}

#[zbus::export::async_trait::async_trait]
impl PpOps for ZbusPpOps {
    async fn active_profile(&self) -> String {
        let Ok(conn) = self.connection().await else {
            return String::new();
        };
        match crate::network::get_property(
            &conn,
            PP_BUS_NAME,
            PP_PATH,
            &format!("{PP_IFACE}.ActiveProfile"),
        )
        .await
        {
            Ok(v) => crate::network::variant_string(&v).unwrap_or_default(),
            Err(_) => String::new(),
        }
    }
    async fn profiles(&self) -> Option<Vec<String>> {
        let conn = self.connection().await.ok()?;
        let v = crate::network::get_property(
            &conn,
            PP_BUS_NAME,
            PP_PATH,
            &format!("{PP_IFACE}.Profiles"),
        )
        .await
        .ok()?;
        profile_names_from_owned(&v)
    }
    async fn set_profile_prop(&self, name: &str) -> Result<(), String> {
        let conn = self.connection().await?;
        crate::network::set_property(
            &conn,
            PP_BUS_NAME,
            PP_PATH,
            PP_IFACE,
            "ActiveProfile",
            &crate::network::ov_str(name),
        )
        .await
    }
}

pub fn profile_names_from_owned(v: &OwnedValue) -> Option<Vec<String>> {
    let rows = crate::network::variant_dict_list(v)?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(pv) = row.get("Profile") {
            if let Some(name) = crate::network::variant_string(pv) {
                if !name.is_empty() {
                    out.push(name);
                }
            }
        }
    }
    Some(out)
}

pub fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

pub fn since_stamp(ns: i64, now_ns: i64) -> Duration {
    if ns == 0 {
        return Duration::from_secs(1 << 40);
    }
    let diff = now_ns - ns;
    if diff <= 0 {
        Duration::ZERO
    } else {
        Duration::from_nanos(diff as u64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileAction {
    None,
    Persist,
    Reassert,
}

#[allow(clippy::too_many_arguments)]
pub fn decide_profile_change(
    active: &str,
    saved: &str,
    restore_done: bool,
    on_battery: bool,
    saver_feature: bool,
    game_mode: bool,
    since_ac_flip: Duration,
    since_restore: Duration,
) -> ProfileAction {
    if active.is_empty() || !restore_done {
        return ProfileAction::None;
    }
    if game_mode {
        return ProfileAction::None;
    }
    if active == PP_SAVER && on_battery && saver_feature {
        return ProfileAction::None;
    }
    if since_ac_flip < AUTO_SWITCH_WINDOW {
        return ProfileAction::None;
    }
    if !saved.is_empty() && active != saved && since_restore < RESTORE_REASSERT_WINDOW {
        return ProfileAction::Reassert;
    }
    ProfileAction::Persist
}

pub fn should_seed_balanced(saved: &str, active: &str, gaming: bool) -> bool {
    saved.is_empty() && active == "performance" && !gaming
}

pub fn should_apply_profile(cfg: &[u8], active: &str) -> bool {
    if active.is_empty() {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(cfg) else {
        return false;
    };
    v.get("profiles")
        .and_then(Value::as_object)
        .map(|m| m.contains_key(active))
        .unwrap_or(false)
}

pub fn apply_delay_for_path(path: &Path) -> Duration {
    const DEF: Duration = Duration::from_millis(400);
    let Ok(b) = std::fs::read(path) else {
        return DEF;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&b) else {
        return DEF;
    };
    match v.get("applyDelayMs").and_then(Value::as_i64) {
        Some(ms) if ms > 0 => Duration::from_millis(ms as u64),
        _ => DEF,
    }
}

pub fn persisted_profile_path() -> PathBuf {
    let dir = config_dir();
    if dir.as_os_str().is_empty() {
        return PathBuf::new();
    }
    dir.join("power-profile.json")
}

pub fn power_config_path() -> PathBuf {
    config_dir().join("power.json")
}

pub fn game_mode_profile_path() -> PathBuf {
    if let Some(f) = std::env::var_os("REDKU_GAMEMODE_PROFILE_FILE") {
        if !f.is_empty() {
            return PathBuf::from(f);
        }
    }
    let dir = std::env::var_os("REDKU_STATE_PATH")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state_dir().join("redku"));
    dir.join("game-mode.profile")
}

pub fn game_mode_active_at(path: &Path) -> bool {
    path.exists()
}

pub fn read_persisted_profile_at(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let Ok(b) = std::fs::read(path) else {
        return String::new();
    };
    let Ok(v) = serde_json::from_slice::<Value>(&b) else {
        return String::new();
    };
    v.get("profile")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub type ApplyCmd = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub fn default_apply_cmd() -> ApplyCmd {
    Arc::new(|profile: &str| {
        std::process::Command::new("redku-power")
            .args(["apply-profile", profile])
            .status()
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

pub struct PowerProfilesState {
    ops: Arc<dyn PpOps>,
    topic: Option<Arc<StateTopic>>,
    persisted_path: PathBuf,
    power_cfg_path: PathBuf,
    game_mode_path: PathBuf,
    apply_cmd: ApplyCmd,
    handle: Option<tokio::runtime::Handle>,
    saved: Mutex<String>,
    last_active: Mutex<String>,
    restore_done: AtomicBool,
    restore_ns: AtomicI64,
    ac_flip_ns: AtomicI64,
    apply_gen: AtomicU64,
    apply_lock: Mutex<()>,
    last_apply_err: Mutex<String>,
}

impl PowerProfilesState {
    pub fn new(
        ops: Arc<dyn PpOps>,
        topic: Option<Arc<StateTopic>>,
        persisted_path: PathBuf,
        power_cfg_path: PathBuf,
        game_mode_path: PathBuf,
    ) -> PowerProfilesState {
        PowerProfilesState {
            ops,
            topic,
            persisted_path,
            power_cfg_path,
            game_mode_path,
            apply_cmd: default_apply_cmd(),
            handle: tokio::runtime::Handle::try_current().ok(),
            saved: Mutex::new(String::new()),
            last_active: Mutex::new(String::new()),
            restore_done: AtomicBool::new(false),
            restore_ns: AtomicI64::new(0),
            ac_flip_ns: AtomicI64::new(0),
            apply_gen: AtomicU64::new(0),
            apply_lock: Mutex::new(()),
            last_apply_err: Mutex::new(String::new()),
        }
    }

    #[allow(dead_code)]
    pub fn with_apply_cmd(mut self, cmd: ApplyCmd) -> Self {
        self.apply_cmd = cmd;
        self
    }

    pub fn game_mode_active(&self) -> bool {
        game_mode_active_at(&self.game_mode_path)
    }

    pub async fn active_profile(&self) -> String {
        let a = self.ops.active_profile().await;
        if !a.is_empty() {
            *self.last_active.lock().unwrap() = a.clone();
        }
        a
    }

    pub fn last_active_profile(&self) -> String {
        self.last_active.lock().unwrap().clone()
    }

    pub async fn profiles(&self) -> Option<Vec<String>> {
        self.ops.profiles().await
    }

    pub async fn state_value(&self) -> Value {
        let active = self.active_profile().await;
        let profiles = self.profiles().await;
        json!({
            "active_profile": active,
            "profiles": profiles,
        })
    }

    pub async fn publish(&self) {
        let Some(topic) = &self.topic else { return };
        let frame = self.state_value().await;
        topic.publish_json(&frame);
    }

    pub async fn set_profile(&self, name: &str) -> Result<(), String> {
        if name.is_empty() {
            return Err("empty profile".to_string());
        }
        let known = self
            .profiles()
            .await
            .unwrap_or_default()
            .iter()
            .any(|n| n == name);
        if !known {
            return Err(format!("unknown profile: {name}"));
        }
        self.ops.set_profile_prop(name).await
    }

    pub async fn set_user_profile(&self, name: &str) -> Result<(), String> {
        self.set_profile(name).await?;
        if !self.game_mode_active() {
            *self.saved.lock().unwrap() = name.to_string();
            self.persist_profile(name);
        }
        Ok(())
    }

    pub fn persist_profile(&self, name: &str) {
        if name.is_empty() || self.persisted_path.as_os_str().is_empty() {
            return;
        }
        let _ = write_json_file(&self.persisted_path, &json!({"profile": name}));
    }

    pub fn read_persisted(&self) -> String {
        read_persisted_profile_at(&self.persisted_path)
    }

    pub fn note_ac_flip(&self) {
        self.ac_flip_ns.store(now_ns(), Ordering::SeqCst);
    }

    pub fn since_ac_flip(&self) -> Duration {
        since_stamp(self.ac_flip_ns.load(Ordering::SeqCst), now_ns())
    }
    pub fn since_restore(&self) -> Duration {
        since_stamp(self.restore_ns.load(Ordering::SeqCst), now_ns())
    }

    pub async fn maybe_handle_profile_change(&self) {
        let active = self.active_profile().await;
        let saved = self.saved.lock().unwrap().clone();
        let st = read_power_state();
        let on_battery = st.present && st.discharging;
        match decide_profile_change(
            &active,
            &saved,
            self.restore_done.load(Ordering::SeqCst),
            on_battery,
            perf_flag("autoPowerSaverOnBattery"),
            self.game_mode_active(),
            self.since_ac_flip(),
            self.since_restore(),
        ) {
            ProfileAction::Persist => {
                self.persist_profile(&active);
                *self.saved.lock().unwrap() = active;
            }
            ProfileAction::Reassert => {
                if let Err(e) = self.set_profile(&saved).await {
                    eprintln!("redku-shell: re-assert power profile {saved:?} over ppd default {active:?}: {e}");
                }
            }
            ProfileAction::None => {}
        }
    }

    pub fn schedule_apply_arc(self: &Arc<Self>) {
        let gen = self.apply_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let delay = apply_delay_for_path(&self.power_cfg_path);
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            if this.apply_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            let handle = this.handle.clone();
            let ops = Arc::clone(&this.ops);
            let active =
                crate::network::block_on_with(
                    &handle,
                    async move { Ok(ops.active_profile().await) },
                )
                .unwrap_or_default();
            this.apply_active_profile(&active);
        });
    }

    pub fn apply_active_profile(&self, active: &str) {
        let cfg = std::fs::read(&self.power_cfg_path).unwrap_or_default();
        if !should_apply_profile(&cfg, active) {
            return;
        }
        let _guard = self.apply_lock.lock().unwrap();
        match (self.apply_cmd)(active) {
            Ok(()) => {
                *self.last_apply_err.lock().unwrap() = String::new();
            }
            Err(e) => {
                let mut last = self.last_apply_err.lock().unwrap();
                if *last != active {
                    eprintln!("redku-shell: apply-profile {active:?} failed: {e}");
                    *last = active.to_string();
                }
            }
        }
    }

    /// Startup restore/seed like Go startPowerProfiles' tail.
    pub async fn startup(&self) {
        let saved = self.read_persisted();
        *self.saved.lock().unwrap() = saved.clone();
        let active = self.active_profile().await;
        if !saved.is_empty() && saved != active {
            if let Err(e) = self.set_profile(&saved).await {
                eprintln!("redku-shell: restore power profile {saved:?}: {e}");
            }
        }
        let active2 = self.active_profile().await;
        if should_seed_balanced(&saved, &active2, self.game_mode_active()) {
            match self.set_profile(SEED_PROFILE).await {
                Ok(()) => {
                    *self.saved.lock().unwrap() = SEED_PROFILE.to_string();
                    self.persist_profile(SEED_PROFILE);
                }
                Err(e) => eprintln!("redku-shell: seed power profile {SEED_PROFILE:?}: {e}"),
            }
        }
        self.restore_ns.store(now_ns(), Ordering::SeqCst);
        self.restore_done.store(true, Ordering::SeqCst);
        self.publish().await;
    }

    /// Go `powerProfilesCLI` against this state (sync reply string).
    pub fn cli(self: &Arc<Self>, args: &[&str]) -> String {
        let handle = self.handle.clone();
        match args {
            ["state"] => {
                let this = Arc::clone(self);
                match crate::network::block_on_with(
                    &handle,
                    async move { Ok(this.state_value().await) },
                ) {
                    Ok(v) => v.to_string(),
                    Err(e) => format!("err powerprofiles: {e}"),
                }
            }
            ["set", profile] => {
                let profile = profile.to_string();
                let this = Arc::clone(self);
                match crate::network::block_on_with(&handle, async move {
                    this.set_user_profile(&profile).await
                }) {
                    Ok(()) => "ok".to_string(),
                    Err(e) => format!("err powerprofiles: {e}"),
                }
            }
            _ => "err powerprofiles: expected state or set <profile>".to_string(),
        }
    }
}

static PP_STATE: OnceLock<Arc<PowerProfilesState>> = OnceLock::new();

pub fn pp_state() -> Option<Arc<PowerProfilesState>> {
    PP_STATE.get().cloned()
}

/// Whether Power Saver should shape the desktop (Go `saverActive`).
#[allow(dead_code)]
pub fn saver_active() -> bool {
    let Some(p) = pp_state() else { return false };
    if !perf_flag_default("powerProfileEffects", true) {
        return false;
    }
    p.last_active_profile() == PP_SAVER
}

pub fn register_powerprofiles(daemon: &Daemon) {
    let topic = daemon.register_topic("powerprofiles");
    let ops: Arc<dyn PpOps> = Arc::new(ZbusPpOps::new());
    let state = Arc::new(PowerProfilesState::new(
        ops,
        Some(topic),
        persisted_profile_path(),
        power_config_path(),
        game_mode_profile_path(),
    ));
    let _ = PP_STATE.set(Arc::clone(&state));
    let handle = tokio::runtime::Handle::try_current().ok();

    {
        let s = Arc::clone(&state);
        let h = handle.clone();
        daemon.register_call("powerprofiles.setProfile", move |args: Value| {
            let profile = args
                .get("profile")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let ss = Arc::clone(&s);
            crate::network::block_on_with(&h, async move { ss.set_user_profile(&profile).await })?;
            Ok(Value::Null)
        });
    }
    {
        let s = Arc::clone(&state);
        let h = handle.clone();
        daemon.register_call("powerprofiles.state", move |_args: Value| {
            let ss = Arc::clone(&s);
            crate::network::block_on_with(&h, async move { Ok(ss.state_value().await) })
        });
    }

    if let Some(handle) = handle {
        let s = Arc::clone(&state);
        handle.spawn(async move {
            let zops = ZbusPpOps::new();
            match zops.connect().await {
                Ok(_conn) => {}
                Err(e) => {
                    eprintln!("redku-shell: power profiles disabled: {e}");
                    return;
                }
            }
            s.startup().await;
            watch_pp_signals(s).await;
        });
    }
}

async fn watch_pp_signals(state: Arc<PowerProfilesState>) {
    let ops = ZbusPpOps::new();
    let Ok(conn) = ops.connect().await else {
        return;
    };
    loop {
        let rule = match zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .path(PP_PATH)
            .and_then(|b| b.interface(PROPS_IFACE))
            .and_then(|b| b.member("PropertiesChanged"))
        {
            Ok(b) => b.build(),
            Err(_) => return,
        };
        let Ok(stream) = zbus::MessageStream::for_match_rule(rule, &conn, Some(8)).await else {
            // Fall back to a slow poll so the topic never wedges stale.
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                state.publish().await;
                state.schedule_apply_arc();
                state.maybe_handle_profile_change().await;
            }
        };
        let mut stream: crate::network::BoxedMessageStream = Box::pin(stream);
        loop {
            let Some(msg) = crate::network::stream_next(&mut stream).await else {
                break;
            };
            let header = msg.header();
            if header.path().map(|p| p.as_str()) != Some(PP_PATH)
                || header.member().map(|m| m.as_str()) != Some("PropertiesChanged")
            {
                continue;
            }
            state.publish().await;
            state.schedule_apply_arc();
            state.maybe_handle_profile_change().await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Offline fallback (client.rs): same signature as the stub requires.
/// Talks to PPD directly when the daemon socket is unreachable.
pub fn direct_powerprofiles_cli(args: &[&str]) -> Result<(), String> {
    let ops = Arc::new(ZbusPpOps::new()) as Arc<dyn PpOps>;
    let state = Arc::new(PowerProfilesState::new(
        ops,
        None,
        persisted_profile_path(),
        power_config_path(),
        game_mode_profile_path(),
    ));
    // Probe connectivity first so the refusal names the absence like Go.
    let probe_ops = Arc::new(ZbusPpOps::new());
    let handle = state.handle.clone();
    crate::network::block_on_with(
        &handle,
        async move { probe_ops.connect().await.map(|_| ()) },
    )
    .map_err(|e| format!("power profiles unavailable: {e}"))?;
    let reply = state.cli(args);
    if let Some(rest) = reply.strip_prefix("err ") {
        return Err(rest.to_string());
    }
    if !reply.is_empty() && reply != "ok" {
        println!("{reply}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakePp {
        active: Mutex<String>,
        profiles: Vec<String>,
        sets: Mutex<Vec<String>>,
    }

    #[zbus::export::async_trait::async_trait]
    impl PpOps for FakePp {
        async fn active_profile(&self) -> String {
            self.active.lock().unwrap().clone()
        }
        async fn profiles(&self) -> Option<Vec<String>> {
            Some(self.profiles.clone())
        }
        async fn set_profile_prop(&self, name: &str) -> Result<(), String> {
            *self.active.lock().unwrap() = name.to_string();
            self.sets.lock().unwrap().push(name.to_string());
            Ok(())
        }
    }

    fn tempdir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-pp-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_state(active: &str) -> (Arc<PowerProfilesState>, Arc<FakePp>, PathBuf) {
        let dir = tempdir("pp");
        let fake = Arc::new(FakePp {
            active: Mutex::new(active.to_string()),
            profiles: vec![
                "power-saver".into(),
                "balanced".into(),
                "performance".into(),
            ],
            sets: Mutex::new(Vec::new()),
        });
        let state = Arc::new(
            PowerProfilesState::new(
                fake.clone() as Arc<dyn PpOps>,
                None,
                dir.join("power-profile.json"),
                dir.join("power.json"),
                dir.join("game-mode.profile"),
            )
            .with_apply_cmd(Arc::new(|_| Ok(()))),
        );
        (state, fake, dir)
    }

    #[test]
    fn profile_names_extraction() {
        // Build via OwnedValue from a dict list like the bus sends.
        let mut row1 = std::collections::HashMap::new();
        row1.insert("Profile".to_string(), crate::network::ov_str("power-saver"));
        row1.insert("Driver".to_string(), crate::network::ov_str("amd_pstate"));
        let mut row2 = std::collections::HashMap::new();
        row2.insert("Profile".to_string(), crate::network::ov_str("balanced"));
        let mut row3 = std::collections::HashMap::new();
        row3.insert("Driver".to_string(), crate::network::ov_str("only"));
        let mut row4 = std::collections::HashMap::new();
        row4.insert("Profile".to_string(), crate::network::ov_str("performance"));
        let v =
            OwnedValue::try_from(zbus::zvariant::Value::new(vec![row1, row2, row3, row4])).unwrap();
        assert_eq!(
            profile_names_from_owned(&v).unwrap(),
            vec!["power-saver", "balanced", "performance"]
        );
        assert_eq!(profile_names_from_owned(&crate::network::ov_str("x")), None);
    }

    #[test]
    fn should_apply_profile_cases() {
        assert!(!should_apply_profile(b"{\"chargeLimit\":80}", "balanced"));
        assert!(!should_apply_profile(
            b"{\"profiles\":{\"performance\":{}}}",
            "balanced"
        ));
        assert!(!should_apply_profile(
            b"{\"profiles\":{\"balanced\":{}}}",
            ""
        ));
        assert!(!should_apply_profile(b"not json", "balanced"));
        assert!(should_apply_profile(
            b"{\"profiles\":{\"balanced\":{\"governor\":\"powersave\"}}}",
            "balanced"
        ));
    }

    #[test]
    fn apply_delay_default_and_value() {
        let dir = tempdir("delay");
        let path = dir.join("power.json");
        assert_eq!(apply_delay_for_path(&path), Duration::from_millis(400));
        std::fs::write(&path, "{\"applyDelayMs\":1000}").unwrap();
        assert_eq!(apply_delay_for_path(&path), Duration::from_secs(1));
        std::fs::write(&path, "{\"applyDelayMs\":0}").unwrap();
        assert_eq!(apply_delay_for_path(&path), Duration::from_millis(400));
    }

    #[test]
    fn apply_active_profile_no_config_never_execs() {
        let (state, _fake, dir) = fake_state("balanced");
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let counter = Arc::clone(&calls);
        let state2 = PowerProfilesState::new(
            Arc::new(FakePp {
                active: Mutex::new("balanced".into()),
                profiles: vec!["balanced".into()],
                sets: Mutex::new(Vec::new()),
            }),
            None,
            dir.join("power-profile.json"),
            dir.join("power.json"),
            dir.join("game-mode.profile"),
        )
        .with_apply_cmd(Arc::new(move |p: &str| {
            counter.lock().unwrap().push(p.to_string());
            Ok(())
        }));
        std::fs::write(dir.join("power.json"), "{\"chargeLimit\":80}").unwrap();
        state2.apply_active_profile("balanced");
        assert!(
            calls.lock().unwrap().is_empty(),
            "must stay hands-off with no profiles block"
        );
        std::fs::write(
            dir.join("power.json"),
            "{\"profiles\":{\"balanced\":{\"governor\":\"powersave\"}}}",
        )
        .unwrap();
        state2.apply_active_profile("balanced");
        assert_eq!(calls.lock().unwrap().clone(), vec!["balanced".to_string()]);
        let _ = state;
    }

    #[test]
    fn decide_profile_change_cases() {
        const LONG: Duration = Duration::from_secs(3600);
        const NEAR: Duration = Duration::from_secs(2);
        type Row = (
            &'static str,
            &'static str,
            &'static str,
            bool,
            bool,
            bool,
            bool,
            Duration,
            Duration,
            ProfileAction,
        );
        let rows: &[Row] = &[
            (
                "empty",
                "",
                "balanced",
                true,
                false,
                false,
                false,
                LONG,
                LONG,
                ProfileAction::None,
            ),
            (
                "boot noise",
                "performance",
                "balanced",
                false,
                false,
                false,
                false,
                LONG,
                LONG,
                ProfileAction::None,
            ),
            (
                "game mode",
                "performance",
                "balanced",
                true,
                false,
                false,
                true,
                LONG,
                LONG,
                ProfileAction::None,
            ),
            (
                "game in window",
                "performance",
                "balanced",
                true,
                false,
                false,
                true,
                LONG,
                NEAR,
                ProfileAction::None,
            ),
            (
                "battery saver",
                "power-saver",
                "balanced",
                true,
                true,
                true,
                false,
                LONG,
                LONG,
                ProfileAction::None,
            ),
            (
                "ac flip",
                "performance",
                "balanced",
                true,
                false,
                false,
                false,
                NEAR,
                LONG,
                ProfileAction::None,
            ),
            (
                "reassert",
                "performance",
                "balanced",
                true,
                false,
                false,
                false,
                LONG,
                NEAR,
                ProfileAction::Reassert,
            ),
            (
                "no saved",
                "performance",
                "",
                true,
                false,
                false,
                false,
                LONG,
                NEAR,
                ProfileAction::Persist,
            ),
            (
                "equal saved",
                "balanced",
                "balanced",
                true,
                false,
                false,
                false,
                LONG,
                NEAR,
                ProfileAction::Persist,
            ),
            (
                "saver on ac",
                "power-saver",
                "balanced",
                true,
                false,
                true,
                false,
                LONG,
                LONG,
                ProfileAction::Persist,
            ),
            (
                "late pick",
                "performance",
                "balanced",
                true,
                false,
                false,
                false,
                LONG,
                LONG,
                ProfileAction::Persist,
            ),
            (
                "settled",
                "balanced",
                "balanced",
                true,
                false,
                false,
                false,
                LONG,
                LONG,
                ProfileAction::Persist,
            ),
        ];
        for r in rows {
            let got = decide_profile_change(r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8);
            assert_eq!(got, r.9, "{}", r.0);
        }
    }

    #[test]
    fn seed_balanced_cases() {
        assert!(should_seed_balanced("", "performance", false));
        assert!(!should_seed_balanced("performance", "performance", false));
        assert!(!should_seed_balanced("balanced", "performance", false));
        assert!(!should_seed_balanced("", "power-saver", false));
        assert!(!should_seed_balanced("", "balanced", false));
        assert!(!should_seed_balanced("", "performance", true));
    }

    #[test]
    fn cli_set_under_game_mode_does_not_persist() {
        let (state, fake, dir) = fake_state("balanced");
        // Game mode owns the profile: a set applies but is not banked.
        std::fs::write(dir.join("game-mode.profile"), "balanced\n").unwrap();
        let reply = state.cli(&["set", "performance"]);
        assert_eq!(reply, "ok");
        assert_eq!(
            fake.sets.lock().unwrap().clone(),
            vec!["performance".to_string()]
        );
        assert_eq!(
            state.read_persisted(),
            "",
            "game-mode pick must not persist"
        );
    }

    #[test]
    fn cli_state_and_set_against_fake() {
        let (state, fake, _dir) = fake_state("balanced");
        let reply = state.cli(&["state"]);
        let v: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(v["active_profile"], "balanced");
        assert_eq!(v["profiles"].as_array().unwrap().len(), 3);
        // game mode marker absent here: set banks + persists
        let reply = state.cli(&["set", "balanced"]);
        assert_eq!(reply, "ok");
        assert_eq!(
            fake.sets.lock().unwrap().clone(),
            vec!["balanced".to_string()]
        );
        assert_eq!(state.read_persisted(), "balanced");
        assert_eq!(
            state.cli(&["bogus"]),
            "err powerprofiles: expected state or set <profile>"
        );
        assert_eq!(
            state.cli(&["set", "nope"]),
            "err powerprofiles: unknown profile: nope"
        );
    }
}
