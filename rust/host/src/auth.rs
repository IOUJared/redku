//! The `auth` verb, mirroring `ryoku/cli/internal/host/auth.go` (`Auth`,
//! `fingerprintStatus`, `setFingerprintPAM`, `readPAM`,
//! `fingerprintModulePresent`, `fingerprintTarget`): a `fingerprint` subcommand
//! that reports and edits the PAM stacks carrying Redku's fingerprint module.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app::{command_exit, App};
use crate::exit::{EXIT_OK, EXIT_USAGE};

/// The PAM line the fingerprint module is enabled with, byte-for-byte Go's
/// `fingerprintPAMLine`.
const FINGERPRINT_PAM_LINE: &str = "auth        sufficient    pam_fprintd_grosshack.so";

/// The PAM services the fingerprint module targets, in Go's order.
const FINGERPRINT_PAM_TARGETS: [&str; 3] = ["sudo", "sddm", "polkit-1"];

/// The JSON body of `auth fingerprint status`, mirroring Go's
/// `fingerprintStatus`. `targets` is a sorted map so the emitted key order
/// matches Go's `encoding/json`.
#[derive(Serialize, Deserialize)]
struct FingerprintStatus {
    supported: bool,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    reason: String,
    targets: BTreeMap<String, bool>,
}

/// The `auth` verb. `args[0]` is the verb itself, so `args[1]` is the
/// subcommand (`fingerprint`), exactly as Go's `Execute` strips the verb and
/// passes `args[1:]` to `Auth`.
pub fn auth_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() < 3 || args[1] != "fingerprint" {
        return EXIT_USAGE;
    }
    match args[2].as_str() {
        "status" => {
            if args.len() != 3 {
                return EXIT_USAGE;
            }
            fingerprint_status(app)
        }
        "set" => {
            if args.len() != 5
                || !fingerprint_target(&args[3])
                || (args[4] != "on" && args[4] != "off")
            {
                return EXIT_USAGE;
            }
            if app.uid() != 0 {
                return command_exit(&app.run(
                    "pkexec",
                    &[
                        "redku-host",
                        "auth",
                        "fingerprint",
                        "set",
                        args[3].as_str(),
                        args[4].as_str(),
                    ],
                ));
            }
            set_fingerprint_pam(app, args[3].as_str(), args[4] == "on")
        }
        _ => EXIT_USAGE,
    }
}

fn fingerprint_status(app: &mut App) -> i32 {
    let supported = fingerprint_module_present(app);
    let mut status = FingerprintStatus {
        supported,
        reason: String::new(),
        targets: BTreeMap::new(),
    };
    if !supported {
        status.reason = redku_i18n::t(
            "Fingerprint authentication integration is not installed on this edition.",
        )
        .to_string();
    }
    for target in FINGERPRINT_PAM_TARGETS {
        let enabled = match read_pam(app, target) {
            Ok(read) => String::from_utf8_lossy(&read.body).contains("pam_fprintd_grosshack"),
            Err(_) => false,
        };
        status.targets.insert(target.to_string(), enabled);
    }
    // `FingerprintStatus` serializes infallibly (only bool/string/map fields),
    // so the Go encoder's error branch has no Rust equivalent.
    let json = serde_json::to_string(&status).expect("fingerprint status serializes");
    app.write_stdout_line(&json);
    EXIT_OK
}

