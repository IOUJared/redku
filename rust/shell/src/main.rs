//! redku-shell: single control plane for the desktop shell. As
//! `redku-shell daemon` it supervises the Quickshell components, brings
//! up helpers, and owns one Unix socket. As `redku-shell <command>` it
//! forwards that command to the daemon; Hyprland keybinds use this form.

mod bar_anchors;
mod battery;
mod client;
mod clipboard;
mod daemon;
mod dbus_services;
mod dispatch;
mod event_wake;
mod input;
mod lifecycle;
mod lockkeys;
mod media;
mod network;
mod nightlight;
mod settings;
mod settings_watch;
mod theming;
mod topics;

fn usage() {
    eprintln!("usage:");
    eprintln!("  redku-shell daemon");
    eprintln!("  redku-shell <launcher|overview|clipboard|settings|quicksettings|notifications|cheatsheet|screenshot>");
    eprintln!("  redku-shell menu <app-launcher|quick-settings|screenshot>");
    eprintln!("  redku-shell plugin <id>");
    eprintln!("  redku-shell lock");
    eprintln!("  redku-shell suspend");
    eprintln!("  redku-shell theme [<scheme>|catalog]");
    eprintln!("  redku-shell wallpaper [set <path>]");
    eprintln!("  redku-shell gtk apply <light|dark>");
    eprintln!("  redku-shell voice");
    eprintln!(
        "  redku-shell bar <list|catalog|move|show|hide|set|position|form|defaults|settings>"
    );
    eprintln!("  redku-shell powerprofiles <state|set PROFILE>");
    eprintln!("  redku-shell <reload|status|ping|quit>");
}

fn main() {
    // Before anything else: strip Quickshell's inherited crash-recovery
    // handles so every qs we spawn honours its -c config.
    lifecycle::scrub_quickshell_crash_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        std::process::exit(2);
    }
    if args[0] == "daemon" {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        if let Err(err) = runtime.block_on(daemon::run_daemon()) {
            eprintln!("redku-shell: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args[0] == "theme" && args.len() == 2 && args[1] == "catalog" {
        // Static catalog, larger than the daemon's socket reply: print
        // locally without a round trip.
        println!("{}", theming::theme_catalog_json());
        return;
    }
    if args[0] == "matugen-preview" && args.len() == 2 {
        if let Err(err) = theming::matugen_preview(&args[1]) {
            eprintln!("redku-shell: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args[0] == "icons" {
        std::process::exit(theming::run_icons(&args[1..]));
    }
    if args[0] == "no-display-entries" {
        std::process::exit(theming::run_no_display_entries());
    }
    if args[0] == "browser-host" {
        std::process::exit(theming::run_browser_host());
    }
    if let Err(err) = client::send_command(&args.join(" ")) {
        eprintln!("redku-shell: {err}");
        // A compositor exec bind discards stderr, so a failed keypress must
        // still surface. Only a transport failure means the daemon is down;
        // a daemon-side error keeps its own message instead of falsely
        // claiming the daemon is not running.
        if is_surface_verb(&args[0]) {
            let message = failure_toast(&err);
            let _ = std::process::Command::new("notify-send")
                .args(["-a", "Redku", "Redku", &message])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
        std::process::exit(1);
    }
}

fn failure_toast(err: &str) -> String {
    if err.starts_with("daemon not reachable") || err.starts_with("no reply from the daemon") {
        "Shell daemon is not running".to_string()
    } else {
        let short: String = err.chars().take(160).collect();
        format!("Shell command failed: {short}")
    }
}

fn is_surface_verb(verb: &str) -> bool {
    matches!(
        verb,
        "launcher"
            | "clipboard"
            | "power"
            | "overview"
            | "settings"
            | "quicksettings"
            | "cheatsheet"
            | "voice"
            | "lock"
            | "wallpaper"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_verbs_are_visible_on_daemon_failure() {
        for verb in ["launcher", "clipboard", "power", "overview", "settings"] {
            assert!(is_surface_verb(verb), "{verb}");
        }
        assert!(!is_surface_verb("ping"));
        assert!(is_surface_verb("cheatsheet"));
        assert!(is_surface_verb("wallpaper"));
    }

    #[test]
    fn daemon_errors_are_not_reported_as_a_dead_daemon() {
        let transport = failure_toast("daemon not reachable at /run/user/1000/redku-shell.sock");
        assert_eq!(transport, "Shell daemon is not running");
        assert_eq!(
            failure_toast("no reply from the daemon: broken pipe"),
            "Shell daemon is not running"
        );
        let daemon_err = failure_toast("err hub: redku-hub-ui is not installed");
        assert!(!daemon_err.contains("not running"), "{daemon_err}");
        assert!(
            daemon_err.contains("redku-hub-ui is not installed"),
            "{daemon_err}"
        );
    }
}
