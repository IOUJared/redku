//! Loopback HTTP/1.1 serving for the two hubs: the palette endpoints, the
//! preferences endpoints, the SSE streams, and `/healthz`. Hand-rolled on
//! `TcpListener` like the Go service is on stdlib `net/http`: few routes,
//! exact headers, no framework. Slow clients are handled by the hub's
//! latest-wins queues; this layer only frames bytes.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::net::TcpListener;
use std::os::unix::io::AsRawFd;
use std::sync::Arc;
use std::time::Duration;

use crate::hub::{PaletteHub, Snapshot, SnapshotSource};
use crate::preferences::PreferencesHub;
use crate::watch::Stop;

const POLLIN: i16 = 0x0001;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

/// Maximum header block, as Go's server default.
const MAX_HEADER_BYTES: usize = 1 << 20;
const HEARTBEAT: Duration = Duration::from_secs(30);

struct Routes {
    palette: Arc<PaletteHub>,
    preferences: Arc<PreferencesHub>,
}

/// Accepts connections until `stop` is requested. `poll` blocks on the
/// listener and the stop self-pipe together (no timeout), so an idle
/// server never wakes; each connection runs on its own thread.
pub fn serve(
    listener: TcpListener,
    palette: Arc<PaletteHub>,
    preferences: Arc<PreferencesHub>,
    stop: &Stop,
) -> Result<(), String> {
    // Non-blocking so the accept after a readable `poll` can never block
    // shutdown if the pending connection was aborted in between; the
    // `poll` is what blocks, never a timeout slice.
    listener
        .set_nonblocking(true)
        .map_err(|err| err.to_string())?;
    let routes = Arc::new(Routes {
        palette,
        preferences,
    });
    let mut poll_fds = [
        PollFd {
            fd: listener.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: stop.wake_fd(),
            events: POLLIN,
            revents: 0,
        },
    ];
    loop {
        if stop.is_stopped() {
            return Ok(());
        }
        poll_fds[0].revents = 0;
        poll_fds[1].revents = 0;
        // SAFETY: `poll_fds` is a valid two-element pollfd array; both fds
        // stay open (owned by `listener` and `stop`) throughout.
        let ready = unsafe { poll(poll_fds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            if stop.is_stopped() {
                return Ok(());
            }
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(std::io::Error::last_os_error().to_string());
        }
        if poll_fds[1].revents != 0 {
            continue;
        }
        if poll_fds[0].revents == 0 {
            continue;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let routes = Arc::clone(&routes);
                std::thread::spawn(move || handle_connection(stream, &routes));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
}

fn handle_connection(stream: std::net::TcpStream, routes: &Routes) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_nodelay(true);
    let read_half = match stream.try_clone() {
        Ok(clone) => clone,
        Err(_) => return,
    };
    let mut reader = BufReader::new(read_half);
    let Some(request) = read_request(&mut reader) else {
        return;
    };
    let mut writer = BufWriter::new(stream);
    match request.path.as_str() {
        "/colors.json" | "/v1/palette" => palette_endpoint(&mut writer, &request, &*routes.palette),
        "/v1/events" => events_endpoint(&mut writer, &request, &*routes.palette),
        "/v1/preferences" => palette_endpoint(&mut writer, &request, &*routes.preferences),
        "/v1/preferences/events" => events_endpoint(&mut writer, &request, &*routes.preferences),
        "/healthz" => {
            let headers = [("Content-Type", "text/plain; charset=utf-8".to_string())];
            let _ = write_response(&mut writer, 200, &headers, b"ok\n");
        }
        _ => {
            let _ = write_error(&mut writer, 404, "404 page not found", &[]);
        }
    }
    let _ = writer.flush();
}

struct Request {
    method: String,
    path: String,
}

fn read_request(reader: &mut BufReader<std::net::TcpStream>) -> Option<Request> {
    let mut first_line = String::new();
    let mut total = reader.read_line(&mut first_line).ok()?;
    if total == 0 {
        return None;
    }
    // Drain headers; bodies are never read (every route is a GET surface,
    // and Go's handlers answer without touching the body either).
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).ok()?;
        total += read;
        if read == 0 || total > MAX_HEADER_BYTES || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?;
    let path = target.split('?').next().unwrap_or(target).to_string();
    Some(Request { method, path })
}

fn cors_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Access-Control-Allow-Origin", "*".to_string()),
        ("Access-Control-Allow-Methods", "GET, OPTIONS".to_string()),
        ("Access-Control-Allow-Private-Network", "true".to_string()),
    ]
}