fn set_fingerprint_pam(app: &mut App, target: &str, enabled: bool) -> i32 {
    if !fingerprint_module_present(app) {
        return app.failf(
            "%s",
            &[&redku_i18n::t(
                "Fingerprint authentication integration is not installed on this edition.",
            )],
        );
    }
    let path = PathBuf::from(app.pam_dir()).join(target);
    let path_text = path.to_string_lossy().into_owned();
    let read = match read_pam(app, target) {
        Ok(read) => read,
        Err(err) => return app.failf(redku_i18n::t("read %s: %v"), &[&path_text, &err]),
    };
    if read.vendor && !enabled {
        // The vendor stack carries no fingerprint line, so there is nothing
        // to undo.
        app.write_stdout_line(target);
        return EXIT_OK;
    }
    if !read.vendor {
        let backup = format!("{}.redku-fp-bak", path.display());
        if let Err(err) = write_file_with_mode(Path::new(&backup), &read.body, read.mode) {
            return app.failf(redku_i18n::t("back up %s: %v"), &[&path_text, &err]);
        }
    }

    let out = rebuild_stack(&read.body, enabled);
    if !enabled {
        let vendor_path = PathBuf::from(app.vendor_pam_dir()).join(target);
        if let Ok(vendor) = fs::read(&vendor_path) {
            if trim_suffix_newline(&vendor) == trim_suffix_newline(out.as_bytes()) {
                if let Err(err) = fs::remove_file(&path) {
                    return app.failf(redku_i18n::t("remove %s: %v"), &[&path_text, &err]);
                }
                app.write_stdout_line(target);
                return EXIT_OK;
            }
        }
    }
    if let Err(err) = write_file_with_mode(&path, out.as_bytes(), read.mode) {
        return app.failf(redku_i18n::t("write %s: %v"), &[&path_text, &err]);
    }
    app.write_stdout_line(target);
    EXIT_OK
}

/// A service's PAM stack, whether it came from the vendor directory, and the
/// file mode it should keep on rewrite. Mirrors Go's `readPAM` return shape.
struct PamRead {
    body: Vec<u8>,
    mode: u32,
    vendor: bool,
}

/// Reads a service's PAM stack. Newer packages (polkit 128) ship their stack
/// only in `/usr/lib/pam.d`, and PAM reads it whenever `/etc` has no file of
/// that name, so a missing `/etc` file is not a missing service.
fn read_pam(app: &App, target: &str) -> Result<PamRead, std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    let path = PathBuf::from(app.pam_dir()).join(target);
    let info = match fs::metadata(&path) {
        Ok(info) => info,
        Err(err) => {
            if err.kind() != ErrorKind::NotFound {
                return Err(err);
            }
            let vpath = PathBuf::from(app.vendor_pam_dir()).join(target);
            let vinfo = match fs::metadata(&vpath) {
                Ok(vinfo) => vinfo,
                // Go returns the /etc error here, not the vendor one.
                Err(_) => return Err(err),
            };
            let body = fs::read(&vpath)?;
            return Ok(PamRead {
                body,
                mode: vinfo.permissions().mode() & 0o777,
                vendor: true,
            });
        }
    };
    let body = fs::read(&path)?;
    Ok(PamRead {
        body,
        mode: info.permissions().mode() & 0o777,
        vendor: false,
    })
}

fn fingerprint_module_present(app: &App) -> bool {
    app.pam_module_paths()
        .iter()
        .any(|path| fs::metadata(path).map(|m| !m.is_dir()).unwrap_or(false))
}

fn fingerprint_target(target: &str) -> bool {
    FINGERPRINT_PAM_TARGETS.contains(&target)
}

/// Rebuilds a PAM stack with the fingerprint line added (enabled) or every
/// line mentioning the module removed, mirroring the body of Go's
/// `setFingerprintPAM`. The result always ends in exactly one newline.
fn rebuild_stack(body: &[u8], enabled: bool) -> String {
    let text = String::from_utf8_lossy(body).into_owned();
    let trimmed = text.strip_suffix('\n').unwrap_or(text.as_str());
    let mut filtered: Vec<&str> = Vec::with_capacity(trimmed.lines().count() + 1);
    if enabled {
        filtered.push(FINGERPRINT_PAM_LINE);
    }
    for line in trimmed.split('\n') {
        if !line.contains("pam_fprintd_grosshack") {
            filtered.push(line);
        }
    }
    format!("{}\n", filtered.join("\n"))
}

/// `body` with a single trailing `\n` removed, mirroring Go's
/// `strings.TrimSuffix(string(v), "\n")` for the vendor comparison.
fn trim_suffix_newline(body: &[u8]) -> &[u8] {
    body.strip_suffix(b"\n").unwrap_or(body)
}

