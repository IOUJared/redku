//! Service management verb, mirroring `ryoku/cli/internal/host/service.go`.
//! The svc verb provides service management operations.

use crate::app::App;
use crate::exit::{EXIT_OK, EXIT_USAGE};

/// The service verb handler.
/// Returns "not yet ported" for all subcommands until the full implementation lands.
pub fn svc(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return app.failf("svc: missing subcommand", &[]);
    }

    let subcommand = &args[0];
    match subcommand.as_str() {
        "reconcile" => svc_reconcile(app, &args[1..]),
        "start" | "stop" | "restart" | "try-restart" | "reload" | "is-active" | "is-enabled"
        | "enable" | "disable" | "kill" | "reset-failed" | "failed" => {
            app.write_stderr_line("redku-host: the svc command is not yet ported to the Rust host");
            1
        }
        _ => app.failf("svc: unknown subcommand {}", &[subcommand]),
    }
}

/// Implements svc reconcile subcommand.
fn svc_reconcile(app: &mut App, args: &[String]) -> i32 {
    // Placeholder implementation
    app.write_stdout_line("svc reconcile not implemented yet");
    EXIT_OK
}
