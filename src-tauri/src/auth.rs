use std::collections::HashMap;
use std::io::Read;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Largest callback request read; the request line and headers fit easily.
pub const AUTH_MAX_REQUEST_BYTES: usize = 8 * 1024;
/// The callback request must arrive within this once connected.
pub const AUTH_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Callback connections handled at once; extra ones are dropped.
pub const AUTH_MAX_CONNECTIONS: usize = 16;
/// Length of a flow id: a v4 UUID in simple (hex) form, 122 random bits.
const SID_LEN: usize = 32;

pub struct AuthState {
    pub port: Mutex<u16>,
    pub shutdown_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Pending flows keyed by their `sid`.
    pub pending: Arc<Mutex<HashMap<String, PendingAuth>>>,
}

pub struct PendingAuth {
    /// The path the callback must arrive on (`/callback`, or the path of a
    /// caller-supplied `returnUrl`).
    path: String,
    result_tx: Option<std::sync::mpsc::Sender<Result<String, String>>>,
}

impl AuthState {
    pub fn new() -> Self {
        AuthState {
            port: Mutex::new(0),
            shutdown_tx: Mutex::new(None),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl Default for AuthState {
    fn default() -> Self {
        Self::new()
    }
}

/// A flow id from the OS CSPRNG (uuid v4 reads `getrandom`).
fn random_auth_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn is_valid_sid(sid: &str) -> bool {
    sid.len() == SID_LEN && sid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn percent_encode_return_url(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Appends `key=value` (value already encoded) to a URL's query, keeping
/// any `#fragment` after it — appending past a fragment would put the
/// parameter where no server sees it.
fn append_query_param(url: &str, key: &str, value: &str) -> String {
    let (base, fragment) = match url.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (url, None),
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    match fragment {
        Some(fragment) => format!("{base}{sep}{key}={value}#{fragment}"),
        None => format!("{base}{sep}{key}={value}"),
    }
}

/// `authUrl` must be an absolute `http(s)` URL: anything else (`file:`,
/// custom schemes) would be handed to the OS opener as-is.
fn validate_auth_url(auth_url: &str) -> Result<(), String> {
    let parsed = tauri::Url::parse(auth_url.trim()).map_err(|e| format!("invalid authUrl: {e}"))?;
    match parsed.scheme() {
        "http" | "https" if parsed.host_str().is_some_and(|h| !h.is_empty()) => Ok(()),
        "http" | "https" => Err("invalid authUrl: missing host".into()),
        other => Err(format!(
            "invalid authUrl: scheme must be http or https, not {other}"
        )),
    }
}

/// A caller-supplied `returnUrl` must be `http(s)` on a loopback host.
/// Returns the path the callback has to arrive on.
fn validate_return_url(return_url: &str) -> Result<String, String> {
    let parsed = tauri::Url::parse(return_url).map_err(|e| format!("invalid returnUrl: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("invalid returnUrl: scheme must be http".into());
    }
    let host = parsed.host_str().unwrap_or_default();
    if !crate::webdriver::is_loopback_host_name(host) {
        return Err(format!(
            "invalid returnUrl: host must be localhost, 127.0.0.1 or ::1, not {host}"
        ));
    }
    Ok(parsed.path().to_string())
}

fn response_html() -> &'static [u8] {
    b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!DOCTYPE html><html><body><p>Sign-in complete. You can close this tab and return to the desktop app.</p></body></html>"
}

fn response_404() -> &'static [u8] {
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
}

fn response_405() -> &'static [u8] {
    b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
}

fn extract_query_params(target: &str) -> Vec<(String, String)> {
    let path = target.split('#').next().unwrap_or(target);
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or_default();
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter_map(|pair| {
            let mut parts = pair.splitn(2, '=');
            let key = parts.next()?.to_string();
            let value = parts.next().unwrap_or_default().to_string();
            Some((key, value))
        })
        .collect()
}

/// Reads the request line: `(method, target)`. At most
/// `AUTH_MAX_REQUEST_BYTES` are read, within the socket's read timeout.
fn read_request_line(stream: &mut TcpStream) -> Result<(String, String), String> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    // The request line is all we need; stop at its end or at the cap.
    while !buffer.contains(&b'\n') && buffer.len() < AUTH_MAX_REQUEST_BYTES {
        let read = stream
            .read(&mut chunk)
            .map_err(|e| format!("read auth callback: {e}"))?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    if buffer.is_empty() {
        return Err("empty request".into());
    }
    buffer.truncate(AUTH_MAX_REQUEST_BYTES);

    let request = String::from_utf8_lossy(&buffer);
    let request_line = request.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    Ok((method, target))
}

/// Matches a callback against the pending flows and, on a match, resolves
/// the flow. Returns the bytes to answer with.
fn handle_callback(
    pending: &Mutex<HashMap<String, PendingAuth>>,
    method: &str,
    target: &str,
) -> &'static [u8] {
    let path = target.split(['?', '#']).next().unwrap_or_default();
    let params = extract_query_params(target);
    let param = |name: &str| {
        params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };

    let Some(sid) = param("sid").filter(|sid| is_valid_sid(sid)) else {
        return response_404();
    };

    let mut pending_lock = pending.lock().unwrap();
    let Some(entry) = pending_lock.get(&sid) else {
        return response_404();
    };
    if entry.path != path {
        return response_404();
    }
    if method != "GET" {
        return response_405();
    }

    let result = if let Some(err) = param("error") {
        Err(format!("authentication error: {err}"))
    } else if let Some(code) = param("authCode") {
        Ok(code)
    } else {
        // Stray requests (favicon, prefetch) leave the flow pending.
        return response_404();
    };

    if let Some(mut entry) = pending_lock.remove(&sid) {
        if let Some(tx) = entry.result_tx.take() {
            let _ = tx.send(result);
        }
    }
    response_html()
}

fn serve_callback(mut stream: TcpStream, pending: &Mutex<HashMap<String, PendingAuth>>) {
    // macOS/BSD hand out accepted sockets with the listener's non-blocking
    // flag; read blocking, with a deadline.
    if stream.set_nonblocking(false).is_err()
        || stream.set_read_timeout(Some(AUTH_READ_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(AUTH_READ_TIMEOUT)).is_err()
    {
        return;
    }
    let reply = match read_request_line(&mut stream) {
        Ok((method, target)) => handle_callback(pending, &method, &target),
        Err(_) => response_404(),
    };
    let _ = stream.write_all(reply);
}

/// Decrements the connection count when a callback thread ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn ensure_auth_listener(app: &AppHandle) -> Result<u16, String> {
    let state = app.state::<AuthState>();
    let mut port = state.port.lock().unwrap();
    if *port != 0 {
        return Ok(*port);
    }

    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind auth listener: {e}"))?;
    let actual_port = listener
        .local_addr()
        .map_err(|e| format!("get auth listener addr: {e}"))?
        .port();

    let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();
    *state.shutdown_tx.lock().unwrap() = Some(shutdown_tx);

    let pending = state.pending.clone();

    thread::spawn(move || {
        listener
            .set_nonblocking(true)
            .map_err(|e| eprintln!("auth listener nonblocking: {e}"))
            .ok();
        let open = Arc::new(AtomicUsize::new(0));

        loop {
            match shutdown_rx.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => {}
            }

            match listener.accept() {
                Ok((stream, _)) => {
                    if open.fetch_add(1, Ordering::SeqCst) >= AUTH_MAX_CONNECTIONS {
                        open.fetch_sub(1, Ordering::SeqCst);
                        continue;
                    }
                    let slot = Slot(open.clone());
                    let pending = pending.clone();
                    thread::spawn(move || {
                        let _slot = slot;
                        serve_callback(stream, &pending);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    eprintln!("auth accept error: {e}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    });

    *port = actual_port;
    Ok(actual_port)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn shell_auth_via_browser(
    app: AppHandle,
    auth_url: String,
    timeout_ms: Option<u64>,
    return_url: Option<String>,
) -> Result<String, String> {
    validate_auth_url(&auth_url)?;
    let custom_return = match return_url {
        Some(url) if !url.trim().is_empty() => {
            let url = url.trim().to_string();
            let path = validate_return_url(&url)?;
            Some((url, path))
        }
        _ => None,
    };

    let port = ensure_auth_listener(&app)?;
    let state = app.state::<AuthState>();
    let timeout = timeout_ms.unwrap_or(120_000);

    let sid = random_auth_id();
    let (effective_return_url, path) = match custom_return {
        Some((base, path)) => (append_query_param(&base, "sid", &sid), path),
        None => (
            format!("http://127.0.0.1:{port}/callback?sid={sid}"),
            "/callback".to_string(),
        ),
    };

    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();

    state.pending.lock().unwrap().insert(
        sid.clone(),
        PendingAuth {
            path,
            result_tx: Some(tx),
        },
    );

    let browser_url = append_query_param(
        auth_url.trim(),
        "returnUrl",
        &percent_encode_return_url(&effective_return_url),
    );

    if let Err(e) = open::that(&browser_url) {
        state.pending.lock().unwrap().remove(&sid);
        return Err(format!("open browser: {e}"));
    }

    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let channel_result = rx.recv_timeout(Duration::from_millis(timeout));

        if channel_result.is_err() {
            app_clone
                .state::<AuthState>()
                .pending
                .lock()
                .unwrap()
                .remove(&sid);
        }

        channel_result.map_err(|e| match e {
            RecvTimeoutError::Timeout => {
                "authentication timed out waiting for browser callback".to_string()
            }
            RecvTimeoutError::Disconnected => "auth flow cancelled".to_string(),
        })?
    })
    .await
    .map_err(|e| format!("auth task: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn flow(
        pending: &Mutex<HashMap<String, PendingAuth>>,
        path: &str,
    ) -> (String, mpsc::Receiver<Result<String, String>>) {
        let sid = random_auth_id();
        let (tx, rx) = mpsc::channel();
        pending.lock().unwrap().insert(
            sid.clone(),
            PendingAuth {
                path: path.into(),
                result_tx: Some(tx),
            },
        );
        (sid, rx)
    }

    #[test]
    fn sids_are_full_length_random_hex() {
        let a = random_auth_id();
        let b = random_auth_id();
        assert!(is_valid_sid(&a), "{a}");
        assert_ne!(a, b);
        assert!(!is_valid_sid(""));
        assert!(!is_valid_sid(&a[..16]));
        assert!(!is_valid_sid(&a.to_uppercase()));
        assert!(!is_valid_sid(&format!("{a}0")));
    }

    #[test]
    fn callbacks_match_the_sid_exactly() {
        let pending = Mutex::new(HashMap::new());
        let (sid, rx) = flow(&pending, "/callback");

        // An empty or partial sid matches nothing.
        for target in [
            "/callback?sid=&authCode=evil".to_string(),
            format!("/callback?sid={}&authCode=evil", &sid[..8]),
            format!("/callback?sid={}0&authCode=evil", sid),
            "/callback?authCode=evil".to_string(),
        ] {
            assert_eq!(
                handle_callback(&pending, "GET", &target),
                response_404(),
                "{target}"
            );
        }
        assert!(rx.try_recv().is_err());

        // Wrong path, wrong method.
        let good = format!("/callback?sid={sid}&authCode=abc");
        assert_eq!(
            handle_callback(&pending, "GET", &format!("/x?sid={sid}&authCode=abc")),
            response_404()
        );
        assert_eq!(handle_callback(&pending, "POST", &good), response_405());
        // A stray request leaves the flow pending.
        assert_eq!(
            handle_callback(&pending, "GET", &format!("/callback?sid={sid}")),
            response_404()
        );
        assert!(rx.try_recv().is_err());

        assert_eq!(handle_callback(&pending, "GET", &good), response_html());
        assert_eq!(rx.try_recv().unwrap(), Ok("abc".into()));
        assert!(pending.lock().unwrap().is_empty());
        // One shot.
        assert_eq!(handle_callback(&pending, "GET", &good), response_404());
    }

    #[test]
    fn callback_errors_reject_the_flow() {
        let pending = Mutex::new(HashMap::new());
        let (sid, rx) = flow(&pending, "/cb");
        let target = format!("/cb?sid={sid}&error=denied");
        assert_eq!(handle_callback(&pending, "GET", &target), response_html());
        assert_eq!(
            rx.try_recv().unwrap(),
            Err("authentication error: denied".into())
        );
    }

    #[test]
    fn auth_urls_must_be_http() {
        assert!(validate_auth_url("https://idp.example.com/login?x=1").is_ok());
        assert!(validate_auth_url("http://localhost:8080/login").is_ok());
        for bad in [
            "file:///Applications/Calculator.app#",
            "javascript:alert(1)",
            "myapp://callback",
            "/relative",
            "",
        ] {
            assert!(validate_auth_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn return_urls_must_be_loopback() {
        assert_eq!(
            validate_return_url("http://127.0.0.1:41417/callback").unwrap(),
            "/callback"
        );
        assert!(validate_return_url("http://localhost:41417/cb").is_ok());
        assert!(validate_return_url("http://[::1]:41417/cb").is_ok());
        for bad in [
            "https://evil.example/cb",
            "http://127.0.0.1.evil.example/cb",
            "file:///tmp/cb",
            "not a url",
        ] {
            assert!(validate_return_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn query_params_land_before_the_fragment() {
        assert_eq!(
            append_query_param("https://a/b", "k", "v"),
            "https://a/b?k=v"
        );
        assert_eq!(
            append_query_param("https://a/b?x=1", "k", "v"),
            "https://a/b?x=1&k=v"
        );
        assert_eq!(
            append_query_param("https://a/b?x=1#frag", "k", "v"),
            "https://a/b?x=1&k=v#frag"
        );
    }

    #[test]
    fn callback_reads_are_capped_and_time_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // A client that connects and sends nothing.
        let _idle = TcpStream::connect(addr).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        assert!(read_request_line(&mut stream).is_err());

        // A client that never ends its request line.
        let mut flood = TcpStream::connect(addr).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let junk = vec![b'a'; AUTH_MAX_REQUEST_BYTES * 2];
        let writer = thread::spawn(move || {
            let _ = flood.write_all(&junk);
        });
        let (method, _) = read_request_line(&mut stream).unwrap();
        assert!(method.len() <= AUTH_MAX_REQUEST_BYTES);
        drop(stream);
        let _ = writer.join();
    }
}
