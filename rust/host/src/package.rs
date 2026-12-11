//! Package management verb, mirroring `ryoku/cli/internal/host/package.go`.
//! The pkg verb provides package management operations but is not yet ported.

use crate::app::App;

/// The package verb handler.
/// Returns "not yet ported" for all subcommands until the full implementation lands.
pub fn package(app: &mut App, _args: &[String]) -> i32 {
    app.write_stderr_line("redku-host: the pkg command is not yet ported to the Rust host");
    1
}
