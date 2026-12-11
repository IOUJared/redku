//! The GNOME keyring "system prompter": owns
//! `org.gnome.keyring.SystemPrompter` on the session bus and implements
//! `org.gnome.keyring.internal.Prompter`, the interface gnome-keyring-daemon
//! drives when it needs the keyring password. The prompt renders as a pill
//! island in QML; the typed secret returns over the daemon control socket
//! and goes back out sealed by the gcr secret exchange, so the wire
//! protocol matches gcr's exactly. Port of `prompter.go`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use zbus::message::Header;
use zbus::names::UniqueName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection, DBusError};

use super::secretexchange::SecretExchange;

pub const PROMPTER_NAME: &str = "org.gnome.keyring.SystemPrompter";
pub const PROMPTER_PATH: &str = "/org/gnome/keyring/Prompter";
pub const CALLBACK_IFACE: &str = "org.gnome.keyring.internal.Prompter.Callback";

pub const REPLY_YES: &str = "yes";
pub const REPLY_NO: &str = "no";

/// Errors ride out as `org.gnome.keyring.Prompter.Failed` with the message
/// as the string body, mirroring Go's `dbus.NewError(errPromptFailed, ...)`.
#[derive(Debug, Clone, DBusError)]
#[zbus(prefix = "org.gnome.keyring.Prompter", impl_display = true)]
pub enum PrompterError {
    Failed(String),
}

type PrompterResult<T> = Result<T, PrompterError>;

fn failed(message: impl Into<String>) -> PrompterError {
    PrompterError::Failed(message.into())
}

/// One client's prompt across its life. The secret exchange is set up once
/// (in BeginPrompting) and reused for every PerformPrompt on the same
/// callback; gnome-keyring only sends the properties that changed, so props
/// accumulates them.
pub struct PromptSession {
    callback: String,
    sender: String,
    exchange: Mutex<SecretExchange>,
    props: Mutex<HashMap<String, OwnedValue>>,
    id: Mutex<i32>,
}

impl PromptSession {
    fn new(callback: String, sender: String) -> PromptSession {
        PromptSession {
            callback,
            sender,
            exchange: Mutex::new(SecretExchange::new()),
            props: Mutex::new(HashMap::new()),
            id: Mutex::new(0),
        }
    }
}

