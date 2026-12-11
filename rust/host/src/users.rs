//! Users management verb, mirroring `ryoku/cli/internal/host/users.go`.
//! The users verb provides user management operations.

use crate::app::App;
use crate::exit::{EXIT_OK, EXIT_USAGE};

/// The users verb handler.
/// Returns "not yet ported" for all subcommands until the full implementation lands.
pub fn users(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return app.failf("users: missing subcommand", &[]);
    }

    let subcommand = &args[0];
    match subcommand.as_str() {
        "list" => users_list(app),
        "caps" => users_caps(app),
        "add" => users_add(app, &args[1..]),
        "delete" => users_delete(app, &args[1..]),
        "set-role" => users_set_role(app, &args[1..]),
        "set-perms" => users_set_perms(app, &args[1..]),
        "set-password" => users_set_password(app, &args[1..]),
        "set-limit" => users_set_limit(app, &args[1..]),
        _ => app.failf("users: unknown subcommand {}", &[subcommand]),
    }
}

/// Implements users list subcommand.
fn users_list(app: &mut App) -> i32 {
    app.write_stdout_line("users list not implemented yet");
    EXIT_OK
}

/// Implements users caps subcommand.
fn users_caps(app: &mut App) -> i32 {
    app.write_stdout_line("users caps not implemented yet");
    EXIT_OK
}

/// Implements users add subcommand.
fn users_add(app: &mut App, args: &[String]) -> i32 {
    app.write_stderr_line("redku-host: the users add command is not yet ported to the Rust host");
    1
}

/// Implements users delete subcommand.
fn users_delete(app: &mut App, args: &[String]) -> i32 {
    app.write_stderr_line(
        "redku-host: the users delete command is not yet ported to the Rust host",
    );
    1
}

/// Implements users set-role subcommand.
fn users_set_role(app: &mut App, args: &[String]) -> i32 {
    app.write_stderr_line(
        "redku-host: the users set-role command is not yet ported to the Rust host",
    );
    1
}

/// Implements users set-perms subcommand.
fn users_set_perms(app: &mut App, args: &[String]) -> i32 {
    app.write_stderr_line(
        "redku-host: the users set-perms command is not yet ported to the Rust host",
    );
    1
}

/// Implements users set-password subcommand.
fn users_set_password(app: &mut App, args: &[String]) -> i32 {
    app.write_stderr_line(
        "redku-host: the users set-password command is not yet ported to the Rust host",
    );
    1
}

/// Implements users set-limit subcommand.
fn users_set_limit(app: &mut App, args: &[String]) -> i32 {
    app.write_stderr_line(
        "redku-host: the users set-limit command is not yet ported to the Rust host",
    );
    1
}
