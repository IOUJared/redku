//! The keyboard layout across every screen that asks for one,
//! mirroring Go's `internal/keyboard`. A layout has to land in
//! four places and the desktop only owns the last:
//!
//!   initramfs   a copy of /etc/vconsole.conf   the LUKS passphrase prompt
//!   X11 config  00-keyboard.conf               the SDDM greeter
//!   console     /etc/vconsole.conf KEYMAP      the TTYs
//!   hypr.json   input.kbLayout                 the desktop
//!
//! Adopting reads the layout the installer was told about into the
//! desktop; applying pushes a chosen layout back out. The
//! initramfs traps people: its builder copies vconsole.conf into
//! the image, so the passphrase prompt is frozen to the keymap
//! current when the image was last generated.
//!
//! Go's package-level path vars become the `Paths` struct here so
//! tests run on isolated filesystems in parallel.

pub(crate) mod cmd;
pub(crate) mod xkbrules;

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

/// Console keymap names that differ from their xkb layout code.
/// Anything absent passes through when short enough, which covers
/// the many that agree already (fr, de, es, it, pt, ru...).
fn console_to_xkb() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("uk", "gb"),
        ("gb", "gb"),
        ("fr-latin1", "fr"),
        ("fr-pc", "fr"),
        ("azerty", "fr"),
        ("be-latin1", "be"),
        ("de-latin1", "de"),
        ("de_CH-latin1", "ch"),
        ("sg", "ch"),
        ("sf", "ch"),
        ("es-cp850", "es"),
        ("la-latin1", "latam"),
        ("it2", "it"),
        ("pt-latin1", "pt"),
        ("br-abnt2", "br"),
        ("no-latin1", "no"),
        ("nb", "no"),
        ("fi-latin1", "fi"),
        ("se-latin1", "se"),
        ("dk-latin1", "dk"),
        ("is-latin1", "is"),
        ("pl2", "pl"),
        ("cz-lat2", "cz"),
        ("sk-qwertz", "sk"),
        ("hu101", "hu"),
        ("croat", "hr"),
        ("slovene", "si"),
        ("trq", "tr"),
        ("trf", "tr"),
        ("ua-utf", "ua"),
        ("ruwin_alt-UTF-8", "ru"),
        ("gr", "gr"),
        ("il", "il"),
        ("jp106", "jp"),
        ("kr", "kr"),
        ("us-acentos", "us"),
        ("dvorak", "us"),
        ("colemak", "us"),
    ])
}

/// Locale country to the layout its keyboards ship with. Only the
/// unambiguous ones: a country whose boards are commonly QWERTY
/// is left out so it falls through to us.
fn locale_to_xkb() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("FR", "fr"),
        ("BE", "be"),
        ("LU", "fr"),
        ("DE", "de"),
        ("AT", "de"),
        ("CH", "ch"),
        ("ES", "es"),
        ("IT", "it"),
        ("PT", "pt"),
        ("BR", "br"),
        ("RU", "ru"),
        ("UA", "ua"),
        ("PL", "pl"),
        ("CZ", "cz"),
        ("SK", "sk"),
        ("HU", "hu"),
        ("HR", "hr"),
        ("SI", "si"),
        ("RS", "rs"),
        ("BG", "bg"),
        ("RO", "ro"),
        ("GR", "gr"),
        ("TR", "tr"),
        ("IL", "il"),
        ("SE", "se"),
        ("NO", "no"),
        ("DK", "dk"),
        ("FI", "fi"),
        ("IS", "is"),
        ("EE", "ee"),
        ("LV", "lv"),
        ("LT", "lt"),
        ("JP", "jp"),
        ("KR", "kr"),
        ("GB", "gb"),
        ("MA", "fr"),
        ("DZ", "fr"),
        ("TN", "fr"),
        ("SN", "fr"),
        ("CI", "fr"),
    ])
}

/// One detection answer plus where it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detected {
    pub layout: String,
    pub source: String,
}

