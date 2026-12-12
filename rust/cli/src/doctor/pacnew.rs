//! Pending package config updates and orphaned packages, mirroring
//! `reconcilePacnew` and `reconcileOrphans` in `doctor/doctor.go`.
//!
//! The .pacnew classification is pure: identical bytes, a
//! pacman.conf whose sole diff is Redku's own [redku] repo stanza,
//! a re-commented locale.gen, and a live file untouched since
//! before the box's first pacman transaction are safe to resolve;
//! anything else is a genuine conflict for `sudo pacdiff`.

use std::time::SystemTime;

/// How one .pacnew compares to its live file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PacnewOutcome {
    /// Bytes match: pacman's new default is already in place.
    Identical,
    /// Differs only by Redku's deterministic [redku] repo stanza.
    RyokuOnly,
    /// locale.gen re-shipping the template that re-comments the
    /// user's locale.
    LocaleGen,
    /// A real merge only a human should make.
    Conflict,
}

pub(crate) fn classify_pacnew(live_path: &str, live: &[u8], pacnew: &[u8]) -> PacnewOutcome {
    if live == pacnew {
        return PacnewOutcome::Identical;
    }
    let base = std::path::Path::new(live_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if base == "pacman.conf"
        && trim_trailing(&strip_redku_repo_stanza(live)) == trim_trailing(pacnew)
    {
        return PacnewOutcome::RyokuOnly;
    }
    if base == "locale.gen" && locale_configured(live) {
        return PacnewOutcome::LocaleGen;
    }
    PacnewOutcome::Conflict
}

/// Whether locale.gen has at least one active (uncommented) locale
/// definition: a charset-shaped second field distinguishes a locale
/// line from the prose header.
pub(crate) fn locale_configured(live: &[u8]) -> bool {
    let text = String::from_utf8_lossy(live);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() == 2 && fields[0].contains(['_', '.']) && is_locale_charset(fields[1]) {
            return true;
        }
    }
    false
}

fn is_locale_charset(field: &str) -> bool {
    // ^[A-Z0-9][A-Z0-9._-]*$
    let mut chars = field.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Removes the `[redku]` section (and blank separators before it)
/// the installer appends to pacman.conf. A later section header
/// ends the stanza, so edits after [redku] survive the comparison.
pub(crate) fn strip_redku_repo_stanza(conf: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(conf);
    let mut out: Vec<&str> = Vec::new();
    let mut in_ryoku = false;
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed == "[redku]" {
            in_ryoku = true;
            while out.last().is_some_and(|last| last.trim().is_empty()) {
                out.pop();
            }
            continue;
        }
        if in_ryoku {
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_ryoku = false;
            } else {
                continue;
            }
        }
        out.push(line);
    }
    out.join("\n").into_bytes()
}

pub(crate) fn trim_trailing(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    &bytes[..end]
}

/// Whether a live config predates the box itself: a file older
/// than the box's first pacman transaction is exactly what an
/// older package shipped. An unknown install time never qualifies.
pub(crate) fn untouched_since_install(
    live_mtime: SystemTime,
    installed_at: Option<SystemTime>,
) -> bool {
    installed_at.is_some_and(|installed| live_mtime < installed)
}

/// Parses the first pacman.log line's stamp
/// ("[2026-06-17T16:10:08+0000] ...") into a SystemTime. Pure.
pub(crate) fn parse_pacman_log_stamp(line: &str) -> Option<SystemTime> {
    let stamp = line.strip_prefix('[')?;
    let stamp = stamp.split(']').next()?;
    parse_stamp(stamp)
}

