//! Bar-media publisher (slice 1 of the GPUI bar port): the daemon-side
//! source behind the `bar-media` topic the GPUI bar segment in
//! `redku-shell-ui` (`bar.rs`) subscribes to.
//!
//! Shape: `{title, artist, playing, levels:[f32;40]}`. This topic is
//! additive and separate from `music`: the QML subscriber of `music`
//! (`services/Music.qml`) never sees a 30 fps frame, because `music`
//! frames keep their exact shape and rate. Only shell-ui subscribes
//! here.
//!
//! Single-owner rule for cava: the daemon spawns its one cava child
//! only while the one gate (`lifecycle::bar_enabled`, captured at
//! registration; toggling it means restarting the daemon, like the
//! other `REDKU_SHELL_UI_*` gates) holds AND at least one subscriber
//! is attached to `bar-media`. The daemon sets `REDKU_SHELL_UI_BAR=1`
//! in the qs and shell-ui environments under the same predicate
//! (`lifecycle::qs_env`), so QML stands its MPRIS slot and its cava
//! feed down exactly when -- and only when -- this publisher may run
//! and shell-ui creates its bar windows from that same env.
//! Gate off => nothing changes anywhere: no publisher thread activity,
//! no env flag, QML owns the bar.
//!
//! cava config mirrors the QML `CavaFeed` plugin
//! (`ryoku/shell/plugin/cavafeed.cpp` `writeConfig`): 40 bars,
//! 30 fps, pipewire method, raw binary 16-bit mono on stdout, and
//! the peak-follow gain from `processFrame` ported in
//! `process_cava_frame`. Source defaults to `auto`; the QML feed
//! uses the music sink's `.monitor`, which the daemon cannot see, so
//! `REDKU_BAR_CAVA_SOURCE` overrides it when set.
//!
//! Track state arrives on the existing `music.track` call: QML
//! `Music.push()` also sends `playing` (additive field the daemon's
//! `MusicTrack` accepts; the `music` topic frame shape is unchanged
//! and does not carry it).
//!
//! Supervision: a cava that dies instantly (bad source, missing
//! binary) must not fork-loop. Restarts back off exponentially
//! (1 s doubling to 60 s, reset after a healthy run of >= 30 frames),
//! one stderr line per state change, the config file is written once
//! per parameter change, and every exit path reaps the child. The
//! frame reader runs on its own thread feeding a channel, so a
//! wedged cava (no frames) is noticed within one recv timeout and
//! killed when the last subscriber leaves instead of blocking the
//! loop inside `read_exact` forever.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const BAR_MEDIA_TOPIC: &str = "bar-media";
pub const BAR_MEDIA_ENV: &str = "REDKU_SHELL_UI_BAR";
pub const BAR_LEVELS: usize = 40;
/// cava raw frame: 40 bars x 16-bit mono samples.
pub const CAVA_FRAME_BYTES: usize = BAR_LEVELS * 2;
/// Frames that prove a cava run healthy (1 s of the 30 fps feed);
/// reaching it resets the restart backoff, as `CavaFeed` resets its
/// restart delay on every frame.
pub const HEALTHY_FRAMES: u64 = 30;

const PEAK_TARGET: f32 = 0.6;
const PEAK_RELEASE_MS: f32 = 8000.0;
const QUIET_BOOST_MAX: f32 = 8.0;
const LOUD_CUT_MIN: f32 = 0.5;
const NO_SUBSCRIBER_POLL_MS: u64 = 250;
const RECV_TIMEOUT_MS: u64 = 500;

/// Exponential restart backoff: 1 s doubling to a 60 s cap, reset
/// after a healthy run. Pure state machine so the crash-loop bound
/// is unit-testable without spawning anything.
#[derive(Debug)]
pub struct Backoff {
    delay: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            delay: Duration::from_secs(1),
        }
    }
}

