//! Pacman log parsing, mirroring `ryoku/cli/internal/host/installedat.go`.
//! Reads pacman.log to determine when packages were installed.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Parses pacman log to find installation dates for packages.
pub fn parse_pacman_log(log_path: &str, package_name: &str) -> Option<String> {
    let file = File::open(log_path).ok()?;
    let reader = BufReader::new(file);

    // Look for lines like "[$timestamp] [ALPM] installed package-name (version)"
    for line in reader.lines() {
        let line = line.ok()?;
        if line.contains(&format!("installed {} ", package_name))
            || line.contains(&format!("installed {}-", package_name))
        {
            // Extract timestamp from format: "[2024-01-01 12:34:56]"
            if let Some(start) = line.find('[') {
                if let Some(end) = line[start..].find(']') {
                    let timestamp = &line[start + 1..start + end];
                    return Some(timestamp.to_string());
                }
            }
        }
    }

    None
}
