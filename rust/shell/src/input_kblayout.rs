//! Keyboard layout memory (kblayout.go): remember the user's layout
//! across sessions and walk back to it on reconnect.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const KB_RESTORE_WINDOW: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KbLayoutState {
    #[serde(rename = "layout")]
    pub layout: String,
    #[serde(rename = "layouts")]
    pub layouts: Vec<String>,
}

struct Inner {
    saved: KbLayoutState,
    fresh: bool,
    restoring: bool,
    budget: i64,
    until: Instant,
}

pub struct KbLayoutMemory {
    path: PathBuf,
    inner: Arc<Mutex<Inner>>,
    cycle: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
}

pub fn kb_layout_path() -> PathBuf {
    crate::nightlight::state_dir()
        .join("redku")
        .join("keyboard-layout.json")
}

impl KbLayoutMemory {
    pub fn new(
        path: PathBuf,
        cycle: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    ) -> KbLayoutMemory {
        let saved = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<KbLayoutState>(&b).ok())
            .unwrap_or_default();
        KbLayoutMemory {
            path,
            inner: Arc::new(Mutex::new(Inner {
                saved,
                fresh: true,
                restoring: false,
                budget: 0,
                until: Instant::now(),
            })),
            cycle,
        }
    }

    /// Marks the next observe() as a fresh stream (first frame after
    /// (re)connect): a saved layout differing from current is
    /// restored instead of adopted. Production sets this at
    /// construction; tests drive it directly.
    #[allow(dead_code)]
    pub fn new_stream(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.fresh = true;
        inner.restoring = false;
    }

    pub fn observe(&self, current: &str, layouts: &[String]) {
        if current.is_empty() || layouts.len() < 2 {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.restoring && Instant::now() < inner.until {
            if current == inner.saved.layout {
                inner.restoring = false;
            } else if inner.budget > 0 {
                inner.budget -= 1;
                self.fire_locked(&mut inner);
            } else {
                inner.restoring = false;
            }
            return;
        }
        inner.restoring = false;
        if inner.fresh {
            inner.fresh = false;
            if !inner.saved.layout.is_empty()
                && inner.saved.layout != current
                && inner.saved.layouts == layouts
            {
                inner.restoring = true;
                inner.budget = layouts.len() as i64 - 2;
                inner.until = Instant::now() + KB_RESTORE_WINDOW;
                self.fire_locked(&mut inner);
                return;
            }
        }
        if current == inner.saved.layout && inner.saved.layouts == layouts {
            return;
        }
        inner.saved = KbLayoutState {
            layout: current.to_string(),
            layouts: layouts.to_vec(),
        };
        let saved = inner.saved.clone();
        drop(inner);
        self.write(&saved);
    }

    fn fire_locked(&self, _inner: &mut Inner) {
        let cycle = Arc::clone(&self.cycle);
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            if cycle().is_err() {
                inner.lock().unwrap().restoring = false;
            }
        });
    }

    fn write(&self, saved: &KbLayoutState) {
        let Ok(body) = serde_json::to_vec(saved) else {
            return;
        };
        if let Some(dir) = self.path.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
        }
        let tmp = crate::nightlight::tmp_path(&self.path);
        if std::fs::write(&tmp, body).is_err() {
            return;
        }
        if std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    // Test-visible state.
    #[allow(dead_code)]
    pub fn saved(&self) -> KbLayoutState {
        self.inner.lock().unwrap().saved.clone()
    }
    #[allow(dead_code)]
    pub fn is_restoring(&self) -> bool {
        self.inner.lock().unwrap().restoring
    }
}

