//! Shared exit codes for the `redku-host` CLI, mirroring the Go `host`
//! package's `Exit*` constants byte for byte: 0 success/true, 1 failure,
//! 2 usage, 3 false, 4 absent, 5 not provided, 127 command not found.

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_FALSE: i32 = 3;
pub const EXIT_ABSENT: i32 = 4;
pub const EXIT_NOT_PROVIDED: i32 = 5;
