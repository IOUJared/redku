//! Timed button sequences (mousemacro.go): validate + execute with
//! cancellation-aware waits and held-key unwind.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::keypress::EV_KEY;
use super::mousemap::{chord_codes, SynthEvent, EV_SYN};

pub const MAX_MOUSE_SEQUENCE_STEPS: usize = 64;
pub const MAX_MOUSE_SEQUENCE_REPEAT: i64 = 100;
pub const MAX_MOUSE_SEQUENCE_DELAY_MS: i64 = 60_000;
pub const MAX_MOUSE_SEQUENCE_RUN: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseMacroStep {
    #[serde(rename = "kind", default)]
    pub kind: String,
    #[serde(rename = "keys", default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    #[serde(rename = "delayMs", default, skip_serializing_if = "is_zero_i64")]
    pub delay_ms: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

pub fn validate_mouse_sequence(target: &super::mousemap::MouseTarget) -> Result<(), String> {
    if target.sequence.is_empty() {
        return Err("sequence target requires at least one step".to_string());
    }
    if target.sequence.len() > MAX_MOUSE_SEQUENCE_STEPS {
        return Err(format!(
            "sequence target has more than {MAX_MOUSE_SEQUENCE_STEPS} steps"
        ));
    }
    let repeat = if target.repeat == 0 { 1 } else { target.repeat };
    if !(1..=MAX_MOUSE_SEQUENCE_REPEAT).contains(&repeat) {
        return Err(format!(
            "sequence repeat must be between 1 and {MAX_MOUSE_SEQUENCE_REPEAT}"
        ));
    }
    let mut delay_ms: i64 = 0;
    for (i, step) in target.sequence.iter().enumerate() {
        match step.kind.as_str() {
            "down" | "up" | "tap" => {
                if step.keys.is_empty() {
                    return Err(format!("sequence step {} requires at least one key", i + 1));
                }
                if step.delay_ms != 0 {
                    return Err(format!(
                        "sequence step {} cannot combine keys and delay",
                        i + 1
                    ));
                }
                chord_codes(&step.keys).map_err(|e| format!("sequence step {}: {e}", i + 1))?;
            }
            "delay" => {
                if !step.keys.is_empty() {
                    return Err(format!("sequence step {} delay cannot contain keys", i + 1));
                }
                if step.delay_ms <= 0 || step.delay_ms > MAX_MOUSE_SEQUENCE_DELAY_MS {
                    return Err(format!(
                        "sequence step {} delay must be between 1 and {MAX_MOUSE_SEQUENCE_DELAY_MS} ms",
                        i + 1
                    ));
                }
                delay_ms += step.delay_ms;
            }
            other => {
                return Err(format!(
                    "sequence step {} has unknown kind {other:?}",
                    i + 1
                ));
            }
        }
    }
    if Duration::from_millis(delay_ms as u64) * repeat as u32 > MAX_MOUSE_SEQUENCE_RUN {
        return Err(format!(
            "sequence delays exceed {:?}",
            MAX_MOUSE_SEQUENCE_RUN
        ));
    }
    Ok(())
}

pub type MacroWait = Arc<dyn Fn(&AtomicBool, Duration) -> bool + Send + Sync>;
pub type MacroSink = Arc<dyn Fn(SynthEvent) -> Result<(), String> + Send + Sync>;

pub fn default_wait(cancelled: &AtomicBool, delay: Duration) -> bool {
    let deadline = std::time::Instant::now() + delay;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2).min(deadline - now));
    }
}

pub struct MouseMacroExecutor {
    sink: MacroSink,
    wait: MacroWait,
    runs: Mutex<HashMap<u16, Arc<AtomicBool>>>,
    handles: Mutex<HashMap<u16, std::thread::JoinHandle<()>>>,
    write_lock: Arc<Mutex<()>>,
}

