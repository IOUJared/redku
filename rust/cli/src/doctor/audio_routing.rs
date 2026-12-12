//! Playback stranded off the default sink, mirroring
//! `doctor/reconcile_audioroute.go`: connecting a headset makes it
//! the default sink, but PipeWire's stream-restore remembers a
//! device per application, so a stream already running keeps the old
//! one. Only the unambiguous case is healed: the default sink
//! carries no stream at all while another carries every stream.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SinkInput {
    pub id: String,
    pub sink: String,
}

/// Playing streams as (input id, sink id) pairs. `pactl list short
/// sink-inputs` prints them one per line, id first and sink second.
fn pactl_sink_inputs() -> Vec<SinkInput> {
    let Ok(out) = crate::sys::run_out("pactl", &["list", "short", "sink-inputs"]) else {
        return Vec::new();
    };
    parse_sink_inputs(&out)
}

pub(crate) fn parse_sink_inputs(out: &str) -> Vec<SinkInput> {
    let mut got = Vec::new();
    for line in out.trim().lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2 {
            got.push(SinkInput {
                id: fields[0].to_string(),
                sink: fields[1].to_string(),
            });
        }
    }
    got
}

/// A sink name's numeric index, since sink-inputs report the index
/// while the default sink is reported by name.
fn pactl_sink_index(name: &str) -> String {
    let Ok(out) = crate::sys::run_out("pactl", &["list", "short", "sinks"]) else {
        return String::new();
    };
    parse_sink_index(&out, name)
}

pub(crate) fn parse_sink_index(out: &str, name: &str) -> String {
    for line in out.trim().lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2 && fields[1] == name {
            return fields[0].to_string();
        }
    }
    String::new()
}

pub(crate) fn reconcile_audio_routing(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    if crate::sys::look_path("pactl").is_none() {
        return super::ok_res(redku_i18n::t("pactl absent, nothing to check"));
    }
    let Ok(out) = crate::sys::run_out("pactl", &["get-default-sink"]) else {
        return super::ok_res(redku_i18n::t("no PipeWire session to inspect"));
    };
    let def = out.trim().to_string();
    if def.is_empty() {
        return super::ok_res(redku_i18n::t("no default sink set"));
    }
    let idx = pactl_sink_index(&def);
    if idx.is_empty() {
        return super::ok_res(redku_i18n::tf("default sink %s not listed", &[&def]));
    }

    let inputs = pactl_sink_inputs();
    if inputs.is_empty() {
        return super::ok_res(redku_i18n::t("nothing playing"));
    }
    let mut stranded: Vec<String> = Vec::new();
    for input in &inputs {
        if input.sink == idx {
            return super::ok_res(redku_i18n::t("playback is on the default sink"));
        }
        stranded.push(input.id.clone());
    }

    if check_only {
        return super::would_res(redku_i18n::tf(
            "%d stream(s) playing off the default sink %s",
            &[&stranded.len(), &def],
        ))
        .with_fix("redku doctor");
    }
    let mut moved = 0;
    for id in &stranded {
        if crate::sys::run_quiet("pactl", &["move-sink-input", id, &def]).is_ok() {
            moved += 1;
        }
    }
    if moved == 0 {
        return super::warn_res(redku_i18n::tf(
            "%d stream(s) playing off the default sink %s",
            &[&stranded.len(), &def],
        ))
        .with_fix(redku_i18n::tf(
            "pactl move-sink-input %s %s",
            &[&stranded[0], &def],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "moved %d stream(s) onto the default sink %s",
        &[&moved, &def],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::os::unix::fs::PermissionsExt as _;

    const TWO_SINKS: &str =
        "30667\talsa_output.analog\tPipeWire\ts32le\tRUNNING\n38922\tbluez_output.bt\tPipeWire\tfloat32le\tIDLE\n";

    fn fake_pactl(default_sink: &str, sink_inputs: &str) -> (EnvGuard, std::path::PathBuf) {
        let bin = temp_dir("fake-pactl");
        let log = bin.join("moves.log");
        let script = format!(
            "#!/bin/sh\n\
             case \"$1 $2\" in\n\
             'get-default-sink ') printf '%s\\n' '{default_sink}' ;;\n\
             'list short') case \"$3\" in\n\
             sinks) printf '%s' '{TWO_SINKS}' ;;\n\
             sink-inputs) printf '%s' '{sink_inputs}' ;;\n\
             esac ;;\n\
             'move-sink-input '*) printf '%s->%s\\n' \"$2\" \"$3\" >> '{log}' ;;\n\
             esac\n",
            log = log.display()
        );
        let path = bin.join("pactl");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var("PATH").unwrap_or_default();
        let guard = EnvGuard::set(&[("PATH", &format!("{}:{old_path}", bin.display()))]);
        (guard, log)
    }

    fn read_log(log: &std::path::Path) -> String {
        std::fs::read_to_string(log).unwrap_or_default()
    }

    #[test]
    fn audio_routing_leaves_healthy_routing_alone() {
        let _lock = env_lock();
        let (_guard, log) = fake_pactl("bluez_output.bt", "37475\t38922\t37474\tPipeWire\n");
        let hooks = super::super::Hooks::default();
        let result = reconcile_audio_routing(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(read_log(&log), "", "healthy routing must not move anything");
    }

    #[test]
    fn audio_routing_moves_stranded_playback() {
        let _lock = env_lock();
        let (_guard, log) = fake_pactl("bluez_output.bt", "37475\t30667\t37474\tPipeWire\n");
        let hooks = super::super::Hooks::default();
        let result = reconcile_audio_routing(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(read_log(&log), "", "check-only must not move anything");

        let result = reconcile_audio_routing(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(
            read_log(&log).contains("37475->bluez_output.bt"),
            "stream not moved onto the default sink, log: {:?}",
            read_log(&log)
        );
    }

    #[test]
    fn audio_routing_leaves_deliberate_split_alone() {
        let _lock = env_lock();
        let (_guard, log) = fake_pactl(
            "bluez_output.bt",
            "37475\t30667\t37474\tPipeWire\n37476\t38922\t37474\tPipeWire\n",
        );
        let hooks = super::super::Hooks::default();
        let result = reconcile_audio_routing(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(read_log(&log), "");
    }

    #[test]
    fn audio_routing_ignores_silence() {
        let _lock = env_lock();
        let (_guard, log) = fake_pactl("bluez_output.bt", "");
        let hooks = super::super::Hooks::default();
        let result = reconcile_audio_routing(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(read_log(&log), "");
    }
}
