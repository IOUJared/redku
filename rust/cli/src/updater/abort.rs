//! A run can be stopped — Ctrl-C, a closed terminal, or the Hub's Stop.
//! Dying on the signal would leave whatever the run had quiesced
//! quiesced, so a stop unwinds instead: registered hooks run in reverse,
//! the run's own children are signalled (package managers excepted —
//! they finish or roll back themselves), and the process exits 130.
//! Mirrors `ryoku/cli/internal/updater/abort.go`.
//!
//! Rust has no goroutine to block on signals, so the handler writes to a
//! self-pipe (async-signal-safe) and a watcher thread runs the unwind,
//! exactly the shape Go's signal goroutine takes.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

struct AbortHook {
    name: String,
    func: Box<dyn FnOnce() + Send + 'static>,
}

static ABORT_HOOKS: Mutex<Vec<AbortHook>> = Mutex::new(Vec::new());
// stopping is set the moment a stop signal lands: the step the signal
// also killed fails on the main thread at the same time, and that failure
// must neither replace the stop on screen nor exit first.
static STOPPING: AtomicBool = AtomicBool::new(false);
static STOP_PIPE_W: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_stop_signal(_sig: libc::c_int) {
    STOPPING.store(true, Ordering::SeqCst);
    // Go's handler ignores further stop signals once the first lands.
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let fd = STOP_PIPE_W.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = [1u8; 1];
        // SAFETY: write(2) is async-signal-safe; fd is the pipe write end.
        unsafe {
            libc::write(fd, byte.as_ptr() as *const libc::c_void, 1);
        }
    }
}

/// Registers how to undo `name` if the run is stopped.
pub fn on_abort(name: &str, func: impl FnOnce() + Send + 'static) {
    let mut hooks = ABORT_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    hooks.push(AbortHook {
        name: name.to_string(),
        func: Box::new(func),
    });
}

/// Forgets `name` once the run has given it back itself (the most recent
/// registration of that name, mirroring Go).
pub fn drop_abort(name: &str) {
    let mut hooks = ABORT_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = hooks.iter().rposition(|h| h.name == name) {
        hooks.remove(pos);
    }
}

/// Whether a stop signal has landed.
pub fn is_stopping() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

fn run_abort_hooks() {
    let hooks: Vec<AbortHook> = {
        let mut guard = ABORT_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    for hook in hooks.into_iter().rev() {
        (hook.func)();
    }
}

/// Installs the stop handler for this process's share of the run.
/// `on_stopped` runs the run's own unwind tail (progress fail, console
/// close, log stop) after the hooks; the watcher then exits 130.
pub fn trap_stop(on_stopped: Arc<dyn Fn() + Send + Sync>) {
    let mut fds = [0; 2];
    // SAFETY: pipe fills fds on success.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    STOP_PIPE_W.store(fds[1], Ordering::SeqCst);
    // SAFETY: installing the handler is signal-safe; the handler only
    // writes to the pipe and sets an atomic.
    unsafe {
        libc::signal(libc::SIGINT, on_stop_signal as *const () as usize);
        libc::signal(libc::SIGTERM, on_stop_signal as *const () as usize);
        libc::signal(libc::SIGHUP, on_stop_signal as *const () as usize);
    }
    std::thread::spawn(move || {
        let mut buf = [0u8; 1];
        // SAFETY: fds[0] is the pipe read end created above.
        let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut libc::c_void, 1) };
        if n <= 0 {
            return;
        }
        crate::updater::watch::terminate_tree(std::process::id() as i32);
        run_abort_hooks();
        on_stopped();
        std::process::exit(130);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    // The registry is process-global; this single test exercises the
    // register/drop/reverse-run contract end to end.
    #[test]
    fn hooks_run_in_reverse_and_drop_forgets_the_latest() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        static ORDER: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

        // Capture the baseline so parallel runs cannot leak state in.
        fn record(label: &'static str) -> impl FnOnce() + Send + 'static {
            move || {
                ORDER.lock().unwrap().push(label);
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
        }

        on_abort("first", record("first"));
        on_abort("second", record("second"));
        on_abort("first", record("first-again"));
        // dropAbort forgets the most recent registration of the name.
        drop_abort("first");
        assert!(!is_stopping());

        run_abort_hooks();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(ORDER.lock().unwrap().as_slice(), ["second", "first"]);
    }
}