/// Keyboard-layout memory fed by the daemon's single full wm watch
/// via the on_wm_keyboard hook (was: a second provider watch thread
/// here). One merged-watch nuance: on provider reconnect the fresh
/// restore check only runs for the first keyboard frame after
/// daemon start — a layout changed while the provider was down is
/// adopted as-is instead of restored (the old thread re-marked
/// fresh on every reconnect of its own watch).
pub fn start_kb_layout_watcher(daemon: &crate::daemon::Daemon) {
    let client = Arc::new(redku_wm::Client::open());
    let cycle: Arc<dyn Fn() -> Result<(), String> + Send + Sync> = Arc::new(move || {
        client
            .act(redku_wm_protocol::ACTION_KEYBOARD_CYCLE_LAYOUT, &[])
            .map_err(|e| e.to_string())
    });
    let memory = Arc::new(KbLayoutMemory::new(kb_layout_path(), cycle));
    let observed = Arc::clone(&memory);
    let mut hooks = daemon.hooks.lock().unwrap_or_else(|e| e.into_inner());
    hooks.on_wm_keyboard = Some(Arc::new(move |_daemon, layout, layouts| {
        observed.observe(layout, layouts);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn test_memory(fail: bool) -> (KbLayoutMemory, mpsc::Receiver<()>) {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("redku-kb-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = mpsc::channel::<()>();
        let memory = KbLayoutMemory::new(
            dir.join("keyboard-layout.json"),
            Arc::new(move || {
                let _ = tx.send(());
                if fail {
                    Err("no switch".to_string())
                } else {
                    Ok(())
                }
            }),
        );
        (memory, rx)
    }

    fn wait_cycles(rx: &mpsc::Receiver<()>, want: usize) {
        for i in 0..want {
            rx.recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("got {i} cycles, want {want}"));
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "more than {want} cycles"
        );
    }

    fn list(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn restored_on_new_session() {
        let names = list(&["English (US)", "Finnish"]);
        let path_dir = {
            let (m, rx) = test_memory(false);
            m.new_stream();
            m.observe("English (US)", &names);
            m.observe("Finnish", &names);
            wait_cycles(&rx, 0);
            m.path.clone()
        };
        // next login: same file, xkb starts on first layout
        let (tx, rx) = mpsc::channel::<()>();
        let m = KbLayoutMemory::new(
            path_dir,
            Arc::new(move || {
                let _ = tx.send(());
                Ok(())
            }),
        );
        m.new_stream();
        m.observe("English (US)", &names);
        wait_cycles(&rx, 1);
        m.observe("Finnish", &names);
        assert!(!m.is_restoring());
        assert_eq!(m.saved().layout, "Finnish");
        m.observe("English (US)", &names);
        wait_cycles(&rx, 0);
        assert_eq!(m.saved().layout, "English (US)");
    }

    #[test]
    fn restore_walks_three_layout_set() {
        let names = list(&["us", "fi", "de"]);
        let (mut m, rx) = test_memory(false);
        m.inner.lock().unwrap().saved = KbLayoutState {
            layout: "German".into(),
            layouts: names.clone(),
        };
        m.new_stream();
        m.observe("English (US)", &names);
        wait_cycles(&rx, 1);
        m.observe("Finnish", &names);
        wait_cycles(&rx, 1);
        m.observe("German", &names);
        wait_cycles(&rx, 0);
        assert!(!m.is_restoring());
        assert_eq!(m.saved().layout, "German");
        let _ = &mut m;
    }

    #[test]
    fn changed_set_is_not_restored() {
        let (m, rx) = test_memory(false);
        m.inner.lock().unwrap().saved = KbLayoutState {
            layout: "Finnish".into(),
            layouts: list(&["us", "fi"]),
        };
        m.new_stream();
        m.observe("Finnish", &list(&["fi", "us"]));
        m.observe("English (US)", &list(&["fi", "us"]));
        wait_cycles(&rx, 0);
        assert_eq!(m.saved().layout, "English (US)");
        assert_eq!(m.saved().layouts, list(&["fi", "us"]));
    }

    #[test]
    fn failed_switch_keeps_remembering() {
        let names = list(&["us", "fi"]);
        let (m, rx) = test_memory(true);
        m.inner.lock().unwrap().saved = KbLayoutState {
            layout: "Finnish".into(),
            layouts: names.clone(),
        };
        m.new_stream();
        m.observe("English (US)", &names);
        wait_cycles(&rx, 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while m.is_restoring() {
            assert!(
                Instant::now() < deadline,
                "failed switch left restore armed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        m.observe("Finnish", &names);
        m.observe("English (US)", &names);
        assert_eq!(m.saved().layout, "English (US)");
    }
}
