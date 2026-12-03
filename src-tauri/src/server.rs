//! Local HTTP and WebSocket servers for page JS (`shell.httpStart`,
//! `shell.wsStart`). Both bind loopback only. HTTP is the one-request-per-
//! connection layer in `webdriver.rs`. Every connection gets a read
//! deadline and a body/message cap; unanswered HTTP requests expire; the
//! WebSocket server caps connections and refuses browser pages from
//! non-loopback origins unless the app lists them in `allowedOrigins`.

use crate::webdriver::{is_loopback_origin, refuse_connection, HttpConn, HttpHead, Slot};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

/// Largest HTTP request body handed to JS; bigger requests get 413.
pub const HTTP_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Deadline for receiving a whole request (head and body); then 408.
pub const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A request JS has not answered with `httpRespond` within this gets 504.
pub const HTTP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
/// Most WebSocket connections open at once; extra upgrades get 503.
pub const WS_MAX_CONNECTIONS: usize = 64;
/// Largest WebSocket message (and frame) accepted from a client.
pub const WS_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// HTTP connections open at once, counting those waiting for JS to answer;
/// extra ones get 503 unread.
pub const HTTP_MAX_IN_FLIGHT: usize = 64;
/// The upgrade request must arrive within this.
pub const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the accept / poll loops look at their stop flag.
const POLL: Duration = Duration::from_millis(50);

