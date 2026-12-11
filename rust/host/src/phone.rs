//! Phone management verb, mirroring `ryoku/cli/internal/host/phone.go`.
//! The phone verb provides phone management operations.

use crate::app::App;
use crate::exit::{EXIT_OK, EXIT_USAGE};

/// The phone verb handler.
/// Returns "not yet ported" for all subcommands until the full implementation lands.
pub fn phone(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return app.failf("phone: missing subcommand", &[]);
    }

    let subcommand = &args[0];
    match subcommand.as_str() {
        "status" => phone_status(app),
        "enable" | "disable" => phone_enable_disable(app, subcommand),
        "plan-enable" | "plan-disable" => phone_plan_enable_disable(app, subcommand),
        _ => app.failf("phone: unknown subcommand {}", &[subcommand]),
    }
}

/// Implements phone status subcommand.
fn phone_status(app: &mut App) -> i32 {
    app.write_stdout_line("phone status not implemented yet");
    EXIT_OK
}

/// Implements phone enable/disable subcommand.
fn phone_enable_disable(app: &mut App, command: &str) -> i32 {
    app.write_stderr_line(&format!(
        "redku-host: the {} command is not yet ported to the Rust host",
        command
    ));
    1
}

/// Implements phone plan-enable/plan-disable subcommand.
fn phone_plan_enable_disable(app: &mut App, command: &str) -> i32 {
    app.write_stderr_line(&format!(
        "redku-host: the {} command is not yet ported to the Rust host",
        command
    ));
    1
}