impl Backoff {
    /// The delay to sleep before the next attempt; escalates for the
    /// following one.
    pub fn next_delay(&mut self) -> Duration {
        let wait = self.delay;
        self.delay = (self.delay * 2).min(Duration::from_secs(60));
        wait
    }

    pub fn reset(&mut self) {
        self.delay = Duration::from_secs(1);
    }

    pub fn current(&self) -> Duration {
        self.delay
    }
}

/// Peak-follow state ported from `cavafeed.cpp` `processFrame`.
#[derive(Debug, Default)]
pub struct PeakFollow {
    peak: f32,
    last: Option<Instant>,
}

/// One 80-byte cava frame -> 40 levels in [0, 1], peak-follow gain
/// applied exactly as the QML plugin does (noise floor 0, its
/// default). The 1000 ms elapsed cap matches `cavafeed.cpp`
/// (`std::min(now - m_lastFrameMs, qint64(1000))`). Pure; `now` is
/// injected for tests.
pub fn process_cava_frame(bytes: &[u8], peak: &mut PeakFollow, now: Instant) -> Vec<f32> {
    let mut raw = [0f32; BAR_LEVELS];
    let mut frame_max = 0f32;
    for (i, slot) in raw.iter_mut().enumerate() {
        let lo = bytes.get(i * 2).copied().unwrap_or(0) as f32;
        let hi = bytes.get(i * 2 + 1).copied().unwrap_or(0) as f32;
        *slot = (lo + hi * 256.0) / 65535.0;
        frame_max = frame_max.max(*slot);
    }
    let elapsed_ms = match peak.last {
        Some(last) => now.saturating_duration_since(last).as_secs_f32() * 1000.0,
        None => 0.0,
    };
    let decay = (-elapsed_ms.min(1000.0) / PEAK_RELEASE_MS).exp();
    peak.peak = frame_max.max(peak.peak * decay);
    let gain = if peak.peak > 0.0 {
        (PEAK_TARGET / peak.peak).clamp(LOUD_CUT_MIN, QUIET_BOOST_MAX)
    } else {
        1.0
    };
    peak.last = Some(now);
    raw.iter().map(|v| (v * gain).min(1.0)).collect()
}

/// The cava config the daemon writes, mirroring
/// `cavafeed.cpp` `writeConfig` for the AudioBars feed parameters
/// (40 bars, 30 fps, pipewire, autosens, sensitivity 150, noise
/// reduction 25).
pub fn cava_config(source: &str) -> String {
    format!(
        "[general]\nframerate = 30\nbars = {BAR_LEVELS}\nautosens = 1\nsensitivity = 150\n\n[input]\nmethod = pipewire\nsource = {source}\nactive = 1\n\n[output]\nmethod = raw\nraw_target = /dev/stdout\ndata_format = binary\nbit_format = 16bit\nchannels = mono\nmono_option = average\n\n[smoothing]\nnoise_reduction = 25\n"
    )
}

pub fn cava_source() -> String {
    match std::env::var("REDKU_BAR_CAVA_SOURCE") {
        Ok(s) if !s.trim().is_empty() => s.trim().replace(['\n', '\r'], " "),
        _ => "auto".to_string(),
    }
}

pub fn cava_config_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join(format!("redku-cava-daemon-{}.conf", std::process::id()))
}

/// Write the cava config only when it changed since the last write
/// (`cache` holds the last content written). Returns true when a
/// write happened. A failed write leaves the cache untouched so the
/// next spawn retries instead of running a stale/missing config.
pub fn ensure_cava_config(path: &Path, desired: &str, cache: &mut Option<String>) -> bool {
    if cache.as_deref() == Some(desired) {
        return false;
    }
    match std::fs::write(path, desired) {
        Ok(()) => {
            *cache = Some(desired.to_string());
            true
        }
        Err(_) => false,
    }
}

#[derive(Clone, Debug, Default)]
struct TrackState {
    title: String,
    artist: String,
    playing: bool,
    levels: Vec<f32>,
}