pub type ShowHook = Arc<dyn Fn(i32, &str, &HashMap<String, OwnedValue>) + Send + Sync>;
pub type ReadyHook = Arc<dyn Fn(&str, &HashMap<String, Value<'static>>, &str) + Send + Sync>;

pub struct PrompterInner {
    conn: OnceLock<Connection>,
    prompts: Mutex<HashMap<String, Arc<PromptSession>>>,
    active: Mutex<Option<Arc<PromptSession>>>,
    next_id: Mutex<i32>,
    on_show: Mutex<Option<ShowHook>>,
    on_hide: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    mon: Mutex<Option<Arc<dyn Fn() -> String + Send + Sync>>>,
    ready_hook: Mutex<Option<ReadyHook>>,
}

impl PrompterInner {
    pub fn new(conn: Option<Connection>) -> PrompterInner {
        let lock = OnceLock::new();
        if let Some(conn) = conn {
            let _ = lock.set(conn);
        }
        PrompterInner {
            conn: lock,
            prompts: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            next_id: Mutex::new(0),
            on_show: Mutex::new(None),
            on_hide: Mutex::new(None),
            mon: Mutex::new(None),
            ready_hook: Mutex::new(None),
        }
    }

    /// Test seam: replace the island-show delivery (default: `qs ipc`).
    #[cfg(test)]
    pub fn set_on_show(&self, hook: ShowHook) {
        *self.on_show.lock().expect("on_show lock") = Some(hook);
    }

    /// Test seam: intercept outgoing PromptReady deliveries.
    #[cfg(test)]
    pub fn set_ready_hook(&self, hook: ReadyHook) {
        *self.ready_hook.lock().expect("ready hook lock") = Some(hook);
    }

    /// Focused-output provider for the island payload. The lifecycle chunk
    /// wires the wm watcher's warm cache here; cold reads "" like Go.
    // Seam behind dbus_services::set_prompter_mon; no caller yet.
    #[allow(dead_code)]
    pub fn set_mon(&self, mon: Arc<dyn Fn() -> String + Send + Sync>) {
        *self.mon.lock().expect("mon lock") = Some(mon);
    }

    fn begin_prompting(self: &Arc<Self>, callback: &str, sender: &str) -> PrompterResult<String> {
        let sess = Arc::new(PromptSession::new(callback.to_string(), sender.to_string()));
        let begin = sess
            .exchange
            .lock()
            .expect("exchange lock")
            .begin()
            .map_err(failed)?;
        self.prompts
            .lock()
            .expect("prompts lock")
            .insert(callback.to_string(), Arc::clone(&sess));
        // PromptReady must fire only AFTER BeginPrompting's reply reaches
        // the client (the reply completes the client's open on the first
        // ready), hence the brief defer; the bus preserves message order
        // once the reply is out.
        let inner = Arc::clone(self);
        let deferred = begin.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            inner.call_ready(&sess, "", &HashMap::new(), &deferred);
        });
        Ok(begin)
    }

    fn perform_prompt(
        &self,
        callback: &str,
        ptype: &str,
        properties: HashMap<String, OwnedValue>,
        exchange: &str,
    ) -> PrompterResult<()> {
        let sess = {
            let prompts = self.prompts.lock().expect("prompts lock");
            prompts.get(callback).cloned()
        };
        let Some(sess) = sess else {
            return Err(failed("unknown prompt"));
        };
        sess.exchange
            .lock()
            .expect("exchange lock")
            .receive(exchange)
            .map_err(failed)?;
        {
            let mut props = sess.props.lock().expect("props lock");
            for (key, value) in properties {
                props.insert(key, value);
            }
        }
        let (id, props) = {
            let mut next_id = self.next_id.lock().expect("next_id lock");
            *next_id += 1;
            let id = *next_id;
            *sess.id.lock().expect("session id lock") = id;
            *self.active.lock().expect("active lock") = Some(Arc::clone(&sess));
            let props = sess.props.lock().expect("props lock").clone();
            (id, props)
        };
        self.show(id, ptype, &props);
        Ok(())
    }

    fn stop_prompting(&self, callback: &str) {
        let sess = {
            let mut prompts = self.prompts.lock().expect("prompts lock");
            prompts.remove(callback)
        };
        if let Some(removed) = &sess {
            let mut active = self.active.lock().expect("active lock");
            if matches!(&*active, Some(current) if Arc::ptr_eq(current, removed)) {
                *active = None;
            }
        }
        // Best effort: hide the island, ack with PromptDone (the client has
        // often already dropped its callback).
        self.hide();
        if let Some(sess) = &sess {
            if let Some(conn) = self.conn.get() {
                let conn = conn.clone();
                let sender = sess.sender.clone();
                let callback = sess.callback.clone();
                let _ = tokio::runtime::Handle::try_current().map(|handle| {
                    handle.spawn(async move {
                        let call = conn
                            .call_method(
                                sender_is_bus_name(&sender),
                                callback.as_str(),
                                Some(CALLBACK_IFACE),
                                "PromptDone",
                                &(),
                            )
                            .await;
                        if let Err(err) = call {
                            eprintln!("redku-shell: keyring PromptDone: {err}");
                        }
                    });
                });
            } else if let Some(hook) = &*self.ready_hook.lock().expect("ready hook lock") {
                hook("done", &HashMap::new(), "");
            }
        }
    }

    /// Hands the island's answer back to gnome-keyring. `action` ==
    /// "continue" (user submitted) or anything else (cancel); `choice` is
    /// the optional checkbox. A stale id (prompt replaced or torn down) is
    /// ignored with "ok", as in Go. Called from the daemon's control socket
    /// so the secret never crosses a command line.
    pub fn respond(&self, id: i32, action: &str, choice: bool, secret: &str) -> String {
        let sess = self.active.lock().expect("active lock").clone();
        let Some(sess) = sess else {
            return "ok".to_string();
        };
        if *sess.id.lock().expect("session id lock") != id {
            return "ok".to_string();
        }
        let (reply, exchange) = if action == "continue" {
            match sess
                .exchange
                .lock()
                .expect("exchange lock")
                .send(Some(secret.as_bytes()))
            {
                Ok(wire) => (REPLY_YES, wire),
                Err(err) => return format!("err keyring: {err}"),
            }
        } else {
            match sess.exchange.lock().expect("exchange lock").send(None) {
                Ok(wire) => (REPLY_NO, wire),
                Err(err) => return format!("err keyring: {err}"),
            }
        };
        let mut props: HashMap<String, Value<'static>> = HashMap::new();
        {
            let session_props = sess.props.lock().expect("props lock");
            if !str_prop(&session_props, "choice-label").is_empty() {
                props.insert("choice-chosen".to_string(), Value::Bool(choice));
            }
        }
        self.call_ready(&sess, reply, &props, &exchange);
        "ok".to_string()
    }

    fn call_ready(
        &self,
        sess: &PromptSession,
        reply: &str,
        props: &HashMap<String, Value<'static>>,
        exchange: &str,
    ) {
        if let Some(hook) = &*self.ready_hook.lock().expect("ready hook lock") {
            hook(reply, props, exchange);
            return;
        }
        if let Some(conn) = self.conn.get() {
            let conn = conn.clone();
            let sender = sess.sender.clone();
            let callback = sess.callback.clone();
            let reply = reply.to_string();
            let props = props.clone();
            let exchange = exchange.to_string();
            let spawn = tokio::runtime::Handle::try_current().map(|handle| {
                handle.spawn(async move {
                    let call = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        conn.call_method(
                            sender_is_bus_name(&sender),
                            callback.as_str(),
                            Some(CALLBACK_IFACE),
                            "PromptReady",
                            &(reply.as_str(), props, exchange.as_str()),
                        ),
                    )
                    .await;
                    match call {
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) => eprintln!("redku-shell: keyring PromptReady: {err}"),
                        Err(_) => eprintln!("redku-shell: keyring PromptReady: timed out"),
                    }
                });
            });
            if spawn.is_err() {
                eprintln!("redku-shell: keyring PromptReady: no runtime to deliver reply");
            }
        }
    }

    fn show(&self, id: i32, ptype: &str, props: &HashMap<String, OwnedValue>) {
        if let Some(hook) = &*self.on_show.lock().expect("on_show lock") {
            hook(id, ptype, props);
            return;
        }
        self.push_prompt(id, ptype, props);
    }

    fn hide(&self) {
        if let Some(hook) = &*self.on_hide.lock().expect("on_hide lock") {
            hook();
            return;
        }
        std::thread::spawn(|| {
            shell_ipc("keyringHide", &[]);
        });
    }

    /// Ships one prompt's fields to the pill island as JSON over `qs ipc`,
    /// mirroring Go's `shellIpc("keyringPrompt", payload)`.
    fn push_prompt(&self, id: i32, ptype: &str, props: &HashMap<String, OwnedValue>) {
        let mon = match &*self.mon.lock().expect("mon lock") {
            Some(mon) => mon(),
            None => String::new(),
        };
        let payload = serde_json::json!({
            "id": id,
            "type": ptype,
            "mon": mon,
            "title": str_prop(props, "title"),
            "message": str_prop(props, "message"),
            "description": str_prop(props, "description"),
            "warning": str_prop(props, "warning"),
            "choiceLabel": str_prop(props, "choice-label"),
            "choiceChosen": bool_prop(props, "choice-chosen"),
            "passwordNew": bool_prop(props, "password-new"),
            "continueLabel": str_prop(props, "continue-label"),
            "cancelLabel": str_prop(props, "cancel-label"),
        });
        let text = payload.to_string();
        std::thread::spawn(move || {
            shell_ipc("keyringPrompt", &[text.as_str()]);
        });
    }
}

