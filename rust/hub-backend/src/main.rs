//! redku-hub: the backend for the Redku Settings GUI. The frontend
//! shells out to it the same way the rest of the desktop talks to
//! redku-shell: a subcommand prints data on stdout or mutates persisted
//! state. Mirrors `ryoku/hub/backend/main.go` dispatch and usage.

mod appentries;
mod apps;
mod clipboard;
mod config;
mod cpu;
mod daemonclient;
mod desktop;
mod gpu;
mod keybinds;
mod lighting;
mod lock;
mod matugen;
mod outputs;
mod palettebridge;
mod paths;
mod privileged;
mod profile;
mod reloadcover;
mod rice;
mod shellpref;
mod starship;
#[cfg(test)]
mod test_support;
mod wifi;
mod wm;

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rest: Vec<String> = args.iter().skip(2).cloned().collect();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if args.len() < 2 {
        usage();
        std::process::exit(2);
    }
    let result: Result<(), String> = match args[1].as_str() {
        "keybinds" => keybinds::print_keybinds(&mut out),
        "apps" => {
            if rest.first().map(String::as_str) == Some("entries") {
                appentries::run_app_entries(&rest[1..], &mut out)
            } else {
                apps::print_apps(&mut out)
            }
        }
        "config" => run_config(&rest),
        "shell" => shellpref::run_shell_pref(&rest, &mut out),
        "desktop" => desktop::run_desktop(&rest, &mut out),
        "wm" => wm::run_wm(&rest, &mut out),
        "outputs" => outputs::run_outputs(&rest, &mut out),
        "lock" => lock::run_lock(&rest, &mut out),
        "gpu" => gpu::run_gpu(&rest, &mut out),
        "cpu" => cpu::run_cpu(&rest, &mut out),
        "lighting" => lighting::run_lighting(&rest, &mut out),
        "rice" => rice::run_rice(&rest, &mut out),
        "starship" => starship::run_starship(&rest, &mut out),
        "profile" => profile::run_profile(&rest, &mut out),
        "matugen" => matugen::run_matugen_cmd(&rest, &mut out),
        "reload-cover" => reloadcover::run_reload_cover(&rest, &mut out),
        "palette-bridge" => palettebridge::run_palette_bridge(&rest, &mut out),
        "clipboard" => clipboard::run_clipboard(&rest, &mut out),
        "wifi" => {
            let mut stdin = std::io::stdin();
            match wifi::run_wifi(&rest, &mut stdin, &mut out) {
                Ok(()) => Ok(()),
                Err(err) => {
                    let _ = out.flush();
                    eprintln!("redku-hub: {err}");
                    let code = if matches!(
                        err,
                        wifi::WifiError::DaemonDown | wifi::WifiError::JoinNotRun(_)
                    ) {
                        wifi::WIFI_EXIT_DAEMON_DOWN
                    } else {
                        1
                    };
                    std::process::exit(code);
                }
            }
        }
        _ => {
            usage();
            std::process::exit(2);
        }
    };
    let _ = out.flush();
    if let Err(err) = result {
        eprintln!("redku-hub: {err}");
        std::process::exit(1);
    }
}

fn run_config(args: &[String]) -> Result<(), String> {
    let Some(verb) = args.first() else {
        return Err("config needs get|set".to_string());
    };
    match verb.as_str() {
        "get" => {
            let Some(key) = args.get(1) else {
                return Err("config get needs a key".to_string());
            };
            match config::config_get(key) {
                Some(value) => {
                    println!("{value}");
                    Ok(())
                }
                None => Err(format!("unknown config key: {key}")),
            }
        }
        "set" => {
            if args.len() < 3 {
                return Err("config set needs a key and value".to_string());
            }
            config::config_set(&args[1], &args[2])
        }
        _ => Err("config needs get|set".to_string()),
    }
}

fn usage() {
    eprintln!("usage:");
    eprintln!("  redku-hub keybinds");
    eprintln!("  redku-hub config get <key>");
    eprintln!("  redku-hub config set <key> <value>");
    eprintln!("  redku-hub shell get|set|loaders <fish|bash|zsh>");
    eprintln!("  redku-hub desktop get|defaults|cursors|icons|layouts");
    eprintln!("  redku-hub desktop icon-theme [set <theme>|apply]");
    eprintln!("  redku-hub desktop variants <layout>");
    eprintln!("  redku-hub desktop save|preview <json>");
    eprintln!("  redku-hub desktop restore");
    eprintln!("  redku-hub desktop set-rebind <default> <chosen>");
    eprintln!("  redku-hub desktop plugins list");
    eprintln!("  redku-hub desktop plugins rebuild [--all|--stale] [--checkout <dir>] [<id>...]");
    eprintln!("  redku-hub desktop plugins add [--inspect] <git-url> [<plugin>...]");
    eprintln!("  redku-hub desktop plugins remove <id>");
    eprintln!("  redku-hub wifi connect <ssid>   (passphrase on stdin)");
    eprintln!("  redku-hub wm list");
    eprintln!("  redku-hub wm preview <name>");
    eprintln!("  redku-hub outputs [list]");
    eprintln!("  redku-hub outputs apply <json>");
    eprintln!("  redku-hub outputs profiles");
    eprintln!("  redku-hub outputs save <name> <json>");
    eprintln!("  redku-hub outputs load|rm <name>");
    eprintln!("  redku-hub lock list");
    eprintln!("  redku-hub lock set <slug>");
    eprintln!("  redku-hub gpu caps|mode");
    eprintln!("  redku-hub gpu tune caps|get");
    eprintln!("  redku-hub gpu tune set <gpu> <id> <value>");
    eprintln!("  redku-hub gpu tune reset [<gpu>]");
    eprintln!("  redku-hub cpu caps [<profile>]");
    eprintln!("  redku-hub cpu active");
    eprintln!("  redku-hub cpu set <scope> <id> <value>");
    eprintln!("  redku-hub lighting state|scan|enable|disable|apply");
    eprintln!("  redku-hub lighting set <device> <json>");
    eprintln!("  redku-hub lighting follow <device>|--all on|off");
    eprintln!("  redku-hub lighting accent [#RRGGBB]");
    eprintln!("  redku-hub lighting save|release <device>");
    eprintln!("  redku-hub palette-bridge status|install|service|integration|doctor [<source>]");
    eprintln!("  redku-hub rice list|preflight|capture|apply|restore|save|fork|delete|import|setwall|files|export");
    eprintln!("  redku-hub rice capture [--force] <name> [all|layer ...]");
    eprintln!("  redku-hub starship list|get|set <layout>|palette <fixed|wallpaper>");
    eprintln!("  redku-hub reload-cover import <path>");
    eprintln!("  redku-hub reload-cover prune [<managed-path>]");
    eprintln!("  redku-hub clipboard stats|prune");
}
