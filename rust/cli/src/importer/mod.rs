//! The `redku import` front door, mirroring Go's
//! `internal/importer`: the engine lives in redku-hub; this is
//! the headless orchestrator that scans a dropped config,
//! auto-resolves every keybind clash by a single policy
//! (--keep), applies, and prints the result.

use std::collections::BTreeMap;
use std::io::Write as _;

use serde::{Deserialize, Serialize};

fn usage_text() -> String {
    redku_i18n::t(
        "Usage: redku import <path> [flags]\n\n  <path>              a config folder, a dropped ~/.config, or a dotfiles tree\n  --url <git-url>     clone a dotfiles repo instead of reading a local path\n  --keep mine|redku   how to settle every keybind clash (default: mine)\n  --undo [<ts>]       roll back the last import, or the one stamped <ts>\n\nHeadless: scan, resolve all conflicts to one side, apply, print the change set.\nThe Hub's Import page is the interactive path for reviewing clash by clash.\n",
    )
    .to_string()
}

/// Runs redku-hub with optional stdin, capturing stdout; stderr
/// streams through so clone progress and engine errors reach the
/// user live.
fn run_hub_live(stdin: Option<&[u8]>, args: &[&str]) -> Result<Vec<u8>, String> {
    let joined = args.join(" ");
    let mut cmd = std::process::Command::new("redku-hub");
    cmd.args(args)
        .stderr(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped());
    if stdin.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    } else {
        cmd.stdin(std::process::Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("redku-hub {joined}: {err}"))?;
    if let Some(payload) = stdin {
        if let Some(mut input) = child.stdin.take() {
            let _ = input.write_all(payload);
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|err| format!("redku-hub {joined}: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "redku-hub {joined}: {}",
            match out.status.code() {
                Some(code) => format!("exit status {code}"),
                None => "signal terminated".to_string(),
            }
        ));
    }
    Ok(out.stdout)
}

/// The hub seam: stdin payload in, stdout out.
pub trait HubRunner {
    fn run_hub(&self, stdin: Option<&[u8]>, args: &[&str]) -> Result<Vec<u8>, String>;
}

struct LiveHub;

impl HubRunner for LiveHub {
    fn run_hub(&self, stdin: Option<&[u8]>, args: &[&str]) -> Result<Vec<u8>, String> {
        run_hub_live(stdin, args)
    }
}

/// The narrowed scan contract: the resolved local source and, per
/// app, its id and each conflict's stable norm key.
#[derive(Debug, Deserialize, Default)]
struct ScanResult {
    #[serde(default)]
    source: String,
    #[serde(default)]
    apps: Vec<ScanApp>,
}

#[derive(Debug, Deserialize, Default)]
struct ScanApp {
    #[serde(default)]
    id: String,
    #[serde(default)]
    conflicts: Vec<ScanConflict>,
}

#[derive(Debug, Deserialize, Default)]
struct ScanConflict {
    #[serde(default)]
    norm: String,
}

/// The apply payload: which apps to include and how each
/// conflict (by norm) is settled, always a plain side string.
#[derive(Debug, Serialize, PartialEq)]
struct Decisions {
    source: String,
    apps: BTreeMap<String, AppChoice>,
    conflicts: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, PartialEq)]
struct AppChoice {
    include: bool,
}

#[derive(Debug, Deserialize, Default)]
struct ApplyResult {
    #[serde(default)]
    ts: String,
    #[serde(rename = "backupDir", default)]
    backup_dir: String,
    #[serde(rename = "filesWritten", default)]
    files_written: Vec<String>,
    #[serde(rename = "bindsIngested", default)]
    binds_ingested: i64,
    #[serde(rename = "rulesIngested", default)]
    rules_ingested: i64,
    #[serde(default)]
    unbinds: i64,
}

#[derive(Debug, Deserialize, Default)]
struct UndoResult {
    #[serde(default)]
    ts: String,
    #[serde(default)]
    restored: Vec<String>,
}

