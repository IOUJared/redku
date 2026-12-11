//! Install advice, mirroring `ryoku/cli/internal/host/advice.go`.

use crate::app::App;
use crate::detect::{detect_package_manager, PackageManager};
use crate::dnf;
use crate::package::xbps_table;
use crate::table::{translate_packages, PackageTable};

/// The install command for the package names this host can provide, naming
/// anything that has no package on this host. Mirrors Go's `InstallAdvice`.
pub fn install_advice(app: &mut App, names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let manager = match detect_package_manager(app) {
        Ok(m) => m,
        Err(_) => return String::new(),
    };
    match manager {
        PackageManager::Pacman => format!("sudo pacman -S {}", names.join(" ")),
        PackageManager::DNF => match dnf::fedora_table(app) {
            Ok(table) => translated_install_advice(
                &format!("sudo {} install", dnf::dnf_command(app)),
                &table,
                names,
            ),
            Err(_) => unavailable_advice(names),
        },
        PackageManager::XBPS => match xbps_table(app) {
            Ok(table) => translated_install_advice("sudo xbps-install -S", &table, names),
            Err(_) => unavailable_advice(names),
        },
    }
}

fn translated_install_advice(command: &str, table: &PackageTable, names: &[String]) -> String {
    let (translated, unavailable) = translate_packages(table, names);
    let mut parts: Vec<String> = Vec::new();
    if !translated.is_empty() {
        parts.push(format!("{command} {}", translated.join(" ")));
    }
    for name in &unavailable {
        parts.push(format!("{name} is not packaged for this system"));
    }
    parts.join("; ")
}

fn unavailable_advice(names: &[String]) -> String {
    names
        .iter()
        .map(|name| format!("{name} is not packaged for this system"))
        .collect::<Vec<_>>()
        .join("; ")
}
