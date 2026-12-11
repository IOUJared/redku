//! Catalogue overlay handling, mirroring `ryoku/cli/internal/host/overlay.go`.
//!
//! The catalogue overlay names packages Redku's edition tables never list: a
//! package bundle maps its own Arch catalogue names to each edition in a table
//! of the same format. `pkg --overlay PATH` (or `REDKU_HOST_PKG_OVERLAY`)
//! lays it under the edition table, so Redku's own mapping wins and a name in
//! neither table keeps its identity fallback. The option crosses sudo, which
//! drops the environment.

use std::path::Path;

use crate::app::App;
use crate::table::{read_package_table, PackageTable};

/// Mirrors Go's `packageOverlayArgs`: returns the remaining args and whether
/// parsing succeeded. The overlay path is recorded on the app for the table
/// loads that follow within this invocation.
pub fn package_overlay_args(app: &mut App, args: &[String]) -> (Vec<String>, bool) {
    app.set_overlay(app.getenv("REDKU_HOST_PKG_OVERLAY"));
    if args.is_empty() || args[0] != "--overlay" {
        return (args.to_vec(), true);
    }
    if args.len() < 3 || args[1].is_empty() {
        return (Vec::new(), false);
    }
    app.set_overlay(args[1].clone());
    (args[2..].to_vec(), true)
}

/// Layers the recorded overlay under `table`, mirroring Go's `withOverlay`:
/// the edition table wins on conflict, a missing overlay warns and leaves the
/// edition table alone, a malformed one is an error.
pub fn with_overlay(
    app: &mut App,
    table: PackageTable,
    distribution: &str,
) -> Result<PackageTable, String> {
    let overlay_path = app.overlay().to_string();
    if overlay_path.is_empty() {
        return Ok(table);
    }
    if !Path::new(&overlay_path).exists() {
        app.write_stderr_line(&format!(
            "redku-host: warning: package overlay {overlay_path} is missing; using the edition table only"
        ));
        return Ok(table);
    }
    let overlay = read_package_table(&overlay_path, distribution)
        .map_err(|e| format!("package overlay: {e}"))?;
    let mut merged = overlay;
    for (name, mapping) in table {
        merged.insert(name, mapping);
    }
    Ok(merged)
}