/// Turns a scan into the apply payload: import every detected
/// app and settle every conflict to `keep`. Pure.
fn build_decisions(scan: &ScanResult, keep: &str) -> Decisions {
    let mut decisions = Decisions {
        source: scan.source.clone(),
        apps: BTreeMap::new(),
        conflicts: BTreeMap::new(),
    };
    for app in &scan.apps {
        decisions
            .apps
            .insert(app.id.clone(), AppChoice { include: true });
        for conflict in &app.conflicts {
            decisions
                .conflicts
                .insert(conflict.norm.clone(), keep.to_string());
        }
    }
    decisions
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Options {
    source: String,
    keep: String,
    undo: bool,
    ts: String,
    help: bool,
}

/// Reads the flag surface. --url and the positional path are two
/// ways to name one source; --undo takes an optional timestamp.
fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut opts = Options {
        keep: "mine".to_string(),
        ..Default::default()
    };
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--url" => {
                i += 1;
                if i >= args.len() {
                    return Err(redku_i18n::t("--url needs a git URL").to_string());
                }
                opts.source = args[i].clone();
            }
            "--keep" => {
                i += 1;
                if i >= args.len() {
                    return Err(redku_i18n::t("--keep needs mine or redku").to_string());
                }
                opts.keep = args[i].clone();
            }
            "--undo" => opts.undo = true,
            "-h" | "--help" | "help" => opts.help = true,
            other => {
                if other.starts_with('-') {
                    return Err(redku_i18n::tf("unknown flag: %s", &[&other]));
                }
                positional.push(other.to_string());
            }
        }
        i += 1;
    }
    if opts.keep != "mine" && opts.keep != "redku" {
        return Err(redku_i18n::tf(
            "--keep must be mine or redku, got %q",
            &[&opts.keep],
        ));
    }
    if opts.undo {
        if let Some(first) = positional.first() {
            opts.ts = first.clone();
        }
    } else if opts.source.is_empty() {
        if let Some(first) = positional.first() {
            opts.source = first.clone();
        }
    }
    Ok(opts)
}

/// The `redku import` entry point.
pub fn run(args: &[String]) -> Result<(), String> {
    run_with(args, &LiveHub)
}

fn run_with(args: &[String], hub: &dyn HubRunner) -> Result<(), String> {
    let opts = parse_args(args)?;
    if opts.help {
        print!("{}", usage_text());
        return Ok(());
    }
    if opts.undo {
        return run_undo(hub, &opts.ts);
    }
    if opts.source.is_empty() {
        print!("{}", usage_text());
        return Err(redku_i18n::t("import needs a path or --url <git-url>").to_string());
    }
    run_import(hub, &opts.source, &opts.keep)
}

fn run_import(hub: &dyn HubRunner, source: &str, keep: &str) -> Result<(), String> {
    let out = hub.run_hub(None, &["import", "scan", source])?;
    let scan: ScanResult = serde_json::from_slice(&out)
        .map_err(|err| redku_i18n::tf("parsing scan result: %v", &[&err.to_string()]))?;
    let payload =
        serde_json::to_vec(&build_decisions(&scan, keep)).map_err(|err| err.to_string())?;
    let out = hub.run_hub(Some(&payload), &["import", "apply", "-"])?;
    let res: ApplyResult = serde_json::from_slice(&out)
        .map_err(|err| redku_i18n::tf("parsing apply result: %v", &[&err.to_string()]))?;
    print_apply(&res, scan.apps.len());
    Ok(())
}

fn run_undo(hub: &dyn HubRunner, ts: &str) -> Result<(), String> {
    let mut args: Vec<&str> = vec!["import", "undo"];
    if !ts.is_empty() {
        args.push(ts);
    }
    let out = hub.run_hub(None, &args)?;
    let res: UndoResult = serde_json::from_slice(&out)
        .map_err(|err| redku_i18n::tf("parsing undo result: %v", &[&err.to_string()]))?;
    if res.restored.is_empty() {
        println!("{}", redku_i18n::t("Nothing to undo."));
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::tf("Undid import %s, restored:", &[&res.ts])
    );
    for file in &res.restored {
        println!("  {file}");
    }
    Ok(())
}

