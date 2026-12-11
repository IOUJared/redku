//! redku-wm-hyprland: the Hyprland half of the window-manager seam, and
//! the only program allowed to run hyprctl, read
//! HYPRLAND_INSTANCE_SIGNATURE or write Hyprland's config. Mirrors
//! `ryoku/wm/hyprland` (Go), module for module.
//!
//! ```text
//! caps | act <id> [args] | watch [kinds...] | apply <store> [--preview]
//! outputs <file> | state | defaults | session | schema | binds [store]
//! environment <pid> | plugins <verb>
//! ```

mod act;
mod apply;
mod caps;
mod config_binds;
mod config_plugins;
mod config_plugins_build;
mod config_plugins_tier;
mod config_settings;
mod config_store;
#[cfg(test)]
mod fake;
mod legend;
mod outputs;
mod query;
mod schema;
mod session;
mod watch;
mod watch_state;

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use session::Compositor;

fn usage() {
    eprint!(
        "redku-wm-hyprland: the Hyprland window-manager provider\n\n  caps             capability manifest (JSON)\n  act <id> [args]  perform a neutral action\n  state            one state snapshot (JSON)\n  session          the wayland-session desktop entry\n  schema           exclusive settings rows the Hub renders (JSON)\n  binds [store]    compositor-exclusive keybinds the cheatsheet lists (JSON)\n  watch            stream state frames (newline-delimited JSON)\n  apply <store>    write the compositor config from the neutral store\n  outputs <file>   apply an output layout from the neutral display store\n  environment <pid> export this provider's session handle (NUL-delimited)\n  plugins <verb>   list | rebuild [--stale]\n\nConsumers should go through wm.Client rather than exec this directly.\n"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
        std::process::exit(2);
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let compositor: Arc<dyn Compositor> = Arc::new(session::HyprctlCompositor);
    let rest: Vec<String> = args[2..].to_vec();
    let result: Result<(), String> = match args[1].as_str() {
        "caps" => caps::run_caps(&*compositor, &mut out),
        "act" => act::run_act(&*compositor, &act::RealHooks, &rest, &mut out),
        "watch" => watch::run_watch(&*compositor, &rest, &mut out),
        "apply" => {
            if args.len() < 3 {
                Err("apply: missing store path".to_string())
            } else {
                apply::run_apply(&*compositor, &rest, &mut out)
            }
        }
        "outputs" => outputs::run_outputs(&rest, &mut out),
        "state" => watch::run_state(&*compositor, &mut out),
        "defaults" => apply::run_defaults(&*compositor, &mut out),
        "session" => apply::run_session(&mut out),
        "schema" => schema::run_schema(&mut out),
        "binds" => legend::run_binds(&rest, &mut out),
        "environment" => session::run_environment(&rest, Path::new("/proc"), &mut out),
        "plugins" => config_plugins::run_plugins(&*compositor, &rest, &mut out),
        "-h" | "--help" | "help" => {
            usage();
            Ok(())
        }
        other => Err(format!("unknown verb {other:?}")),
    };
    // Flush before reporting, so a verb that printed a partial result and
    // then failed still shows what it managed.
    let _ = out.flush();
    if let Err(err) = result {
        eprintln!("redku-wm-hyprland: {err}");
        std::process::exit(1);
    }
}