/// Resolves a layout from what the system records, strongest
/// source first. An empty layout means nothing says anything.
pub fn detect(x11: &str, console: &str, locale: &str) -> Detected {
    let x11 = x11.trim();
    if !x11.is_empty() {
        let first = x11.split(',').next().unwrap_or("");
        if !first.is_empty() {
            return Detected {
                layout: first.to_string(),
                source: redku_i18n::t("the X11 keymap").to_string(),
            };
        }
    }
    let from_console = console_as_xkb(console);
    if !from_console.is_empty() {
        return Detected {
            layout: from_console,
            source: redku_i18n::t("the console keymap").to_string(),
        };
    }
    let country = locale_country(locale);
    if !country.is_empty() {
        if let Some(mapped) = locale_to_xkb().get(country.as_str()) {
            return Detected {
                layout: mapped.to_string(),
                source: redku_i18n::t("the system locale").to_string(),
            };
        }
    }
    Detected::default()
}

/// Converts a console keymap name to its xkb layout code, so
/// comparing the console against the desktop does not read uk
/// versus gb as drift. Empty when the name says nothing.
pub fn console_as_xkb(console: &str) -> String {
    let v = console.trim();
    if v.is_empty() {
        return String::new();
    }
    if let Some(mapped) = console_to_xkb().get(v) {
        return mapped.to_string();
    }
    if v.chars().count() <= 3 && !v.contains(['-', '_']) {
        return v.to_string();
    }
    if let Some(base) = v.split('-').next() {
        if !base.is_empty() && base.chars().count() <= 3 {
            return base.to_string();
        }
    }
    String::new()
}

pub(crate) fn locale_country(locale: &str) -> String {
    let mut v = locale.trim();
    if let Some(idx) = v.find(['.', '@']) {
        v = &v[..idx];
    }
    match v.splitn(2, '_').collect::<Vec<_>>().as_slice() {
        [_, country] => country.to_uppercase(),
        _ => String::new(),
    }
}

/// The filesystem the keyboard layers live on. Go's package vars
/// (`X11Path`, `VconsolePath`, `BootKeymapStamp`, `BootImageGlobs`,
/// `bootToolDirs`, `bootImageTimeout`, `bootImageAsRoot`).
#[derive(Debug, Clone)]
pub struct Paths {
    pub x11: String,
    pub vconsole: String,
    pub stamp: String,
    pub globs: Vec<String>,
    pub tool_dirs: Vec<String>,
    pub boot_timeout: Duration,
    /// Prefix the boot tool with sudo when not root.
    pub boot_as_root: bool,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            x11: "/etc/X11/xorg.conf.d/00-keyboard.conf".to_string(),
            vconsole: "/etc/vconsole.conf".to_string(),
            stamp: "/var/lib/redku/boot-keymap".to_string(),
            globs: vec![
                "/boot/EFI/Linux/*.efi".to_string(),
                "/boot/initramfs-*.img".to_string(),
            ],
            // /usr/local/bin is left out: limine-mkinitcpio-hook puts
            // a mkinitcpio wrapper there that builds nothing.
            tool_dirs: vec![
                "/usr/bin".to_string(),
                "/usr/sbin".to_string(),
                "/bin".to_string(),
                "/sbin".to_string(),
            ],
            boot_timeout: Duration::from_secs(600),
            boot_as_root: true,
        }
    }
}

/// The greeter's layout, from the X11 keyboard config
/// (`Option "XkbLayout" "..."`, case-insensitive).
pub fn x11_layout_at(path: &str) -> String {
    let Ok(body) = std::fs::read_to_string(path) else {
        return String::new();
    };
    x11_layout_in(&body)
}