fn write_response(
    writer: &mut impl Write,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let reason = reason_phrase(status);
    write!(writer, "HTTP/1.1 {status} {reason}\r\n")?;
    for (name, value) in headers {
        write!(writer, "{name}: {value}\r\n")?;
    }
    if status != 204 {
        write!(writer, "Content-Length: {}\r\n", body.len())?;
    }
    write!(writer, "Connection: close\r\n\r\n")?;
    writer.write_all(body)
}

fn write_error(
    writer: &mut impl Write,
    status: u16,
    message: &str,
    cors: &[(&str, String)],
) -> std::io::Result<()> {
    let body = format!("{message}\n");
    let mut headers: Vec<(&str, String)> = cors.to_vec();
    headers.push(("Content-Type", "text/plain; charset=utf-8".to_string()));
    headers.push(("X-Content-Type-Options", "nosniff".to_string()));
    write_response(writer, status, &headers, body.as_bytes())
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

fn palette_endpoint(writer: &mut impl Write, request: &Request, hub: &dyn SnapshotSource) {
    let cors = cors_headers();
    if request.method == "OPTIONS" {
        let _ = write_response(writer, 204, &cors, b"");
        return;
    }
    if request.method != "GET" {
        let _ = write_error(writer, 405, "method not allowed", &cors);
        return;
    }
    let snapshot = hub.snapshot();
    if snapshot.is_empty() {
        let _ = write_error(writer, 503, "palette unavailable", &cors);
        return;
    }
    let mut headers = cors;
    headers.push(("Content-Type", "application/json".to_string()));
    headers.push(("Cache-Control", "no-store".to_string()));
    headers.push(("ETag", format!("\"{}\"", snapshot.version)));
    let _ = write_response(writer, 200, &headers, &snapshot.data);
}

fn event_frame(snapshot: &Snapshot) -> Vec<u8> {
    let mut frame = format!("id: {}\ndata: ", snapshot.version).into_bytes();
    frame.extend_from_slice(&snapshot.data);
    frame.extend_from_slice(b"\n\n");
    frame
}

fn events_endpoint(writer: &mut impl Write, request: &Request, hub: &dyn SnapshotSource) {
    let cors = cors_headers();
    if request.method == "OPTIONS" {
        let _ = write_response(writer, 204, &cors, b"");
        return;
    }
    if request.method != "GET" {
        let _ = write_error(writer, 405, "method not allowed", &cors);
        return;
    }
    let (id, queue, initial) = hub.register_client();
    let result = stream_events(writer, &queue, &initial);
    hub.unregister_client(id);
    let _ = result;
}

fn stream_events(
    writer: &mut impl Write,
    queue: &crate::hub::ClientQueue,
    initial: &Snapshot,
) -> std::io::Result<()> {
    let cors = cors_headers();
    write!(writer, "HTTP/1.1 200 {}\r\n", reason_phrase(200))?;
    for (name, value) in &cors {
        write!(writer, "{name}: {value}\r\n")?;
    }
    write!(writer, "Content-Type: text/event-stream\r\n")?;
    write!(writer, "Cache-Control: no-cache\r\n")?;
    write!(writer, "Connection: keep-alive\r\n\r\n")?;
    if !initial.is_empty() {
        writer.write_all(&event_frame(initial))?;
        writer.flush()?;
    }
    loop {
        match queue.next_timeout(HEARTBEAT) {
            Some(snapshot) => {
                writer.write_all(&event_frame(&snapshot))?;
            }
            None => {
                writer.write_all(b": keepalive\n\n")?;
            }
        }
        writer.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::serve;
    use crate::hub::PaletteHub;
    use crate::preferences::PreferencesHub;
    use crate::watch::Stop;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const PALETTE: &[u8] = br##"{"primary":"#111111","surface":"#112233","onSurface":"#ffffff"}"##;
    const DEFAULT_PREFERENCES: &str = r#"{"spotify":{"neutralStyle":false,"accentStrength":100,"surfaceTint":5,"neutralText":true,"removeGradients":true,"surfaceBrightness":50,"sidebarTint":100,"playerTint":100,"cardTint":100,"accentButtons":true,"accentProgress":true,"accentLinks":true}}"#;

    struct TestServer {
        addr: std::net::SocketAddr,
        stop: Arc<Stop>,
        handle: Option<std::thread::JoinHandle<Result<(), String>>>,
        palette: Arc<PaletteHub>,
    }

    fn start() -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let palette = Arc::new(PaletteHub::new());
        let preferences = Arc::new(PreferencesHub::new());
        let stop = Arc::new(Stop::new().expect("stop pipe"));
        let flag = Arc::clone(&stop);
        let (p, q) = (Arc::clone(&palette), Arc::clone(&preferences));
        let handle = std::thread::spawn(move || serve(listener, p, q, &flag));
        TestServer {
            addr,
            stop,
            handle: Some(handle),
            palette,
        }
    }

    impl TestServer {
        fn finish(mut self) {
            self.stop.request();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }

        fn request(&self, method: &str, path: &str) -> String {
            let mut stream = TcpStream::connect(self.addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write!(stream, "{method} {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        }
    }

    fn status(response: &str) -> u16 {
        response
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    }

    fn body(response: &str) -> &str {
        response.split("\r\n\r\n").nth(1).unwrap_or("")
    }

    // Mirrors the handler surface in main_test.go / preferences_test.go.
    #[test]
    fn palette_endpoints() {
        let server = start();
        let unavailable = server.request("GET", "/colors.json");
        assert_eq!(status(&unavailable), 503);
        assert_eq!(body(&unavailable), "palette unavailable\n");
        assert!(unavailable.contains("Access-Control-Allow-Origin: *"));

        server.palette.publish(PALETTE).unwrap();
        for path in ["/colors.json", "/v1/palette"] {
            let response = server.request("GET", path);
            assert_eq!(status(&response), 200, "{path}");
            assert_eq!(body(&response), std::str::from_utf8(PALETTE).unwrap());
            assert!(response.contains("ETag: \"1\""), "{response}");
            assert!(response.contains("Cache-Control: no-store"));
            assert!(response.contains("Content-Type: application/json"));
        }
        assert_eq!(status(&server.request("OPTIONS", "/colors.json")), 204);
        assert_eq!(status(&server.request("POST", "/colors.json")), 405);
        assert_eq!(status(&server.request("GET", "/nope")), 404);

        let health = server.request("GET", "/healthz");
        assert_eq!(status(&health), 200);
        assert_eq!(body(&health), "ok\n");
        server.finish();
    }

    #[test]
    fn preferences_endpoints() {
        let server = start();
        let response = server.request("GET", "/v1/preferences");
        assert_eq!(status(&response), 200);
        assert_eq!(body(&response).trim(), DEFAULT_PREFERENCES);
        assert_eq!(status(&server.request("POST", "/v1/preferences")), 405);
        assert_eq!(status(&server.request("OPTIONS", "/v1/preferences")), 204);
        server.finish();
    }

    #[test]
    fn sse_streams_initial_and_updates() {
        let server = start();
        server.palette.publish(PALETTE).unwrap();
        let mut stream = TcpStream::connect(server.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        write!(stream, "GET /v1/events HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut received = String::new();
        let first_frame = format!("id: 1\ndata: {}\n\n", std::str::from_utf8(PALETTE).unwrap());
        let deadline = Instant::now() + Duration::from_secs(4);
        while !received.contains(&first_frame) {
            assert!(
                Instant::now() < deadline,
                "no initial frame in {received:?}"
            );
            let mut chunk = [0u8; 1024];
            let read = stream.read(&mut chunk).unwrap();
            received.push_str(std::str::from_utf8(&chunk[..read]).unwrap());
        }
        server
            .palette
            .publish(br##"{"primary":"#222222","surface":"#112233","onSurface":"#ffffff"}"##)
            .unwrap();
        let second_frame =
            "id: 2\ndata: {\"primary\":\"#222222\",\"surface\":\"#112233\",\"onSurface\":\"#ffffff\"}\n\n";
        let deadline = Instant::now() + Duration::from_secs(4);
        while !received.contains(second_frame) {
            assert!(Instant::now() < deadline, "no update frame in {received:?}");
            let mut chunk = [0u8; 1024];
            let read = stream.read(&mut chunk).unwrap();
            received.push_str(std::str::from_utf8(&chunk[..read]).unwrap());
        }
        drop(stream);
        server.finish();
    }
}
