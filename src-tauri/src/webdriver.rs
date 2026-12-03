//! A W3C WebDriver endpoint served from inside the shell.
//!
//! Tauri's official automation story is `tauri-driver`, an external process
//! that wraps the platform's native WebDriver (and has no macOS support at
//! all). This module takes the other route: the shell itself listens on a
//! loopback port and speaks enough of the WebDriver protocol that a Selenium
//! or WebdriverIO client — or plain `curl` — can drive the running app on
//! every platform the shell builds for. Commands are carried out by
//! evaluating the harness in [`scripts/webdriver-harness.js`] inside the
//! session's window, so what the endpoint can see is exactly what the page
//! can see.
//!
//! It is off unless `[webdriver] enabled = true` in `app.toml` or `--webdriver`
//! is passed, and it binds loopback by default.

use crate::commands::{
    child_webdriver_url_allowed, eval_in_window, managed_load_count, managed_window_info,
    open_child_window, popups_allowed, set_popups_allowed, window_identity, EvalState, ShellState,
    CHILD_WINDOW_PREFIX, DEFAULT_CHILD_POPUPS, WINDOW_LIMIT_ERROR,
};
use crate::config::WebDriverConfig;
use chrono::Local;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize};

const HARNESS: &str = include_str!("../scripts/webdriver-harness.js");

pub const DEFAULT_PORT: u16 = 4444;
pub const DEFAULT_HOST: &str = "127.0.0.1";

const DEFAULT_SCRIPT_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_PAGE_LOAD_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_IMPLICIT_WAIT_MS: u64 = 0;

// Every eval is given the command's own budget plus this, so the JS side —
// which polls its own deadline for implicit waits — is the one that reports a
// timeout, with the right W3C error code, instead of the Rust side guessing.
const EVAL_GRACE_MS: u64 = 2_000;

// ── Settings ────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct WebDriverSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
}

impl Default for WebDriverSettings {
    fn default() -> Self {
        WebDriverSettings {
            enabled: false,
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT,
            token: None,
        }
    }
}

/// CLI overrides, in the order they were parsed. Kept separate from the
/// config so `resolve_settings` can apply "flag beats file" without caring
/// where either came from.
#[derive(Debug, Clone, Default)]
pub struct WebDriverCliOverrides {
    pub enabled: Option<bool>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub token: Option<String>,
}

/// Reads `--webdriver`, `--no-webdriver`, `--webdriver-port`,
/// `--webdriver-host` and `--webdriver-token`. Each value flag accepts both
/// `--flag value` and `--flag=value`. Passing a port or host without
/// `--webdriver` still turns the endpoint on — asking for a port you don't
/// want listened on isn't a thing anyone means.
pub fn parse_cli_overrides<I: IntoIterator<Item = String>>(args: I) -> WebDriverCliOverrides {
    let args: Vec<String> = args.into_iter().collect();
    let mut overrides = WebDriverCliOverrides::default();
    let mut explicitly_off = false;

    let value_for = |index: usize, flag: &str, arg: &str| -> Option<String> {
        if let Some(inline) = arg.strip_prefix(&format!("{flag}=")) {
            return Some(inline.to_string());
        }
        args.get(index + 1).cloned()
    };

    for (index, arg) in args.iter().enumerate() {
        let flag = arg.split('=').next().unwrap_or(arg);
        match flag {
            "--webdriver" if arg == "--webdriver" => overrides.enabled = Some(true),
            "--no-webdriver" => {
                overrides.enabled = Some(false);
                explicitly_off = true;
            }
            "--webdriver-port" => {
                if let Some(port) = value_for(index, "--webdriver-port", arg)
                    .and_then(|value| value.parse::<u16>().ok())
                {
                    overrides.port = Some(port);
                }
            }
            "--webdriver-host" => {
                overrides.host = value_for(index, "--webdriver-host", arg);
            }
            "--webdriver-token" => {
                overrides.token = value_for(index, "--webdriver-token", arg);
            }
            // `--webdriver=4444` is a natural shorthand to reach for.
            "--webdriver" => {
                overrides.enabled = Some(true);
                if let Some(port) =
                    value_for(index, "--webdriver", arg).and_then(|value| value.parse::<u16>().ok())
                {
                    overrides.port = Some(port);
                }
            }
            _ => {}
        }
    }

    if !explicitly_off
        && overrides.enabled.is_none()
        && (overrides.port.is_some() || overrides.host.is_some() || overrides.token.is_some())
    {
        overrides.enabled = Some(true);
    }

    overrides
}

/// Environment variable that supplies the token without putting it on the
/// command line, where `ps` shows it to every local user.
pub const TOKEN_ENV: &str = "APP_LY_WEBDRIVER_TOKEN";

/// Resolves the effective settings: CLI flags beat `APP_LY_WEBDRIVER_TOKEN`,
/// which beats `app.toml`. The environment variable only supplies a token; it
/// does not turn the endpoint on.
pub fn resolve_settings(
    config: Option<&WebDriverConfig>,
    overrides: &WebDriverCliOverrides,
) -> WebDriverSettings {
    let env_token = std::env::var(TOKEN_ENV).ok();
    resolve_settings_with_env(config, overrides, env_token.as_deref())
}

fn resolve_settings_with_env(
    config: Option<&WebDriverConfig>,
    overrides: &WebDriverCliOverrides,
    env_token: Option<&str>,
) -> WebDriverSettings {
    let mut settings = WebDriverSettings::default();

    if let Some(config) = config {
        // A `[webdriver]` table that says nothing about `enabled` still means
        // "I want this on" — nobody writes the table to leave it off.
        settings.enabled = config.enabled.unwrap_or(true);
        if let Some(host) = &config.host {
            settings.host = host.clone();
        }
        if let Some(port) = config.port {
            settings.port = port;
        }
        settings.token = config.token.clone();
    }

    if let Some(enabled) = overrides.enabled {
        settings.enabled = enabled;
    }
    if let Some(host) = &overrides.host {
        settings.host = host.clone();
    }
    if let Some(port) = overrides.port {
        settings.port = port;
    }
    if let Some(token) = env_token.filter(|token| !token.trim().is_empty()) {
        settings.token = Some(token.to_string());
    }
    if let Some(token) = &overrides.token {
        settings.token = Some(token.clone());
    }
    // An empty token is no token: it would otherwise "authenticate" a bare
    // `Authorization:` header and dodge the non-loopback refusal.
    if settings
        .token
        .as_deref()
        .is_some_and(|token| token.trim().is_empty())
    {
        settings.token = None;
    }

    settings
}

// ── Browser gate (shared with the JS HTTP / WebSocket servers) ──────
//
// Same logic as the `/mcp` gate in `agent/mcp_server.rs`: a browser always
// sends `Origin` on cross-origin POSTs and WebSocket upgrades, and a DNS
// rebinding attack shows up as a foreign name in `Host`.

/// Whether a host name (no port) names this machine's loopback.
pub(crate) fn is_loopback_host_name(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The host part of a `Host` header value (`name`, `name:port`, `[v6]:port`).
pub(crate) fn host_of_authority(authority: &str) -> &str {
    let authority = authority.trim();
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => authority,
    }
}

/// Whether an `Origin` header is a loopback `http(s)` origin. `null` and
/// every other scheme are not.
pub(crate) fn is_loopback_origin(origin: &str) -> bool {
    let origin = origin.trim();
    let rest = match origin.split_once("://") {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            rest
        }
        _ => return false,
    };
    let authority = rest.trim_end_matches('/');
    if authority.is_empty() || authority.contains(['/', '@', '?', '#']) {
        return false;
    }
    is_loopback_host_name(host_of_authority(authority))
}

/// Whether a `Content-Type` is `application/json` (parameters allowed).
pub(crate) fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

/// The CSRF / DNS-rebinding gate, run before auth. `header` looks a header
/// up by lowercase name. `Some((status, error))` refuses the request.
fn refuse_browser_request(
    header: impl Fn(&str) -> Option<String>,
    has_body: bool,
    loopback_bound: bool,
) -> Option<(u16, WdError)> {
    if let Some(origin) = header("origin") {
        if !is_loopback_origin(&origin) {
            return Some((403, unknown_error(format!("origin not allowed: {origin}"))));
        }
    }
    if loopback_bound {
        if let Some(host) = header("host") {
            if !is_loopback_host_name(host_of_authority(&host)) {
                return Some((403, unknown_error(format!("host not allowed: {host}"))));
            }
        }
    }
    // A body is only ever JSON. Requiring the header blocks the form /
    // `text/plain` POSTs a page can send without a CORS preflight.
    if has_body && !header("content-type").is_some_and(|value| is_json_content_type(&value)) {
        return Some((
            415,
            invalid_argument("Content-Type must be application/json"),
        ));
    }
    None
}

// ── Errors ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct WdError {
    pub code: String,
    pub message: String,
    pub stacktrace: String,
}

impl WdError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        WdError {
            code: code.into(),
            message: message.into(),
            stacktrace: String::new(),
        }
    }

    /// HTTP status per the W3C error table. Anything unrecognised is treated
    /// as an unknown error, which is also what the spec says to do.
    pub fn http_status(&self) -> u16 {
        match self.code.as_str() {
            "element click intercepted"
            | "element not interactable"
            | "insecure certificate"
            | "invalid argument"
            | "invalid cookie domain"
            | "invalid element state"
            | "invalid selector" => 400,
            "invalid session id"
            | "no such alert"
            | "no such cookie"
            | "no such element"
            | "no such frame"
            | "no such window"
            | "stale element reference"
            | "unknown command" => 404,
            "unknown method" => 405,
            _ => 500,
        }
    }

    fn body(&self) -> Value {
        json!({
            "value": {
                "error": self.code,
                "message": self.message,
                "stacktrace": self.stacktrace,
            }
        })
    }
}

