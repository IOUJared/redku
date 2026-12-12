//! The stale install crypt mapper, mirroring
//! `reconcileStaleCryptMapper` in `doctor/doctor.go`: clear a
//! /dev/mapper/root the installer left open. Safe: a "root" node
//! backing a live mount (the running root) is never touched, only a
//! true orphan with no mount; closing a LUKS mapper only re-locks it.

use std::collections::HashSet;

pub(crate) fn reconcile_stale_crypt_mapper(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let nodes = crypt_mapper_nodes();
    if nodes.is_empty() {
        return super::ok_res(redku_i18n::t("no crypt mappers present"));
    }
    let stale = stale_install_mapper(&nodes, &mount_source_of("/"), &mounted_sources());
    if stale.is_empty() {
        return super::ok_res(redku_i18n::t("no orphaned install crypt mapper"));
    }
    let node = format!("/dev/mapper/{stale}");
    if check_only {
        return super::would_res(redku_i18n::tf(
            "orphaned crypt mapper %s from a failed install blocks `cryptsetup open ... %s`",
            &[&node, &stale],
        ))
        .with_fix(redku_i18n::tf("sudo cryptsetup close %s", &[&stale]));
    }
    if let Err(err) = crate::sys::run("sudo", &["cryptsetup", "close", &stale]) {
        return super::fail_res(redku_i18n::tf(
            "could not close orphaned crypt mapper %s: %v",
            &[&node, &err],
        ))
        .with_fix(redku_i18n::tf("sudo cryptsetup close %s", &[&stale]));
    }
    super::fixed_res(redku_i18n::tf(
        "closed orphaned crypt mapper %s left by a failed install",
        &[&node],
    ))
}

/// "root" only when /dev/mapper/root is a true orphan: present, not
/// backing "/", and holding no mount. Pure, so the safety gate is
/// testable without device-mapper.
pub(crate) fn stale_install_mapper(
    crypt_nodes: &[String],
    root_source: &str,
    mounted_sources: &HashSet<String>,
) -> String {
    const NODE: &str = "/dev/mapper/root";
    if !crypt_nodes.iter().any(|m| m == NODE) {
        return String::new();
    }
    if root_source == NODE || mounted_sources.contains(NODE) {
        return String::new(); // backs a live mount: the running root or a mounted target
    }
    "root".to_string()
}

/// The device-mapper nodes of type crypt as /dev/mapper/<name>. Empty
/// when dmsetup is absent, unprivileged, or finds none.
fn crypt_mapper_nodes() -> Vec<String> {
    match crate::sys::run_out("dmsetup", &["ls", "--target", "crypt"]) {
        Ok(out) => parse_crypt_mapper_nodes(&out),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn parse_crypt_mapper_nodes(out: &str) -> Vec<String> {
    let mut nodes = Vec::new();
    for line in super::non_empty_lines(out) {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some(first) if first != "No" => nodes.push(format!("/dev/mapper/{first}")),
            _ => continue,
        }
    }
    nodes
}

/// The bare backing device of a mountpoint, btrfs subvolume suffix
/// stripped (/dev/mapper/root[/@] -> /dev/mapper/root).
fn mount_source_of(path: &str) -> String {
    let out = crate::sys::run_out("findmnt", &["-n", "-o", "SOURCE", path]).unwrap_or_default();
    base_source(&out)
}

/// The set of block devices with a current mount, subvolume suffixes
/// stripped, so a crypt mapper backing any live mount is recognizable.
fn mounted_sources() -> HashSet<String> {
    let mut sources = HashSet::new();
    let out = crate::sys::run_out("findmnt", &["-rn", "-o", "SOURCE"]).unwrap_or_default();
    for line in super::non_empty_lines(&out) {
        let source = base_source(&line);
        if !source.is_empty() {
            sources.insert(source);
        }
    }
    sources
}

/// Trims findmnt's btrfs subvolume suffix:
/// "/dev/mapper/root[/@home]" -> "/dev/mapper/root".
pub(crate) fn base_source(s: &str) -> String {
    let s = s.trim();
    match s.find('[') {
        Some(index) => s[..index].to_string(),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_install_mapper_cases() {
        const NODE: &str = "/dev/mapper/root";
        let nodes =
            |names: &[&str]| -> Vec<String> { names.iter().map(|s| s.to_string()).collect() };
        let mounted =
            |names: &[&str]| -> HashSet<String> { names.iter().map(|s| s.to_string()).collect() };
        assert_eq!(
            stale_install_mapper(&nodes(&[NODE]), "/dev/nvme0n1p2", &mounted(&[])),
            "root"
        );
        assert_eq!(
            stale_install_mapper(&nodes(&[NODE]), NODE, &mounted(&[NODE])),
            ""
        );
        assert_eq!(
            stale_install_mapper(&nodes(&[NODE]), "/dev/sda1", &mounted(&[NODE])),
            ""
        );
        assert_eq!(
            stale_install_mapper(&[], "/dev/nvme0n1p2", &mounted(&[])),
            ""
        );
        assert_eq!(
            stale_install_mapper(&nodes(&["/dev/mapper/cr"]), "/dev/sda1", &mounted(&[])),
            ""
        );
    }

    #[test]
    fn parse_crypt_mapper_nodes_cases() {
        assert!(parse_crypt_mapper_nodes("No devices found\n").is_empty());
        assert!(parse_crypt_mapper_nodes("").is_empty());
        assert_eq!(
            parse_crypt_mapper_nodes("root\t(254:0)\nbackup (254:1)\n"),
            ["/dev/mapper/root", "/dev/mapper/backup"]
        );
    }

    #[test]
    fn base_source_cases() {
        assert_eq!(
            base_source("  /dev/mapper/root[/@home] "),
            "/dev/mapper/root"
        );
        assert_eq!(base_source("/dev/nvme0n1p2"), "/dev/nvme0n1p2");
    }
}
