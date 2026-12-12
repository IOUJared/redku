//! Saved doctor dismissals, mirroring `doctor/dismissals.go`: a warn or
//! todo finding can be dismissed by its full check name, and the
//! dismissal expires when the status, detail or remedy changes beyond
//! whitespace.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DismissedFinding {
    #[serde(rename = "status")]
    pub status: String,
    #[serde(rename = "detail")]
    pub detail: String,
    #[serde(rename = "remedy", skip_serializing_if = "String::is_empty", default)]
    pub remedy: String,
}

pub(crate) type Dismissals = BTreeMap<String, DismissedFinding>;

pub(crate) fn dismissal_path() -> PathBuf {
    PathBuf::from(crate::sys::state_dir()).join("dismissed-findings.json")
}

pub(crate) fn load_dismissals() -> Result<Dismissals, String> {
    let path = dismissal_path();
    let body = match std::fs::read_to_string(&path) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Dismissals::new());
        }
        Err(err) => return Err(err.to_string()),
    };
    serde_json::from_str(&body).map_err(|err| err.to_string())
}

pub(crate) fn save_dismissals(saved: &Dismissals) -> Result<(), String> {
    // Go's MarshalIndent escapes <, > and &; serde_json does not.
    let body = serde_json::to_string_pretty(saved)
        .map_err(|err| err.to_string())?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    crate::sys::write_file_atomic(
        &dismissal_path().to_string_lossy(),
        &format!("{body}\n"),
        0o600,
    )
}