fn x11_layout_in(body: &str) -> String {
    let lower = body.to_lowercase();
    let bytes = lower.as_bytes();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("option") {
        let after = search + rel + "option".len();
        let rest = &lower[after..];
        let trimmed = rest.trim_start();
        let Some(rest) = trimmed.strip_prefix('"') else {
            search = after;
            continue;
        };
        let Some(end) = rest.find('"') else {
            return String::new();
        };
        if &rest[..end] != "xkblayout" {
            search = after + (lower[after..].len() - rest.len()) + end + 1;
            continue;
        }
        let rest = rest[end + 1..].trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            return String::new();
        };
        let Some(end) = rest.find('"') else {
            return String::new();
        };
        // The value keeps its original case.
        let value_start = body.len() - rest.len();
        let _ = bytes;
        return body[value_start..value_start + end].trim().to_string();
    }
    String::new()
}

/// KEYMAP from /etc/vconsole.conf at `path`.
pub fn console_keymap_at(path: &str) -> String {
    let Ok(body) = std::fs::read_to_string(path) else {
        return String::new();
    };
    for line in body.lines() {
        if let Some(value) = line.trim().strip_prefix("KEYMAP=") {
            return value.trim().trim_matches('"').to_string();
        }
    }
    String::new()
}

/// /etc/locale.conf `LANG=`, else the caller's environment.
pub fn system_locale() -> String {
    if let Ok(body) = std::fs::read_to_string("/etc/locale.conf") {
        for line in body.lines() {
            if let Some(value) = line.trim().strip_prefix("LANG=") {
                return value.trim().trim_matches('"').to_string();
            }
        }
    }
    std::env::var("LANG").unwrap_or_default()
}

/// Matches one path component against a pattern with `*` wildcards
/// (no `/` in a match), enough for the boot-image globs.
fn glob_component_match(pattern: &str, name: &str) -> bool {
    fn inner(p: &[u8], n: &[u8]) -> bool {
        if p.is_empty() {
            return n.is_empty();
        }
        if p[0] == b'*' {
            for skip in 0..=n.len() {
                if inner(&p[1..], &n[skip..]) {
                    return true;
                }
            }
            false
        } else if n.is_empty() {
            false
        } else {
            p[0] == n[0] && inner(&p[1..], &n[1..])
        }
    }
    inner(pattern.as_bytes(), name.as_bytes())
}

fn glob_paths(pattern: &str) -> Vec<String> {
    let (dir, file_pattern) = match pattern.rsplit_once('/') {
        Some((dir, name)) => (if dir.is_empty() { "/" } else { dir }, name),
        None => (".", pattern),
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if glob_component_match(file_pattern, &name) {
            out.push(entry.path().to_string_lossy().into_owned());
        }
    }
    out
}

/// The newest non-fallback boot image and its mtime. A fallback
/// image is regenerated on its own schedule, so it never speaks
/// for freshness.
pub fn boot_image_time(paths: &Paths) -> (Option<SystemTime>, String) {
    let mut newest: Option<SystemTime> = None;
    let mut which = String::new();
    for pattern in &paths.globs {
        for path in glob_paths(pattern) {
            if path.contains("fallback") {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            if newest.is_none_or(|current| mtime > current) {
                newest = Some(mtime);
                which = path;
            }
        }
    }
    (newest, which)
}

fn vconsole_digest_at(path: &str) -> String {
    use sha2::{Digest, Sha256};
    let Ok(body) = std::fs::read(path) else {
        return String::new();
    };
    format!("{:x}", Sha256::digest(&body))
}

/// Whether the boot image predates the current vconsole.conf,
/// meaning the passphrase prompt still carries the keymap baked
/// in when it was built. mtimes alone never clear: a reproducible
/// rebuild keeps the image's old mtime, and a clock that ran
/// ahead at install dates vconsole.conf in the future.
pub fn boot_stale(paths: &Paths) -> (bool, String) {
    let (when, path) = boot_image_time(paths);
    let Some(when) = when else {
        return (false, String::new());
    };
    let Ok(meta) = std::fs::metadata(&paths.vconsole) else {
        return (false, path);
    };
    let Ok(changed) = meta.modified() else {
        return (false, path);
    };
    let future = changed > SystemTime::now();
    if !future && changed <= when {
        return (false, path);
    }
    match std::fs::read_to_string(&paths.stamp) {
        Err(_) => (!future, path),
        Ok(recorded) => (recorded.trim() != vconsole_digest_at(&paths.vconsole), path),
    }
}

/// One keyboard choice, in xkb terms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    pub layout: String,
    pub variant: String,
    pub options: String,
}

