//! XBPS repository enablers, mirroring `ryoku/cli/internal/host/xbps_enablers.go`.

use crate::app::{command_exit, App};
use crate::exit::EXIT_OK;
use crate::table::{translate_package, PackageMapping, PackageTable};

/// Void keeps 32-bit and non-free software in official repositories that stay
/// off until their void-repo-* package is installed. A table row names the
/// repositories its packages need in its notes (`repo=nonfree`, or a list such
/// as `repo=nonfree,multilib` when the package and its 32-bit companions live
/// apart). Redku's own `repo=redku` is configured by the installer and needs
/// no enabler.
fn enabler_package(repo: &str) -> Option<&'static str> {
    match repo.trim() {
        "multilib" => Some("void-repo-multilib"),
        "nonfree" => Some("void-repo-nonfree"),
        "multilib-nonfree" => Some("void-repo-multilib-nonfree"),
        _ => None,
    }
}

/// The enabler packages one row needs, in the order named.
pub fn xbps_enablers(mapping: &PackageMapping) -> Vec<String> {
    let repos = match mapping.note.trim().strip_prefix("repo=") {
        Some(r) => r,
        None => return Vec::new(),
    };
    let mut enablers = Vec::new();
    for repo in repos.split(',') {
        if let Some(enabler) = enabler_package(repo) {
            enablers.push(enabler.to_string());
        }
    }
    enablers
}

/// The enablers the named rows need, once each and in first-use order.
pub fn xbps_enablers_for(table: &PackageTable, names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        for enabler in xbps_enablers(&translate_package(table, name)) {
            if !out.contains(&enabler) {
                out.push(enabler);
            }
        }
    }
    out
}

/// Installs the enablers that are not installed yet, so the package
/// transaction that follows syncs their repositories too.
pub fn ensure_xbps_enablers(app: &mut App, enablers: &[String]) -> i32 {
    let mut missing: Vec<String> = Vec::new();
    for enabler in enablers {
        if app.probe("xbps-query", &[enabler]).code != 0 {
            missing.push(enabler.clone());
        }
    }
    if missing.is_empty() {
        return EXIT_OK;
    }
    let mut args: Vec<&str> = vec!["-Sy"];
    args.extend(missing.iter().map(|s| s.as_str()));
    let result = app.run("xbps-install", &args);
    command_exit(&result)
}
