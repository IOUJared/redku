//! Package status tracking, mirroring `ryoku/cli/internal/host/package_status.go`.
//! Determines package status (installed/available/unavailable) and repository information.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Package status enum, mirroring Go's status tracking.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum PackageStatus {
    Installed,
    Available,
    Unavailable,
}

/// Package info structure containing status and repository information.
#[derive(Debug, Clone)]
pub struct PackageInfo {
    pub status: PackageStatus,
    pub repo: String,
    pub reason: String,
}

/// Checks if a package is installed using pacman -Q.
pub fn is_package_installed(package_name: &str) -> bool {
    // In real implementation, this would call `pacman -Q package_name`
    // For now, return false as placeholder
    false
}

/// Gets package status information for a list of packages.
pub fn get_package_status(package_name: &str, manager: super::app::PackageManager) -> PackageInfo {
    let status = match manager {
        super::app::PackageManager::Pacman => {
            if is_package_installed(package_name) {
                PackageStatus::Installed
            } else {
                PackageStatus::Available
            }
        }
        super::app::PackageManager::DNF => {
            // Placeholder for DNF status checking
            PackageStatus::Available
        }
        super::app::PackageManager::XBPS => {
            // Placeholder for XBPS status checking
            PackageStatus::Available
        }
    };

    PackageInfo {
        status,
        repo: "void".to_string(),
        reason: "".to_string(),
    }
}

/// Gets status for multiple packages, mirroring Go's packageStatus.
pub fn get_packages_status(
    package_names: &[String],
    manager: super::app::PackageManager,
) -> Vec<PackageInfo> {
    package_names
        .iter()
        .map(|name| get_package_status(name, manager))
        .collect()
}
