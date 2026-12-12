//! The `redku keyboard` command, mirroring Go's
//! `internal/keyboard/cmd.go`: status, detect, and apply (with
//! the pkexec re-exec for tty-less callers).

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Layout, Paths};

fn usage_text() -> String {
    redku_i18n::t(
        "Usage: redku keyboard <command>\n\n  status [--json]      what layout each layer uses: desktop, greeter, console,\n                       and whether the boot image still carries an older one\n  detect               the layout this system records, and where it came from\n  apply [<layout>]     put a layout on the greeter and the console, and rebuild\n                       the boot image so the disk passphrase prompt follows.\n                       No layout means the desktop's own.\n      --no-boot        skip the boot image rebuild (greeter and TTY only)\n",
    )
    .to_string()
}

/// The `redku keyboard` entry point.
pub fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        print!("{}", usage_text());
        return Ok(());
    }
    match args[0].as_str() {
        "status" => run_status(&args[1..]),
        "detect" => run_detect(),
        "apply" => run_apply(&args[1..]),
        "-h" | "--help" | "help" => {
            print!("{}", usage_text());
            Ok(())
        }
        other => Err(redku_i18n::tf("unknown keyboard command: %s", &[&other])),
    }
}

/// Reads the layout the desktop uses, from the Hub's store. That
/// store is the source of truth: settings.lua is generated from it.
pub fn desktop_layout() -> Layout {
    desktop_layout_in(&PathBuf::from(crate::sys::config_home()).join("redku"))
}

pub fn desktop_layout_in(redku_dir: &Path) -> Layout {
    let nested = read_desktop_layout(&redku_dir.join("desktop.json"), true);
    if nested != Layout::default() {
        return nested;
    }
    read_desktop_layout(&redku_dir.join("hypr.json"), false)
}

/// Pulls the input leaves out of one store file. The Hub writes
/// them under desktop.input; the retired hypr.json carried them at
/// the top level and is still read.
fn read_desktop_layout(path: &Path, nested: bool) -> Layout {
    let Ok(body) = std::fs::read_to_string(path) else {
        return Layout::default();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Layout::default();
    };
    let input = if nested {
        doc.get("desktop").and_then(|d| d.get("input"))
    } else {
        doc.get("input")
    };
    let Some(input) = input else {
        return Layout::default();
    };
    let get = |key: &str| {
        input
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    Layout {
        layout: get("kbLayout"),
        variant: get("kbVariant"),
        options: get("kbOptions"),
    }
}

/// Every layer at once, plus whether they agree.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct State {
    pub desktop: String,
    pub greeter: String,
    pub console: String,
    #[serde(rename = "console_as_layout")]
    pub console_xkb: String,
    pub boot_image: String,
    pub boot_stale: bool,
    pub agrees: bool,
}

/// Gathers all four layers. Greeter and console are compared in
/// xkb terms, so a console keymap that spells the same layout
/// differently (uk for gb) is not reported as drift.
pub fn read_state(paths: &Paths) -> State {
    let desktop = desktop_layout().primary();
    let (stale, img) = super::boot_stale(paths);
    let greeter_full = super::x11_layout_at(&paths.x11);
    let greeter = greeter_full.split(',').next().unwrap_or("").to_string();
    let console = super::console_keymap_at(&paths.vconsole);
    let console_xkb = super::console_as_xkb(&console);
    // A layer that says nothing is unset, not disagreeing.
    let greeter_ok = greeter.is_empty() || desktop.is_empty() || greeter == desktop;
    let console_ok = console_xkb.is_empty() || desktop.is_empty() || console_xkb == desktop;
    State {
        agrees: greeter_ok && console_ok && !stale,
        desktop,
        greeter,
        console,
        console_xkb,
        boot_image: img,
        boot_stale: stale,
    }
}