impl MouseMacroExecutor {
    pub fn new(sink: MacroSink, wait: Option<MacroWait>) -> MouseMacroExecutor {
        MouseMacroExecutor {
            sink,
            wait: wait.unwrap_or_else(|| Arc::new(default_wait)),
            runs: Mutex::new(HashMap::new()),
            handles: Mutex::new(HashMap::new()),
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn start(
        &self,
        source: u16,
        target: super::mousemap::MouseTarget,
    ) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        if validate_mouse_sequence(&target).is_err() {
            drop(tx);
            return rx;
        }
        {
            let runs = self.runs.lock().unwrap();
            if runs.contains_key(&source) {
                drop(tx);
                return rx;
            }
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.runs
            .lock()
            .unwrap()
            .insert(source, Arc::clone(&cancelled));
        let sink = Arc::clone(&self.sink);
        let wait = Arc::clone(&self.wait);
        let write_lock = Arc::clone(&self.write_lock);
        let handle = std::thread::spawn(move || {
            run_sequence(&cancelled, &sink, &wait, &write_lock, &target);
            let _ = tx.send(());
        });
        self.handles.lock().unwrap().insert(source, handle);
        rx
    }

    pub fn release(&self, source: u16, cancel_on_release: bool) {
        if !cancel_on_release {
            return;
        }
        if let Some(c) = self.runs.lock().unwrap().get(&source) {
            c.store(true, Ordering::SeqCst);
        }
    }

    pub fn stop(&self) {
        for c in self.runs.lock().unwrap().values() {
            c.store(true, Ordering::SeqCst);
        }
        let mut handles = self.handles.lock().unwrap();
        for (_, h) in handles.drain() {
            let _ = h.join();
        }
        self.runs.lock().unwrap().clear();
    }
}

fn run_sequence(
    cancelled: &AtomicBool,
    sink: &MacroSink,
    wait: &MacroWait,
    write_lock: &Arc<Mutex<()>>,
    target: &super::mousemap::MouseTarget,
) {
    let emit =
        |events: &[SynthEvent], sink: &MacroSink, lock: &Arc<Mutex<()>>| -> Result<(), String> {
            let _guard = lock.lock().unwrap();
            for e in events {
                sink(*e)?;
            }
            sink(SynthEvent {
                etype: EV_SYN,
                code: 0,
                value: 0,
            })
        };
    let repeat = if target.repeat == 0 { 1 } else { target.repeat };
    let mut held: Vec<u16> = Vec::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..repeat {
            for step in &target.sequence {
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                if step.kind == "delay" {
                    if !wait(cancelled, Duration::from_millis(step.delay_ms as u64)) {
                        return;
                    }
                    continue;
                }
                let Ok(codes) = chord_codes(&step.keys) else {
                    return;
                };
                match step.kind.as_str() {
                    "down" => {
                        let events: Vec<SynthEvent> = codes
                            .iter()
                            .map(|c| SynthEvent {
                                etype: EV_KEY,
                                code: *c,
                                value: 1,
                            })
                            .collect();
                        for c in &codes {
                            held.push(*c);
                        }
                        if emit(&events, sink, write_lock).is_err() {
                            return;
                        }
                    }
                    "up" => {
                        let mut events = Vec::new();
                        for c in codes.iter().rev() {
                            events.push(SynthEvent {
                                etype: EV_KEY,
                                code: *c,
                                value: 0,
                            });
                            held = remove_held(&held, *c);
                        }
                        if emit(&events, sink, write_lock).is_err() {
                            return;
                        }
                    }
                    "tap" => {
                        let down: Vec<SynthEvent> = codes
                            .iter()
                            .map(|c| SynthEvent {
                                etype: EV_KEY,
                                code: *c,
                                value: 1,
                            })
                            .collect();
                        let up: Vec<SynthEvent> = codes
                            .iter()
                            .rev()
                            .map(|c| SynthEvent {
                                etype: EV_KEY,
                                code: *c,
                                value: 0,
                            })
                            .collect();
                        if emit(&down, sink, write_lock).is_err()
                            || emit(&up, sink, write_lock).is_err()
                        {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
    }));
    let _ = result;
    if !held.is_empty() {
        let releases: Vec<SynthEvent> = held
            .iter()
            .rev()
            .map(|c| SynthEvent {
                etype: EV_KEY,
                code: *c,
                value: 0,
            })
            .collect();
        let _ = emit(&releases, sink, write_lock);
    }
}

pub fn remove_held(held: &[u16], code: u16) -> Vec<u16> {
    match held.iter().rposition(|c| *c == code) {
        Some(i) => {
            let mut v = held.to_vec();
            v.remove(i);
            v
        }
        None => held.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::mousemap::MouseTarget;

    fn target(steps: Vec<MouseMacroStep>, repeat: i64) -> MouseTarget {
        MouseTarget {
            kind: "sequence".to_string(),
            sequence: steps,
            repeat,
            ..Default::default()
        }
    }

    #[test]
    #[allow(clippy::useless_vec)]
    fn sequence_validation() {
        let valid = target(
            vec![
                MouseMacroStep {
                    kind: "down".into(),
                    keys: vec!["ctrl".into(), "shift".into()],
                    delay_ms: 0,
                },
                MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["c".into()],
                    delay_ms: 0,
                },
                MouseMacroStep {
                    kind: "delay".into(),
                    keys: vec![],
                    delay_ms: 40,
                },
                MouseMacroStep {
                    kind: "up".into(),
                    keys: vec!["ctrl".into(), "shift".into()],
                    delay_ms: 0,
                },
            ],
            3,
        );
        assert!(validate_mouse_sequence(&valid).is_ok());
        let invalids = vec![
            target(Vec::new(), 0),
            target(
                vec![MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["a".into()],
                    delay_ms: 0,
                }],
                -1,
            ),
            target(
                vec![MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["a".into()],
                    delay_ms: 0,
                }],
                MAX_MOUSE_SEQUENCE_REPEAT + 1,
            ),
            target(
                vec![MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["notakey".into()],
                    delay_ms: 0,
                }],
                0,
            ),
            target(
                vec![MouseMacroStep {
                    kind: "delay".into(),
                    keys: vec![],
                    delay_ms: 0,
                }],
                0,
            ),
            target(
                vec![MouseMacroStep {
                    kind: "delay".into(),
                    keys: vec![],
                    delay_ms: MAX_MOUSE_SEQUENCE_DELAY_MS + 1,
                }],
                0,
            ),
            target(
                vec![MouseMacroStep {
                    kind: "hold".into(),
                    keys: vec!["a".into()],
                    delay_ms: 0,
                }],
                0,
            ),
        ];
        for (i, t) in invalids.iter().enumerate() {
            assert!(validate_mouse_sequence(t).is_err(), "invalid {i} accepted");
        }
    }
}