pub struct BarPublisher {
    topic: Arc<StateTopic>,
    track: Mutex<TrackState>,
    peak: Mutex<PeakFollow>,
}

impl BarPublisher {
    pub fn new(topic: Arc<StateTopic>) -> Arc<BarPublisher> {
        Arc::new(BarPublisher {
            topic,
            track: Mutex::new(TrackState::default()),
            peak: Mutex::new(PeakFollow::default()),
        })
    }

    /// The pinned `bar-media` frame shape.
    pub fn frame_value(&self) -> Value {
        let t = self.track.lock().unwrap();
        json!({
            "title": t.title,
            "artist": t.artist,
            "playing": t.playing,
            "levels": t.levels,
        })
    }

    /// A `music.track` push arrived: update title/artist/playing and
    /// republish (the topic suppresses byte-identical repeats, so a
    /// metadata-only push that changes nothing visible costs no
    /// frame). Levels ride along unchanged.
    pub fn note_track(&self, title: &str, artist: &str, playing: bool) {
        {
            let mut t = self.track.lock().unwrap();
            t.title = title.to_string();
            t.artist = artist.to_string();
            t.playing = playing;
        }
        let frame = self.frame_value();
        self.topic.publish_json(&frame);
    }

    /// One cava frame: fold levels in and publish. Returns false
    /// when the caller should stop the child (no subscriber anymore).
    pub fn note_cava_frame(&self, bytes: &[u8], now: Instant) -> bool {
        if self.topic.subscriber_count() == 0 {
            return false;
        }
        let levels = {
            let mut peak = self.peak.lock().unwrap();
            process_cava_frame(bytes, &mut peak, now)
        };
        {
            let mut t = self.track.lock().unwrap();
            if t.levels == levels {
                return true;
            }
            t.levels = levels;
        }
        let frame = self.frame_value();
        self.topic.publish_json(&frame);
        true
    }

    pub fn subscriber_count(&self) -> usize {
        self.topic.subscriber_count()
    }
}