fn run_status(args: &[String]) -> Result<(), String> {
    let paths = Paths::default();
    let s = read_state(&paths);
    if !args.is_empty() && args[0] == "--json" {
        let body = serde_json::to_string_pretty(&s).map_err(|err| err.to_string())?;
        println!("{body}");
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::tf("desktop   %s", &[&or_unset(&s.desktop)])
    );
    println!(
        "{}",
        redku_i18n::tf("greeter   %s", &[&or_unset(&s.greeter)])
    );
    println!(
        "{}",
        redku_i18n::tf("console   %s%s", &[&or_unset(&s.console), &xkb_note(&s)])
    );
    if s.boot_image.is_empty() {
        println!("{}", redku_i18n::t("boot      no image found"));
    } else if s.boot_stale {
        println!(
            "{}",
            redku_i18n::tf(
                "boot      %s is older than %s, so the passphrase prompt still uses the keymap it was built with",
                &[
                    &base_name(&s.boot_image),
                    &paths.vconsole,
                ],
            )
        );
    } else {
        println!(
            "{}",
            redku_i18n::tf(
                "boot      %s carries the current keymap",
                &[&base_name(&s.boot_image)]
            )
        );
    }
    if s.agrees {
        println!("{}", redku_i18n::t("\nevery layer agrees."));
    } else {
        println!(
            "{}",
            redku_i18n::t(
                "\nthey disagree; `redku keyboard apply` puts the desktop's layout on all of them."
            )
        );
    }
    Ok(())
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn xkb_note(s: &State) -> String {
    if !s.console_xkb.is_empty() && s.console_xkb != s.console {
        return redku_i18n::tf(" (%s as a layout)", &[&s.console_xkb]);
    }
    String::new()
}

fn or_unset(v: &str) -> String {
    if v.is_empty() {
        redku_i18n::t("unset").to_string()
    } else {
        v.to_string()
    }
}

fn run_detect() -> Result<(), String> {
    let paths = Paths::default();
    let got = super::detect(
        &super::x11_layout_at(&paths.x11),
        &super::console_keymap_at(&paths.vconsole),
        &super::system_locale(),
    );
    if got.layout.is_empty() {
        println!(
            "{}",
            redku_i18n::t("nothing on this system records a keyboard layout")
        );
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::tf("%s (from %s)", &[&got.layout, &got.source])
    );
    Ok(())
}

fn run_apply(args: &[String]) -> Result<(), String> {
    let (want, no_boot, resolved) = parse_apply_args(args)?;
    let paths = Paths::default();

    // The privileged pass (root, re-exec'd under pkexec) does the writes.
    if let Some(resolved) = resolved {
        return apply_system_and_boot(&paths, &resolved, no_boot);
    }

    let mut l = desktop_layout();
    if !want.is_empty() {
        l.layout = want;
    }
    if l.primary().is_empty() {
        return Err(
            redku_i18n::t("no layout to apply: pass one, or set it in Redku Settings").to_string(),
        );
    }

    // Both writes need root. In a terminal sudo/polkit can prompt,
    // but the Hub runs this with no controlling tty, so escalate
    // once through pkexec carrying the resolved layout so the root
    // pass touches no per-user config.
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if euid != 0 && !crate::sys::stdin_is_tty() && crate::sys::has("pkexec") {
        let self_path = std::env::current_exe().map_err(|err| {
            redku_i18n::tf(
                "locate the redku binary to escalate: %s",
                &[&err.to_string()],
            )
        })?;
        let mut re_args: Vec<String> = vec![
            self_path.to_string_lossy().into_owned(),
            "keyboard".to_string(),
            "apply".to_string(),
            "--resolved".to_string(),
            l.layout.clone(),
            l.variant.clone(),
            l.options.clone(),
        ];
        if no_boot {
            re_args.push("--no-boot".to_string());
        }
        let refs: Vec<&str> = re_args.iter().map(String::as_str).collect();
        return crate::sys::run(refs[0], &refs[1..]);
    }
    apply_system_and_boot(&paths, &l, no_boot)
}

/// Pulls the flags out of `keyboard apply` arguments. resolved is
/// present only for our own pkexec re-exec (`--resolved <layout>
/// <variant> <options>`), which hands the fully-resolved layout
/// across the privilege boundary.
fn parse_apply_args(args: &[String]) -> Result<(String, bool, Option<Layout>), String> {
    let mut want = String::new();
    let mut no_boot = false;
    let mut resolved: Option<Layout> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--no-boot" => no_boot = true,
            "--resolved" => {
                if i + 3 >= args.len() {
                    return Err(
                        redku_i18n::t("--resolved needs a layout, variant and options").to_string(),
                    );
                }
                resolved = Some(Layout {
                    layout: args[i + 1].clone(),
                    variant: args[i + 2].clone(),
                    options: args[i + 3].clone(),
                });
                i += 3;
            }
            _ if a.starts_with('-') => {
                return Err(redku_i18n::tf("unknown flag: %s", &[&a.to_string()]));
            }
            _ if want.is_empty() => want = a.clone(),
            _ => {
                return Err(redku_i18n::t("only one layout may be given").to_string());
            }
        }
        i += 1;
    }
    Ok((want, no_boot, resolved))
}