impl Layout {
    /// The first layout of a "fr,us" pair, which names the console
    /// keymap and the layout the login screen opens on.
    pub fn primary(&self) -> String {
        self.layout
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    }

    /// The layouts in order with blanks dropped, so a stored
    /// "fr,us," never reaches the system as an empty slot.
    pub fn list(&self) -> String {
        self.layout
            .split(',')
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Runs `redku-host keymap set ...`, returning its exit code.
fn host_keymap_code(layout: &str, variant: &str, options: &str) -> i32 {
    match std::process::Command::new("redku-host")
        .args(["keymap", "set", layout, variant, options])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.code().unwrap_or(-1),
        Err(_) => 1,
    }
}

/// Writes the layout to the greeter and console through the host
/// seam. Every layout goes, not just the first: the login screen
/// switches between them.
pub fn apply_system(l: &Layout) -> Result<(), String> {
    apply_system_with(l, &host_keymap_code)
}

pub fn apply_system_with(
    l: &Layout,
    keymap: &dyn Fn(&str, &str, &str) -> i32,
) -> Result<(), String> {
    if l.primary().is_empty() {
        return Err(redku_i18n::t("no layout to apply").to_string());
    }
    let code = keymap(&l.list(), &l.variant, &l.options);
    if code != 0 {
        return Err(redku_i18n::tf(
            "set the greeter and console keymap: redku-host exited %d",
            &[&code],
        ));
    }
    Ok(())
}

fn system_tool(paths: &Paths, name: &str) -> String {
    use std::os::unix::fs::PermissionsExt as _;
    for dir in &paths.tool_dirs {
        let dir = dir.strip_suffix('/').unwrap_or(dir);
        let candidate = format!("{dir}/{name}");
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return candidate;
            }
        }
    }
    String::new()
}

// limine-mkinitcpio first: a Limine UKI box has no presets for
// mkinitcpio -P.
pub fn boot_image_command(paths: &Paths) -> Result<Vec<String>, String> {
    let tool = system_tool(paths, "limine-mkinitcpio");
    if !tool.is_empty() {
        return Ok(vec![tool]);
    }
    let tool = system_tool(paths, "mkinitcpio");
    if !tool.is_empty() {
        return Ok(vec![tool, "-P".to_string()]);
    }
    let tool = system_tool(paths, "dracut");
    if !tool.is_empty() {
        return Ok(vec![
            tool,
            "--regenerate-all".to_string(),
            "--force".to_string(),
        ]);
    }
    Err(redku_i18n::t("neither mkinitcpio nor dracut is installed").to_string())
}

/// The rebuild to run by hand.
pub fn boot_image_rebuild_hint(paths: &Paths) -> String {
    let Ok(mut argv) = boot_image_command(paths) else {
        return "sudo mkinitcpio -P".to_string();
    };
    argv[0] = std::path::Path::new(&argv[0])
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| argv[0].clone());
    format!("sudo {}", argv.join(" "))
}

/// Go's `time.Duration.String()` for the magnitudes the boot tool
/// timeout takes.
fn go_duration(d: Duration) -> String {
    let nanos = d.as_nanos();
    if d < Duration::from_secs(1) {
        if nanos.is_multiple_of(1_000_000) {
            return format!("{}ms", nanos / 1_000_000);
        }
        return format!("{}ns", nanos);
    }
    let secs = d.as_secs();
    let sub_ms = d.subsec_millis();
    if secs >= 60 && sub_ms == 0 && secs.is_multiple_of(60) {
        return format!("{}m0s", secs / 60);
    }
    if sub_ms == 0 {
        return format!("{secs}s");
    }
    let frac = format!("{sub_ms:03}").trim_end_matches('0').to_string();
    format!("{secs}.{frac}s")
}