fn sender_is_bus_name(sender: &str) -> Option<&str> {
    if sender.is_empty() {
        None
    } else {
        Some(sender)
    }
}

/// Decodes a control-socket `keyring-respond <id> <action> <choice>` line.
/// The typed secret rides the following line, not this one.
pub fn parse_keyring_respond(cmd: &str) -> Result<(i32, String, bool), String> {
    let fields: Vec<&str> = cmd.split_whitespace().collect();
    if fields.len() < 4 {
        return Err("malformed keyring response".to_string());
    }
    let id: i32 = fields[1]
        .parse()
        .map_err(|_| "malformed keyring id".to_string())?;
    Ok((id, fields[2].to_string(), fields[3] == "1"))
}

pub fn str_prop(props: &HashMap<String, OwnedValue>, key: &str) -> String {
    match props.get(key).map(|value| &**value) {
        Some(Value::Str(text)) => text.as_str().to_string(),
        _ => String::new(),
    }
}

pub fn bool_prop(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
    matches!(
        props.get(key).map(|value| &**value),
        Some(Value::Bool(true))
    )
}

/// `qs ipc call shell shell <fn> <args...>`, with Go's brief retry while
/// the shell instance answers. Returns "ok" or an `err qs ipc ...` line.
pub fn shell_ipc(function: &str, args: &[&str]) -> String {
    let mut argv: Vec<String> = Vec::new();
    match std::env::var("REDKU_SHELL_DIR") {
        Ok(dir) if !dir.is_empty() => {
            argv.push("-p".to_string());
            argv.push(format!("{dir}/quickshell/shell"));
        }
        _ => {
            argv.push("-c".to_string());
            argv.push("shell".to_string());
        }
    }
    argv.extend([
        "ipc".to_string(),
        "call".to_string(),
        "shell".to_string(),
        "shell".to_string(),
        function.to_string(),
    ]);
    argv.extend(args.iter().map(|arg| arg.to_string()));
    let mut last_output = String::new();
    let mut last_err = String::new();
    for _ in 0..10 {
        match std::process::Command::new("qs").args(&argv).output() {
            Ok(output) if output.status.success() => return "ok".to_string(),
            Ok(output) => {
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                last_output = text.trim().to_string();
            }
            Err(err) => last_err = err.to_string(),
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let message = if last_output.is_empty() {
        last_err
    } else {
        last_output
    };
    format!("err qs ipc shell/{function}: {message}")
}

/// The exported object: thin service wrapper over the shared inner state.
pub struct PrompterService {
    inner: Arc<PrompterInner>,
}

impl PrompterService {
    pub fn new(inner: Arc<PrompterInner>) -> PrompterService {
        PrompterService { inner }
    }
}

#[interface(name = "org.gnome.keyring.internal.Prompter")]
impl PrompterService {
    // Client registers a callback; we reply, then call PromptReady on it
    // once, seeding the secret exchange.
    async fn begin_prompting(
        &self,
        callback: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), PrompterError> {
        let sender = header
            .sender()
            .map(|name: &UniqueName<'_>| name.as_str().to_string())
            .unwrap_or_default();
        self.inner.begin_prompting(callback.as_str(), &sender)?;
        Ok(())
    }

    // Show one prompt. Returns at once; the answer comes back later via
    // PromptReady.
    async fn perform_prompt(
        &self,
        callback: OwnedObjectPath,
        ptype: String,
        properties: HashMap<String, OwnedValue>,
        exchange: String,
    ) -> Result<(), PrompterError> {
        self.inner
            .perform_prompt(callback.as_str(), &ptype, properties, &exchange)?;
        Ok(())
    }

    // Tear the prompt down; we answer PromptDone.
    async fn stop_prompting(&self, callback: OwnedObjectPath) -> Result<(), PrompterError> {
        self.inner.stop_prompting(callback.as_str());
        Ok(())
    }
}

/// Brings the prompter up on the session bus, grabbing the well-known name
/// (with replacement, like Go) so gcr's own prompter stays the fallback
/// when another prompter already owns it. Returns None (after reporting)
/// when the bus is unavailable or the name is held elsewhere.
pub async fn start_prompter() -> Option<Arc<PrompterInner>> {
    let inner = Arc::new(PrompterInner::new(None));
    let service = PrompterService::new(Arc::clone(&inner));
    let builder = match zbus::connection::Builder::session() {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: keyring prompter disabled: {err}");
            return None;
        }
    };
    let builder = match builder.serve_at(PROMPTER_PATH, service) {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: keyring prompter disabled: {err}");
            return None;
        }
    };
    // Go requests the name with ReplaceExisting | DoNotQueue; the builder
    // always sets DoNotQueue and takes replacement as an opt-in, which is
    // exactly that pair. The builder does not surface an Exists reply as
    // an error, so ownership is verified below (Go checks PrimaryOwner).
    let builder = builder
        .replace_existing_names(true)
        .allow_name_replacements(true);
    let builder = match builder.name(PROMPTER_NAME) {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: keyring prompter disabled: {err}");
            return None;
        }
    };
    let connection = match builder.build().await {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("redku-shell: keyring prompter disabled: {err}");
            return None;
        }
    };
    // Verify we actually own the name (the builder's build() succeeds
    // even on an Exists reply).
    let owns_name = match connection.unique_name() {
        Some(unique) => {
            let unique = unique.as_str().to_string();
            match connection
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "GetNameOwner",
                    &(PROMPTER_NAME,),
                )
                .await
            {
                Ok(reply) => reply
                    .body()
                    .deserialize::<String>()
                    .map(|owner| owner == unique)
                    .unwrap_or(false),
                Err(_) => false,
            }
        }
        None => false,
    };
    if !owns_name {
        eprintln!("redku-shell: keyring prompter disabled: {PROMPTER_NAME} already owned");
        return None;
    }
    if inner.conn.set(connection).is_err() {
        eprintln!("redku-shell: keyring prompter disabled: connection already installed");
        return None;
    }
    Some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus_services::secretexchange::SecretExchange;

    #[test]
    fn parse_keyring_respond_cases() {
        let cases: &[(&str, i32, &str, bool, bool)] = &[
            ("keyring-respond 7 continue 1", 7, "continue", true, true),
            ("keyring-respond 0 cancel 0", 0, "cancel", false, true),
            ("keyring-respond 12 continue 0", 12, "continue", false, true),
            ("keyring-respond", 0, "", false, false),
            ("keyring-respond 7 continue", 0, "", false, false),
            ("keyring-respond x continue 1", 0, "", false, false),
        ];
        for (cmd, want_id, want_action, want_choice, ok) in cases {
            let result = parse_keyring_respond(cmd);
            assert_eq!(result.is_ok(), *ok, "{cmd}: ok={ok} err={result:?}");
            if !ok {
                continue;
            }
            let (id, action, choice) = result.expect("parse");
            assert_eq!(
                (id, action.as_str(), choice),
                (*want_id, *want_action, *want_choice),
                "{cmd}"
            );
        }
    }

    #[test]
    fn parse_keyring_respond_error_wording() {
        assert_eq!(
            parse_keyring_respond("keyring-respond").expect_err("short"),
            "malformed keyring response"
        );
        assert_eq!(
            parse_keyring_respond("keyring-respond x continue 1").expect_err("bad id"),
            "malformed keyring id"
        );
    }

    // Full respond round trip with a fake client exchange: the prompter
    // session begins, the client (gnome-keyring side) derives its half,
    // the prompter performs a prompt, respond(continue) seals the typed
    // secret, and the client recovers it byte-for-byte.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn respond_continue_seals_the_secret() {
        let inner = Arc::new(PrompterInner::new(None));
        let captured = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
        let sink = Arc::clone(&captured);
        inner.set_ready_hook(Arc::new(move |reply, props, exchange| {
            let choice = props
                .get("choice-chosen")
                .map(|value| matches!(value, Value::Bool(true)))
                .unwrap_or(false);
            sink.lock().expect("capture lock").push((
                reply.to_string(),
                choice.to_string(),
                exchange.to_string(),
            ));
        }));
        let shown = Arc::new(Mutex::new(Vec::<i32>::new()));
        let shown_hook = Arc::clone(&shown);
        inner.set_on_show(Arc::new(move |id, _ptype, _props| {
            shown_hook.lock().expect("shown lock").push(id);
        }));

        let begin = inner.begin_prompting("/cb", ":1.42").expect("begin");
        // Client side of the exchange (fresh: GNULIB-style derive on receive).
        let mut client = SecretExchange::new();
        client.receive(&begin).expect("client receive");
        let client_pub = client.send(None).expect("client send");

        let mut props: HashMap<String, OwnedValue> = HashMap::new();
        props.insert(
            "choice-label".to_string(),
            Value::Str("Unlock forever".into())
                .try_into_owned()
                .expect("owned"),
        );
        inner
            .perform_prompt("/cb", "password", props, &client_pub)
            .expect("perform");
        assert_eq!(*shown.lock().expect("shown lock"), vec![1]);

        assert_eq!(inner.respond(1, "continue", true, "hunter2"), "ok");
        let deliveries = captured.lock().expect("capture lock").clone();
        // The deferred BeginPrompting PromptReady may or may not have raced
        // in by now (60ms sleep); the answer delivery is the "yes" one.
        let answer = deliveries
            .iter()
            .find(|(reply, _, _)| reply == REPLY_YES)
            .expect("yes delivery captured");
        assert_eq!(answer.1, "true", "choice-chosen follows the checkbox");
        let secret = client
            .receive(&answer.2)
            .expect("client decrypt")
            .expect("secret present");
        assert_eq!(secret, b"hunter2");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn respond_cancel_sends_no_secret_and_stale_id_is_ignored() {
        let inner = Arc::new(PrompterInner::new(None));
        let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let sink = Arc::clone(&captured);
        inner.set_ready_hook(Arc::new(move |reply, _props, exchange| {
            sink.lock()
                .expect("capture lock")
                .push((reply.to_string(), exchange.to_string()));
        }));
        inner.set_on_show(Arc::new(|_id, _ptype, _props| {}));

        let begin = inner.begin_prompting("/cb", ":1.42").expect("begin");
        let mut client = SecretExchange::new();
        client.receive(&begin).expect("client receive");
        let client_pub = client.send(None).expect("client send");
        inner
            .perform_prompt("/cb", "password", HashMap::new(), &client_pub)
            .expect("perform");

        // Stale id: ignored, no answer delivered. (The deferred
        // BeginPrompting ready may have landed by now; only answers count.)
        assert_eq!(inner.respond(99, "continue", false, "hunter2"), "ok");
        assert!(
            captured
                .lock()
                .expect("capture lock")
                .iter()
                .all(|(reply, _)| reply != REPLY_YES),
            "stale id must not deliver an answer"
        );

        assert_eq!(inner.respond(1, "cancel", false, ""), "ok");
        let deliveries = captured.lock().expect("capture lock").clone();
        let answer = deliveries
            .iter()
            .find(|(reply, _)| reply == REPLY_NO)
            .expect("no delivery captured");
        assert_eq!(
            client.receive(&answer.1).expect("cancel exchange parses"),
            None,
            "cancel carries no secret"
        );
    }

    #[test]
    fn perform_prompt_unknown_callback_fails() {
        use zbus::DBusError as _;
        let inner = PrompterInner::new(None);
        let err = inner
            .perform_prompt("/nope", "password", HashMap::new(), "[sx-aes-1]\n")
            .expect_err("unknown prompt");
        assert_eq!(err.name().as_str(), "org.gnome.keyring.Prompter.Failed");
        assert_eq!(err.description(), Some("unknown prompt"));
    }

    #[test]
    fn prop_helpers_read_typed_values() {
        fn owned(value: Value<'static>) -> OwnedValue {
            value.try_into_owned().expect("owned value")
        }
        let mut props: HashMap<String, OwnedValue> = HashMap::new();
        props.insert("title".to_string(), owned(Value::Str("Unlock".into())));
        props.insert("password-new".to_string(), owned(Value::Bool(true)));
        props.insert("count".to_string(), owned(Value::U32(3)));
        assert_eq!(str_prop(&props, "title"), "Unlock");
        assert_eq!(str_prop(&props, "missing"), "");
        assert_eq!(
            str_prop(&props, "count"),
            "",
            "non-string reads empty like Go"
        );
        assert!(bool_prop(&props, "password-new"));
        assert!(!bool_prop(&props, "title"));
        assert!(!bool_prop(&props, "missing"));
    }
}