fn parse_stamp(stamp: &str) -> Option<SystemTime> {
    // 2006-01-02T15:04:05-0700
    let bytes = stamp.as_bytes();
    if bytes.len() != 24 {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> { stamp.get(range)?.parse().ok() };
    let year = num(0..4)?;
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    let sign: i64 = match bytes[19] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let off_hour = num(20..22)?;
    let off_min = num(22..24)?;
    let days = days_from_civil(year, month, day);
    let local = days * 86_400 + hour * 3_600 + minute * 60 + second;
    let epoch = local - sign * (off_hour * 3_600 + off_min * 60);
    if epoch >= 0 {
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(epoch as u64))
    } else {
        Some(SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(-epoch as u64))
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date
/// (Howard Hinnant's days_from_civil).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The pending-config check's registry name (Go's
/// `pendingConfigCheckName`).
pub(crate) fn pending_config_check_name(hooks: &super::Hooks) -> &'static str {
    if super::dnf_host(hooks) {
        "pending package config updates"
    } else {
        "pending config (.pacnew)"
    }
}

pub(crate) fn reconcile_pacnew(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let manager =
        match (hooks.package_manager)() {
            Ok(manager) => manager,
            Err(_) => return super::note_res(redku_i18n::t(
                "could not identify the package manager; pending config updates were not checked",
            )),
        };
    if manager == "dnf" {
        let mut files = (hooks.find_pending_config)("*.rpmnew");
        files.extend((hooks.find_pending_config)("*.rpmsave"));
        if files.is_empty() {
            return super::ok_res(redku_i18n::t("no pending package config updates"));
        }
        return super::warn_res(redku_i18n::tf(
            "%d pending RPM config update(s) need review: %s",
            &[&files.len(), &files.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "merge each .rpmnew or .rpmsave file into its base config, then remove the reviewed files",
        ));
    }
    if manager == "xbps" {
        let files = (hooks.find_pending_config)("*.new-*");
        if files.is_empty() {
            return super::ok_res(redku_i18n::t("no pending config updates"));
        }
        return super::warn_res(redku_i18n::tf(
            "%d pending XBPS config update(s) need review: %s",
            &[&files.len(), &files.join(", ")],
        ))
        .with_fix(redku_i18n::tf(
            "merge each .new-<version> file into its base config, then remove the reviewed files with `sudo rm -f %s`",
            &[&files.join(" ")],
        ));
    }
    let files = (hooks.find_pending_config)("*.pacnew");
    if files.is_empty() {
        return super::ok_res(redku_i18n::t("no pending config updates"));
    }
    let installed_at = (hooks.box_installed_at)();
    let (mut resolved, mut conflicts) = (0usize, 0usize);
    for pacnew in &files {
        let live = pacnew.strip_suffix(".pacnew").unwrap_or(pacnew);
        let (Ok(live_bytes), Ok(pacnew_bytes)) = (std::fs::read(live), std::fs::read(pacnew))
        else {
            conflicts += 1;
            continue;
        };
        let mut apply: Vec<String> = vec!["rm".to_string(), "-f".to_string(), pacnew.clone()];
        if classify_pacnew(live, &live_bytes, &pacnew_bytes) == PacnewOutcome::Conflict {
            let mtime = std::fs::metadata(live).and_then(|info| info.modified());
            match mtime {
                Ok(mtime) if untouched_since_install(mtime, installed_at) => {
                    apply = vec![
                        "mv".to_string(),
                        "-f".to_string(),
                        pacnew.clone(),
                        live.to_string(),
                    ];
                }
                _ => {
                    conflicts += 1;
                    continue;
                }
            }
        }
        if check_only {
            resolved += 1;
            continue;
        }
        let argv: Vec<&str> = apply.iter().map(String::as_str).collect();
        if crate::sys::sudo(&argv).is_err() {
            conflicts += 1;
            continue;
        }
        resolved += 1;
    }
    if conflicts == 0 {
        if check_only {
            return super::would_res(redku_i18n::tf(
                "%d pending .pacnew are safe to resolve (identical to the live config, only the [redku] repo addition, a re-commented locale.gen, or a config never edited on this box)",
                &[&resolved],
            ));
        }
        return super::fixed_res(redku_i18n::tf(
            "resolved %d safe .pacnew (identical to the live config, only the [redku] repo addition, a re-commented locale.gen, or a config never edited on this box)",
            &[&resolved],
        ));
    }
    if resolved > 0 {
        let verb: &str = if check_only {
            "safe to resolve"
        } else {
            "resolved"
        };
        return super::warn_res(redku_i18n::tf(
            "%d pending config update(s) (.pacnew) need review (%d %s)",
            &[&conflicts, &resolved, &verb],
        ))
        .with_fix(redku_i18n::t(
            "review and merge with `sudo pacdiff` (from pacman-contrib)",
        ));
    }
    super::warn_res(redku_i18n::tf(
        "%d pending config update(s) (.pacnew) need review",
        &[&conflicts],
    ))
    .with_fix(redku_i18n::t(
        "review and merge with `sudo pacdiff` (from pacman-contrib)",
    ))
}

pub(crate) fn reconcile_orphans(_check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let orphans = match (hooks.orphans)() {
        Ok(orphans) => orphans,
        Err(err) => {
            return super::note_res(redku_i18n::tf(
                "could not check orphaned packages: %v",
                &[&err],
            ))
        }
    };
    if orphans.is_empty() {
        return super::ok_res(redku_i18n::t("no orphaned packages"));
    }
    let result = super::note_res(redku_i18n::tf("%d orphaned package(s)", &[&orphans.len()]));
    let manager = match (hooks.package_manager)() {
        Ok(manager) => manager,
        Err(_) => return result,
    };
    match manager.as_str() {
        "xbps" => result.with_fix(redku_i18n::t(
            "review `xbps-query -O`, then `sudo xbps-remove -o` if unneeded",
        )),
        "dnf" => result.with_fix(redku_i18n::tf(
            "review the list, then run `sudo %s autoremove` if unneeded",
            &[&super::dnf_command()],
        )),
        _ => result.with_fix(redku_i18n::t(
            "review `pacman -Qtd`, then `sudo pacman -Rns $(pacman -Qtdq)` if unneeded",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn classify_pacnew_cases() {
        const STOCK_PACMAN: &str =
            "[options]\nHoldPkg = pacman glibc\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n";
        let live_with_ryoku = format!(
            "{STOCK_PACMAN}\n[redku]\nSigLevel = Required\nServer = https://repo.ryoku.dev/stable/$arch\n"
        );
        let cases: &[(&str, &str, &str, &str, PacnewOutcome)] = &[
            ("identical bytes", "/etc/foo.conf", "a=1\n", "a=1\n", PacnewOutcome::Identical),
            (
                "pacman.conf only redku stanza",
                "/etc/pacman.conf",
                &live_with_ryoku,
                STOCK_PACMAN,
                PacnewOutcome::RyokuOnly,
            ),
            (
                "pacman.conf with a real [options] edit",
                "/etc/pacman.conf",
                "[options]\nParallelDownloads = 5\nHoldPkg = pacman glibc\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n\n[redku]\nSigLevel = Required\nServer = x\n",
                STOCK_PACMAN,
                PacnewOutcome::Conflict,
            ),
            (
                "non-pacman modified file",
                "/etc/hosts",
                "127.0.1.1 box\n",
                "# stock\n",
                PacnewOutcome::Conflict,
            ),
            (
                "pacman.conf real base change",
                "/etc/pacman.conf",
                &live_with_ryoku,
                &format!("{STOCK_PACMAN}[extra]\nInclude = /etc/pacman.d/mirrorlist\n"),
                PacnewOutcome::Conflict,
            ),
            (
                "locale.gen configured, template re-shipped with a new locale",
                "/etc/locale.gen",
                "# header\n#af_ZA.UTF-8 UTF-8\nen_US.UTF-8 UTF-8\n",
                "# header\n#af_ZA.UTF-8 UTF-8\n#en_US.UTF-8 UTF-8\n#hrx_BR.UTF-8 UTF-8\n",
                PacnewOutcome::LocaleGen,
            ),
            (
                "locale.gen with nothing active is left for review",
                "/etc/locale.gen",
                "# header\n#en_US.UTF-8 UTF-8\n",
                "# header\n#en_US.UTF-8 UTF-8\n#hrx_BR.UTF-8 UTF-8\n",
                PacnewOutcome::Conflict,
            ),
        ];
        for (name, path, live, pacnew, want) in cases {
            assert_eq!(
                classify_pacnew(path, live.as_bytes(), pacnew.as_bytes()),
                *want,
                "{name}"
            );
        }
    }

    #[test]
    fn strip_redku_repo_stanza_cases() {
        const BASE: &str =
            "[options]\nHoldPkg = pacman\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n";
        let appended = format!(
            "{BASE}\n[redku]\nSigLevel = Required\nServer = https://repo.ryoku.dev/stable/$arch\n"
        );
        assert_eq!(
            trim_trailing(&strip_redku_repo_stanza(appended.as_bytes())),
            trim_trailing(BASE.as_bytes())
        );
        let with_tail =
            format!("{BASE}\n[redku]\nSigLevel = Required\nServer = x\n[custom]\nServer = y\n");
        let want_tail = format!("{BASE}[custom]\nServer = y\n");
        assert_eq!(
            trim_trailing(&strip_redku_repo_stanza(with_tail.as_bytes())),
            trim_trailing(want_tail.as_bytes()),
            "section after [redku] not preserved"
        );
    }

    #[test]
    fn untouched_since_install_cases() {
        let installed = parse_stamp("2026-06-17T16:10:08+0000").unwrap();
        let at = |s: &str| parse_stamp(s).unwrap();
        assert!(untouched_since_install(
            at("2024-09-13T21:29:00+0000"),
            Some(installed)
        ));
        assert!(!untouched_since_install(
            installed + std::time::Duration::from_secs(180),
            Some(installed)
        ));
        assert!(!untouched_since_install(
            at("2026-09-01T00:00:00+0000"),
            Some(installed)
        ));
        assert!(!untouched_since_install(
            at("2024-09-13T00:00:00+0000"),
            None
        ));
    }

    #[test]
    fn parse_pacman_log_stamp_cases() {
        let got = parse_pacman_log_stamp("[2026-06-17T16:10:08+0000] [ALPM] transaction started")
            .unwrap();
        assert_eq!(got, parse_stamp("2026-06-17T16:10:08+0000").unwrap());
        assert!(parse_pacman_log_stamp("no stamp").is_none());
        assert!(parse_pacman_log_stamp("[2026-06-17] x").is_none());
    }

    fn pacnew_hooks(manager: &str, files: Vec<String>) -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new({
                let manager = manager.to_string();
                move || Ok(manager.clone())
            }),
            find_pending_config: Rc::new(move |pattern: &str| {
                if pattern == "*.pacnew" || pattern == "*.rpmnew" {
                    files.clone()
                } else {
                    Vec::new()
                }
            }),
            orphans: Rc::new(|| Ok(vec!["unused-1.0_1".to_string()])),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn pacnew_dnf_and_xbps_advice() {
        // Fedora: .rpmnew files warn, never pacman advice.
        let hooks = pacnew_hooks("dnf", vec!["/etc/example.conf.rpmnew".to_string()]);
        let result = reconcile_pacnew(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains(".rpmnew"), "{result:?}");
        assert!(!result.remedy.contains("pacman"), "{result:?}");

        // Empty: ok.
        let hooks = pacnew_hooks("pacman", Vec::new());
        let result = reconcile_pacnew(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Check name follows the host.
        let hooks = pacnew_hooks("dnf", Vec::new());
        assert_eq!(
            pending_config_check_name(&hooks),
            "pending package config updates"
        );
        let hooks = pacnew_hooks("pacman", Vec::new());
        assert_eq!(
            pending_config_check_name(&hooks),
            "pending config (.pacnew)"
        );
    }

    #[test]
    fn pacnew_check_only_counts_safe_and_conflicts() {
        let dir = crate::sys::testenv::temp_dir("pacnew-check");
        let live = dir.join("foo.conf");
        let pacnew = dir.join("foo.conf.pacnew");
        std::fs::write(&live, "a=1\n").unwrap();
        std::fs::write(&pacnew, "a=1\n").unwrap();
        let other_live = dir.join("bar.conf");
        let other_pacnew = dir.join("bar.conf.pacnew");
        std::fs::write(&other_live, "edited on this box\n").unwrap();
        std::fs::write(&other_pacnew, "# stock\n").unwrap();

        let hooks = pacnew_hooks(
            "pacman",
            vec![
                pacnew.to_string_lossy().into_owned(),
                other_pacnew.to_string_lossy().into_owned(),
            ],
        );
        let result = reconcile_pacnew(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("1 pending"), "{result:?}");
        assert!(result.detail.contains("1 safe to resolve"), "{result:?}");
        assert!(result.remedy.contains("pacdiff"), "{result:?}");
    }

    #[test]
    fn orphans_cases() {
        // XBPS remedy, no pacman wording.
        let hooks = pacnew_hooks("xbps", Vec::new());
        let result = reconcile_orphans(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.remedy.contains("xbps-query -O"), "{result:?}");
        assert!(!result.remedy.contains("pacman"), "{result:?}");

        // DNF remedy mentions autoremove.
        let hooks = pacnew_hooks("dnf", Vec::new());
        let result = reconcile_orphans(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.remedy.contains("autoremove"), "{result:?}");

        // Pacman remedy.
        let hooks = pacnew_hooks("pacman", Vec::new());
        let result = reconcile_orphans(true, &hooks);
        assert!(result.remedy.contains("pacman -Qtd"), "{result:?}");

        // None orphaned: ok.
        let mut hooks = pacnew_hooks("pacman", Vec::new());
        hooks.orphans = Rc::new(|| Ok(Vec::new()));
        let result = reconcile_orphans(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
