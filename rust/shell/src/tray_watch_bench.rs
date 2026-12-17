//! Tray signal-watch regression tests and the release idle benchmark, kept
//! out of the production `tray.rs` file so the tray itself stays focused.

use super::integration_tests::throwaway_bus;
use super::*;

async fn connect(addr: &str) -> Connection {
    zbus::connection::Builder::address(addr)
        .expect("builder address")
        .build()
        .await
        .expect("connect")
}

fn ping_rule(iface: &'static str) -> MatchRule<'static> {
    MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(iface)
        .expect("interface")
        .member("Ping")
        .expect("member")
        .build()
}

async fn ping_streams(conn: &Connection, ifaces: &[&'static str]) -> Vec<MessageStream> {
    let mut streams = Vec::new();
    for iface in ifaces {
        streams.push(
            MessageStream::for_match_rule(ping_rule(iface), conn, Some(16))
                .await
                .expect("stream"),
        );
    }
    streams
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_signal_wakes_on_the_matching_stream() {
    let (addr, _reap) = throwaway_bus().await;
    let conn = connect(&addr).await;
    let sender = connect(&addr).await;
    let mut streams = ping_streams(&conn, &["org.example.Idle", "org.example.Busy"]).await;
    let emit = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        sender
            .emit_signal(None::<&str>, "/t", "org.example.Busy", "Ping", &())
            .await
            .expect("emit signal");
    });
    let (index, item) = tokio::time::timeout(Duration::from_secs(2), next_signal(&mut streams, 0))
        .await
        .expect("signal wake timed out");
    assert_eq!(index, 1, "woke on the wrong stream");
    let message = item.expect("stream open").expect("signal message");
    assert_eq!(
        message.header().interface().map(|iface| iface.as_str()),
        Some("org.example.Busy")
    );
    emit.await.expect("emit task");
}

/// With both streams ready, the advancing start index must service them in
/// strict rotation: a continuously ready first stream cannot starve the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_signal_rotates_fairly_across_ready_streams() {
    let (addr, _reap) = throwaway_bus().await;
    let conn = connect(&addr).await;
    let sender = connect(&addr).await;
    let mut streams = ping_streams(&conn, &["org.example.One", "org.example.Two"]).await;
    for _ in 0..4 {
        sender
            .emit_signal(None::<&str>, "/t", "org.example.One", "Ping", &())
            .await
            .expect("emit one");
        sender
            .emit_signal(None::<&str>, "/t", "org.example.Two", "Ping", &())
            .await
            .expect("emit two");
    }
    // Let the bus deliver the burst into both per-stream queues.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut next = 0usize;
    let mut seen = Vec::new();
    for _ in 0..8 {
        let (index, item) =
            tokio::time::timeout(Duration::from_secs(2), next_signal(&mut streams, next))
                .await
                .expect("queued burst must not block");
        assert!(item.expect("stream open").is_ok());
        seen.push(index);
        next = (index + 1) % streams.len();
    }
    assert_eq!(
        seen,
        [0, 1, 0, 1, 0, 1, 0, 1],
        "ready streams must rotate fairly, got {seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_signal_reports_a_closed_stream_instead_of_spinning() {
    let (addr, reap) = throwaway_bus().await;
    let conn = connect(&addr).await;
    let mut streams = ping_streams(&conn, &["org.example.One"]).await;
    drop(reap);
    let mut closed = false;
    for _ in 0..8 {
        if let Ok((_, item)) =
            tokio::time::timeout(Duration::from_secs(2), next_signal(&mut streams, 0)).await
        {
            if item.is_none() {
                closed = true;
                break;
            }
        }
    }
    assert!(
        closed,
        "closed bus stream must yield None so the watch loop drops it"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watch_signals_returns_when_the_bus_closes() {
    let (addr, reap) = throwaway_bus().await;
    let shared = Arc::new(TrayShared::new(
        Arc::new(StateTopic::new()),
        std::env::temp_dir().join(format!("redku-tray-close-{}", std::process::id())),
    ));
    *shared.is_watcher.lock().expect("watcher lock") = true;
    let conn = connect(&addr).await;
    let streams = build_signal_streams(&conn, false).await;
    let task = tokio::spawn(watch_signals(shared, streams));
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(reap);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("watch_signals stayed alive after every stream closed")
        .expect("join");
}

fn ticks_and_ctx() -> (u64, u64) {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("proc stat");
    let fields: Vec<&str> = stat[stat.rfind(')').expect("paren") + 2..]
        .split_whitespace()
        .collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    let ctx = std::fs::read_dir("/proc/self/task")
        .expect("task dir")
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("status")).ok())
        .map(|s| {
            s.lines()
                .filter_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                .filter_map(|v| v.trim().parse::<u64>().ok())
                .sum::<u64>()
        })
        .sum();
    (ticks, ctx)
}

async fn idle_window(secs: u64) -> (f64, u64, u64) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (t0, c0) = ticks_and_ctx();
    let started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_secs(secs)).await;
    let elapsed = started.elapsed();
    let (t1, c1) = ticks_and_ctx();
    (
        elapsed.as_secs_f64(),
        t1.saturating_sub(t0),
        c1.saturating_sub(c0),
    )
}

