//! Test doubles for the compositor seam: a recording `Compositor` fake
//! (the role Go's swapped `ctl`/`query`/`aliveCheck` vars played), an
//! env-serialising lock (env-based fixtures cannot run in parallel), and
//! a temp-dir helper.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::session::Compositor;

type Handler = Arc<dyn Fn(&[String]) -> Result<Vec<u8>, String> + Send + Sync>;
type Responses = Mutex<HashMap<Vec<String>, Result<Vec<u8>, String>>>;
type HandlerSlot = Mutex<Option<Handler>>;

#[derive(Default)]
pub struct FakeCompositor {
    pub alive: bool,
    ctl_log: Mutex<Vec<Vec<String>>>,
    query_log: Mutex<Vec<Vec<String>>>,
    ctl_responses: Responses,
    query_responses: Responses,
    ctl_handler: HandlerSlot,
    query_handler: HandlerSlot,
}

impl FakeCompositor {
    pub fn new(alive: bool) -> FakeCompositor {
        FakeCompositor {
            alive,
            ..FakeCompositor::default()
        }
    }

    pub fn on_ctl(&self, args: &[&str], out: &[u8]) {
        self.ctl_responses
            .lock()
            .unwrap()
            .insert(strings(args), Ok(out.to_vec()));
    }

    #[allow(dead_code)]
    pub fn on_ctl_err(&self, args: &[&str], message: &str) {
        self.ctl_responses
            .lock()
            .unwrap()
            .insert(strings(args), Err(message.to_string()));
    }

    pub fn on_query(&self, args: &[&str], out: &[u8]) {
        self.query_responses
            .lock()
            .unwrap()
            .insert(strings(args), Ok(out.to_vec()));
    }

    #[allow(dead_code)]
    pub fn on_query_err(&self, args: &[&str], message: &str) {
        self.query_responses
            .lock()
            .unwrap()
            .insert(strings(args), Err(message.to_string()));
    }

    pub fn set_ctl_handler<F>(&self, handler: F)
    where
        F: Fn(&[String]) -> Result<Vec<u8>, String> + Send + Sync + 'static,
    {
        *self.ctl_handler.lock().unwrap() = Some(Arc::new(handler));
    }

    pub fn set_query_handler<F>(&self, handler: F)
    where
        F: Fn(&[String]) -> Result<Vec<u8>, String> + Send + Sync + 'static,
    {
        *self.query_handler.lock().unwrap() = Some(Arc::new(handler));
    }

    pub fn ctl_calls(&self) -> Vec<Vec<String>> {
        self.ctl_log.lock().unwrap().clone()
    }

    pub fn query_calls(&self) -> Vec<Vec<String>> {
        self.query_log.lock().unwrap().clone()
    }

    pub fn clear_logs(&self) {
        self.ctl_log.lock().unwrap().clear();
        self.query_log.lock().unwrap().clear();
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

impl Compositor for FakeCompositor {
    fn ctl(&self, args: &[String]) -> Result<Vec<u8>, String> {
        self.ctl_log.lock().unwrap().push(args.to_vec());
        if let Some(result) = self.ctl_responses.lock().unwrap().get(args) {
            return result.clone();
        }
        if let Some(handler) = self.ctl_handler.lock().unwrap().clone() {
            return handler(args);
        }
        Err(format!("fake: unstubbed ctl {args:?}"))
    }

    fn query(&self, args: &[String]) -> Result<Vec<u8>, String> {
        self.query_log.lock().unwrap().push(args.to_vec());
        if let Some(result) = self.query_responses.lock().unwrap().get(args) {
            return result.clone();
        }
        if let Some(handler) = self.query_handler.lock().unwrap().clone() {
            return handler(args);
        }
        Err(format!("fake: unstubbed query {args:?}"))
    }

    fn alive(&self) -> bool {
        self.alive
    }
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Serialises tests that mutate process environment.
pub fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A unique temporary directory, removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> TempDir {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "redku-wm-hyprland-test-{label}-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&self, relative: &str, body: &[u8]) -> PathBuf {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&target, body).expect("write file");
        target
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