fn squash(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn dismissal_for(result: &super::RecResult) -> DismissedFinding {
    DismissedFinding {
        status: result.status.label().to_string(),
        detail: squash(&result.detail),
        remedy: squash(&result.remedy),
    }
}

pub(crate) fn dismissal_matches(saved: &Dismissals, name: &str, result: &super::RecResult) -> bool {
    (result.status == super::RecStatus::Warn || result.status == super::RecStatus::WouldFix)
        && saved.get(name) == Some(&dismissal_for(result))
}

pub(crate) fn run_with_dismissals(
    reconciler: &super::Reconciler,
    check_only: bool,
    saved: &Dismissals,
    hooks: &super::Hooks,
) -> super::RecResult {
    if saved.contains_key(&reconciler.name) {
        let result = (reconciler.run)(true, hooks);
        if dismissal_matches(saved, &reconciler.name, &result) {
            let mut result = result;
            result.status = super::RecStatus::Dismissed;
            return result;
        }
        if check_only {
            return result;
        }
    }
    (reconciler.run)(check_only, hooks)
}

/// Runs one `--dismiss`/`--restore`/`--dismissed` action and returns the
/// text the Go command prints, split by stream.
pub(crate) fn manage_dismissals(
    action: &str,
    name: &str,
    checks: &[super::Reconciler],
    want_json: bool,
    hooks: &super::Hooks,
) -> Result<super::DoctorOutput, String> {
    let mut saved = load_dismissals().map_err(|err| format!("read doctor dismissals: {err}"))?;
    match action {
        "list" => {
            let findings: Vec<super::Finding> = saved
                .iter()
                .map(|(name, finding)| super::Finding {
                    name: name.clone(),
                    res: super::RecResult {
                        status: super::RecStatus::Dismissed,
                        detail: finding.detail.clone(),
                        remedy: String::new(),
                    },
                })
                .collect();
            if want_json {
                let json = super::emit_findings_json(&findings)?;
                return Ok(super::DoctorOutput {
                    stdout: format!("{json}\n"),
                    stderr: String::new(),
                });
            }
            if findings.is_empty() {
                return Ok(super::DoctorOutput {
                    stdout: format!("{}\n", redku_i18n::t("No dismissed findings")),
                    stderr: String::new(),
                });
            }
            let rendered = super::render_findings(&findings, true);
            return Ok(super::DoctorOutput {
                stdout: rendered.stdout,
                stderr: rendered.stderr,
            });
        }
        "restore" => {
            if saved.remove(name).is_none() {
                return Err(redku_i18n::tf(
                    "no dismissal saved for %s",
                    &[&quoted(name)],
                ));
            }
        }
        "dismiss" => {
            let mut found = false;
            for check in checks {
                if check.name != name {
                    continue;
                }
                let result = (check.run)(true, hooks);
                if result.status != super::RecStatus::Warn
                    && result.status != super::RecStatus::WouldFix
                {
                    return Err(redku_i18n::tf(
                        "%s is %s; only warn and todo findings can be dismissed",
                        &[&quoted(name), &result.status.label()],
                    ));
                }
                saved.insert(name.to_string(), dismissal_for(&result));
                found = true;
                break;
            }
            if !found {
                return Err(redku_i18n::tf(
                    "unknown check %s; use redku doctor --check to list check names",
                    &[&quoted(name)],
                ));
            }
        }
        _ => {}
    }
    save_dismissals(&saved).map_err(|err| format!("save doctor dismissals: {err}"))?;
    Ok(super::DoctorOutput {
        stdout: format!("{action}: {name}\n"),
        stderr: String::new(),
    })
}

fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::cell::Cell;
    use std::rc::Rc;

    fn dismissal_home() -> (std::sync::MutexGuard<'static, ()>, EnvGuard) {
        let lock = env_lock();
        let home = temp_dir("dismissal-home");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy()),
            (
                "XDG_STATE_HOME",
                &home.join(".local/state").to_string_lossy(),
            ),
            ("REDKU_REPO", ""),
            ("REDKU_CHANNEL", ""),
        ]);
        // Go's dismissalTestHome also stubs the euid to a normal user; the
        // hooks below carry that instead of the process-global stub.
        (lock, guard)
    }

    fn hooks_with(checks: Vec<super::super::Reconciler>) -> super::super::Hooks {
        super::super::Hooks {
            euid: Rc::new(|| 1000),
            reconcilers: Rc::new(move |_| checks.clone()),
            ..super::super::Hooks::default()
        }
    }

    fn check(name: &str, run: super::super::ReconcilerRunFn) -> super::super::Reconciler {
        super::super::Reconciler {
            name: name.to_string(),
            run,
        }
    }

    #[test]
    fn dismissal_lifecycle() {
        let (_lock, _guard) = dismissal_home();
        let result = Rc::new(std::cell::RefCell::new(super::super::warn_res(
            "root filesystem is not btrfs; snapshots and rollbacks unavailable",
        )));
        let applied = Rc::new(Cell::new(0));
        let applied_run = applied.clone();
        let result_run = result.clone();
        let checks = vec![check(
            "snapper configuration",
            Rc::new(move |check_only, _hooks| {
                if !check_only {
                    applied_run.set(applied_run.get() + 1);
                }
                result_run.borrow().clone()
            }),
        )];
        let hooks = hooks_with(checks.clone());

        let status = |hooks: &super::super::Hooks| -> String {
            let findings = super::super::run_reconcilers(true, hooks);
            assert_eq!(findings.len(), 1);
            findings[0].res.status.label().to_string()
        };
        assert_eq!(status(&hooks), "warn");

        let out =
            manage_dismissals("dismiss", "snapper configuration", &checks, false, &hooks).unwrap();
        assert_eq!(out.stdout, "dismiss: snapper configuration\n");

        let before = std::fs::read(dismissal_path()).unwrap();
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(dismissal_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode, 0o600, "state permissions must be 0600");

        assert_eq!(status(&hooks), "dismissed");
        let listing =
            super::super::render_findings(&super::super::run_reconcilers(true, &hooks), true);
        assert!(listing.stdout.contains("(dismissed)"), "{}", listing.stdout);

        let listed = manage_dismissals("list", "", &[], true, &hooks).unwrap();
        assert!(
            listed.stdout.contains("snapper configuration"),
            "{}",
            listed.stdout
        );

        let plain_hooks = hooks.clone();
        let findings = super::super::run_reconcilers(false, &plain_hooks);
        assert_eq!(findings[0].res.status, super::super::RecStatus::Dismissed);
        assert_eq!(applied.get(), 0, "dismissed check must not be applied");

        let after = std::fs::read(dismissal_path()).unwrap();
        assert_eq!(before, after, "diagnostic run changed dismissals");

        // Whitespace-only change stays dismissed.
        result.borrow_mut().detail =
            "root filesystem is not btrfs;\n snapshots and rollbacks unavailable".to_string();
        assert_eq!(status(&hooks), "dismissed");

        *result.borrow_mut() = super::super::warn_res("snapshots now fail on a btrfs root");
        assert_eq!(status(&hooks), "warn");

        manage_dismissals("restore", "snapper configuration", &checks, false, &hooks).unwrap();
        assert!(load_dismissals().unwrap().is_empty());
        assert_eq!(status(&hooks), "warn");
    }

    #[test]
    fn dismissal_eligibility_and_changes() {
        for original in [
            super::super::RecStatus::Warn,
            super::super::RecStatus::WouldFix,
        ] {
            let base = super::super::RecResult {
                status: original,
                detail: "same detail".to_string(),
                remedy: "same remedy".to_string(),
            };
            let mut saved = Dismissals::new();
            saved.insert("check".to_string(), dismissal_for(&base));
            let other = if original == super::super::RecStatus::Warn {
                super::super::RecStatus::WouldFix
            } else {
                super::super::RecStatus::Warn
            };
            let changed_cases = [
                super::super::RecResult {
                    status: super::super::RecStatus::Failed,
                    ..base.clone()
                },
                super::super::RecResult {
                    status: super::super::RecStatus::Ok,
                    ..base.clone()
                },
                super::super::RecResult {
                    status: other,
                    ..base.clone()
                },
                super::super::RecResult {
                    detail: "different detail".to_string(),
                    ..base.clone()
                },
                super::super::RecResult {
                    remedy: "different remedy".to_string(),
                    ..base.clone()
                },
            ];
            for changed in changed_cases {
                assert!(
                    !dismissal_matches(&saved, "check", &changed),
                    "changed result remained dismissed: {changed:?}"
                );
            }

            let checks = Rc::new(Cell::new(0));
            let checks_run = checks.clone();
            let base_run = base.clone();
            let reconciler = check(
                "check",
                Rc::new(move |check_only, _hooks| {
                    assert!(check_only, "dismissed check attempted repairs");
                    checks_run.set(checks_run.get() + 1);
                    base_run.clone()
                }),
            );
            let hooks = super::super::Hooks::default();
            let result = run_with_dismissals(&reconciler, false, &saved, &hooks);
            assert_eq!(result.status, super::super::RecStatus::Dismissed);
            assert_eq!(checks.get(), 1);
        }

        let (_lock, _guard) = dismissal_home();
        for state in [
            super::super::RecStatus::Ok,
            super::super::RecStatus::Note,
            super::super::RecStatus::Fixed,
            super::super::RecStatus::Failed,
        ] {
            let checks = vec![check(
                "check",
                Rc::new(move |_, _hooks| super::super::RecResult {
                    status: state,
                    detail: String::new(),
                    remedy: String::new(),
                }),
            )];
            let hooks = hooks_with(checks.clone());
            assert!(
                manage_dismissals("dismiss", "check", &checks, false, &hooks).is_err(),
                "dismissed {}",
                state.label()
            );
        }
        let hooks = hooks_with(vec![]);
        for args in [
            ("dismiss", "", false),
            ("restore", "", false),
            ("dismiss", "missing", false),
            ("restore", "missing", false),
        ] {
            assert!(
                manage_dismissals(args.0, args.1, &[], args.2, &hooks).is_err(),
                "accepted invalid dismissal action {args:?}"
            );
        }
    }

    #[test]
    fn dismissal_does_not_hide_errors() {
        let (_lock, _guard) = dismissal_home();
        let base = super::super::warn_res("same detail");
        let mut saved = Dismissals::new();
        saved.insert("check".to_string(), dismissal_for(&base));
        save_dismissals(&saved).unwrap();

        let checks = vec![check(
            "check",
            Rc::new(|_, _hooks| super::super::fail_res("same detail")),
        )];
        let hooks = hooks_with(checks);
        let findings = super::super::run_reconcilers(true, &hooks);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].res.status, super::super::RecStatus::Failed);

        std::fs::write(dismissal_path(), "{").unwrap();
        let findings = super::super::run_reconcilers(true, &hooks);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].res.status, super::super::RecStatus::Failed);
        assert_eq!(findings[1].res.status, super::super::RecStatus::Failed);

        assert!(manage_dismissals("list", "", &[], false, &hooks).is_err());
    }

    #[test]
    fn dismissed_todo_skips_repairs() {
        let (_lock, _guard) = dismissal_home();
        let repairs = Rc::new(Cell::new(0));
        let repairs_run = repairs.clone();
        let checks = vec![check(
            "optional repair",
            Rc::new(move |check_only, _hooks| {
                if check_only {
                    return super::super::would_res("a host-specific repair");
                }
                repairs_run.set(repairs_run.get() + 1);
                super::super::fixed_res("repaired")
            }),
        )];
        let hooks = hooks_with(checks.clone());

        manage_dismissals("dismiss", "optional repair", &checks, false, &hooks).unwrap();
        let _ = super::super::run_reconcilers(false, &hooks);
        manage_dismissals("restore", "optional repair", &checks, false, &hooks).unwrap();
        assert_eq!(repairs.get(), 0, "dismissal action applied a repair");

        let _ = super::super::run_reconcilers(false, &hooks);
        assert_eq!(repairs.get(), 1, "restored repair must run again");
    }
}