/// Event sink: `(event name, payload)`. The commands emit to the main
/// window; tests collect into a channel.
type Emit = Arc<dyn Fn(&'static str, Value) + Send + Sync>;

fn emit_to_main(app: AppHandle) -> Emit {
    Arc::new(move |event, payload| {
        let _ = app.emit_to("main", event, payload);
    })
}

/// A running listener: its port, its stop flag, and its loop thread.
struct Running {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Running {
    /// Flags the loop and waits for it, so the listening socket is closed
    /// (and the port free) once this returns.
    fn shutdown(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.join();
    }
}

#[derive(Serialize)]
pub struct ServerStarted {
    pub port: u16,
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_id(prefix: &str) -> String {
    format!("{}-{}", prefix, ID_COUNTER.fetch_add(1, Ordering::Relaxed))
}

// ── HTTP Server ─────────────────────────────────────────────────────

pub struct HttpServerState {
    running: Mutex<Option<Running>>,
    pending: Pending,
}

/// A request read in full, waiting for `httpRespond`. Holds its connection
/// slot until answered.
struct PendingHttpRequest {
    conn: HttpConn,
    head_only: bool,
    received: Instant,
    _slot: Slot,
}

impl Default for HttpServerState {
    fn default() -> Self {
        HttpServerState {
            running: Mutex::new(None),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

type Pending = Arc<Mutex<HashMap<String, PendingHttpRequest>>>;

/// Answers every pending request older than `max_age` with 504.
fn expire_pending(pending: &Pending, max_age: Duration) {
    let expired: Vec<PendingHttpRequest> = {
        let mut map = pending.lock().unwrap();
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, entry)| entry.received.elapsed() >= max_age)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter().filter_map(|id| map.remove(&id)).collect()
    };
    for entry in expired {
        entry.conn.respond_status(504);
    }
}

fn read_http_request(conn: &mut HttpConn) -> Result<(HttpHead, Vec<u8>), Option<u16>> {
    let mut head = conn.read_head()?;
    let body = conn.read_body(&mut head, HTTP_MAX_BODY_BYTES)?;
    Ok((head, body))
}

/// Reads one request (on its own thread, so a slow client cannot stall the
/// loop), parks it in `pending` and tells JS.
fn accept_http_connection(
    stream: TcpStream,
    slot: Slot,
    pending: Pending,
    stop: Arc<AtomicBool>,
    emit: Emit,
) {
    let Ok(mut conn) = HttpConn::new(stream, HTTP_READ_TIMEOUT) else {
        return;
    };
    let (head, body) = match read_http_request(&mut conn) {
        Ok(request) => request,
        Err(Some(status)) => return conn.respond_status(status),
        Err(None) => return,
    };

    let id = next_id("http-req");
    let headers: HashMap<String, String> = head.headers.iter().cloned().collect();
    {
        let mut map = pending.lock().unwrap();
        // Checked under the lock `stop` drains under, so nothing is parked
        // after the drain.
        if stop.load(Ordering::SeqCst) {
            drop(map);
            return conn.respond_status(503);
        }
        map.insert(
            id.clone(),
            PendingHttpRequest {
                conn,
                head_only: head.method == "HEAD",
                received: Instant::now(),
                _slot: slot,
            },
        );
    }

    emit(
        "shell://http-request",
        serde_json::json!({
            "id": id,
            "method": head.method,
            "url": head.target,
            "headers": headers,
            "body": String::from_utf8_lossy(&body),
        }),
    );
}

fn start_http(port: Option<u16>, pending: Pending, emit: Emit) -> Result<Running, String> {
    let listener = TcpListener::bind(("127.0.0.1", port.unwrap_or(0)))
        .map_err(|e| format!("start HTTP server: {e}"))?;
    let actual_port = listener
        .local_addr()
        .map_err(|e| format!("get HTTP addr: {e}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("HTTP listener nonblocking: {e}"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let loop_stop = stop.clone();
    let thread = thread::spawn(move || {
        let open = Arc::new(AtomicUsize::new(0));
        while !loop_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let Some(slot) = Slot::take(&open, HTTP_MAX_IN_FLIGHT) else {
                        refuse_connection(stream, 503, b"");
                        continue;
                    };
                    let (pending, stop, emit) = (pending.clone(), loop_stop.clone(), emit.clone());
                    thread::spawn(move || {
                        accept_http_connection(stream, slot, pending, stop, emit)
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(POLL),
                Err(e) => {
                    eprintln!("HTTP accept error: {e}");
                    thread::sleep(POLL);
                }
            }
            expire_pending(&pending, HTTP_RESPONSE_TIMEOUT);
        }
        // Unanswered requests get a reply rather than a hung socket.
        let drained: Vec<PendingHttpRequest> = pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in drained {
            entry.conn.respond_status(503);
        }
        drop(listener);
    });

    Ok(Running {
        port: actual_port,
        stop,
        thread,
    })
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_http_start(
    app: AppHandle,
    state: State<'_, HttpServerState>,
    port: Option<u16>,
) -> Result<ServerStarted, String> {
    let mut running = state.running.lock().unwrap();
    if running.is_some() {
        return Err("HTTP server is already running".into());
    }
    let started = start_http(port, state.pending.clone(), emit_to_main(app))?;
    let port = started.port;
    *running = Some(started);
    Ok(ServerStarted { port })
}

/// Writes JS's answer. Framing headers (`Content-Length`, `Connection`,
/// `Transfer-Encoding`) and headers with invalid names or line breaks in
/// the value are dropped; every response closes its connection.
fn respond_http(
    pending: &Pending,
    id: &str,
    status: u16,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<(), String> {
    if !(100..=999).contains(&status) {
        return Err(format!("invalid HTTP status {status}"));
    }
    let entry = pending
        .lock()
        .unwrap()
        .remove(id)
        .ok_or_else(|| format!("HTTP request {id} not found or already responded"))?;
    let headers: Vec<(String, String)> = headers.unwrap_or_default().into_iter().collect();
    entry.conn.respond(
        status,
        &headers,
        body.unwrap_or_default().as_bytes(),
        entry.head_only,
    );
    Ok(())
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_http_respond(
    state: State<'_, HttpServerState>,
    id: String,
    status: u16,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<(), String> {
    respond_http(&state.pending, &id, status, headers, body)
}

/// Stops the listener, answers every pending request with 503 and frees
/// the port before returning. Stopping a stopped server is a no-op.
#[tauri::command(rename_all = "camelCase")]
pub fn shell_http_stop(state: State<'_, HttpServerState>) -> Result<(), String> {
    let running = state.running.lock().unwrap().take();
    if let Some(running) = running {
        running.shutdown();
    }
    Ok(())
}

// ── WebSocket Server ────────────────────────────────────────────────

pub struct WsServerState {
    running: Mutex<Option<Running>>,
    connections: Connections,
}

struct WsConnectionHandle {
    cmd_tx: std::sync::mpsc::Sender<WsCommand>,
}

enum WsCommand {
    Send(String),
    Close,
}

type Connections = Arc<Mutex<HashMap<String, WsConnectionHandle>>>;

impl Default for WsServerState {
    fn default() -> Self {
        WsServerState {
            running: Mutex::new(None),
            connections: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// Whether an upgrade's `Origin` may connect. No `Origin` means a
/// non-browser client (browsers always send one on a WebSocket upgrade);
/// loopback origins and the app's own pages (`SHELL_ORIGINS`:
/// `shell://localhost`, or `http(s)://shell.localhost` on Windows) are
/// always allowed; anything else must be listed in
/// `allowedOrigins` (exact match, case-insensitive, trailing `/` ignored),
/// or the list must contain `"*"`.
fn ws_origin_allowed(origin: Option<&str>, allowed: &[String]) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let origin = origin.trim().trim_end_matches('/');
    if is_loopback_origin(origin)
        || crate::commands::SHELL_ORIGINS
            .iter()
            .any(|shell| shell.eq_ignore_ascii_case(origin))
    {
        return true;
    }
    allowed.iter().any(|entry| {
        let entry = entry.trim();
        entry == "*" || entry.trim_end_matches('/').eq_ignore_ascii_case(origin)
    })
}

fn start_ws(
    port: Option<u16>,
    allowed_origins: Vec<String>,
    connections: Connections,
    emit: Emit,
) -> Result<Running, String> {
    let listener = TcpListener::bind(("127.0.0.1", port.unwrap_or(0)))
        .map_err(|e| format!("start WS server: {e}"))?;
    let actual_port = listener
        .local_addr()
        .map_err(|e| format!("get WS addr: {e}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("WS listener nonblocking: {e}"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let loop_stop = stop.clone();
    let allowed = Arc::new(allowed_origins);
    let thread = thread::spawn(move || {
        let open = Arc::new(AtomicUsize::new(0));
        while !loop_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let Some(slot) = Slot::take(&open, WS_MAX_CONNECTIONS) else {
                        refuse_connection(stream, 503, b"");
                        continue;
                    };
                    let (connections, emit, allowed, stop) = (
                        connections.clone(),
                        emit.clone(),
                        allowed.clone(),
                        loop_stop.clone(),
                    );
                    thread::spawn(move || {
                        let _slot = slot;
                        handle_ws_connection(stream, &allowed, connections, stop, emit);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(POLL),
                Err(e) => {
                    eprintln!("WS accept error: {e}");
                    thread::sleep(POLL);
                }
            }
        }
        for (_, handle) in connections.lock().unwrap().drain() {
            let _ = handle.cmd_tx.send(WsCommand::Close);
        }
        drop(listener);
    });

    Ok(Running {
        port: actual_port,
        stop,
        thread,
    })
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_ws_start(
    app: AppHandle,
    state: State<'_, WsServerState>,
    port: Option<u16>,
    allowed_origins: Option<Vec<String>>,
) -> Result<ServerStarted, String> {
    let mut running = state.running.lock().unwrap();
    if running.is_some() {
        return Err("WebSocket server is already running".into());
    }
    let started = start_ws(
        port,
        allowed_origins.unwrap_or_default(),
        state.connections.clone(),
        emit_to_main(app),
    )?;
    let port = started.port;
    *running = Some(started);
    Ok(ServerStarted { port })
}

// The handshake callback's error type is tungstenite's `ErrorResponse`.
#[allow(clippy::result_large_err)]
fn handle_ws_connection(
    stream: TcpStream,
    allowed: &[String],
    connections: Connections,
    stop: Arc<AtomicBool>,
    emit: Emit,
) {
    // On macOS/BSD an accepted socket inherits the listener's non-blocking
    // flag; the handshake wants a blocking read with a deadline.
    if stream.set_nonblocking(false).is_err()
        || stream.set_read_timeout(Some(WS_HANDSHAKE_TIMEOUT)).is_err()
        || stream
            .set_write_timeout(Some(WS_HANDSHAKE_TIMEOUT))
            .is_err()
    {
        return;
    }

    let mut origin: Option<String> = None;
    let mut path = String::new();
    let check = |request: &tungstenite::handshake::server::Request,
                 response: tungstenite::handshake::server::Response| {
        let request_origin = request
            .headers()
            .get("origin")
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
        path = request.uri().to_string();
        if !ws_origin_allowed(request_origin.as_deref(), allowed) {
            let mut refusal = tungstenite::handshake::server::ErrorResponse::new(Some(
                "origin not allowed".to_string(),
            ));
            *refusal.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
            return Err(refusal);
        }
        origin = request_origin;
        Ok(response)
    };

    let config = tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(WS_MAX_MESSAGE_BYTES),
        max_frame_size: Some(WS_MAX_MESSAGE_BYTES),
        ..Default::default()
    };

    let mut ws = match tungstenite::accept_hdr_with_config(stream, check, Some(config)) {
        Ok(ws) => ws,
        Err(_) => return,
    };

    if stop.load(Ordering::SeqCst) {
        let _ = ws.close(None);
        let _ = ws.flush();
        return;
    }

    let conn_id = next_id("ws");
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<WsCommand>();
    connections
        .lock()
        .unwrap()
        .insert(conn_id.clone(), WsConnectionHandle { cmd_tx });

    emit(
        "shell://ws-connection",
        serde_json::json!({ "id": conn_id, "origin": origin, "path": path }),
    );

    // From here the socket is polled; a write that blocks for this long is
    // a client that stopped reading.
    let _ = ws.get_ref().set_write_timeout(Some(WS_HANDSHAKE_TIMEOUT));
    if let Err(e) = ws.get_ref().set_nonblocking(true) {
        eprintln!("WS nonblocking: {e}");
    }

    let mut closed = false;
    while !closed {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            let _ = ws.flush();
            break;
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WsCommand::Send(data) => {
                    if ws.send(tungstenite::Message::Text(data)).is_err() {
                        closed = true;
                    }
                }
                WsCommand::Close => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    closed = true;
                }
            }
        }
        if closed {
            break;
        }

        match ws.read() {
            Ok(tungstenite::Message::Text(text)) => emit(
                "shell://ws-message",
                serde_json::json!({ "id": conn_id, "data": text }),
            ),
            Ok(tungstenite::Message::Close(_)) => closed = true,
            Ok(_) => {}
            Err(tungstenite::Error::Io(ref e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(POLL);
            }
            Err(_) => closed = true,
        }
    }

    connections.lock().unwrap().remove(&conn_id);
    emit("shell://ws-close", serde_json::json!({ "id": conn_id }));
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_ws_send(
    state: State<'_, WsServerState>,
    id: String,
    data: String,
) -> Result<(), String> {
    let connections = state.connections.lock().unwrap();
    let handle = connections
        .get(&id)
        .ok_or_else(|| format!("WebSocket connection {id} not found"))?;
    handle
        .cmd_tx
        .send(WsCommand::Send(data))
        .map_err(|_| format!("WebSocket connection {id} closed"))
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_ws_close(state: State<'_, WsServerState>, id: String) -> Result<(), String> {
    let connections = state.connections.lock().unwrap();
    let handle = connections
        .get(&id)
        .ok_or_else(|| format!("WebSocket connection {id} not found"))?;
    handle
        .cmd_tx
        .send(WsCommand::Close)
        .map_err(|_| format!("WebSocket connection {id} closed"))
}

/// Stops the listener, closes every connection and frees the port before
/// returning. Stopping a stopped server is a no-op.
#[tauri::command(rename_all = "camelCase")]
pub fn shell_ws_stop(state: State<'_, WsServerState>) -> Result<(), String> {
    let running = state.running.lock().unwrap().take();
    if let Some(running) = running {
        running.shutdown();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::mpsc;

    fn collector() -> (Emit, mpsc::Receiver<(&'static str, Value)>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let emit: Emit = Arc::new(move |event, payload| {
            let _ = tx.lock().unwrap().send((event, payload));
        });
        (emit, rx)
    }

    /// The port can be bound again (retrying briefly: the accept
    /// thread's socket closes a moment after the server is dropped).
    fn port_is_free(port: u16) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn http_request(port: u16, raw: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = stream.read_to_string(&mut out);
        out
    }

    fn http_head(port: u16, raw: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut buf = [0u8; 256];
        let n = stream.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[test]
    fn http_stop_answers_pending_requests_and_frees_the_port() {
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (emit, events) = collector();
        let running = start_http(None, pending.clone(), emit).unwrap();
        let port = running.port;

        let client = thread::spawn(move || {
            http_request(
                port,
                "GET /x HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
        });
        let (event, payload) = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event, "shell://http-request");
        assert_eq!(payload["url"], "/x");
        assert_eq!(pending.lock().unwrap().len(), 1);

        running.shutdown();
        assert!(client.join().unwrap().starts_with("HTTP/1.1 503"));
        assert!(pending.lock().unwrap().is_empty());
        assert!(port_is_free(port), "port {port} still bound after stop");
    }

    #[test]
    fn http_responds_and_rejects_oversized_bodies() {
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (emit, events) = collector();
        let running = start_http(None, pending.clone(), emit).unwrap();
        let port = running.port;

        let client = thread::spawn(move || {
            http_request(
                port,
                "POST /p HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi",
            )
        });
        let (_, payload) = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(payload["body"], "hi");
        let id = payload["id"].as_str().unwrap().to_string();
        respond_http(&pending, &id, 201, None, Some("ok".into())).unwrap();
        assert!(client.join().unwrap().starts_with("HTTP/1.1 201"));
        assert!(respond_http(&pending, &id, 200, None, None).is_err());

        // Declared far beyond the cap and never sent: answered at once
        // (the connection is then abandoned, so read only the head).
        let big = http_head(
            port,
            &format!(
                "POST /p HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                usize::MAX / 4
            ),
        );
        assert!(big.starts_with("HTTP/1.1 413"), "{big}");
        assert!(events.try_recv().is_err());
        running.shutdown();
    }

    #[test]
    fn oversized_http_requests_close_and_do_not_leak() {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
            let (emit, events) = collector();
            let running = start_http(None, pending.clone(), emit).unwrap();
            let port = running.port;
            let fds = || {
                std::fs::read_dir(if cfg!(target_os = "linux") {
                    "/proc/self/fd"
                } else {
                    "/dev/fd"
                })
                .map(|entries| entries.count())
                .ok()
            };
            let before = fds();
            for _ in 0..50 {
                let refused = http_request(
                    port,
                    &format!(
                        "POST /p HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
                        70 * 1024 * 1024
                    ),
                );
                assert!(refused.starts_with("HTTP/1.1 413"), "{refused}");
            }
            assert!(events.try_recv().is_err());
            // Still serving.
            let client = thread::spawn(move || {
                http_request(port, "GET /ok HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            });
            let (_, payload) = events.recv_timeout(Duration::from_secs(5)).unwrap();
            respond_http(&pending, payload["id"].as_str().unwrap(), 200, None, None).unwrap();
            assert!(client.join().unwrap().starts_with("HTTP/1.1 200"));
            if let Some(before) = before {
                let deadline = Instant::now() + Duration::from_secs(5);
                while fds().unwrap() > before + 20 {
                    assert!(Instant::now() < deadline, "descriptors leaked");
                    thread::sleep(Duration::from_millis(50));
                }
            }
            running.shutdown();
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(30)).expect("timed out");
    }

    #[test]
    fn unanswered_http_requests_expire_with_504() {
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (emit, events) = collector();
        let running = start_http(None, pending.clone(), emit).unwrap();
        let port = running.port;
        let client = thread::spawn(move || {
            http_request(
                port,
                "GET /slow HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
        });
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        expire_pending(&pending, Duration::ZERO);
        assert!(client.join().unwrap().starts_with("HTTP/1.1 504"));
        assert!(pending.lock().unwrap().is_empty());
        running.shutdown();
    }

    #[test]
    fn ws_origin_policy() {
        let none: Vec<String> = vec![];
        assert!(ws_origin_allowed(None, &none));
        assert!(ws_origin_allowed(Some("http://localhost:5173"), &none));
        assert!(ws_origin_allowed(Some("http://127.0.0.1"), &none));
        assert!(!ws_origin_allowed(Some("https://evil.example"), &none));
        assert!(!ws_origin_allowed(Some("null"), &none));
        // The app's own pages.
        for shell in crate::commands::SHELL_ORIGINS {
            assert!(ws_origin_allowed(Some(shell), &none), "{shell}");
        }
        assert!(!ws_origin_allowed(Some("shell://evil"), &none));
        assert!(!ws_origin_allowed(
            Some("http://shell.localhost:8080"),
            &none
        ));

        let listed = vec!["https://app.example.com/".to_string(), "null".to_string()];
        assert!(ws_origin_allowed(Some("https://APP.example.com"), &listed));
        assert!(ws_origin_allowed(Some("null"), &listed));
        assert!(!ws_origin_allowed(
            Some("https://app.example.com.evil"),
            &listed
        ));

        let any = vec!["*".to_string()];
        assert!(ws_origin_allowed(Some("https://evil.example"), &any));
    }

    fn ws_upgrade(port: u16, origin: Option<&str>) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let origin = origin
            .map(|o| format!("Origin: {o}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "GET /chat?room=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{origin}\r\n"
        )
        .unwrap();
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[test]
    fn ws_checks_origin_reports_it_and_stop_frees_the_port() {
        let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
        let (emit, events) = collector();
        let running = start_ws(None, vec![], connections.clone(), emit).unwrap();
        let port = running.port;

        let refused = ws_upgrade(port, Some("https://evil.example"));
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");

        let accepted = ws_upgrade(port, Some("http://localhost:3000"));
        assert!(accepted.starts_with("HTTP/1.1 101"), "{accepted}");
        let (event, payload) = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event, "shell://ws-connection");
        assert_eq!(payload["origin"], "http://localhost:3000");
        assert_eq!(payload["path"], "/chat?room=1");

        // No Origin: a non-browser client.
        assert!(ws_upgrade(port, None).starts_with("HTTP/1.1 101"));
        let (_, payload) = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(payload["origin"].is_null());

        running.shutdown();
        assert!(connections.lock().unwrap().is_empty());
        assert!(port_is_free(port), "port {port} still bound after stop");
    }

    #[test]
    fn ws_caps_connections() {
        let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
        let (emit, _events) = collector();
        let running = start_ws(None, vec![], connections, emit).unwrap();
        let port = running.port;
        // Hold the cap with idle sockets (they sit in the handshake).
        let held: Vec<TcpStream> = (0..WS_MAX_CONNECTIONS)
            .map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        thread::sleep(Duration::from_millis(300));
        let refused = ws_upgrade(port, None);
        assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
        drop(held);
        running.shutdown();
    }
}
