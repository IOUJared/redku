//! Package management verb, mirroring `ryoku/cli/internal/host/package.go`.
//! The pkg verb provides package management operations.

use crate::app::{App, PackageManager};
use crate::exit::{EXIT_OK, EXIT_USAGE};
use crate::table::PackageTable;

/// The package verb handler.
/// Dispatches to subcommands: advice, installed-at, status, why, etc.
pub fn package(app: &mut App, args: &[String]) -> i32 {
    // Handle --overlay argument and get remaining args
    let (remaining_args, overlay_set) = package_overlay_args(app, args);
    if !overlay_set {
        return app.failf("pkg: invalid arguments", &[]);
    }

    if remaining_args.is_empty() {
        return app.failf("pkg: missing subcommand", &[]);
    }

    let subcommand = &remaining_args[0];
    match subcommand.as_str() {
        "advice" => package_advice(app, &remaining_args[1..]),
        "installed-at" => package_installed_at(app, &remaining_args[1..]),
        "status" => package_status(app, &remaining_args[1..]),
        "why" => package_why(app, &remaining_args[1..]),
        _ => app.failf("pkg: unknown subcommand {}", &[subcommand]),
    }
}

/// Handles the --overlay argument, mirroring Go's packageOverlayArgs.
/// Returns (remaining_args, success) where success is false if parsing failed.
fn package_overlay_args(app: &mut App, args: &[String]) -> (Vec<String>, bool) {
    let mut remaining = Vec::new();
    let mut i = 0;

    while i < args.len() {
        if args[i] == "--overlay" {
            if i + 1 >= args.len() || args[i + 1].is_empty() {
                return (Vec::new(), false);
            }
            app.set_overlay(args[i + 1].clone());
            i += 2;
        } else {
            remaining.push(args[i].clone());
            i += 1;
        }
    }

    (remaining, true)
}

/// Implements pkg advice subcommand, mirroring Go's InstallAdvice.
fn package_advice(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return app.failf("pkg advice: missing package names", &[]);
    }

    let manager = match app.package_manager() {
        Ok(m) => m,
        Err(e) => return app.failf("{}", &[&e]),
    };

    let advice = match manager {
        PackageManager::Pacman => {
            format!("sudo pacman -S {}", args.join(" "))
        }
        PackageManager::DNF => {
            // For DNF, use fedora table for translations
            let table = match app.fedora_table_with_overlay() {
                Ok(t) => t,
                Err(_) => {
                    // Fall back to void table
                    match app.xbps_table_with_overlay() {
                        Ok(t) => t,
                        Err(_) => PackageTable::new(),
                    }
                }
            };

            // Simple translation: use first name if mapped, otherwise original
            let translated: Vec<String> = args
                .iter()
                .map(|name| {
                    if let Some(mapping) = table.get(name) {
                        if !mapping.names.is_empty() {
                            mapping.names[0].clone()
                        } else {
                            name.clone()
                        }
                    } else {
                        name.clone()
                    }
                })
                .collect();

            format!("sudo dnf install {}", translated.join(" "))
        }
        PackageManager::XBPS => {
            // For XBPS, use xbps table for translations
            let table = match app.xbps_table_with_overlay() {
                Ok(t) => t,
                Err(_) => PackageTable::new(),
            };

            // Simple translation: use first name if mapped, otherwise original
            let translated: Vec<String> = args
                .iter()
                .map(|name| {
                    if let Some(mapping) = table.get(name) {
                        if !mapping.names.is_empty() {
                            mapping.names[0].clone()
                        } else {
                            name.clone()
                        }
                    } else {
                        name.clone()
                    }
                })
                .collect();

            format!("sudo xbps-install -S {}", translated.join(" "))
        }
    };

    app.write_stdout_line(&advice);
    EXIT_OK
}

/// Implements pkg installed-at subcommand, mirroring Go's packageInstalledAt.
fn package_installed_at(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 {
        return app.failf("pkg installed-at: exactly one package name required", &[]);
    }

    let package_name = &args[0];
    match app.package_installed_at(package_name) {
        Some(date) => {
            app.write_stdout_line(&date);
            EXIT_OK
        }
        None => app.failf(
            "pkg installed-at: package {} not found in pacman log",
            &[package_name],
        ),
    }
}

/// Implements pkg status subcommand, mirroring Go's packageStatus.
fn package_status(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return app.failf("pkg status: missing package names", &[]);
    }

    let manager = match app.package_manager() {
        Ok(m) => m,
        Err(e) => return app.failf("{}", &[&e]),
    };

    // Get package status information
    let statuses = crate::package_status::get_packages_status(args, manager);

    // Output in format: name<TAB>status<TAB>repo<TAB>reason
    for (i, package) in args.iter().enumerate() {
        let status = &statuses[i];
        let status_str = match status.status {
            crate::package_status::PackageStatus::Installed => "installed",
            crate::package_status::PackageStatus::Available => "available",
            crate::package_status::PackageStatus::Unavailable => "unavailable",
        };

        app.write_stdout_line(&format!(
            "{}\t{}\t{}\t{}",
            package, status_str, status.repo, status.reason
        ));
    }

    EXIT_OK
}

/// Implements pkg why subcommand, mirroring Go's dnfPackageWhy for DNF.
fn package_why(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 {
        return app.failf("pkg why: exactly one package name required", &[]);
    }

    let manager = match app.package_manager() {
        Ok(m) => m,
        Err(e) => return app.failf("{}", &[&e]),
    };

    match manager {
        PackageManager::Pacman => {
            // Pacman doesn't support why, returns false (exit 3)
            3
        }
        PackageManager::DNF => {
            // Placeholder for DNF why implementation
            app.write_stdout_line("dnf why not implemented yet");
            EXIT_OK
        }
        PackageManager::XBPS => {
            // Placeholder for XBPS why implementation
            app.write_stdout_line("xbps why not implemented yet");
            EXIT_OK
        }
    }
}