fn invalid_argument(message: impl Into<String>) -> WdError {
    WdError::new("invalid argument", message)
}

fn unknown_error(message: impl Into<String>) -> WdError {
    WdError::new("unknown error", message)
}

// ── Session state ───────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Session {
    id: String,
    window: String,
    script_timeout_ms: u64,
    page_load_timeout_ms: u64,
    implicit_wait_ms: u64,
}

impl Session {
    fn timeouts(&self) -> Value {
        json!({
            "implicit": self.implicit_wait_ms,
            "pageLoad": self.page_load_timeout_ms,
            "script": self.script_timeout_ms,
        })
    }
}

struct Context {
    app: AppHandle,
    app_name: String,
    settings: WebDriverSettings,
    session: Mutex<Option<Session>>,
    /// Commands run one at a time (what the protocol expects of a session,
    /// and it keeps the eval bridge honest); reading a request is parallel
    /// so a slow client cannot stall the others.
    dispatch_lock: Mutex<()>,
}

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_session_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(SESSION_COUNTER.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", hasher.finish())
}

// ── JS plumbing ─────────────────────────────────────────────────────

pub(crate) fn lit<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

/// Substitutes `$NAME$` placeholders in a JS template. Single-pass over the
/// template only, so a substituted value (a selector, a user script) is never
/// rescanned for placeholders of its own.
pub(crate) fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 128);
    let mut rest = template;
    while let Some(start) = rest.find('$') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('$') {
            Some(end) => match vars.iter().find(|(name, _)| *name == &after[..end]) {
                Some((_, value)) => {
                    out.push_str(value);
                    rest = &after[end + 1..];
                }
                None => {
                    out.push('$');
                    rest = after;
                }
            },
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The full script for one harness evaluation: the harness itself, then
/// `body` run as an async arrow function with `WD` bound to the harness.
/// Shared with the MCP page tools (`agent::mcp_service`).
pub(crate) fn harness_script(body: &str) -> String {
    format!(
        "{HARNESS}\nconst WD = window.__APPLY_WD__;\nreturn await WD.run(async () => {{ {body} }});"
    )
}

/// Unwraps the harness's tagged `{ status, value | error, message, stacktrace }`
/// result into the command's value or its W3C error.
pub(crate) fn harness_result(raw: Value) -> Result<Value, WdError> {
    match raw.get("status").and_then(Value::as_str) {
        Some("ok") => Ok(raw.get("value").cloned().unwrap_or(Value::Null)),
        Some("error") => Err(WdError {
            code: raw
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("javascript error")
                .to_string(),
            message: raw
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            stacktrace: raw
                .get("stacktrace")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }),
        _ => Err(unknown_error("the harness returned an unrecognised result")),
    }
}

/// Async harness evaluation for callers already on a runtime (the MCP page
/// tools): same script and result handling as [`eval`], bounded by
/// `timeout_ms`.
pub(crate) async fn eval_harness(
    app: &AppHandle,
    label: &str,
    body: &str,
    timeout_ms: u64,
) -> Result<Value, WdError> {
    let window = app
        .get_webview_window(label)
        .ok_or_else(|| WdError::new("no such window", format!("no window named {label}")))?;
    let code = harness_script(body);
    let state = app.state::<EvalState>();
    let raw = match tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        eval_in_window(&state, &window, &code),
    )
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(message)) => return Err(unknown_error(message)),
        Err(_) => {
            return Err(WdError::new(
                "timeout",
                format!("the page did not answer within {timeout_ms}ms"),
            ))
        }
    };
    harness_result(raw)
}

/// The command body that runs `script` as an async function applied to
/// `args` (element references deserialized) — WebDriver's execute/sync, and
/// the MCP `eval_window` tool.
pub(crate) fn execute_script_body(script: &str, args: &Value) -> String {
    render(
        EXECUTE_SYNC_JS,
        &[
            ("ARGS", &lit(args)),
            ("SCRIPT", &lit(&script)),
            ("ASYNC_FUNCTION", ASYNC_FUNCTION_JS),
        ],
    )
}

/// Evaluates a command body in `label`'s window and unwraps the harness's
/// tagged result. The body runs as an async arrow function; `WD` is the
/// harness and `return` hands back the command's value.
fn eval(context: &Context, label: &str, body: &str, timeout_ms: u64) -> Result<Value, WdError> {
    let window = require_window(context, label)?;

    let code = harness_script(body);

    let (tx, rx) = std::sync::mpsc::channel();
    let app = context.app.clone();
    // The task is bounded too: dropping `eval_in_window` on timeout removes
    // its pending entry, where an unbounded task would hold it forever.
    let budget = Duration::from_millis(timeout_ms);
    tauri::async_runtime::spawn(async move {
        let state = app.state::<EvalState>();
        if let Ok(result) =
            tokio::time::timeout(budget, eval_in_window(&state, &window, &code)).await
        {
            let _ = tx.send(result);
        }
    });

    let raw = match rx.recv_timeout(Duration::from_millis(timeout_ms)) {
        Ok(Ok(value)) => value,
        Ok(Err(message)) => return Err(unknown_error(message)),
        Err(_) => {
            return Err(WdError::new(
                "timeout",
                format!("the page did not answer within {timeout_ms}ms"),
            ))
        }
    };

    harness_result(raw)
}

fn eval_in_session(context: &Context, session: &Session, body: &str) -> Result<Value, WdError> {
    // about: pages (a fresh `POST /window/new` window, a scripted blank
    // popup) have no script bridge: fail now rather than at the timeout.
    if let Some((_, _, url)) = managed_window_info(&session.window) {
        if url.starts_with("about:") {
            return Err(WdError::new(
                "unsupported operation",
                format!(
                    "window {} is on {url}, where commands can't run; navigate it first (POST /session/{{id}}/url)",
                    session.window
                ),
            ));
        }
    }
    let budget = session
        .script_timeout_ms
        .max(session.implicit_wait_ms)
        .saturating_add(EVAL_GRACE_MS);
    eval(context, &session.window, body, budget)
}

// ── Command bodies ──────────────────────────────────────────────────

const FIND_JS: &str = r#"
  const deadline = Date.now() + $WAIT$;
  const root = $ROOT$;
  for (;;) {
    const found = WD.locate($USING$, $VALUE$, root, $ALL$);
    if (found.length) return $ALL$ ? found.map(WD.ref) : WD.ref(found[0]);
    if (Date.now() >= deadline) {
      if ($ALL$) return [];
      throw WD.fail('no such element', 'no element matching ' + $USING$ + ' ' + $VALUE$);
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
"#;

fn find_body(session: &Session, using: &str, value: &str, root: Option<&str>, all: bool) -> String {
    let root_expr = match root {
        Some(id) => format!("WD.deref({})", lit(&id)),
        None => "document".into(),
    };
    render(
        FIND_JS,
        &[
            ("WAIT", &session.implicit_wait_ms.to_string()),
            ("ROOT", &root_expr),
            ("USING", &lit(&using)),
            ("VALUE", &lit(&value)),
            ("ALL", if all { "true" } else { "false" }),
        ],
    )
}

// Built as an async function rather than a plain one so a script body can use
// top-level `await` — the same affordance `shell.evalWindow` gives, and the
// thing anyone debugging an app reaches for first. `arguments` still works:
// an AsyncFunction is a normal function, not an arrow.
const ASYNC_FUNCTION_JS: &str =
    "const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;";

const EXECUTE_SYNC_JS: &str = r#"
  const args = WD.deserialize($ARGS$);
  $ASYNC_FUNCTION$
  const fn = new AsyncFunction($SCRIPT$);
  return await fn.apply(window, args);
"#;

const EXECUTE_ASYNC_JS: &str = r#"
  const args = WD.deserialize($ARGS$);
  $ASYNC_FUNCTION$
  const fn = new AsyncFunction($SCRIPT$);
  return await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(WD.fail('script timeout', 'async script did not call its callback within $TIMEOUT$ms')), $TIMEOUT$);
    const done = (value) => { clearTimeout(timer); resolve(value); };
    try {
      fn.apply(window, args.concat([done]));
    } catch (err) {
      clearTimeout(timer);
      reject(err);
    }
  });
"#;

// Navigation is scheduled rather than awaited: the page is torn down mid-eval,
// so the harness's own callback would never make it back. `wait_for_load`
// below picks the window back up once it settles.
const NAVIGATE_JS: &str = r#"
  setTimeout(() => { $ACTION$; }, 10);
  return null;
"#;

fn navigate_body(action: &str) -> String {
    render(NAVIGATE_JS, &[("ACTION", action)])
}

