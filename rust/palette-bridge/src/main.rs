//! redku-palette-bridge: loopback HTTP/SSE bridge between the session's
//! colour files and anything that styles itself from them. Mirrors
//! `ryoku/palette-bridge` (Go): `-palette` and `-listen` flags, the
//! `/colors.json` + `/v1/palette` + `/v1/events` palette routes, the
//! `/v1/preferences` pair, and `/healthz`.
//!
//! ```text
//! redku-palette-bridge [-palette <path>] [-listen <addr>]
//! ```

mod hub;
mod json;
mod preferences;
mod server;
#[cfg(test)]
mod test_support;
mod watch;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

use hub::PaletteHub;
use preferences::PreferencesHub;

struct Args {
    palette: PathBuf,
    listen: String,
}

enum FlagOutcome {
    Run(Args),
    /// Process exit code; any message has already been printed.
    Exit(u8),
}

fn log_line(message: &str) {
    eprintln!("{message}");
}

fn fatal(message: &str) -> ! {
    log_line(message);
    std::process::exit(1)
}

fn usage(program: &str, default_palette: &std::path::Path) -> String {
    format!(
        "Usage of {program}:\n  -listen string\n    \tHTTP listen address (default \"127.0.0.1:47616\")\n  -palette string\n    \tpalette JSON path (default \"{}\")\n",
        default_palette.display()
    )
}

fn home_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => fatal("$HOME is not defined"),
    }
}

fn default_palette_path() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    cache.join("redku").join("colors.json")
}

fn parse_flags() -> FlagOutcome {
    let mut argv = std::env::args_os();
    let program = argv
        .next()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "redku-palette-bridge".to_string());
    let args: Vec<String> = argv
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    let default_palette = default_palette_path();
    let mut palette = default_palette.clone();
    let mut listen = "127.0.0.1:47616".to_string();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if arg == "--" || !arg.starts_with('-') || arg == "-" {
            // Go's flag package stops at the first non-flag; the rest are
            // positional and this program ignores them.
            break;
        }
        let stripped = arg
            .strip_prefix("--")
            .unwrap_or_else(|| arg.strip_prefix('-').unwrap());
        let (name, inline_value) = match stripped.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (stripped, None),
        };
        match name {
            "h" | "help" => {
                eprint!("{}", usage(&program, &default_palette));
                return FlagOutcome::Exit(0);
            }
            "palette" | "listen" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => {
                        if index >= args.len() {
                            eprintln!("flag needs an argument: -{name}");
                            eprint!("{}", usage(&program, &default_palette));
                            return FlagOutcome::Exit(2);
                        }
                        let value = args[index].clone();
                        index += 1;
                        value
                    }
                };
                if name == "palette" {
                    palette = PathBuf::from(value);
                } else {
                    listen = value;
                }
            }
            _ => {
                eprintln!("flag provided but not defined: -{name}");
                eprint!("{}", usage(&program, &default_palette));
                return FlagOutcome::Exit(2);
            }
        }
    }
    FlagOutcome::Run(Args { palette, listen })
}

static STOP: OnceLock<watch::Stop> = OnceLock::new();

extern "C" fn on_signal(_signal: i32) {
    // `request` stores a flag and writes one byte to the wake pipe; both
    // are async-signal-safe, and the pipe is what lets a blocked `poll`
    // in the watcher/accept loops return immediately.
    if let Some(stop) = STOP.get() {
        stop.request();
    }
}

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

fn install_signal_handlers() {
    // SAFETY: `on_signal` only stores to an atomic and writes one byte to
    // the wake pipe, both async-signal-safe; installing it for
    // SIGINT/SIGTERM replaces the default kill.
    unsafe {
        signal(2, on_signal as *const () as usize);
        signal(15, on_signal as *const () as usize);
    }
}

fn main() -> ExitCode {
    let Args { palette, listen } = match parse_flags() {
        FlagOutcome::Run(args) => args,
        FlagOutcome::Exit(code) => return ExitCode::from(code),
    };
    let home = home_dir();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let preferences_path = config.join("redku").join("ryogami.json");

    let stop = STOP.get_or_init(|| {
        watch::Stop::new().unwrap_or_else(|err| fatal(&format!("stop pipe: {err}")))
    });
    let palette_hub = Arc::new(PaletteHub::new());
    // No palette yet is a box nobody has logged in to: the session writes
    // one on first login, and until then the endpoints answer
    // "unavailable".
    if let Err(err) = palette_hub.read_file(&palette) {
        log_line(&format!("initial palette: {err}; waiting for one"));
    }
    {
        let hub = Arc::clone(&palette_hub);
        let watched = palette.clone();
        let reloaded = palette.clone();
        std::thread::spawn(move || {
            if let Err(err) = watch::watch_palette(&watched, stop, move || hub.read_file(&reloaded))
            {
                fatal(&format!("palette watcher: {err}"));
            }
        });
    }

    let preferences_hub = Arc::new(PreferencesHub::new());
    if let Err(err) = preferences_hub.read_file(&preferences_path) {
        log_line(&format!("initial preferences ignored: {err}"));
    }
    {
        let hub = Arc::clone(&preferences_hub);
        let watched = preferences_path.clone();
        let reloaded = preferences_path.clone();
        std::thread::spawn(move || {
            if let Err(err) = watch::watch_palette(&watched, stop, move || hub.read_file(&reloaded))
            {
                log_line(&format!(
                    "preferences watcher unavailable; retaining current preferences: {err}"
                ));
            }
        });
    }

    let bind_addr = if let Some(port) = listen.strip_prefix(':') {
        format!("0.0.0.0:{port}")
    } else {
        listen.clone()
    };
    let listener =
        std::net::TcpListener::bind(&bind_addr).unwrap_or_else(|err| fatal(&err.to_string()));
    install_signal_handlers();
    log_line(&format!("serving {} on http://{listen}", palette.display()));
    match server::serve(listener, palette_hub, preferences_hub, stop) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => fatal(&err),
    }
}