/// Kill (if still running) and reap. Every supervision exit path goes
/// through here so no zombie or leaked cava survives a state change,
/// including the defensive `stdout.take() == None` path.
fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Sleep in short slices so a closed gate (or daemon shutdown in
/// tests) is noticed promptly instead of after a 60 s backoff.
fn sleep_or_stop(dur: Duration, should_run: &(dyn Fn() -> bool + Send)) {
    let deadline = Instant::now() + dur;
    loop {
        if !should_run() {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

/// The cava supervision loop. Spawned only when the gate was on at
/// registration; `should_run` is the captured gate predicate (the
/// subscriber half is re-checked live every frame/timeout).
pub fn run_cava_loop(
    publisher: Arc<BarPublisher>,
    cava_bin: String,
    should_run: impl Fn() -> bool + Send + 'static,
) {
    let should_run = Arc::new(should_run);
    let config_path = cava_config_path();
    let mut config_cache: Option<String> = None;
    let mut backoff = Backoff::default();
    let mut last_state = "";
    while should_run() {
        if publisher.subscriber_count() == 0 {
            if last_state != "idle" {
                eprintln!("bar-media: cava stopped (no subscribers)");
                last_state = "idle";
            }
            sleep_or_stop(
                Duration::from_millis(NO_SUBSCRIBER_POLL_MS),
                should_run.as_ref(),
            );
            continue;
        }
        let desired = cava_config(&cava_source());
        ensure_cava_config(&config_path, &desired, &mut config_cache);
        let mut child = match Command::new(&cava_bin)
            .args(["-p", &config_path.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let wait = backoff.next_delay();
                eprintln!(
                    "bar-media: cava spawn failed ({e}); retry in {}s",
                    wait.as_secs()
                );
                last_state = "spawn-failed";
                sleep_or_stop(wait, should_run.as_ref());
                continue;
            }
        };
        eprintln!("bar-media: cava started");
        last_state = "running";
        let started = Instant::now();
        let mut stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                // Unreachable with Stdio::piped(); reap anyway so a
                // defensive path can never leak the child.
                reap(&mut child);
                let wait = backoff.next_delay();
                eprintln!(
                    "bar-media: cava stdout missing; retry in {}s",
                    wait.as_secs()
                );
                sleep_or_stop(wait, should_run.as_ref());
                continue;
            }
        };
        // Reader thread: a wedged cava must not block the loop in
        // read_exact past a subscriber departure. Killing the child
        // EOFs the pipe and ends the reader.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(180);
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; CAVA_FRAME_BYTES];
            loop {
                match stdout.read_exact(&mut buf) {
                    Ok(()) => {
                        if tx.send(buf.to_vec()).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        });
        let mut frames: u64 = 0;
        let mut stop_reason: Option<&'static str> = None;
        loop {
            match rx.recv_timeout(Duration::from_millis(RECV_TIMEOUT_MS)) {
                Ok(bytes) => {
                    frames += 1;
                    if frames == HEALTHY_FRAMES {
                        backoff.reset();
                    }
                    if !should_run() || !publisher.note_cava_frame(&bytes, Instant::now()) {
                        stop_reason = Some(if should_run() {
                            "no subscribers"
                        } else {
                            "gate closed"
                        });
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if !should_run() {
                        stop_reason = Some("gate closed");
                        break;
                    }
                    if publisher.subscriber_count() == 0 {
                        stop_reason = Some("no subscribers");
                        break;
                    }
                    // Source stall with subscribers live: keep
                    // waiting; cava emits silent frames normally,
                    // so only a wedged child sits here, and the
                    // subscriber/gate checks above bound it.
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // Status before kill: an already-exited child reports its
        // real exit; kill+wait reaps either way.
        let status = child.try_wait().ok().flatten();
        reap(&mut child);
        let _ = reader.join();
        match stop_reason {
            Some(reason) => {
                eprintln!("bar-media: cava stopped ({reason})");
                last_state = "idle";
                if reason == "gate closed" {
                    break;
                }
            }
            None => {
                if frames >= HEALTHY_FRAMES {
                    // Healthy run ended (EOF): restart promptly at
                    // the reset delay, logged as its own change.
                    let wait = backoff.next_delay();
                    eprintln!(
                        "bar-media: cava exited ({:?}) after {} frames in {:?}; retry in {}s",
                        status.map(|s| s.to_string()),
                        frames,
                        started.elapsed(),
                        wait.as_secs()
                    );
                    sleep_or_stop(wait, should_run.as_ref());
                } else {
                    let wait = backoff.next_delay();
                    eprintln!(
                        "bar-media: cava exited ({:?}) after {} frames; retry in {}s",
                        status.map(|s| s.to_string()),
                        frames,
                        wait.as_secs()
                    );
                    last_state = "exited";
                    sleep_or_stop(wait, should_run.as_ref());
                }
            }
        }
    }
}

/// Register the topic and publisher. Returns the publisher so
/// `media::register` can hand it to the music call handler.
/// The cava loop thread starts iff `lifecycle::bar_enabled()` holds
/// NOW; with the gate off this registers an inert topic (title-only
/// frames are still published for any subscriber, levels stay empty).
pub fn register_bar_media(daemon: &Daemon) -> Arc<BarPublisher> {
    let topic = daemon.register_topic(BAR_MEDIA_TOPIC);
    let publisher = BarPublisher::new(topic);
    if crate::lifecycle::bar_enabled() {
        let p = Arc::clone(&publisher);
        // Captured once (restart-to-toggle, see module docs); the
        // subscriber half of the rule is re-checked every frame.
        std::thread::spawn(move || {
            run_cava_loop(p, "cava".to_string(), || true);
        });
    }
    publisher
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publisher_with_subscriber() -> (Arc<BarPublisher>, Arc<StateTopic>) {
        let topic = Arc::new(StateTopic::new());
        // `Subscription` has no Drop impl (the serve loop unsubscribes
        // explicitly), so one subscribe here keeps subscriber_count
        // at 1 for the life of the topic, as in topics.rs tests.
        let _sub = topic.subscribe();
        let p = BarPublisher::new(Arc::clone(&topic));
        (p, topic)
    }

    fn stub_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("redku-bar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_stub(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::io::Write;
        let stub = dir.join(name);
        let mut f = std::fs::File::create(&stub).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        stub
    }

    #[test]
    fn backoff_doubles_to_cap_and_resets() {
        let mut b = Backoff::default();
        let seq: Vec<u64> = (0..8).map(|_| b.next_delay().as_secs()).collect();
        assert_eq!(seq, vec![1, 2, 4, 8, 16, 32, 60, 60]);
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_secs(1));
        assert_eq!(b.current(), Duration::from_secs(2));
    }

    #[test]
    fn config_written_once_per_parameter_change() {
        let dir = stub_dir("cfg");
        let path = dir.join("cava.conf");
        let mut cache: Option<String> = None;
        assert!(ensure_cava_config(&path, "a", &mut cache));
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert!(!ensure_cava_config(&path, "a", &mut cache));
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            mtime,
            "unchanged config must not be rewritten"
        );
        assert!(ensure_cava_config(&path, "b", &mut cache));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn golden_frame_shape_matches_bar_rs() {
        // The exact cross-crate contract `bar.rs` `apply_bar_frame`
        // pins. The `music` topic frame must NOT gain these fields
        // (see media_music tests).
        let (p, topic) = publisher_with_subscriber();
        p.note_track("Song", "Band", true);
        let v = p.frame_value();
        assert_eq!(v["title"], "Song");
        assert_eq!(v["artist"], "Band");
        assert_eq!(v["playing"], true);
        assert_eq!(v["levels"], json!([]));
        assert_eq!(topic.subscriber_count(), 1);
    }

    #[test]
    fn cava_frame_peak_follow_port() {
        // All-zero frame: levels 0, peak stays 0, gain 1.
        let mut peak = PeakFollow::default();
        let now = Instant::now();
        let zeros = process_cava_frame(&[0u8; CAVA_FRAME_BYTES], &mut peak, now);
        assert_eq!(zeros, vec![0.0; BAR_LEVELS]);
        // Full-scale frame: raw 1.0, peak 1.0, gain 0.6/1.0 clamped
        // to [0.5, 8] = 0.6, so levels are 0.6 (the C++ gain).
        let mut full = [0u8; CAVA_FRAME_BYTES];
        for i in 0..BAR_LEVELS {
            full[i * 2] = 0xFF;
            full[i * 2 + 1] = 0xFF;
        }
        let levels = process_cava_frame(&full, &mut peak, now + Duration::from_millis(33));
        assert!(levels.iter().all(|v| (*v - 0.6).abs() < 1e-6), "{levels:?}");
        // Short frame reads missing bytes as 0 instead of panicking.
        assert_eq!(
            process_cava_frame(&[0xFF], &mut peak, now).len(),
            BAR_LEVELS
        );
    }

    #[test]
    fn cava_config_mirrors_cavafeed() {
        let cfg = cava_config("auto");
        for needle in [
            "framerate = 30",
            "bars = 40",
            "method = pipewire",
            "source = auto",
            "data_format = binary",
            "bit_format = 16bit",
            "noise_reduction = 25",
        ] {
            assert!(cfg.contains(needle), "missing {needle} in:\n{cfg}");
        }
    }

    #[test]
    fn note_cava_frame_stops_without_subscriber() {
        let topic = Arc::new(StateTopic::new());
        let p = BarPublisher::new(topic);
        assert!(!p.note_cava_frame(&[0u8; CAVA_FRAME_BYTES], Instant::now()));
    }

    #[test]
    fn no_subscriber_spawns_no_cava() {
        // Owner rule: gate on but zero subscribers => zero spawns.
        let dir = stub_dir("nosub");
        let log = dir.join("argv.log");
        let stub = write_stub(
            &dir,
            "cava-stub",
            &format!("#!/bin/sh\necho spawned >> '{}'\nexit 1\n", log.display()),
        );
        let topic = Arc::new(StateTopic::new());
        let p = BarPublisher::new(topic);
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g = Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            run_cava_loop(p, stub.to_string_lossy().into_owned(), move || {
                g.load(std::sync::atomic::Ordering::SeqCst)
            })
        });
        std::thread::sleep(Duration::from_millis(700));
        gate.store(false, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(argv.lines().count(), 0, "cava spawned with no subscriber");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_loop_backs_off_instead_of_fork_looping() {
        // A cava that exits immediately: with 1s-to-60s backoff the
        // spawns in ~2.6 s are at t=0, t=1s, t=3s... so at most 3,
        // where the pre-fix 250 ms loop forked ~10 times in the same
        // window and kept going forever with no log.
        let dir = stub_dir("crash");
        let log = dir.join("argv.log");
        let stub = write_stub(
            &dir,
            "cava-stub",
            &format!("#!/bin/sh\necho spawned >> '{}'\nexit 1\n", log.display()),
        );
        let (p, _topic) = publisher_with_subscriber();
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g = Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            run_cava_loop(p, stub.to_string_lossy().into_owned(), move || {
                g.load(std::sync::atomic::Ordering::SeqCst)
            })
        });
        std::thread::sleep(Duration::from_millis(2600));
        gate.store(false, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        let spawns = argv.lines().count();
        assert!(
            (1..=3).contains(&spawns),
            "expected 1..=3 backed-off spawns in 2.6s, got {spawns}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stub_cava_spawns_once_per_run_and_publishes() {
        // run_cava_loop takes the binary path directly (no PATH
        // games). The stub logs argv, prints 3 zero frames then 2
        // distinct frames, then sleeps holding stdout open: the loop
        // must spawn exactly once and publish the distinct frame.
        // Closing the gate ends the loop promptly (recv timeout <
        // stub sleep), and the child is killed and reaped.
        let dir = stub_dir("happy");
        let log = dir.join("argv.log");
        let stub = write_stub(
            &dir,
            "cava-stub",
            &format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\npython3 -c '\nimport sys, time\nfor v in (0,0,0,32768,32768):\n    sys.stdout.buffer.write(bytes([v & 255, (v >> 8) & 255]) * 40)\n    sys.stdout.buffer.flush()\ntime.sleep(3)\n'\n",
                log.display()
            ),
        );
        let (p, _topic) = publisher_with_subscriber();
        p.note_track("T", "A", true);
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g = Arc::clone(&gate);
        let p_thread = Arc::clone(&p);
        let handle = std::thread::spawn(move || {
            run_cava_loop(p_thread, stub.to_string_lossy().into_owned(), move || {
                g.load(std::sync::atomic::Ordering::SeqCst)
            })
        });
        // Poll (not a fixed sleep): under parallel-builder load the
        // stub's python startup can exceed any short fixed wait.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let lv = p.frame_value()["levels"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if lv.iter().any(|v| v.as_f64().unwrap_or(0.0) > 0.3) {
                break;
            }
            assert!(Instant::now() < deadline, "stub frame never published");
            std::thread::sleep(Duration::from_millis(50));
        }
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        // One log line per spawn (`-p <conf>`); counting lines, not
        // "-p" substrings (the sandbox path itself contains one).
        assert_eq!(argv.lines().count(), 1, "exactly one spawn: {argv}");
        assert!(
            argv.starts_with("-p "),
            "spawn argv is cava -p <conf>: {argv}"
        );
        let frame = p.frame_value();
        let levels = frame["levels"].as_array().unwrap();
        assert_eq!(levels.len(), BAR_LEVELS);
        assert!(
            levels.iter().all(|v| v.as_f64().unwrap() > 0.3),
            "{levels:?}"
        );
        gate.store(false, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