/// No terminal on stdin and a deadline: the update hides child
/// output, so a question would wait forever. On timeout the tool
/// gets SIGTERM (sudo relays it to the generator; SIGKILL would
/// orphan it), then SIGKILL after Go's 30s wait delay.
fn run_boot_image_tool(paths: &Paths, argv: &[String]) -> Result<(), String> {
    let mut full: Vec<String> = Vec::new();
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if paths.boot_as_root && euid != 0 {
        full.push("sudo".to_string());
    }
    full.extend(argv.iter().cloned());
    let mut child = spawn_tool(&full)?;
    let deadline = std::time::Instant::now() + paths.boot_timeout;
    let kill_at = deadline + Duration::from_secs(30);
    let mut termed = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if termed {
                    return Err(timeout_error(argv, paths.boot_timeout));
                }
                if status.success() {
                    return Ok(());
                }
                return Err(match status.code() {
                    Some(code) => format!("exit status {code}"),
                    None => "signal terminated".to_string(),
                });
            }
            Ok(None) => {}
            Err(err) => return Err(err.to_string()),
        }
        let now = std::time::Instant::now();
        if now >= deadline && !termed {
            termed = true;
            signal_child(child.id(), libc::SIGTERM);
        }
        if now >= kill_at {
            signal_child(child.id(), libc::SIGKILL);
            let _ = child.wait();
            return Err(timeout_error(argv, paths.boot_timeout));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Spawns the boot tool, retrying briefly on ETXTBSY: under heavy
/// parallel load a just-written tool script can transiently refuse
/// exec ("Text file busy") even though its writer has closed it.
fn spawn_tool(full: &[String]) -> Result<std::process::Child, String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match std::process::Command::new(&full[0])
            .args(&full[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(err) if err.raw_os_error() == Some(26) && attempt < 50 => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

fn timeout_error(argv: &[String], timeout: Duration) -> String {
    redku_i18n::tf(
        "%s did not finish within %s",
        &[
            &std::path::Path::new(&argv[0])
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| argv[0].clone()),
            &go_duration(timeout),
        ],
    )
}

fn signal_child(pid: u32, signal: i32) {
    // SAFETY: pid is our own live child (or just exited); kill has
    // no preconditions beyond a valid pid/signal pair.
    unsafe {
        libc::kill(pid as libc::pid_t, signal);
    }
}

/// Regenerates every initramfs so the passphrase prompt picks up
/// the console keymap, then records which vconsole.conf the
/// images carry.
pub fn rebuild_boot_image(paths: &Paths) -> Result<(), String> {
    let argv = boot_image_command(paths)?;
    let digest = vconsole_digest_at(&paths.vconsole);
    run_boot_image_tool(paths, &argv)
        .map_err(|err| redku_i18n::tf("rebuild the boot image: %s", &[&err]))?;
    if !digest.is_empty() {
        // A missing stamp only costs one more rebuild next time.
        let _ = crate::sys::write_root_file(&paths.stamp, &format!("{digest}\n"), "0644");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn detect_source_precedence() {
        let cases: &[(&str, &str, &str, &str, &str, &str)] = &[
            (
                "x11 outranks everything",
                "de",
                "fr-latin1",
                "fr_FR.UTF-8",
                "de",
                "the X11 keymap",
            ),
            (
                "keymap outranks locale",
                "",
                "fr-latin1",
                "en_US.UTF-8",
                "fr",
                "the console keymap",
            ),
            (
                "locale only when nothing else",
                "",
                "",
                "fr_FR.UTF-8",
                "fr",
                "the system locale",
            ),
            (
                "a bare keymap is its own code",
                "",
                "fr",
                "en_US.UTF-8",
                "fr",
                "the console keymap",
            ),
            (
                "charset suffix stripped",
                "",
                "fr-latin9",
                "en_US.UTF-8",
                "fr",
                "the console keymap",
            ),
            (
                "uk keymap is the gb layout",
                "",
                "uk",
                "",
                "gb",
                "the console keymap",
            ),
            (
                "swiss german keymap",
                "",
                "sg",
                "",
                "ch",
                "the console keymap",
            ),
            (
                "a second x11 layout is ignored",
                "fr,us",
                "",
                "",
                "fr",
                "the X11 keymap",
            ),
            ("nothing recorded says nothing", "", "", "", "", ""),
            (
                "an English locale stays unmapped",
                "",
                "",
                "en_IE.UTF-8",
                "",
                "",
            ),
        ];
        for (name, x11, console, locale, want_layout, want_source) in cases {
            let got = detect(x11, console, locale);
            assert_eq!(
                (got.layout.as_str(), got.source.as_str()),
                (*want_layout, *want_source),
                "{name}"
            );
        }
    }

    #[test]
    fn detect_us_is_an_answer_not_silence() {
        assert_eq!(detect("", "us", "en_US.UTF-8").layout, "us");
    }

    #[test]
    fn console_as_xkb_cases() {
        for (input, want) in [
            ("uk", "gb"),
            ("fr-latin1", "fr"),
            ("sg", "ch"),
            ("br-abnt2", "br"),
            ("fr", "fr"),
            ("fr-latin9", "fr"),
            ("", ""),
            ("some_long_name", ""),
        ] {
            assert_eq!(console_as_xkb(input), want, "{input}");
        }
    }

    #[test]
    fn locale_country_cases() {
        for (input, want) in [
            ("fr_FR.UTF-8", "FR"),
            ("de_DE@euro", "DE"),
            ("pt_BR", "BR"),
            ("C", ""),
            ("", ""),
            ("en_US.UTF-8", "US"),
        ] {
            assert_eq!(locale_country(input), want, "{input}");
        }
    }

    #[test]
    fn layout_primary_cases() {
        assert_eq!(
            Layout {
                layout: "fr,us".into(),
                ..Default::default()
            }
            .primary(),
            "fr"
        );
        assert_eq!(Layout::default().primary(), "");
    }

    #[test]
    fn x11_layout_parsing() {
        assert_eq!(x11_layout_in("Option \"XkbLayout\" \"fr\"\n"), "fr");
        assert_eq!(
            x11_layout_in("option   \"xkblayout\"   \"de,us\"\n"),
            "de,us"
        );
        assert_eq!(x11_layout_in("Option \"XkbOptions\" \"ctrl:nocaps\"\n"), "");
        assert_eq!(x11_layout_in(""), "");
    }

    fn temp_paths() -> (std::path::PathBuf, Paths) {
        let dir = crate::sys::testenv::temp_dir("keyboard-box");
        let paths = Paths {
            x11: dir.join("00-keyboard.conf").to_string_lossy().into_owned(),
            vconsole: dir.join("vconsole.conf").to_string_lossy().into_owned(),
            stamp: dir.join("boot-keymap").to_string_lossy().into_owned(),
            globs: vec![dir.join("*.efi").to_string_lossy().into_owned()],
            tool_dirs: vec![dir.to_string_lossy().into_owned()],
            boot_timeout: Duration::from_secs(10),
            boot_as_root: false,
        };
        (dir, paths)
    }

    fn touch(path: &std::path::Path, when: SystemTime) {
        std::fs::write(path, b"x").unwrap();
        set_mtime(path, when);
    }

    fn set_mtime(path: &std::path::Path, when: SystemTime) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }

    fn fake_tool(dir: &std::path::Path, name: &str, body: &str, log: &std::path::Path) {
        let script = format!(
            "#!/bin/sh\nLOG={}\necho {name} \"$@\" >>\"$LOG\"\n{body}\n",
            log.display()
        );
        let path = dir.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn read_log(log: &std::path::Path) -> String {
        std::fs::read_to_string(log).unwrap().trim().to_string()
    }

    #[test]
    fn boot_image_command_selects_host_generator() {
        let (dir, mut paths) = temp_paths();
        let log = dir.join("ran.log");
        fake_tool(&dir, "limine-mkinitcpio", "", &log);
        fake_tool(&dir, "mkinitcpio", "", &log);
        rebuild_boot_image(&paths).unwrap();
        assert_eq!(read_log(&log), "limine-mkinitcpio");
        assert_eq!(boot_image_rebuild_hint(&paths), "sudo limine-mkinitcpio");

        let (dir, _) = temp_paths();
        fake_tool(&dir, "mkinitcpio", "", &log);
        fake_tool(&dir, "dracut", "", &log);
        paths.tool_dirs = vec![dir.to_string_lossy().into_owned()];
        let argv = boot_image_command(&paths).unwrap();
        assert_eq!(
            argv.join(" "),
            format!("{} -P", dir.join("mkinitcpio").display())
        );

        let (dir, _) = temp_paths();
        fake_tool(&dir, "dracut", "", &log);
        paths.tool_dirs = vec![dir.to_string_lossy().into_owned()];
        let argv = boot_image_command(&paths).unwrap();
        assert_eq!(
            argv.join(" "),
            format!("{} --regenerate-all --force", dir.join("dracut").display())
        );

        let (dir, _) = temp_paths();
        paths.tool_dirs = vec![dir.to_string_lossy().into_owned()];
        let err = rebuild_boot_image(&paths).unwrap_err();
        assert!(
            err.contains("mkinitcpio") && err.contains("dracut"),
            "{err}"
        );
    }

    #[test]
    fn rebuild_boot_image_never_reads_the_terminal() {
        let (dir, paths) = temp_paths();
        let log = dir.join("ran.log");
        fake_tool(
            &dir,
            "limine-mkinitcpio",
            "if read -r answer; then echo \"answered $answer\" >>\"$LOG\"; else echo eof >>\"$LOG\"; fi",
            &log,
        );
        rebuild_boot_image(&paths).unwrap();
        assert_eq!(read_log(&log), "limine-mkinitcpio\neof");
    }

    #[test]
    fn rebuild_boot_image_times_out() {
        let (dir, mut paths) = temp_paths();
        let log = dir.join("ran.log");
        fake_tool(&dir, "limine-mkinitcpio", "exec sleep 30", &log);
        paths.boot_timeout = Duration::from_millis(200);
        let start = std::time::Instant::now();
        let err = rebuild_boot_image(&paths).unwrap_err();
        assert!(err.contains("did not finish"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn apply_system_delegates_to_host_keymap() {
        let seen = std::cell::RefCell::new((String::new(), String::new(), String::new()));
        let l = Layout {
            layout: "de, us,".to_string(),
            variant: ",nodeadkeys".to_string(),
            options: "ctrl:nocaps".to_string(),
        };
        apply_system_with(&l, &|layout, variant, options| {
            *seen.borrow_mut() = (layout.into(), variant.into(), options.into());
            0
        })
        .unwrap();
        assert_eq!(
            *seen.borrow(),
            (
                "de,us".to_string(),
                ",nodeadkeys".to_string(),
                "ctrl:nocaps".to_string()
            )
        );
        assert!(apply_system_with(&l, &|_, _, _| 1).is_err());
    }

    #[test]
    fn boot_image_time_ignores_fallback() {
        let (dir, mut paths) = temp_paths();
        let base = SystemTime::now() - Duration::from_secs(2 * 3600);
        touch(&dir.join("ryoku_linux.efi"), base);
        touch(
            &dir.join("ryoku_linux-cachyos.efi"),
            base + Duration::from_secs(1800),
        );
        touch(
            &dir.join("initramfs-linux-fallback.img"),
            base + Duration::from_secs(5400),
        );
        paths.globs = vec![
            dir.join("*.efi").to_string_lossy().into_owned(),
            dir.join("initramfs-*.img").to_string_lossy().into_owned(),
        ];
        let (when, which) = boot_image_time(&paths);
        assert!(which.ends_with("ryoku_linux-cachyos.efi"), "{which}");
        assert_eq!(when, Some(base + Duration::from_secs(1800)));
    }

    #[test]
    fn boot_stale_when_vconsole_is_newer() {
        let (dir, paths) = temp_paths();
        let base = SystemTime::now() - Duration::from_secs(3600);
        let img = dir.join("ryoku_linux.efi");
        touch(&img, base);
        touch(
            std::path::Path::new(&paths.vconsole),
            base + Duration::from_secs(600),
        );
        let (stale, got) = boot_stale(&paths);
        assert!(stale);
        assert_eq!(got, img.to_string_lossy().into_owned());
        touch(&img, base + Duration::from_secs(1200));
        assert!(!boot_stale(&paths).0);
    }

    #[test]
    fn boot_stale_clears_after_rebuild_with_same_content() {
        let (dir, paths) = temp_paths();
        let log = dir.join("ran.log");
        fake_tool(&dir, "limine-mkinitcpio", "", &log);
        let base = SystemTime::now() - Duration::from_secs(3600);
        touch(&dir.join("ryoku_linux.efi"), base);
        std::fs::write(&paths.vconsole, b"KEYMAP=us\n").unwrap();
        set_mtime(
            std::path::Path::new(&paths.vconsole),
            base + Duration::from_secs(600),
        );
        assert!(boot_stale(&paths).0);
        rebuild_boot_image(&paths).unwrap();
        assert!(!boot_stale(&paths).0);
        std::fs::write(&paths.vconsole, b"KEYMAP=us\n").unwrap();
        set_mtime(
            std::path::Path::new(&paths.vconsole),
            base + Duration::from_secs(900),
        );
        assert!(
            !boot_stale(&paths).0,
            "same-content rewrite must not read as stale"
        );
        std::fs::write(&paths.vconsole, b"KEYMAP=fr\n").unwrap();
        set_mtime(
            std::path::Path::new(&paths.vconsole),
            base + Duration::from_secs(900),
        );
        assert!(boot_stale(&paths).0);
    }

    #[test]
    fn boot_stale_ignores_future_mtime() {
        let (dir, paths) = temp_paths();
        touch(
            &dir.join("ryoku_linux.efi"),
            SystemTime::now() - Duration::from_secs(3600),
        );
        touch(
            std::path::Path::new(&paths.vconsole),
            SystemTime::now() + Duration::from_secs(8 * 3600),
        );
        assert!(!boot_stale(&paths).0);
    }

    #[test]
    fn french_box_layers() {
        let (dir, paths) = temp_paths();
        let base = SystemTime::now() - Duration::from_secs(3600);
        touch(&dir.join("ryoku_linux.efi"), base);
        std::fs::write(&paths.vconsole, b"KEYMAP=fr-latin1\n").unwrap();
        set_mtime(
            std::path::Path::new(&paths.vconsole),
            base + Duration::from_secs(600),
        );
        std::fs::write(&paths.x11, b"").unwrap();

        assert_eq!(console_keymap_at(&paths.vconsole), "fr-latin1");
        assert_eq!(console_as_xkb(&console_keymap_at(&paths.vconsole)), "fr");
        assert_eq!(
            detect(
                &x11_layout_at(&paths.x11),
                &console_keymap_at(&paths.vconsole),
                ""
            )
            .layout,
            "fr"
        );
        assert!(boot_stale(&paths).0);
    }
}