async fn legacy_idle_loop(mut streams: Vec<MessageStream>) {
    loop {
        for stream in &mut streams {
            let _ = tokio::time::timeout(Duration::from_millis(5), next_message(stream)).await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Release-mode idle benchmark of the exact pre-fix loop vs `watch_signals`,
/// 8 s each against a throwaway bus with four matching streams. Run with
/// `cargo test --release -p redku-shell -- --ignored watch_signals_idle_bench --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "manual benchmark; prints idle CPU and wakeups for the tray signal loop"]
async fn watch_signals_idle_bench() {
    let (addr, _reap) = throwaway_bus().await;
    let conn = connect(&addr).await;
    let build_rule =
        |interface: &'static str, member: Option<&'static str>, sender: Option<&'static str>| {
            let mut builder = MatchRule::builder().msg_type(zbus::message::Type::Signal);
            if let Some(sender) = sender {
                builder = builder.sender(sender).expect("sender");
            }
            builder = builder.interface(interface).expect("interface");
            if let Some(member) = member {
                builder = builder.member(member).expect("member");
            }
            Some(builder.build())
        };
    let rules = [
        build_rule(ITEM_IFACE, None, None),
        build_rule(MENU_IFACE, None, None),
        build_rule(PROPS_IFACE, Some("PropertiesChanged"), None),
        build_rule(DBUS_NAME, Some("NameOwnerChanged"), Some(DBUS_NAME)),
    ];
    let mut streams = Vec::new();
    for rule in rules.into_iter().flatten() {
        streams.push(
            MessageStream::for_match_rule(rule, &conn, Some(128))
                .await
                .expect("bench stream"),
        );
    }
    assert_eq!(streams.len(), 4);
    let legacy = tokio::spawn(legacy_idle_loop(streams));
    let (elapsed, ticks, ctx) = idle_window(8).await;
    legacy.abort();
    let _ = legacy.await;
    println!(
        "BENCH legacy elapsed={elapsed:.2} cpu_ticks={ticks} vol_ctx_sw={ctx} vol_ctx_per_s={:.1}",
        ctx as f64 / elapsed
    );
    let shared = Arc::new(TrayShared::new(
        Arc::new(StateTopic::new()),
        std::env::temp_dir().join(format!("redku-tray-bench-{}", std::process::id())),
    ));
    *shared.is_watcher.lock().expect("watcher lock") = true;
    let conn = connect(&addr).await;
    let streams = build_signal_streams(&conn, false).await;
    let event = tokio::spawn(watch_signals(shared, streams));
    let (elapsed, ticks, ctx) = idle_window(8).await;
    event.abort();
    let _ = event.await;
    println!(
        "BENCH event elapsed={elapsed:.2} cpu_ticks={ticks} vol_ctx_sw={ctx} vol_ctx_per_s={:.1}",
        ctx as f64 / elapsed
    );
}
