//! redku-wm-hyprland: the Hyprland half of the window-manager seam, and
//! the only program allowed to run hyprctl, read
//! HYPRLAND_INSTANCE_SIGNATURE or write Hyprland's config. Mirrors
//! `ryoku/wm/hyprland` (Go), module for module.
//!
//! ```text
//! caps | act <id> [args] | watch [kinds...] | apply <store> [--preview]
//! outputs <file> | state | defaults | session | schema | binds [store]
//! environment <pid> | locks | plugins <verb> | workspace <cmd> [args]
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
mod locks;
mod outputs;
mod query;
mod schema;
mod session;
mod watch;
mod watch_state;
mod workspace;

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use session::Compositor;

fn usage() {
    eprint!(
        "redku-wm-hyprland: the Hyprland window-manager provider\n\n  caps             capability manifest (JSON)\n  act <id> [args]  perform a neutral action\n  state            one state snapshot (JSON)\n  session          the wayland-session desktop entry\n  schema           exclusive settings rows the Hub renders (JSON)\n  binds [store]    compositor-exclusive keybinds the cheatsheet lists (JSON)\n  watch            stream state frames (newline-delimited JSON)\n  apply <store>    write the compositor config from the neutral store\n  outputs <file>   apply an output layout from the neutral display store\n  environment <pid> export this provider's session handle (NUL-delimited)\n  locks            keyboard lock flags (JSON)\n  plugins <verb>   list | inspect | rebuild [--stale] | sync | add | remove\n  workspace <cmd>  desktop | focus <slot> | move <slot> | movesilent <slot> | hide | scratch\n\nConsumers should go through wm.Client rather than exec this directly.\n"
    );
}

/// The verb and its arguments. Installed under the neutral name
/// `redku-workspace` (the package symlinks the binary), the same program is
/// the workspace verb, so keybinds name no compositor.
fn invocation(args: &[String]) -> (String, Vec<String>) {
    let installed_as = args
        .first()
        .and_then(|path| Path::new(path).file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if installed_as == "redku-workspace" {
        return (
            "workspace".to_string(),
            args.get(1..).map(|rest| rest.to_vec()).unwrap_or_default(),
        );
    }
    (
        args.get(1).cloned().unwrap_or_default(),
        args.get(2..).map(|rest| rest.to_vec()).unwrap_or_default(),
    )
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (verb, rest) = invocation(&args);
    if verb.is_empty() {
        usage();
        std::process::exit(2);
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let compositor: Arc<dyn Compositor> = Arc::new(session::HyprctlCompositor);
    let result: Result<(), String> = match verb.as_str() {
        "caps" => caps::run_caps(&*compositor, &mut out),
        "act" => act::run_act(&*compositor, &act::RealHooks, &rest, &mut out),
        "watch" => watch::run_watch(&*compositor, &rest, &mut out),
        "apply" => {
            if rest.is_empty() {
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
        "locks" => locks::run_locks(&*compositor, &mut out),
        "plugins" => config_plugins::run_plugins(&*compositor, &rest, &mut out),
        "workspace" => {
            let mut err = std::io::stderr();
            let code = workspace::run(&*compositor, &rest, &mut out, &mut err);
            let _ = out.flush();
            std::process::exit(code);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn invocation_reads_provider_verbs_and_the_neutral_symlink_name() {
        assert_eq!(
            invocation(&args(&["redku-wm-hyprland", "workspace", "focus", "3"])),
            ("workspace".to_string(), args(&["focus", "3"]))
        );
        assert_eq!(
            invocation(&args(&["/usr/bin/redku-workspace", "focus", "3"])),
            ("workspace".to_string(), args(&["focus", "3"]))
        );
        assert_eq!(
            invocation(&args(&["redku-wm-hyprland", "caps"])),
            ("caps".to_string(), Vec::<String>::new())
        );
        assert_eq!(
            invocation(&args(&["redku-wm-hyprland"])),
            (String::new(), Vec::<String>::new())
        );
    }
}