/// Writes `body` to `path`, creating it with `mode` if absent and truncating
/// otherwise, mirroring Go's `os.WriteFile(path, body, mode)`.
fn write_file_with_mode(path: &Path, body: &[u8], mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true).mode(mode);
    let mut file = opts.open(path)?;
    file.write_all(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use crate::exit::EXIT_OK;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    /// Prepends the verb, so a test lists the Go `Auth` arguments verbatim.
    fn auth_args(sub: &[&str]) -> Vec<String> {
        std::iter::once("auth")
            .chain(sub.iter().copied())
            .map(String::from)
            .collect()
    }

    /// Writes `body` to `path` with an explicit mode, mirroring Go's
    /// `os.WriteFile(path, body, mode)` in the fixtures.
    fn write_mode(path: &Path, body: &[u8], mode: u32) {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true).mode(mode);
        let mut file = opts.open(path).expect("open fixture");
        file.write_all(body).expect("write fixture");
    }

    #[test]
    fn fingerprint_auth_status_and_set() {
        let dir = temp_dir("auth-status-set");
        let pam = dir.join("pam.d");
        fs::create_dir_all(&pam).expect("create pam dir");
        for target in FINGERPRINT_PAM_TARGETS {
            let body = format!("# {target}\nauth required pam_unix.so\n");
            write_mode(&pam.join(target), body.as_bytes(), 0o640);
        }
        let module = dir.join("pam_fprintd_grosshack.so");
        write_mode(&module, b"", 0o644);

        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_pam_dir(pam.to_string_lossy().into_owned());
        app.set_pam_module_paths(vec![module.to_string_lossy().into_owned()]);
        app.set_uid(0);

        assert_eq!(
            auth_verb(&mut app, &auth_args(&["fingerprint", "set", "sudo", "on"])),
            EXIT_OK
        );
        let body = fs::read_to_string(pam.join("sudo")).expect("read enabled PAM");
        assert!(body.starts_with(FINGERPRINT_PAM_LINE), "{body:?}");
        let backup = fs::read_to_string(format!("{}.redku-fp-bak", pam.join("sudo").display()))
            .expect("read backup");
        assert!(!backup.contains("pam_fprintd_grosshack"), "{backup:?}");

        stdout.clear();
        assert_eq!(
            auth_verb(&mut app, &auth_args(&["fingerprint", "status"])),
            EXIT_OK
        );
        let status: FingerprintStatus = serde_json::from_str(&stdout.text()).expect("status JSON");
        assert!(status.supported);
        assert!(status.targets["sudo"]);
        assert!(!status.targets["sddm"]);

        stdout.clear();
        assert_eq!(
            auth_verb(&mut app, &auth_args(&["fingerprint", "set", "sudo", "off"])),
            EXIT_OK
        );
        let body = fs::read_to_string(pam.join("sudo")).expect("read disabled PAM");
        assert!(!body.contains("pam_fprintd_grosshack"), "{body:?}");
    }

    #[test]
    fn fingerprint_auth_set_escalates_whole_operation() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        app.set_uid(1000);
        assert_eq!(
            auth_verb(
                &mut app,
                &auth_args(&["fingerprint", "set", "polkit-1", "on"])
            ),
            EXIT_OK
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(
            commands[0],
            "pkexec redku-host auth fingerprint set polkit-1 on"
        );
    }

    #[test]
    fn fingerprint_auth_status_reports_missing_integration() {
        let dir = temp_dir("auth-missing");
        let missing = temp_dir("auth-missing-mod").join("missing.so");
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_pam_dir(dir.to_string_lossy().into_owned());
        app.set_pam_module_paths(vec![missing.to_string_lossy().into_owned()]);
        assert_eq!(
            auth_verb(&mut app, &auth_args(&["fingerprint", "status"])),
            EXIT_OK
        );
        let status: FingerprintStatus = serde_json::from_str(&stdout.text()).expect("status JSON");
        assert!(!status.supported);
        assert!(!status.reason.is_empty());
    }

    // polkit 128 ships its stack only in the vendor directory (/usr/lib/pam.d),
    // which PAM reads when /etc has no file of that name. Turning fingerprint on
    // seeds /etc from it; turning it off hands the service back to the vendor file.
    #[test]
    fn fingerprint_auth_seeds_from_vendor_pam() {
        let dir = temp_dir("auth-seed");
        let etc = dir.join("etc");
        let vendor = dir.join("vendor");
        fs::create_dir_all(&etc).expect("create etc dir");
        fs::create_dir_all(&vendor).expect("create vendor dir");
        let stack = "#%PAM-1.0\nauth include system-auth\naccount include system-auth\n";
        write_mode(&vendor.join("polkit-1"), stack.as_bytes(), 0o644);
        let module = dir.join("pam_fprintd_grosshack.so");
        write_mode(&module, b"", 0o644);

        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_pam_dir(etc.to_string_lossy().into_owned());
        app.set_vendor_pam_dir(vendor.to_string_lossy().into_owned());
        app.set_pam_module_paths(vec![module.to_string_lossy().into_owned()]);
        app.set_uid(0);
        let seeded = etc.join("polkit-1");

        assert_eq!(
            auth_verb(
                &mut app,
                &auth_args(&["fingerprint", "set", "polkit-1", "off"])
            ),
            EXIT_OK
        );
        assert!(!seeded.exists(), "disabling created {}", seeded.display());

        assert_eq!(
            auth_verb(
                &mut app,
                &auth_args(&["fingerprint", "set", "polkit-1", "on"])
            ),
            EXIT_OK
        );
        let body = fs::read_to_string(&seeded).expect("read seeded PAM");
        assert_eq!(body, format!("{FINGERPRINT_PAM_LINE}\n{stack}"));
        let mode = fs::metadata(&seeded)
            .expect("stat seeded")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644);

        stdout.clear();
        assert_eq!(
            auth_verb(&mut app, &auth_args(&["fingerprint", "status"])),
            EXIT_OK
        );
        let status: FingerprintStatus = serde_json::from_str(&stdout.text()).expect("status JSON");
        assert!(status.targets["polkit-1"]);

        assert_eq!(
            auth_verb(
                &mut app,
                &auth_args(&["fingerprint", "set", "polkit-1", "off"])
            ),
            EXIT_OK
        );
        assert!(
            !seeded.exists(),
            "the /etc copy should be gone once it matches the vendor stack"
        );
        let v = fs::read_to_string(vendor.join("polkit-1")).expect("read vendor stack");
        assert_eq!(v, stack);
    }

    // An /etc copy carrying local edits is kept when fingerprint is turned off.
    #[test]
    fn fingerprint_auth_keeps_an_edited_pam_copy() {
        let dir = temp_dir("auth-edited");
        let etc = dir.join("etc");
        let vendor = dir.join("vendor");
        fs::create_dir_all(&etc).expect("create etc dir");
        fs::create_dir_all(&vendor).expect("create vendor dir");
        let stack = "#%PAM-1.0\nauth include system-auth\n";
        let edited = format!("{FINGERPRINT_PAM_LINE}\n{stack}session optional pam_local.so\n");
        write_mode(&vendor.join("polkit-1"), stack.as_bytes(), 0o644);
        write_mode(&etc.join("polkit-1"), edited.as_bytes(), 0o644);
        let module = dir.join("pam_fprintd_grosshack.so");
        write_mode(&module, b"", 0o644);

        let (mut app, _, _) = test_app(FakeRunner::new(), &[]);
        app.set_pam_dir(etc.to_string_lossy().into_owned());
        app.set_vendor_pam_dir(vendor.to_string_lossy().into_owned());
        app.set_pam_module_paths(vec![module.to_string_lossy().into_owned()]);
        app.set_uid(0);
        assert_eq!(
            auth_verb(
                &mut app,
                &auth_args(&["fingerprint", "set", "polkit-1", "off"])
            ),
            EXIT_OK
        );
        let body = fs::read_to_string(etc.join("polkit-1")).expect("read edited copy");
        assert_eq!(body, format!("{stack}session optional pam_local.so\n"));
    }
}