/// The two privileged writes: the greeter/console keymap and,
/// unless no_boot, the boot image rebuild. Runs as root when
/// reached through the pkexec re-exec.
fn apply_system_and_boot(paths: &Paths, l: &Layout, no_boot: bool) -> Result<(), String> {
    if l.primary().is_empty() {
        return Err(redku_i18n::t("no layout to apply").to_string());
    }
    super::apply_system(l)?;
    println!(
        "{}",
        redku_i18n::tf("greeter and console set to %s", &[&l.primary()])
    );
    if no_boot {
        println!(
            "{}",
            redku_i18n::tf(
                "boot image left alone; the disk passphrase prompt keeps its old keymap until `%s`",
                &[&super::boot_image_rebuild_hint(paths)]
            )
        );
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::t("rebuilding the boot image so the passphrase prompt follows...")
    );
    if let Err(err) = super::rebuild_boot_image(paths) {
        return Err(redku_i18n::tf(
            "%s\ngreeter and console are set; rerun `%s` to finish",
            &[&err, &super::boot_image_rebuild_hint(paths)],
        ));
    }
    println!(
        "{} {}",
        redku_i18n::t("done: the passphrase prompt, greeter, console and desktop all use"),
        l.primary()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_apply_args_cases() {
        let (want, no_boot, resolved) = parse_apply_args(&[
            "--resolved".into(),
            "fr".into(),
            "azerty".into(),
            "ctrl:nocaps".into(),
            "--no-boot".into(),
        ])
        .unwrap();
        assert!(want.is_empty());
        assert!(no_boot);
        assert_eq!(
            resolved,
            Some(Layout {
                layout: "fr".into(),
                variant: "azerty".into(),
                options: "ctrl:nocaps".into(),
            })
        );

        let (want, _, resolved) = parse_apply_args(&["us".into()]).unwrap();
        assert_eq!(want, "us");
        assert_eq!(resolved, None);

        for bad in [
            vec!["--resolved".to_string(), "us".into(), "".into()],
            vec!["--bogus".to_string()],
            vec!["us".to_string(), "de".into()],
        ] {
            assert!(parse_apply_args(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn desktop_layout_reads_nested_then_top_level() {
        let dir = crate::sys::testenv::temp_dir("kb-desktop-layout");
        std::fs::write(
            dir.join("desktop.json"),
            br#"{"desktop":{"input":{"kbLayout":"fr","kbVariant":"azerty","kbOptions":"ctrl:nocaps"}}}"#,
        )
        .unwrap();
        assert_eq!(
            desktop_layout_in(&dir),
            Layout {
                layout: "fr".into(),
                variant: "azerty".into(),
                options: "ctrl:nocaps".into(),
            }
        );

        let dir = crate::sys::testenv::temp_dir("kb-hypr-layout");
        std::fs::write(dir.join("hypr.json"), br#"{"input":{"kbLayout":"de"}}"#).unwrap();
        assert_eq!(desktop_layout_in(&dir).layout, "de");
    }
}
