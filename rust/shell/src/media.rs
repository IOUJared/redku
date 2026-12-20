//! Music/calendar/weather/OSD/sound topics. Ported from Go `music.go`,
//! `calendar.go`, `weather.go`, `osd.go`, `sounds.go`, `powersounds.go`
//! (cue playback half), `devicesounds.go` (cue names), `record.go`.
//!
//! Deviations: the brightness watcher polls the sysfs attribute instead
//! of poll(2)/POLLPRI; `sound`/`record` one-shot verbs are exposed as
//! `sound_verb`/`record_verb` for the dispatch chunk.

use crate::daemon::Daemon;

#[path = "bar_media.rs"]
pub(crate) mod bar_media;
#[path = "media_calendar.rs"]
pub(crate) mod calendar;
#[path = "media_music.rs"]
pub(crate) mod music;
#[path = "media_osd.rs"]
pub(crate) mod osd;
#[path = "media_record.rs"]
pub(crate) mod record;
#[path = "media_sounds.rs"]
pub(crate) mod sounds;
#[path = "media_weather.rs"]
pub(crate) mod weather;

pub fn register(daemon: &Daemon) {
    // The bar-media publisher must exist before the music call
    // handler can forward track pushes to it.
    let bar = bar_media::register_bar_media(daemon);
    music::register_music(daemon, bar);
    calendar::register_calendar(daemon);
    weather::register_weather(daemon);
    osd::register_osd(daemon);
    // sounds.preview is registered by settings (Go registers it from
    // startSettings so it reads the live store); not duplicated here.
    record::register_record(daemon);
}

/// Go dispatch `sound <event>` (daemon.go).
#[allow(dead_code)]
pub fn sound_verb(event: &str) -> String {
    if !sounds::known_sound(event) {
        return "err sound: expected a known event".to_string();
    }
    sounds::play_sound(event);
    "ok".to_string()
}

/// Go dispatch `record ...` (record.go `record`).
#[allow(dead_code)]
pub fn record_verb(args: &[String]) -> String {
    record::record_verb(args)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bar_media_topic_registered_separate_from_music() {
        // Transplanted onto pristine HEAD this compiles (string
        // topic name only) and fails behaviourally: no such topic.
        let daemon = crate::daemon::Daemon::new_shared();
        super::register(&daemon);
        assert!(
            daemon.topic("bar-media").is_some(),
            "bar-media topic must exist alongside music"
        );
        assert!(daemon.topic("music").is_some());
    }
}