/// Polls `document.readyState` until the window has finished loading. Eval
/// errors are expected while the document is being swapped, so they only
/// matter once the deadline passes.
fn wait_for_load(context: &Context, session: &Session) -> Result<(), WdError> {
    let deadline = Instant::now() + Duration::from_millis(session.page_load_timeout_ms);
    let mut last;
    loop {
        last = match eval(
            context,
            &session.window,
            "return document.readyState;",
            2_000,
        ) {
            Ok(Value::String(state)) if state == "complete" => return Ok(()),
            Ok(_) => None,
            Err(error) => Some(error),
        };
        if Instant::now() >= deadline {
            return Err(last.unwrap_or_else(|| {
                WdError::new(
                    "timeout",
                    format!(
                        "page did not finish loading within {}ms",
                        session.page_load_timeout_ms
                    ),
                )
            }));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

// ── Window helpers ──────────────────────────────────────────────────

/// Whether WebDriver may see or drive a window. Agent chat windows
/// (`agent-*`) can answer a hosted harness's permission prompts — more than
/// app privilege — so they are reachable only when a token is configured:
/// the token holder is an explicit operator (the chat-testing flow).
fn window_reachable(settings: &WebDriverSettings, label: &str) -> bool {
    settings.token.is_some() || !label.starts_with(crate::commands::AGENT_WINDOW_PREFIX)
}

fn reachable_handles(
    settings: &WebDriverSettings,
    labels: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut handles: Vec<String> = labels
        .into_iter()
        .filter(|label| window_reachable(settings, label))
        .collect();
    handles.sort_by_key(|handle| (handle != "main", handle.clone()));
    handles
}

fn window_handles(context: &Context) -> Vec<String> {
    reachable_handles(&context.settings, context.app.webview_windows().into_keys())
}

fn require_window(context: &Context, label: &str) -> Result<tauri::WebviewWindow, WdError> {
    let missing = || WdError::new("no such window", format!("no window named {label}"));
    if !window_reachable(&context.settings, label) {
        return Err(missing());
    }
    context.app.get_webview_window(label).ok_or_else(missing)
}

/// A move or resize is dispatched to the platform's event loop, so reading the
/// geometry straight back reports the old rect. Wait briefly for it to land so
/// the response describes the window the caller now has.
fn settled_window_rect(window: &tauri::WebviewWindow, expected: &Value) -> Result<Value, WdError> {
    let deadline = Instant::now() + Duration::from_millis(750);
    loop {
        let rect = window_rect(window)?;
        let matched = ["x", "y", "width", "height"].iter().all(|key| {
            match (
                expected.get(key).and_then(Value::as_i64),
                rect.get(key).and_then(Value::as_i64),
            ) {
                (Some(want), Some(got)) => want == got,
                (Some(_), None) => false,
                (None, _) => true,
            }
        });
        if matched || Instant::now() >= deadline {
            return Ok(rect);
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn window_rect(window: &tauri::WebviewWindow) -> Result<Value, WdError> {
    let position = window
        .outer_position()
        .map_err(|e| unknown_error(format!("get window position: {e}")))?;
    let size = window
        .outer_size()
        .map_err(|e| unknown_error(format!("get window size: {e}")))?;
    Ok(json!({
        "x": position.x,
        "y": position.y,
        "width": size.width,
        "height": size.height,
    }))
}

// ── Request handling ────────────────────────────────────────────────

struct Request {
    method: String,
    segments: Vec<String>,
    query: HashMap<String, String>,
    body: Value,
}

fn parse_target(target: &str) -> (Vec<String>, HashMap<String, String>) {
    let (path, query_string) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };

    let segments = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(percent_decode)
        .collect();

    let mut query = HashMap::new();
    if let Some(query_string) = query_string {
        for pair in query_string.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            query.insert(percent_decode(key), percent_decode(value));
        }
    }

    (segments, query)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                match u8::from_str_radix(&text[index + 1..index + 3], 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn body_str(body: &Value, key: &str) -> Result<String, WdError> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| invalid_argument(format!("missing string field \"{key}\"")))
}

fn body_u64(body: &Value, key: &str) -> Option<u64> {
    body.get(key).and_then(Value::as_u64)
}

fn current_session(context: &Context, id: &str) -> Result<Session, WdError> {
    let session = context.session.lock().unwrap();
    match session.as_ref() {
        Some(session) if session.id == id => Ok(session.clone()),
        Some(_) => Err(WdError::new(
            "invalid session id",
            "another session is active",
        )),
        None => Err(WdError::new("invalid session id", "no active session")),
    }
}

fn update_session<F: FnOnce(&mut Session)>(context: &Context, update: F) {
    if let Some(session) = context.session.lock().unwrap().as_mut() {
        update(session);
    }
}

fn dispatch(context: &Context, request: &Request) -> Result<Value, WdError> {
    let method = request.method.as_str();
    let segments: Vec<&str> = request.segments.iter().map(String::as_str).collect();

    match (method, segments.as_slice()) {
        ("GET", ["status"]) => {
            let busy = context.session.lock().unwrap().is_some();
            Ok(json!({
                "ready": !busy,
                "message": if busy { "a session is already running" } else { "ready for a new session" },
            }))
        }
        ("POST", ["session"]) => new_session(context, &request.body),
        ("DELETE", ["session", id]) => {
            current_session(context, id)?;
            *context.session.lock().unwrap() = None;
            Ok(Value::Null)
        }
        (_, ["status"]) => Err(WdError::new("unknown method", "/status is read with GET")),
        (_, ["session"]) => Err(WdError::new(
            "unknown method",
            "sessions are created with POST /session",
        )),
        (_, []) => Err(WdError::new(
            "unknown command",
            "no command at the endpoint root; start with GET /status",
        )),
        (_, ["session", id, rest @ ..]) => {
            let session = current_session(context, id)?;
            session_command(context, &session, method, rest, request)
        }
        _ => Err(WdError::new(
            "unknown command",
            format!("{method} /{}", request.segments.join("/")),
        )),
    }
}

fn new_session(context: &Context, body: &Value) -> Result<Value, WdError> {
    let mut slot = context.session.lock().unwrap();
    if slot.is_some() {
        return Err(WdError::new(
            "session not created",
            "a session is already running; delete it before starting another",
        ));
    }

    // Clients split capabilities across `alwaysMatch` and the `firstMatch`
    // array in ways that vary by library, so read both and let `alwaysMatch`
    // win — that is the direction the spec's matching algorithm resolves in.
    let always_match = body
        .pointer("/capabilities/alwaysMatch")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let first_match = body
        .pointer("/capabilities/firstMatch/0")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let capability = |name: &str| {
        always_match
            .get(name)
            .or_else(|| first_match.get(name))
            .cloned()
    };

    let requested_window = capability("app-ly:window")
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "main".into());

    let handles = window_handles(context);
    if !handles.iter().any(|handle| handle == &requested_window) {
        return Err(WdError::new(
            "session not created",
            format!("no window named {requested_window}; open windows: {handles:?}"),
        ));
    }

    let timeouts = capability("timeouts").unwrap_or(Value::Null);
    let session = Session {
        id: new_session_id(),
        window: requested_window,
        script_timeout_ms: body_u64(&timeouts, "script").unwrap_or(DEFAULT_SCRIPT_TIMEOUT_MS),
        page_load_timeout_ms: body_u64(&timeouts, "pageLoad")
            .unwrap_or(DEFAULT_PAGE_LOAD_TIMEOUT_MS),
        implicit_wait_ms: body_u64(&timeouts, "implicit").unwrap_or(DEFAULT_IMPLICIT_WAIT_MS),
    };

    let response = json!({
        "sessionId": session.id,
        "capabilities": {
            "browserName": "app-ly",
            "browserVersion": env!("CARGO_PKG_VERSION"),
            "platformName": std::env::consts::OS,
            "acceptInsecureCerts": false,
            "setWindowRect": true,
            "timeouts": session.timeouts(),
            "app-ly:name": context.app_name,
            "app-ly:window": session.window,
            "app-ly:windows": window_handles(context),
        }
    });

    *slot = Some(session);
    Ok(response)
}

fn session_command(
    context: &Context,
    session: &Session,
    method: &str,
    segments: &[&str],
    request: &Request,
) -> Result<Value, WdError> {
    let body = &request.body;

    match (method, segments) {
        // ── Timeouts ──
        ("GET", ["timeouts"]) => Ok(session.timeouts()),
        ("POST", ["timeouts"]) => {
            update_session(context, |session| {
                if let Some(value) = body_u64(body, "script") {
                    session.script_timeout_ms = value;
                }
                if let Some(value) = body_u64(body, "pageLoad") {
                    session.page_load_timeout_ms = value;
                }
                if let Some(value) = body_u64(body, "implicit") {
                    session.implicit_wait_ms = value;
                }
            });
            Ok(Value::Null)
        }

        // ── Navigation ──
        ("POST", ["url"]) if session.window.starts_with(CHILD_WINDOW_PREFIX) => {
            // Child windows navigate natively and wait on the main-frame load
            // count, so neither the page's script bridge (absent on
            // about:blank) nor subframe navigations are involved.
            let url = body_str(body, "url")?;
            let parsed = tauri::Url::parse(&url)
                .map_err(|e| invalid_argument(format!("invalid url: {e}")))?;
            if !child_webdriver_url_allowed(&parsed) {
                return Err(invalid_argument(
                    "a child window can be sent to http, https or about: URLs only",
                ));
            }
            let window = require_window(context, &session.window)?;
            let before = managed_load_count(&session.window).unwrap_or(0);
            window
                .navigate(parsed)
                .map_err(|e| unknown_error(format!("navigate: {e}")))?;
            let deadline = Instant::now() + Duration::from_millis(session.page_load_timeout_ms);
            loop {
                match managed_load_count(&session.window) {
                    Some(count) if count > before => return Ok(Value::Null),
                    Some(_) => {}
                    None => {
                        return Err(WdError::new(
                            "no such window",
                            format!("window {} closed while loading", session.window),
                        ))
                    }
                }
                if Instant::now() >= deadline {
                    return Err(WdError::new(
                        "timeout",
                        format!(
                            "page did not finish loading within {}ms",
                            session.page_load_timeout_ms
                        ),
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        ("POST", ["url"]) => {
            let url = body_str(body, "url")?;
            eval_in_session(
                context,
                session,
                &navigate_body(&format!("window.location.assign({})", lit(&url))),
            )?;
            wait_for_load(context, session)?;
            Ok(Value::Null)
        }
        ("GET", ["url"]) => eval_in_session(context, session, "return window.location.href;"),
        ("GET", ["title"]) => eval_in_session(context, session, "return document.title;"),
        ("GET", ["source"]) => eval_in_session(
            context,
            session,
            "return document.documentElement ? document.documentElement.outerHTML : '';",
        ),
        ("POST", ["back"]) => {
            eval_in_session(context, session, &navigate_body("window.history.back()"))?;
            wait_for_load(context, session)?;
            Ok(Value::Null)
        }
        ("POST", ["forward"]) => {
            eval_in_session(context, session, &navigate_body("window.history.forward()"))?;
            wait_for_load(context, session)?;
            Ok(Value::Null)
        }
        ("POST", ["refresh"]) => {
            eval_in_session(context, session, &navigate_body("window.location.reload()"))?;
            wait_for_load(context, session)?;
            Ok(Value::Null)
        }

        // ── Windows ──
        ("GET", ["window"]) => Ok(json!(session.window)),
        ("GET", ["window", "handles"]) => Ok(json!(window_handles(context))),
        // W3C New Window: always a top-level window (there are no tabs), on
        // about:blank, managed like an `openWindow` one. The session stays
        // where it is until the client switches.
        ("POST", ["window", "new"]) => {
            let blank: tauri::Url = "about:blank".parse().expect("about:blank parses");
            // At `maxWindows` this is an unsupported operation, not a fault.
            let handle = open_child_window(&context.app, blank, None, None, DEFAULT_CHILD_POPUPS)
                .map_err(|e| {
                if e.starts_with(WINDOW_LIMIT_ERROR) {
                    WdError::new("unsupported operation", e)
                } else {
                    unknown_error(e)
                }
            })?;
            Ok(new_window_response(&handle))
        }
        ("POST", ["window"]) => {
            let handle = body_str(body, "handle")?;
            let window = require_window(context, &handle)?;
            let _ = window.set_focus();
            update_session(context, |session| session.window = handle);
            Ok(Value::Null)
        }
        ("DELETE", ["window"]) => {
            if session.window == "main" {
                return Err(WdError::new(
                    "unsupported operation",
                    "closing the main window would quit the app; use DELETE /session instead",
                ));
            }
            let window = require_window(context, &session.window)?;
            window
                .close()
                .map_err(|e| unknown_error(format!("close window: {e}")))?;
            update_session(context, |session| session.window = "main".into());
            // Closing is dispatched to the event loop, so give the handle a
            // moment to disappear before reporting what is left.
            let deadline = Instant::now() + Duration::from_millis(750);
            let closed = session.window.clone();
            loop {
                let handles = window_handles(context);
                if !handles.contains(&closed) || Instant::now() >= deadline {
                    return Ok(json!(handles));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        ("GET", ["window", "rect"]) => window_rect(&require_window(context, &session.window)?),
        ("POST", ["window", "rect"]) => {
            let window = require_window(context, &session.window)?;
            if let (Some(width), Some(height)) = (
                body.get("width").and_then(Value::as_u64),
                body.get("height").and_then(Value::as_u64),
            ) {
                window
                    .set_size(PhysicalSize::new(width as u32, height as u32))
                    .map_err(|e| unknown_error(format!("set window size: {e}")))?;
            }
            if let (Some(x), Some(y)) = (
                body.get("x").and_then(Value::as_i64),
                body.get("y").and_then(Value::as_i64),
            ) {
                window
                    .set_position(PhysicalPosition::new(x as i32, y as i32))
                    .map_err(|e| unknown_error(format!("set window position: {e}")))?;
            }
            settled_window_rect(&window, body)
        }
        ("POST", ["window", "minimize"]) => {
            let window = require_window(context, &session.window)?;
            window
                .minimize()
                .map_err(|e| unknown_error(format!("minimize window: {e}")))?;
            window_rect(&window)
        }
        ("POST", ["window", "maximize"]) => {
            let window = require_window(context, &session.window)?;
            window
                .maximize()
                .map_err(|e| unknown_error(format!("maximize window: {e}")))?;
            window_rect(&window)
        }
        ("POST", ["window", "fullscreen"]) => {
            let window = require_window(context, &session.window)?;
            window
                .set_fullscreen(true)
                .map_err(|e| unknown_error(format!("fullscreen window: {e}")))?;
            window_rect(&window)
        }

        // ── Elements ──
        ("POST", ["element"]) => {
            let (using, value) = locator(body)?;
            eval_in_session(
                context,
                session,
                &find_body(session, &using, &value, None, false),
            )
        }
        ("POST", ["elements"]) => {
            let (using, value) = locator(body)?;
            eval_in_session(
                context,
                session,
                &find_body(session, &using, &value, None, true),
            )
        }
        ("POST", ["element", id, "element"]) => {
            let (using, value) = locator(body)?;
            eval_in_session(
                context,
                session,
                &find_body(session, &using, &value, Some(id), false),
            )
        }
        ("POST", ["element", id, "elements"]) => {
            let (using, value) = locator(body)?;
            eval_in_session(
                context,
                session,
                &find_body(session, &using, &value, Some(id), true),
            )
        }
        ("GET", ["element", "active"]) => eval_in_session(
            context,
            session,
            "const el = document.activeElement; \
             if (!el) throw WD.fail('no such element', 'no active element'); \
             return WD.ref(el);",
        ),
        ("GET", ["element", id, "text"]) => element_get(
            context,
            session,
            id,
            "return el.innerText !== undefined ? el.innerText : (el.textContent || '');",
        ),
        ("GET", ["element", id, "name"]) => {
            element_get(context, session, id, "return el.tagName.toLowerCase();")
        }
        ("GET", ["element", id, "rect"]) => {
            element_get(context, session, id, "return WD.rect(el);")
        }
        ("GET", ["element", id, "displayed"]) => {
            element_get(context, session, id, "return WD.displayed(el);")
        }
        ("GET", ["element", id, "enabled"]) => {
            element_get(context, session, id, "return WD.enabled(el);")
        }
        ("GET", ["element", id, "selected"]) => element_get(
            context,
            session,
            id,
            "return el.selected === true || el.checked === true;",
        ),
        ("GET", ["element", id, "attribute", name]) => element_get(
            context,
            session,
            id,
            &render(
                "const value = el.getAttribute($NAME$); \
                 if (value !== null) return value; \
                 return el[$NAME$] === true ? 'true' : null;",
                &[("NAME", &lit(name))],
            ),
        ),
        ("GET", ["element", id, "property", name]) => element_get(
            context,
            session,
            id,
            &render(
                "const value = el[$NAME$]; return value === undefined ? null : value;",
                &[("NAME", &lit(name))],
            ),
        ),
        ("GET", ["element", id, "css", name]) => element_get(
            context,
            session,
            id,
            &render(
                "return window.getComputedStyle(el).getPropertyValue($NAME$);",
                &[("NAME", &lit(name))],
            ),
        ),
        ("POST", ["element", id, "click"]) => {
            element_get(context, session, id, "WD.click(el); return null;")
        }
        ("POST", ["element", id, "clear"]) => {
            element_get(context, session, id, "WD.clear(el); return null;")
        }
        ("POST", ["element", id, "value"]) => {
            let text = match body.get("text").and_then(Value::as_str) {
                Some(text) => text.to_string(),
                // Older clients send `value` as an array of key chunks.
                None => body
                    .get("value")
                    .and_then(Value::as_array)
                    .map(|chunks| {
                        chunks
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .ok_or_else(|| invalid_argument("missing string field \"text\""))?,
            };
            element_get(
                context,
                session,
                id,
                &render(
                    "WD.sendKeys(el, $TEXT$); return null;",
                    &[("TEXT", &lit(&text))],
                ),
            )
        }

        // ── Scripts ──
        ("POST", ["execute", "sync"]) => {
            let script = body_str(body, "script")?;
            let args = body.get("args").cloned().unwrap_or_else(|| json!([]));
            eval_in_session(context, session, &execute_script_body(&script, &args))
        }
        ("POST", ["execute", "async"]) => {
            let script = body_str(body, "script")?;
            let args = body.get("args").cloned().unwrap_or_else(|| json!([]));
            eval_in_session(
                context,
                session,
                &render(
                    EXECUTE_ASYNC_JS,
                    &[
                        ("ARGS", &lit(&args)),
                        ("SCRIPT", &lit(&script)),
                        ("TIMEOUT", &session.script_timeout_ms.to_string()),
                        ("ASYNC_FUNCTION", ASYNC_FUNCTION_JS),
                    ],
                ),
            )
        }

        // ── app-ly extensions ──
        ("GET", ["app-ly", "windows"]) => app_ly_windows(context),
        ("GET", ["app-ly", "logs"]) => app_ly_logs(context, request),
        // The View → Allow Popups switch (checkbox kept in sync).
        ("GET", ["app-ly", "popups"]) => Ok(json!({ "allowed": popups_allowed() })),
        ("POST", ["app-ly", "popups"]) => {
            let allowed = body
                .get("allowed")
                .and_then(Value::as_bool)
                .ok_or_else(|| invalid_argument("missing boolean field \"allowed\""))?;
            set_popups_allowed(&context.app, allowed);
            Ok(json!({ "allowed": allowed }))
        }
        ("POST", ["app-ly", "devtools"]) => {
            // Same gate as `shell_toggle_devtools`: the inspector is a dev
            // affordance, off unless `showDevMenu` turns it on.
            if !crate::commands::dev_menu_enabled() {
                return Err(WdError::new(
                    "unsupported operation",
                    "devtools are disabled (showDevMenu = false in app.toml)",
                ));
            }
            let window = require_window(context, &session.window)?;
            if window.is_devtools_open() {
                window.close_devtools();
                Ok(json!({ "open": false }))
            } else {
                window.open_devtools();
                Ok(json!({ "open": true }))
            }
        }

        // ── Explicitly out of scope ──
        ("GET", ["screenshot"]) | ("GET", ["element", _, "screenshot"]) => Err(WdError::new(
            "unsupported operation",
            "the shell has no webview capture API; take a screenshot from the OS instead",
        )),
        (_, ["alert_text", ..]) | (_, ["cookie", ..]) | (_, ["frame", ..]) | (_, ["actions"]) => {
            Err(WdError::new(
                "unsupported operation",
                format!(
                    "/{} is not implemented by this endpoint",
                    segments.join("/")
                ),
            ))
        }

        _ => Err(WdError::new(
            "unknown command",
            format!("{method} /session/{{id}}/{}", segments.join("/")),
        )),
    }
}

/// `POST /window/new`'s value. `type` is always `"window"`: the shell has
/// no tabs, which the spec allows whatever type was asked for.
fn new_window_response(handle: &str) -> Value {
    json!({ "handle": handle, "type": "window" })
}

fn locator(body: &Value) -> Result<(String, String), WdError> {
    Ok((body_str(body, "using")?, body_str(body, "value")?))
}

/// Runs `body` with the element bound to `el`, so every per-element command
/// shares one deref (and one stale-reference check).
fn element_get(
    context: &Context,
    session: &Session,
    id: &str,
    body: &str,
) -> Result<Value, WdError> {
    let code = render(
        "const el = WD.deref($ID$);\n$BODY$",
        &[("ID", &lit(&id)), ("BODY", body)],
    );
    eval_in_session(context, session, &code)
}

fn app_ly_windows(context: &Context) -> Result<Value, WdError> {
    let mut windows = Vec::new();
    for handle in window_handles(context) {
        let Some(window) = context.app.get_webview_window(&handle) else {
            continue;
        };
        let (opener_id, popup, url) = window_identity(&handle, &window);
        windows.push(json!({
            "handle": handle,
            "openerId": opener_id,
            "popup": popup,
            "title": window.title().unwrap_or_default(),
            "url": url,
            "visible": window.is_visible().unwrap_or(false),
            "focused": window.is_focused().unwrap_or(false),
            "minimized": window.is_minimized().unwrap_or(false),
            "devtoolsOpen": window.is_devtools_open(),
            "rect": window_rect(&window).unwrap_or(Value::Null),
        }));
    }
    Ok(json!(windows))
}

/// Tail of the app's `shell.log`, so a driver can read what the app logged
/// without reaching into `dataPath` itself.
fn app_ly_logs(context: &Context, request: &Request) -> Result<Value, WdError> {
    let lines: usize = request
        .query
        .get("lines")
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);

    let path = context
        .app
        .state::<ShellState>()
        .data_root
        .join("logs/shell.log");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(unknown_error(format!("read log: {error}"))),
    };

    let all: Vec<&str> = text.lines().collect();
    let tail = all[all.len().saturating_sub(lines)..].to_vec();
    Ok(json!({ "path": path.to_string_lossy(), "lines": tail }))
}

// ── HTTP server ─────────────────────────────────────────────────────

/// Compares in constant time. The token exists for the case where the endpoint
/// is reachable from off-box, and there a `==` that returns early on the first
/// wrong byte lets an attacker walk the secret out one character at a time.
fn secret_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    // Length is not the secret, so branching on it is fine; the content compare
    // below still visits every byte either way.
    let mut difference = u8::from(left.len() != right.len());
    for index in 0..left.len().max(right.len()) {
        let l = left.get(index).copied().unwrap_or(0);
        let r = right.get(index).copied().unwrap_or(0);
        difference |= l ^ r;
    }
    difference == 0
}

/// Strips one `Bearer` scheme, matched case-insensitively as RFC 7235 requires.
/// A bare token with no scheme is accepted too — it is what `curl -H` users
/// tend to send, and there is no other scheme to confuse it with.
fn presented_token(value: &str) -> &str {
    let value = value.trim();
    match value.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("bearer ") => value[7..].trim_start(),
        _ => value,
    }
}

fn authorized(settings: &WebDriverSettings, head: &HttpHead) -> bool {
    let Some(expected) = &settings.token else {
        return true;
    };
    head.headers.iter().any(|(field, value)| {
        if field.eq_ignore_ascii_case("authorization") {
            secret_eq(presented_token(value), expected)
        } else if field.eq_ignore_ascii_case("x-auth-token") {
            secret_eq(value.trim(), expected)
        } else {
            false
        }
    })
}

fn respond(conn: HttpConn, status: u16, body: &Value) {
    let payload = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    conn.respond(
        status,
        &[
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Cache-Control".into(), "no-cache".into()),
        ],
        payload.as_bytes(),
        false,
    );
}

/// Startup notices go to stderr *and* the app's own log file. A Windows release
/// build is linked with `windows_subsystem = "windows"` and so has no console:
/// stderr alone would make "it is listening" — and worse, "it could not bind" —
/// invisible on the one platform where you cannot just watch a terminal.
fn announce(app: &AppHandle, level: &str, message: &str) {
    eprintln!("{message}");

    let Some(state) = app.try_state::<ShellState>() else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.data_root.join("logs/shell.log"))
    else {
        return;
    };
    let _ = writeln!(
        file,
        "{} [{}] {}",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        level,
        message
    );
}

// ── Minimal HTTP/1.1 ────────────────────────────────────────────────
//
// The WebDriver endpoint and the JS HTTP server (`server.rs`) speak just
// enough HTTP/1.1 themselves: one request per connection, `Content-Length`
// bodies only, `Connection: close` on every answer. Owning the socket is
// what lets a connection get a hard deadline, a refused body be skipped
// without being read, and every refused connection actually close —
// Off-the-shelf HTTP servers tend to drain an unread body on drop by
// allocating its full declared length, and may lack per-connection timeouts.

/// Largest request line + headers.
pub(crate) const MAX_HEAD_BYTES: usize = 16 * 1024;
/// After answering, unread input is skipped (so the close does not reset
/// the connection under the response) up to this many bytes…
const LINGER_BYTES: usize = 1024 * 1024;
/// …or for this long, whichever comes first.
const LINGER_TIME: Duration = Duration::from_millis(500);

/// A parsed request line and headers.
pub(crate) struct HttpHead {
    pub method: String,
    pub target: String,
    /// Header names as sent; look up with [`HttpHead::header`].
    pub headers: Vec<(String, String)>,
    pub content_length: usize,
    expect_continue: bool,
    /// Body bytes that arrived in the same reads as the head.
    leftover: Vec<u8>,
}

impl HttpHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Why a request could not be read: `None` means the peer went away (just
/// close), `Some(status)` means answer with that status.
pub(crate) type HttpReadError = Option<u16>;

/// One accepted connection with a deadline for the whole request.
pub(crate) struct HttpConn {
    stream: std::net::TcpStream,
    deadline: Instant,
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

/// A header JS (or anyone) may set: a token name, no control characters in
/// the value, and not one of the framing headers this layer owns.
fn header_allowed(name: &str, value: &str) -> bool {
    let token = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    let framing = ["content-length", "transfer-encoding", "connection"]
        .iter()
        .any(|framing| name.eq_ignore_ascii_case(framing));
    token && !framing && !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

impl HttpConn {
    /// Wraps an accepted stream; `timeout` bounds reading the whole request
    /// (and each write).
    pub fn new(stream: std::net::TcpStream, timeout: Duration) -> std::io::Result<Self> {
        // macOS/BSD hand out accepted sockets with the listener's
        // non-blocking flag.
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(HttpConn {
            stream,
            deadline: Instant::now() + timeout,
        })
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, HttpReadError> {
        use std::io::Read;
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Some(408));
        }
        self.stream.set_read_timeout(Some(left)).map_err(|_| None)?;
        loop {
            return match self.stream.read(buf) {
                Ok(read) => Ok(read),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    Err(Some(408))
                }
                Err(_) => Err(None),
            };
        }
    }

    /// Reads the request line and headers.
    pub fn read_head(&mut self) -> Result<HttpHead, HttpReadError> {
        let mut buffer: Vec<u8> = Vec::with_capacity(1024);
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break at;
            }
            if buffer.len() > MAX_HEAD_BYTES {
                return Err(Some(431));
            }
            let read = self.read_some(&mut chunk)?;
            if read == 0 {
                return Err(if buffer.is_empty() { None } else { Some(400) });
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        if end > MAX_HEAD_BYTES {
            return Err(Some(431));
        }

        let text = std::str::from_utf8(&buffer[..end]).map_err(|_| Some(400))?;
        let mut lines = text.split("\r\n");
        let mut request_line = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(target), Some(version), None) = (
            request_line.next(),
            request_line.next(),
            request_line.next(),
            request_line.next(),
        ) else {
            return Err(Some(400));
        };
        if method.is_empty() || target.is_empty() || !version.starts_with("HTTP/1.") {
            return Err(Some(400));
        }

        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(Some(400))?;
            if name.is_empty() || name.ends_with([' ', '\t']) {
                return Err(Some(400));
            }
            headers.push((name.to_string(), value.trim().to_string()));
        }

        let mut head = HttpHead {
            method: method.to_string(),
            target: target.to_string(),
            headers,
            content_length: 0,
            expect_continue: false,
            leftover: buffer[end + 4..].to_vec(),
        };
        // Chunked uploads are not supported: clients that matter send a
        // length, and refusing keeps every body bounded before it is read.
        if head.header("transfer-encoding").is_some() {
            return Err(Some(411));
        }
        let mut length: Option<usize> = None;
        for (field, value) in &head.headers {
            if field.eq_ignore_ascii_case("content-length") {
                let parsed: usize = value.parse().map_err(|_| Some(400))?;
                if length.is_some_and(|known| known != parsed) {
                    return Err(Some(400));
                }
                length = Some(parsed);
            }
        }
        head.content_length = length.unwrap_or(0);
        head.expect_continue = head
            .header("expect")
            .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"));
        Ok(head)
    }

    /// Reads the body, refusing (413) one declared over `cap` without
    /// reading it.
    pub fn read_body(&mut self, head: &mut HttpHead, cap: usize) -> Result<Vec<u8>, HttpReadError> {
        use std::io::Write as _;
        if head.content_length > cap {
            return Err(Some(413));
        }
        let mut body = std::mem::take(&mut head.leftover);
        body.truncate(head.content_length);
        if body.len() < head.content_length && head.expect_continue {
            self.stream
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .map_err(|_| None)?;
        }
        let mut chunk = [0u8; 16 * 1024];
        while body.len() < head.content_length {
            let want = (head.content_length - body.len()).min(chunk.len());
            let read = self.read_some(&mut chunk[..want])?;
            if read == 0 {
                return Err(None);
            }
            body.extend_from_slice(&chunk[..read]);
        }
        Ok(body)
    }

    /// Writes a complete response and closes the connection.
    pub fn respond(
        mut self,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
        head_only: bool,
    ) {
        use std::io::Write as _;
        let mut out = format!("HTTP/1.1 {status} {}\r\n", reason_phrase(status));
        for (name, value) in headers {
            if header_allowed(name, value) {
                out.push_str(&format!("{name}: {value}\r\n"));
            }
        }
        out.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let mut bytes = out.into_bytes();
        if !head_only {
            bytes.extend_from_slice(body);
        }
        let _ = self.stream.write_all(&bytes);
        let _ = self.stream.flush();
        self.close();
    }

    /// Answers with just a status.
    pub fn respond_status(self, status: u16) {
        self.respond(status, &[], b"", false);
    }

    /// Ends the write side, skips a bounded amount of unread input so the
    /// peer sees the response rather than a reset, then closes.
    fn close(self) {
        use std::io::Read;
        let _ = self.stream.shutdown(std::net::Shutdown::Write);
        let _ = self.stream.set_read_timeout(Some(LINGER_TIME));
        let started = Instant::now();
        let mut skipped = 0;
        let mut chunk = [0u8; 4096];
        let mut stream = &self.stream;
        while skipped < LINGER_BYTES && started.elapsed() < LINGER_TIME {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => skipped += read,
            }
        }
        // Dropping the stream closes the socket.
    }
}

/// Answers a connection that is over a cap, without reading from it.
pub(crate) fn refuse_connection(stream: std::net::TcpStream, status: u16, body: &[u8]) {
    use std::io::Write as _;
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let mut stream = stream;
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reason_phrase(status),
            body.len()
        )
        .as_bytes(),
    );
    let _ = stream.write_all(body);
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

/// Decrements a connection count when the connection ends, panics included.
pub(crate) struct Slot(Arc<std::sync::atomic::AtomicUsize>);

impl Slot {
    /// Takes a slot, or `None` when `count` is already at `cap`.
    pub fn take(count: &Arc<std::sync::atomic::AtomicUsize>, cap: usize) -> Option<Slot> {
        if count.fetch_add(1, Ordering::SeqCst) >= cap {
            count.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(count.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// ── Endpoint ────────────────────────────────────────────────────────

/// Largest request body the endpoint reads; bigger ones get 413 unread.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Deadline for receiving a whole request (head and body).
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Connections open at once (being read, queued or dispatched); beyond
/// this new ones get 503.
pub const MAX_IN_FLIGHT: usize = 32;

/// Why a bind was refused before listening.
fn check_exposure(settings: &WebDriverSettings) -> Result<(), String> {
    if is_loopback_host_name(&settings.host) || settings.token.is_some() {
        return Ok(());
    }
    Err(format!(
        "webdriver: refusing to listen on non-loopback host {} without a token. \
         Anyone who could reach the port could run arbitrary JavaScript in the app. \
         Set [webdriver] token, --webdriver-token or {TOKEN_ENV}, or bind 127.0.0.1",
        settings.host
    ))
}

fn bind(settings: &WebDriverSettings) -> Result<std::net::TcpListener, String> {
    let host = settings.host.trim_start_matches('[').trim_end_matches(']');
    std::net::TcpListener::bind((host, settings.port)).map_err(|error| {
        format!(
            "webdriver: could not listen on {}:{}: {error}",
            settings.host, settings.port
        )
    })
}

/// A request-read failure as a W3C error.
fn read_error(status: u16) -> WdError {
    match status {
        408 => unknown_error("timed out reading the request"),
        411 => invalid_argument("chunked bodies are not supported; send Content-Length"),
        413 => invalid_argument(format!("request body exceeds {MAX_BODY_BYTES} bytes")),
        431 => invalid_argument("request headers too large"),
        _ => invalid_argument("malformed request"),
    }
}

/// Reads, gates and authenticates one request. `Err` carries the response
/// already decided (or `None`: the peer left).
fn read_request(
    settings: &WebDriverSettings,
    conn: &mut HttpConn,
) -> Result<Request, Option<(u16, WdError)>> {
    let mut head = conn
        .read_head()
        .map_err(|error| error.map(|status| (status, read_error(status))))?;

    let loopback_bound = is_loopback_host_name(&settings.host);
    if let Some(refusal) = refuse_browser_request(
        |name| head.header(name).map(str::to_string),
        head.content_length > 0,
        loopback_bound,
    ) {
        return Err(Some(refusal));
    }

    if head.method == "OPTIONS" {
        return Err(Some((200, WdError::new("", ""))));
    }

    if !authorized(settings, &head) {
        // The spec has no auth error code; 401 plus a plain message says
        // more than borrowing an unrelated one.
        return Err(Some((
            401,
            unknown_error("missing or invalid webdriver token"),
        )));
    }

    let raw = conn
        .read_body(&mut head, MAX_BODY_BYTES)
        .map_err(|error| error.map(|status| (status, read_error(status))))?;
    let raw = String::from_utf8(raw)
        .map_err(|_| Some((400, invalid_argument("request body is not UTF-8"))))?;

    let body = if raw.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Value>(&raw).map_err(|error| {
            let error = invalid_argument(format!("invalid JSON body: {error}"));
            Some((error.http_status(), error))
        })?
    };

    let (segments, query) = parse_target(&head.target);
    Ok(Request {
        method: head.method,
        segments,
        query,
        body,
    })
}

fn handle_connection(context: &Context, stream: std::net::TcpStream) {
    let Ok(mut conn) = HttpConn::new(stream, READ_TIMEOUT) else {
        return;
    };
    let parsed = match read_request(&context.settings, &mut conn) {
        Ok(parsed) => parsed,
        Err(None) => return,
        Err(Some((200, _))) => return respond(conn, 200, &json!({ "value": null })),
        Err(Some((status, error))) => return respond(conn, status, &error.body()),
    };

    // Commands run one at a time; reading is parallel so a slow client
    // cannot stall the others.
    let _serial = context
        .dispatch_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match dispatch(context, &parsed) {
        Ok(value) => respond(conn, 200, &json!({ "value": value })),
        Err(error) => respond(conn, error.http_status(), &error.body()),
    }
}

/// Serves connections from `listener` until the process exits. Each gets a
/// thread and a slot; over `MAX_IN_FLIGHT` they get 503 unread.
fn serve(
    listener: std::net::TcpListener,
    handle: impl Fn(std::net::TcpStream) + Send + Sync + 'static,
) {
    let handle = Arc::new(handle);
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let busy =
        serde_json::to_vec(&unknown_error("too many connections").body()).unwrap_or_default();
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(_) => {
                // Out of descriptors and the like: back off instead of spinning.
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let Some(slot) = Slot::take(&open, MAX_IN_FLIGHT) else {
            refuse_connection(stream, 503, &busy);
            continue;
        };
        let handle = handle.clone();
        thread::spawn(move || {
            let _slot = slot;
            handle(stream);
        });
    }
}

/// Starts the endpoint on a background thread. A bind failure — or a
/// non-loopback host with no token — is reported and swallowed: the app is
/// still usable without automation, and taking the window down over it
/// would be worse than losing the endpoint.
pub fn start(app: AppHandle, app_name: String, settings: WebDriverSettings) {
    if !settings.enabled {
        return;
    }

    if let Err(message) = check_exposure(&settings) {
        announce(&app, "error", &message);
        return;
    }

    let listener = match bind(&settings) {
        Ok(listener) => listener,
        Err(message) => {
            announce(&app, "error", &message);
            return;
        }
    };

    announce(
        &app,
        "info",
        &format!(
            "webdriver: listening on http://{}:{} (POST /session to start)",
            settings.host, settings.port
        ),
    );

    let context = Arc::new(Context {
        app,
        app_name,
        settings,
        session: Mutex::new(None),
        dispatch_lock: Mutex::new(()),
    });

    thread::spawn(move || serve(listener, move |stream| handle_connection(&context, stream)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> WebDriverCliOverrides {
        parse_cli_overrides(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn new_window_route_parses_and_answers_a_window_handle() {
        let (segments, _) = parse_target("/session/abc/window/new");
        assert_eq!(segments, ["session", "abc", "window", "new"]);
        assert_eq!(
            new_window_response("shell-window-3"),
            json!({ "handle": "shell-window-3", "type": "window" })
        );
    }

    #[test]
    fn cli_flag_enables_the_endpoint() {
        let overrides = cli(&["app-ly", "--webdriver"]);
        assert_eq!(overrides.enabled, Some(true));
        assert_eq!(overrides.port, None);
    }

    #[test]
    fn cli_accepts_split_and_inline_values() {
        assert_eq!(
            cli(&["app-ly", "--webdriver-port", "9515"]).port,
            Some(9515)
        );
        assert_eq!(cli(&["app-ly", "--webdriver-port=9515"]).port, Some(9515));
        assert_eq!(cli(&["app-ly", "--webdriver=9515"]).port, Some(9515));
        assert_eq!(
            cli(&["app-ly", "--webdriver-host=0.0.0.0"]).host.as_deref(),
            Some("0.0.0.0")
        );
    }

    #[test]
    fn a_port_alone_implies_enabled_but_no_webdriver_still_wins() {
        assert_eq!(
            cli(&["app-ly", "--webdriver-port", "9515"]).enabled,
            Some(true)
        );
        let off = cli(&["app-ly", "--webdriver-port", "9515", "--no-webdriver"]);
        assert_eq!(off.enabled, Some(false));
        assert_eq!(off.port, Some(9515));
    }

    #[test]
    fn config_table_without_enabled_turns_it_on() {
        let config = WebDriverConfig {
            enabled: None,
            host: None,
            port: Some(5555),
            token: None,
        };
        let settings = resolve_settings(Some(&config), &WebDriverCliOverrides::default());
        assert!(settings.enabled);
        assert_eq!(settings.port, 5555);
        assert_eq!(settings.host, DEFAULT_HOST);
    }

    #[test]
    fn absent_config_leaves_it_off() {
        let settings = resolve_settings(None, &WebDriverCliOverrides::default());
        assert!(!settings.enabled);
        assert_eq!(settings.port, DEFAULT_PORT);
    }

    #[test]
    fn cli_overrides_beat_the_config_file() {
        let config = WebDriverConfig {
            enabled: Some(true),
            host: Some("127.0.0.1".into()),
            port: Some(4444),
            token: Some("from-config".into()),
        };
        let settings =
            resolve_settings(Some(&config), &cli(&["app-ly", "--webdriver-port", "9999"]));
        assert_eq!(settings.port, 9999);
        assert_eq!(settings.token.as_deref(), Some("from-config"));

        let off = resolve_settings(Some(&config), &cli(&["app-ly", "--no-webdriver"]));
        assert!(!off.enabled);
    }

    #[test]
    fn error_codes_map_to_the_w3c_http_statuses() {
        assert_eq!(WdError::new("no such element", "").http_status(), 404);
        assert_eq!(WdError::new("invalid argument", "").http_status(), 400);
        assert_eq!(WdError::new("unknown method", "").http_status(), 405);
        assert_eq!(WdError::new("javascript error", "").http_status(), 500);
        assert_eq!(WdError::new("script timeout", "").http_status(), 500);
        assert_eq!(
            WdError::new("stale element reference", "").http_status(),
            404
        );
    }

    #[test]
    fn targets_split_into_segments_and_query() {
        let (segments, query) = parse_target("/session/abc/element/e1/attribute/data-id?lines=10");
        assert_eq!(
            segments,
            vec!["session", "abc", "element", "e1", "attribute", "data-id"]
        );
        assert_eq!(query.get("lines").map(String::as_str), Some("10"));

        let (segments, query) = parse_target("/status");
        assert_eq!(segments, vec!["status"]);
        assert!(query.is_empty());
    }

    #[test]
    fn percent_escapes_survive_the_path() {
        let (segments, _) = parse_target("/session/a/element/e1/css/background%2Dcolor");
        assert_eq!(
            segments.last().map(String::as_str),
            Some("background-color")
        );
    }

    #[test]
    fn render_substitutes_only_template_placeholders() {
        assert_eq!(render("a $X$ b", &[("X", "1")]), "a 1 b");
        // A substituted value that itself looks like a placeholder is left alone.
        assert_eq!(render("$X$", &[("X", "$X$"), ("Y", "2")]), "$X$");
        // Unknown placeholders and lone dollars pass through untouched.
        assert_eq!(
            render("cost: $5 and $Y$", &[("X", "1")]),
            "cost: $5 and $Y$"
        );
    }

    #[test]
    fn find_body_embeds_the_locator_as_json() {
        let session = Session {
            id: "s".into(),
            window: "main".into(),
            script_timeout_ms: 30_000,
            page_load_timeout_ms: 300_000,
            implicit_wait_ms: 500,
        };
        let body = find_body(&session, "css selector", "a[href=\"x\"]", None, false);
        assert!(body.contains("Date.now() + 500"));
        assert!(body.contains(r#""css selector""#));
        assert!(body.contains(r#""a[href=\"x\"]""#));
        assert!(body.contains("document"));
        assert!(!body.contains("$USING$"));
    }

    #[test]
    fn find_body_scopes_to_an_element_when_given_one() {
        let session = Session {
            id: "s".into(),
            window: "main".into(),
            script_timeout_ms: 30_000,
            page_load_timeout_ms: 300_000,
            implicit_wait_ms: 0,
        };
        let body = find_body(&session, "tag name", "li", Some("e7"), true);
        assert!(body.contains(r#"WD.deref("e7")"#));
        assert!(body.contains("found.map(WD.ref)"));
    }

    #[test]
    fn a_bearer_scheme_is_stripped_exactly_once() {
        assert_eq!(presented_token("Bearer s3cret"), "s3cret");
        assert_eq!(presented_token("bearer s3cret"), "s3cret");
        assert_eq!(presented_token("BEARER  s3cret"), "s3cret");
        // A bare token still works.
        assert_eq!(presented_token("  s3cret  "), "s3cret");
        // Only one scheme comes off, so a token that starts with the word
        // survives instead of being eaten.
        assert_eq!(presented_token("Bearer Bearer s3cret"), "Bearer s3cret");
    }

    #[test]
    fn secret_comparison_matches_only_the_exact_token() {
        assert!(secret_eq("s3cret", "s3cret"));
        assert!(!secret_eq("s3cret", "s3crey"));
        assert!(!secret_eq("s3cret", "s3cre"));
        assert!(!secret_eq("s3cret", "s3crett"));
        assert!(!secret_eq("", "s3cret"));
        // A prefix of nul bytes must not pass the padded compare.
        assert!(!secret_eq("s3cret\u{0}", "s3cret"));
        assert!(secret_eq("", ""));
    }

    #[test]
    fn loopback_hosts_are_recognised() {
        assert!(is_loopback_host_name("127.0.0.1"));
        assert!(is_loopback_host_name("localhost"));
        assert!(is_loopback_host_name("::1"));
        assert!(is_loopback_host_name("[::1]"));
        assert!(!is_loopback_host_name("0.0.0.0"));
        assert!(!is_loopback_host_name("192.168.1.10"));
    }
    fn headers(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
            .collect();
        move |name: &str| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        }
    }

    #[test]
    fn browser_gate_refuses_foreign_origins_hosts_and_non_json_bodies() {
        let json = ("Content-Type", "application/json; charset=utf-8");
        let local = ("Host", "127.0.0.1:4444");

        // W3C clients: loopback Host, JSON body, no Origin.
        assert!(refuse_browser_request(headers(&[local, json]), true, true).is_none());
        // GET / DELETE with no body need no Content-Type.
        assert!(refuse_browser_request(headers(&[local]), false, true).is_none());
        // A loopback Origin is fine.
        assert!(refuse_browser_request(
            headers(&[local, json, ("Origin", "http://localhost:3000")]),
            true,
            true
        )
        .is_none());

        let (status, error) = refuse_browser_request(
            headers(&[local, json, ("Origin", "https://evil.example")]),
            true,
            true,
        )
        .unwrap();
        assert_eq!(status, 403);
        assert!(error.body()["value"]["error"].is_string());
        assert_eq!(
            refuse_browser_request(headers(&[local, ("Origin", "null")]), false, true)
                .unwrap()
                .0,
            403
        );

        // DNS rebinding: a foreign name in Host while bound to loopback.
        let rebound = ("Host", "evil.example:4444");
        assert_eq!(
            refuse_browser_request(headers(&[rebound, json]), true, true)
                .unwrap()
                .0,
            403
        );
        // Bound to a LAN address the Host is whatever name clients use.
        assert!(refuse_browser_request(headers(&[rebound, json]), true, false).is_none());

        // Bodies must be JSON: form and text/plain POSTs need no preflight.
        for content_type in ["text/plain", "application/x-www-form-urlencoded"] {
            let (status, error) = refuse_browser_request(
                headers(&[local, ("Content-Type", content_type)]),
                true,
                true,
            )
            .unwrap();
            assert_eq!(status, 415);
            assert_eq!(error.code, "invalid argument");
        }
        assert_eq!(
            refuse_browser_request(headers(&[local]), true, true)
                .unwrap()
                .0,
            415
        );
    }

    #[test]
    fn origin_and_host_helpers_match_the_mcp_gate() {
        for origin in [
            "http://localhost",
            "http://localhost:3000",
            "https://127.0.0.1:8443",
            "http://[::1]:3000",
            "HTTP://LOCALHOST:1",
        ] {
            assert!(is_loopback_origin(origin), "{origin}");
        }
        for origin in [
            "https://evil.example",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "null",
            "file://",
            "shell://localhost",
            "http://user@localhost",
            "",
        ] {
            assert!(!is_loopback_origin(origin), "{origin}");
        }
        for host in ["localhost", "localhost:3000", "127.0.0.1:3333", "[::1]:80"] {
            assert!(is_loopback_host_name(host_of_authority(host)), "{host}");
        }
        for host in ["evil.example", "evil.example:3000", "192.168.1.2:3000"] {
            assert!(!is_loopback_host_name(host_of_authority(host)), "{host}");
        }
        assert!(is_json_content_type("Application/JSON; charset=utf-8"));
        assert!(!is_json_content_type("text/plain"));
    }

    #[test]
    fn non_loopback_hosts_need_a_token() {
        let mut settings = WebDriverSettings {
            enabled: true,
            host: "0.0.0.0".into(),
            ..Default::default()
        };
        let error = check_exposure(&settings).unwrap_err();
        assert!(error.contains("without a token"), "{error}");
        assert!(error.contains(TOKEN_ENV), "{error}");
        settings.token = Some("s3cret".into());
        assert!(check_exposure(&settings).is_ok());
        for host in ["127.0.0.1", "localhost", "::1", "[::1]", "127.0.0.2"] {
            let settings = WebDriverSettings {
                host: host.into(),
                ..Default::default()
            };
            assert!(check_exposure(&settings).is_ok(), "{host}");
        }
    }

    #[test]
    fn token_comes_from_flag_then_env_then_config() {
        let config = WebDriverConfig {
            enabled: Some(true),
            host: None,
            port: None,
            token: Some("from-config".into()),
        };
        let none = WebDriverCliOverrides::default();
        let flag = cli(&["--webdriver-token", "from-flag"]);

        let settings = resolve_settings_with_env(Some(&config), &none, None);
        assert_eq!(settings.token.as_deref(), Some("from-config"));
        let settings = resolve_settings_with_env(Some(&config), &none, Some("from-env"));
        assert_eq!(settings.token.as_deref(), Some("from-env"));
        let settings = resolve_settings_with_env(Some(&config), &flag, Some("from-env"));
        assert_eq!(settings.token.as_deref(), Some("from-flag"));
        // An empty variable is ignored, and the variable alone does not turn
        // the endpoint on.
        let settings = resolve_settings_with_env(Some(&config), &none, Some(""));
        assert_eq!(settings.token.as_deref(), Some("from-config"));
        let settings = resolve_settings_with_env(None, &none, Some("from-env"));
        assert!(!settings.enabled);
        // An empty token is no token.
        let blank = cli(&["--webdriver-token="]);
        assert!(resolve_settings_with_env(None, &blank, None)
            .token
            .is_none());
    }

    /// Runs `f` on a thread and fails the test if it takes over 20 s.
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(20)).expect("timed out")
    }

    /// An endpoint (no app) that reads each request like the real one
    /// (gate, auth, capped body) and answers 200 to whatever passes.
    fn test_endpoint(token: Option<&str>) -> u16 {
        let settings = WebDriverSettings {
            enabled: true,
            port: 0,
            token: token.map(str::to_string),
            ..Default::default()
        };
        let listener = bind(&settings).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            serve(listener, move |stream| {
                let Ok(mut conn) = HttpConn::new(stream, Duration::from_secs(5)) else {
                    return;
                };
                match read_request(&settings, &mut conn) {
                    Ok(request) => respond(conn, 200, &json!({ "value": request.body })),
                    Err(None) => {}
                    Err(Some((status, error))) => respond(conn, status, &error.body()),
                }
            })
        });
        port
    }

    /// Sends `head` (and `body` from a writer thread), returns the response
    /// status line.
    fn exchange(port: u16, head: &str, body: Vec<u8>) -> String {
        use std::io::{Read as _, Write as _};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let send = thread::spawn(move || {
            let _ = writer.write_all(&body);
        });
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        drop(stream);
        let _ = send.join();
        String::from_utf8_lossy(&response).into_owned()
    }

    fn post(length: usize) -> String {
        format!(
            "POST /session HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
        )
    }

    #[test]
    fn requests_are_read_capped_and_answered() {
        within(|| {
            let port = test_endpoint(None);
            let ok = exchange(port, &post(9), br#"{"a":"b"}"#.to_vec());
            assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
            assert!(ok.contains("Connection: close"));
            assert!(ok.ends_with(r#"{"value":{"a":"b"}}"#), "{ok}");

            // GET without a body; no Content-Type needed.
            let get = exchange(
                port,
                "GET /status HTTP/1.1\r\nHost: localhost:4444\r\n\r\n",
                vec![],
            );
            assert!(get.starts_with("HTTP/1.1 200"), "{get}");

            // An absurd declared length: refused unread, no allocation.
            let huge = exchange(port, &post(usize::MAX / 4), vec![]);
            assert!(huge.starts_with("HTTP/1.1 413"), "{huge}");
            assert!(huge.contains("invalid argument"), "{huge}");

            // Just over the cap, with the bytes actually sent.
            let size = MAX_BODY_BYTES + 1;
            let over = exchange(port, &post(size), vec![b' '; size]);
            assert!(over.starts_with("HTTP/1.1 413"), "{over}");

            // Chunked uploads are refused.
            let chunked = exchange(
                port,
                "POST /session HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                b"2\r\n{}\r\n0\r\n\r\n".to_vec(),
            );
            assert!(chunked.starts_with("HTTP/1.1 411"), "{chunked}");

            // Gate before auth: a foreign Origin is 403 even with a body
            // nobody reads.
            let foreign = exchange(
                port,
                &format!(
                    "POST /session HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                    70 * 1024 * 1024
                ),
                vec![],
            );
            assert!(foreign.starts_with("HTTP/1.1 403"), "{foreign}");
        });
    }

    #[test]
    fn the_token_is_checked_before_the_body() {
        within(|| {
            let port = test_endpoint(Some("s3cret"));
            let anonymous = exchange(port, &post(2), b"{}".to_vec());
            assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
            let head = "POST /session HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer s3cret\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n";
            assert!(exchange(port, head, b"{}".to_vec()).starts_with("HTTP/1.1 200"));
        });
    }

    #[test]
    fn stalled_clients_hit_the_deadline() {
        within(|| {
            let port = test_endpoint(None);
            // Head promises a body that never comes: 408 at the 5 s test
            // deadline, not a thread held forever.
            let stalled = exchange(port, &post(100), vec![]);
            assert!(stalled.starts_with("HTTP/1.1 408"), "{stalled}");
        });
    }

    /// Open descriptors of this process (macOS and Linux list them here).
    fn open_fds() -> Option<usize> {
        let dir = if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        std::fs::read_dir(dir).ok().map(|entries| entries.count())
    }

    #[test]
    fn oversized_requests_do_not_leak_connections() {
        within(|| {
            let port = test_endpoint(None);
            let before = open_fds();
            for _ in 0..50 {
                // A 70 MB no-cors POST as a page would send it: refused, and
                // the connection closed.
                let refused = exchange(
                    port,
                    &format!(
                        "POST /session HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                        70 * 1024 * 1024
                    ),
                    vec![b'x'; 256 * 1024],
                );
                assert!(refused.starts_with("HTTP/1.1 415"), "{refused}");
            }
            // Still answering.
            let ok = exchange(port, &post(2), b"{}".to_vec());
            assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
            if let (Some(before), Some(_)) = (before, open_fds()) {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let now = open_fds().unwrap();
                    // Other tests run in parallel and open sockets too; a
                    // leak here would be 50+.
                    if now <= before + 20 {
                        break;
                    }
                    assert!(Instant::now() < deadline, "fds grew {before} -> {now}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        });
    }

    #[test]
    fn connections_over_the_cap_get_503() {
        within(|| {
            let port = test_endpoint(None);
            let held: Vec<std::net::TcpStream> = (0..MAX_IN_FLIGHT)
                .map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap())
                .collect();
            thread::sleep(Duration::from_millis(300));
            let busy = exchange(
                port,
                "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                vec![],
            );
            assert!(busy.starts_with("HTTP/1.1 503"), "{busy}");
            drop(held);
        });
    }

    #[test]
    fn response_headers_are_sanitised() {
        assert!(header_allowed("X-Custom", "ok"));
        assert!(!header_allowed("X-Bad", "a\r\nSet-Cookie: x"));
        assert!(!header_allowed("Bad Name", "v"));
        assert!(!header_allowed("Content-Length", "1"));
        assert!(!header_allowed("connection", "keep-alive"));
    }

    #[test]
    fn agent_windows_need_a_token() {
        let open = || {
            vec![
                "agent-chat".to_string(),
                "child-1".to_string(),
                "main".to_string(),
                "agent-1234".to_string(),
            ]
        };
        let anonymous = WebDriverSettings::default();
        assert!(!window_reachable(&anonymous, "agent-chat"));
        assert!(window_reachable(&anonymous, "main"));
        assert!(window_reachable(&anonymous, "child-1"));
        assert_eq!(reachable_handles(&anonymous, open()), ["main", "child-1"]);

        let operator = WebDriverSettings {
            token: Some("s3cret".into()),
            ..Default::default()
        };
        assert!(window_reachable(&operator, "agent-chat"));
        assert_eq!(
            reachable_handles(&operator, open()),
            ["main", "agent-1234", "agent-chat", "child-1"]
        );
    }
}