fn print_apply(res: &ApplyResult, apps: usize) {
    println!(
        "{}",
        redku_i18n::tf("Imported %s.", &[&count(apps, redku_i18n::t("app"))])
    );
    println!(
        "{}",
        redku_i18n::tf("  binds ingested: %d", &[&res.binds_ingested])
    );
    println!(
        "{}",
        redku_i18n::tf("  window rules ingested: %d", &[&res.rules_ingested])
    );
    println!("{}", redku_i18n::tf("  unbinds added: %d", &[&res.unbinds]));
    println!(
        "{}",
        redku_i18n::tf("  files written: %s", &[&res.files_written.join(", ")])
    );
    println!("{}", redku_i18n::tf("  backup: %s", &[&res.backup_dir]));
    println!(
        "{}",
        redku_i18n::tf("\nUndo with: redku import --undo %s", &[&res.ts])
    );
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SCAN: &str = r#"{
  "source": "/tmp/redku-import-1234",
  "apps": [
    {
      "id": "hyprland",
      "conflicts": [
        { "combo": "SUPER + Q", "norm": "q+super" },
        { "combo": "SUPER + Return", "norm": "return+super" }
      ]
    },
    { "id": "kitty", "conflicts": [] }
  ]
}"#;

    fn parse_sample() -> ScanResult {
        serde_json::from_str(SAMPLE_SCAN).expect("sample scan")
    }

    #[test]
    fn build_decisions_includes_every_app() {
        let d = build_decisions(&parse_sample(), "mine");
        assert_eq!(d.source, "/tmp/redku-import-1234");
        assert_eq!(d.apps.len(), 2);
        assert!(d.apps["hyprland"].include && d.apps["kitty"].include);
    }

    #[test]
    fn build_decisions_resolves_conflicts_to_chosen_side() {
        for keep in ["mine", "redku"] {
            let d = build_decisions(&parse_sample(), keep);
            assert_eq!(d.conflicts.len(), 2, "keep={keep}");
            for norm in ["q+super", "return+super"] {
                assert_eq!(d.conflicts[norm], keep, "keep={keep} norm={norm}");
            }
        }
    }

    #[test]
    fn build_decisions_marshals_to_contract_shape() {
        let payload = serde_json::to_vec(&build_decisions(&parse_sample(), "mine")).unwrap();
        let got: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(got["source"], "/tmp/redku-import-1234");
        assert_eq!(got["apps"]["hyprland"]["include"], true);
        assert_eq!(got["apps"]["kitty"]["include"], true);
        assert_eq!(got["conflicts"]["q+super"], "mine");
    }

    #[test]
    fn parse_args_cases() {
        let cases: Vec<(Vec<&str>, Options)> = vec![
            (
                vec!["/dots"],
                Options {
                    source: "/dots".into(),
                    keep: "mine".into(),
                    ..Default::default()
                },
            ),
            (
                vec!["/dots", "--keep", "redku"],
                Options {
                    source: "/dots".into(),
                    keep: "redku".into(),
                    ..Default::default()
                },
            ),
            (
                vec!["--url", "https://x/y.git"],
                Options {
                    source: "https://x/y.git".into(),
                    keep: "mine".into(),
                    ..Default::default()
                },
            ),
            (
                vec!["--undo"],
                Options {
                    keep: "mine".into(),
                    undo: true,
                    ..Default::default()
                },
            ),
            (
                vec!["--undo", "20260818-140322"],
                Options {
                    keep: "mine".into(),
                    undo: true,
                    ts: "20260818-140322".into(),
                    ..Default::default()
                },
            ),
        ];
        for (args, want) in cases {
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            assert_eq!(parse_args(&owned).unwrap(), want, "{args:?}");
        }
        assert!(parse_args(&["/dots".into(), "--keep".into(), "both".into()]).is_err());
        assert!(parse_args(&["--bogus".into()]).is_err());
        assert!(parse_args(&["--url".into()]).is_err());
    }

    type HubCall = (Option<Vec<u8>>, Vec<String>);

    struct FakeHub {
        scan: Vec<u8>,
        apply: Vec<u8>,
        calls: std::cell::RefCell<Vec<HubCall>>,
    }

    impl HubRunner for FakeHub {
        fn run_hub(&self, stdin: Option<&[u8]>, args: &[&str]) -> Result<Vec<u8>, String> {
            self.calls.borrow_mut().push((
                stdin.map(|b| b.to_vec()),
                args.iter().map(|s| s.to_string()).collect(),
            ));
            if args[1] == "scan" {
                Ok(self.scan.clone())
            } else {
                Ok(self.apply.clone())
            }
        }
    }

    #[test]
    fn run_import_drives_scan_then_apply() {
        let hub = FakeHub {
            scan: SAMPLE_SCAN.as_bytes().to_vec(),
            apply: br#"{"ts":"20260818-140322","backupDir":"/bak","filesWritten":["a"],"bindsIngested":3,"rulesIngested":2,"unbinds":1}"#.to_vec(),
            calls: std::cell::RefCell::new(Vec::new()),
        };
        run_with(&["/dots".to_string()], &hub).unwrap();
        let calls = hub.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1, vec!["import", "scan", "/dots"]);
        assert_eq!(calls[1].1, vec!["import", "apply", "-"]);
        let payload: serde_json::Value =
            serde_json::from_slice(calls[1].0.as_ref().unwrap()).unwrap();
        assert_eq!(payload["conflicts"]["q+super"], "mine");
    }
}
