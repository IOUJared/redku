//! The Secret Service client, mirroring Go's
//! `internal/keyring/dbus.go`: gnome-keyring's guilt-ridden
//! interface lets us create and rekey a keyring by handing over
//! the master password directly instead of driving a prompt. A
//! "plain" session sends that password in the clear, which is
//! fine: it never leaves the user's own session bus.

use std::collections::HashMap;

use serde::Serialize;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const SECRETS_SERVICE: &str = "org.freedesktop.secrets";
const SECRETS_PATH: &str = "/org/freedesktop/secrets";
const IFACE_SERVICE: &str = "org.freedesktop.Secret.Service";
const IFACE_INTERNAL: &str = "org.gnome.keyring.InternalUnsupportedGuiltRiddenInterface";
const IFACE_COLLECTION: &str = "org.freedesktop.Secret.Collection";

/// The D-Bus (oayays) struct the guilt-ridden interface expects.
#[derive(Serialize, zbus::zvariant::Type)]
#[zvariant(signature = "(oayays)")]
struct Secret<'a> {
    session: ObjectPath<'a>,
    parameters: Vec<u8>,
    value: Vec<u8>,
    content_type: &'a str,
}

struct SecretsClient {
    conn: zbus::blocking::Connection,
    session: OwnedObjectPath,
}

fn dial() -> Result<SecretsClient, String> {
    let conn = zbus::blocking::Connection::session()
        .map_err(|err| redku_i18n::tf("session bus: %v", &[&err.to_string()]))?;
    let reply = conn
        .call_method(
            Some(SECRETS_SERVICE),
            SECRETS_PATH,
            Some(IFACE_SERVICE),
            "OpenSession",
            &("plain", Value::new("")),
        )
        .map_err(|err| redku_i18n::tf("open keyring session: %v", &[&err.to_string()]))?;
    let (_out, session): (OwnedValue, OwnedObjectPath) = reply
        .body()
        .deserialize()
        .map_err(|err| redku_i18n::tf("open keyring session: %v", &[&err.to_string()]))?;
    Ok(SecretsClient { conn, session })
}

impl SecretsClient {
    fn secret(&self, password: &str) -> Secret<'_> {
        Secret {
            session: ObjectPath::try_from(self.session.as_str()).expect("session path"),
            parameters: Vec::new(),
            value: password.as_bytes().to_vec(),
            content_type: "text/plain",
        }
    }

    fn create_blank(&self, name: &str) -> Result<(), String> {
        let mut attrs: HashMap<String, OwnedValue> = HashMap::new();
        let label =
            OwnedValue::try_from(Value::new(name.to_string())).map_err(|err| err.to_string())?;
        attrs.insert(format!("{IFACE_COLLECTION}.Label"), label);
        self.conn
            .call_method(
                Some(SECRETS_SERVICE),
                SECRETS_PATH,
                Some(IFACE_INTERNAL),
                "CreateWithMasterPassword",
                &(attrs, self.secret("")),
            )
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    fn change_password(&self, name: &str, old: &str, new_password: &str) -> Result<(), String> {
        let collection = self.collection_by_label(name)?;
        self.conn
            .call_method(
                Some(SECRETS_SERVICE),
                SECRETS_PATH,
                Some(IFACE_INTERNAL),
                "ChangeWithMasterPassword",
                &(
                    ObjectPath::try_from(collection.as_str()).map_err(|err| err.to_string())?,
                    self.secret(old),
                    self.secret(new_password),
                ),
            )
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    fn collection_by_label(&self, name: &str) -> Result<OwnedObjectPath, String> {
        let collections = self.get_property(SECRETS_PATH, IFACE_SERVICE, "Collections")?;
        let Value::Array(paths) = &*collections else {
            return Err(redku_i18n::tf(
                "keyring %q is not loaded by the daemon",
                &[&name],
            ));
        };
        let mut found: Vec<String> = Vec::new();
        for row in paths.iter() {
            let Value::ObjectPath(path) = row else {
                continue;
            };
            found.push(path.as_str().to_string());
        }
        for path in &found {
            let label_value = self.get_property(path, IFACE_COLLECTION, "Label")?;
            if let Value::Str(label) = &*label_value {
                if label.as_str() == name {
                    return ObjectPath::try_from(path.as_str())
                        .map(OwnedObjectPath::from)
                        .map_err(|err| err.to_string());
                }
            }
        }
        Err(redku_i18n::tf(
            "keyring %q is not loaded by the daemon",
            &[&name],
        ))
    }

    /// Reads one property through org.freedesktop.DBus.Properties.Get,
    /// unwrapping the variant.
    fn get_property(
        &self,
        path: &str,
        interface: &str,
        property: &str,
    ) -> Result<OwnedValue, String> {
        let reply = self
            .conn
            .call_method(
                Some(SECRETS_SERVICE),
                path,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(interface, property),
            )
            .map_err(|err| err.to_string())?;
        let value: OwnedValue = reply.body().deserialize().map_err(|err| err.to_string())?;
        Ok(match &*value {
            Value::Value(inner) => {
                let cloned = (**inner).try_clone().map_err(|err| err.to_string())?;
                OwnedValue::try_from(cloned).map_err(|err| err.to_string())?
            }
            _ => value,
        })
    }
}

/// The daemon-facing half of the keyring state machine.
pub trait SecretOps {
    fn create_blank(&self, name: &str) -> Result<(), String>;
    fn change_password(&self, name: &str, old: &str, new_password: &str) -> Result<(), String>;
}

/// The live implementation over a real session bus.
pub struct LiveSecretOps;

fn with_daemon<F: FnOnce(&SecretsClient) -> Result<(), String>>(f: F) -> Result<(), String> {
    let client =
        dial().map_err(|err| redku_i18n::tf("%v (is gnome-keyring-daemon running?)", &[&err]))?;
    f(&client)
}

impl SecretOps for LiveSecretOps {
    fn create_blank(&self, name: &str) -> Result<(), String> {
        with_daemon(|c| c.create_blank(name))
    }

    fn change_password(&self, name: &str, old: &str, new_password: &str) -> Result<(), String> {
        with_daemon(|c| c.change_password(name, old, new_password))
    }
}

/// Whether something owns the secrets name on the session bus.
/// Any bus error reports as not alive.
pub fn daemon_alive() -> bool {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(reply) = conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(SECRETS_SERVICE,),
    ) else {
        return false;
    };
    reply.body().deserialize::<bool>().unwrap_or(false)
}
