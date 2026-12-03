//! MCP server for external agent access (Pattern 2).
//!
//! Serves app-ly features to external agents over the MCP Streamable HTTP
//! transport at `/mcp`, plus `/health` (open, status only) and `/info`
//! (server info). When a token is configured, `/mcp` and `/info` require
//! `Authorization: Bearer <token>` and reject anything else with HTTP 401.
//!
//! Transport behaviour (MCP 2025-06-18, Streamable HTTP):
//! - `POST /mcp` with a JSON-RPC request answers `200` with one JSON
//!   response (`Content-Type: application/json`); no SSE stream is ever
//!   opened, which the spec allows.
//! - A POST carrying only notifications or client responses (no `id`)
//!   answers `202 Accepted` with no body.
//! - A JSON array body is treated as a JSON-RPC batch (2025-03-26 clients).
//! - `GET` / `DELETE /mcp` answer `405`: there is no server-initiated stream
//!   and no session to end. No `Mcp-Session-Id` is issued.
//! - Unparseable JSON answers a JSON-RPC parse error with `id: null`;
//!   every other error echoes the request's id.
//!
//! Browser-borne requests (CSRF, DNS rebinding) are refused before auth:
//! - an `Origin` header that is not a loopback `http(s)` origin gets `403`;
//! - while bound to a loopback address, a `Host` header that does not name
//!   a loopback host gets `403` (a rebound DNS name still says its own name);
//! - a POST without `Content-Type: application/json` gets `415` (a form or
//!   `text/plain` body is what a cross-site page can send without a
//!   preflight).
//!
//! The server refuses to start on a non-loopback address without a token.

use super::mcp::{
    negotiate_protocol_version, McpError, McpInitializeRequest, McpResourceReadRequest,
    McpResourcesListResponse, McpResponse, McpService, McpToolCallRequest, McpToolsListResponse,
    MCP_REQUEST_INITIALIZE, MCP_REQUEST_PING, MCP_REQUEST_RESOURCES_LIST,
    MCP_REQUEST_RESOURCES_READ, MCP_REQUEST_RESOURCE_TEMPLATES_LIST, MCP_REQUEST_TOOLS_CALL,
    MCP_REQUEST_TOOLS_LIST,
};
use super::mcp_service::AppLyMcpService;
use super::security::SecurityValidator;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use warp::http::{HeaderMap, StatusCode};
use warp::{Filter, Reply};

/// Largest request body `/mcp` accepts.
const MAX_BODY_BYTES: u64 = 16 * 1024 * 1024;
/// Most JSON-RPC messages one batch may carry.
const MAX_BATCH_LEN: usize = 32;
/// Environment variable carrying the MCP token, so it need not appear on
/// the command line (`ps`).
pub const TOKEN_ENV: &str = "APP_LY_MCP_TOKEN";

/// The effective MCP token: `--mcp-token` (headless only) wins, then the
/// `APP_LY_MCP_TOKEN` environment variable, then `[mcp] token`. Empty
/// values count as absent.
pub fn resolve_token(cli: Option<&str>, config: Option<&str>) -> Option<String> {
    let env = std::env::var(TOKEN_ENV).ok();
    pick_token(cli, env.as_deref(), config)
}

fn pick_token(cli: Option<&str>, env: Option<&str>, config: Option<&str>) -> Option<String> {
    [cli, env, config]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|token| !token.is_empty())
        .map(str::to_string)
}

/// A refusal decided from the headers alone, before the body is read.
#[derive(Debug)]
struct EarlyRefusal {
    status: StatusCode,
    body: Value,
}

impl warp::reject::Reject for EarlyRefusal {}

impl EarlyRefusal {
    fn new(status: StatusCode, error: McpError) -> Self {
        let body =
            serde_json::to_value(McpResponse::unaddressed_error(error)).unwrap_or(Value::Null);
        Self { status, body }
    }

    fn reply(&self) -> warp::reply::Response {
        json_reply(self.status, &self.body)
    }
}

/// MCP server for external agent access.
pub struct McpServer {
    service: Arc<AppLyMcpService>,
    security: SecurityValidator,
    addr: Option<SocketAddr>,
    server_info: super::mcp::McpServerInfo,
}

impl McpServer {
    pub fn new(service: Arc<AppLyMcpService>, security: SecurityValidator) -> Self {
        let server_info = McpService::server_info(&*service);
        Self {
            service,
            security,
            addr: None,
            server_info,
        }
    }

    /// Set the listen address.
    pub fn with_addr(mut self, addr: SocketAddr) -> Self {
        self.addr = Some(addr);
        self
    }

    /// Start serving. The port is bound before the task is spawned, so a
    /// busy port surfaces as an error instead of dying silently inside the
    /// task. The server runs until the process does — there is no graceful
    /// shutdown, matching the embedded HTTP/WebSocket servers.
    ///
    /// A non-loopback address without a token is refused: the endpoint
    /// would hand files, commands and databases to the whole network.
    pub fn start(&mut self) -> Result<SocketAddr, String> {
        let addr = self.addr.ok_or("server address not set")?;
        check_exposure(&addr, self.security.has_token())?;
        check_page_tools_need_token(&self.security)?;
        let routes = self.create_routes();
        let (bound, server) = warp::serve(routes)
            .try_bind_ephemeral(addr)
            .map_err(|e| format!("bind {addr}: {e}"))?;
        tokio::spawn(server);
        Ok(bound)
    }

    /// Create the warp routes for the MCP server.
    fn create_routes(
        &self,
    ) -> impl Filter<Extract = (warp::reply::Response,), Error = warp::Rejection> + Clone {
        let service = self.service.clone();
        let security = self.security.clone();
        let server_info = self.server_info.clone();
        // No address yet (tests) counts as the loopback default.
        let loopback_bound = self.addr.is_none_or(|addr| addr.ip().is_loopback());

        // JSON-RPC endpoint for MCP. The body is read raw so a parse error
        // can be answered as JSON-RPC instead of a warp rejection.
        // Browser checks and auth run on the headers alone, before warp
        // reads (up to MAX_BODY_BYTES of) the body.
        let gate_security = security.clone();
        let post = warp::path("mcp")
            .and(warp::path::end())
            .and(warp::post())
            .and(warp::header::headers_cloned())
            .and_then(move |headers: HeaderMap| {
                let security = gate_security.clone();
                async move {
                    match gate_headers(&headers, loopback_bound, &security) {
                        Ok(()) => Ok(()),
                        Err(refusal) => Err(warp::reject::custom(refusal)),
                    }
                }
            })
            .untuple_one()
            .and(warp::body::content_length_limit(MAX_BODY_BYTES))
            .and(warp::body::bytes())
            .and_then(move |body: warp::hyper::body::Bytes| {
                let service = service.clone();
                let security = security.clone();
                async move { Ok::<_, warp::Rejection>(handle_post(service, security, &body).await) }
            })
            .recover(|rejection: warp::Rejection| async move {
                match rejection.find::<EarlyRefusal>() {
                    Some(refusal) => Ok(refusal.reply()),
                    None => Err(rejection),
                }
            })
            .unify();

        // No server-initiated SSE stream and no sessions: GET and DELETE are
        // refused the way the transport spec prescribes.
        let not_allowed = warp::path("mcp")
            .and(warp::path::end())
            .and(warp::get().or(warp::delete()).unify())
            .map(|| {
                warp::reply::with_header(
                    warp::reply::with_status(
                        "method not allowed: this server answers POST only",
                        StatusCode::METHOD_NOT_ALLOWED,
                    ),
                    "Allow",
                    "POST",
                )
                .into_response()
            });

        let health = warp::path!("health").and(warp::get()).map(|| {
            warp::reply::json(&json!({
                "status": "ok",
                "service": "app-ly-mcp",
                "protocol": "mcp"
            }))
            .into_response()
        });

        // Same auth as `/mcp`: with a token configured, no token, no info.
        let info_security = self.security.clone();
        let info = warp::path!("info")
            .and(warp::get())
            .and(warp::header::headers_cloned())
            .map(move |headers: HeaderMap| {
                if let Some(refusal) = refuse_browser_origin(&headers, loopback_bound) {
                    return refusal.reply();
                }
                let authorization = headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string);
                match info_security.validate_auth(bearer_of(&authorization)) {
                    Ok(()) => warp::reply::json(&server_info).into_response(),
                    Err(message) => json_reply(
                        StatusCode::UNAUTHORIZED,
                        &McpResponse::unaddressed_error(McpError::unauthorized(message)),
                    ),
                }
            });

        post.or(not_allowed)
            .unify()
            .or(health)
            .unify()
            .or(info)
            .unify()
    }
}

/// Resolve a `[mcp] host` + port to a bind address: an IP literal (v4 or
/// v6), `localhost`, or a name resolved through the system resolver.
pub fn resolve_bind_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}: {e}"))?
        .next()
        .ok_or_else(|| format!("resolve {host}: no address"))
}

/// Refuse to serve page tools (`allowElementInteraction`) without a token:
/// `eval_window` on `main` runs with the full `window.shell` (agent API
/// included), so any local process could otherwise drive the app.
pub fn check_page_tools_need_token(security: &SecurityValidator) -> Result<(), String> {
    if security.allows_element_interaction() && !security.has_token() {
        return Err(format!(
            "refusing to start: [mcp.security] allowElementInteraction = true requires a token; set [mcp] token, {TOKEN_ENV} or --mcp-token"
        ));
    }
    Ok(())
}

/// Refuse to expose the endpoint beyond loopback without a token.
pub fn check_exposure(addr: &SocketAddr, has_token: bool) -> Result<(), String> {
    if addr.ip().is_loopback() || has_token {
        Ok(())
    } else {
        Err(format!(
            "refusing to listen on non-loopback address {addr} without a token; set [mcp] token (or --mcp-token) or bind 127.0.0.1"
        ))
    }
}

/// Whether a host name (no port) names this machine's loopback.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The host part of a `Host` header value (`name`, `name:port`, `[v6]:port`).
fn host_of_authority(authority: &str) -> &str {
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
fn is_loopback_origin(origin: &str) -> bool {
    let origin = origin.trim();
    let rest = match origin.split_once("://") {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            rest
        }
        _ => return false,
    };
    // An origin has no path; tolerate a trailing slash.
    let authority = rest.trim_end_matches('/');
    if authority.is_empty() || authority.contains(['/', '@', '?', '#']) {
        return false;
    }
    is_loopback_host(host_of_authority(authority))
}

/// Whether a `Content-Type` is `application/json` (parameters allowed).
fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

/// The CSRF / DNS-rebinding gate in front of `POST /mcp`: `Some(reply)`
/// refuses the request. MCP clients (claude, opencode, codex) send
/// `Content-Type: application/json` and no browser `Origin`.
fn refuse_browser_request(headers: &HeaderMap, loopback_bound: bool) -> Option<EarlyRefusal> {
    if let Some(refusal) = refuse_browser_origin(headers, loopback_bound) {
        return Some(refusal);
    }
    let is_json = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_json_content_type);
    if !is_json {
        return Some(EarlyRefusal::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            McpError::invalid_request("Content-Type must be application/json"),
        ));
    }
    None
}

/// The `Origin` / `Host` half of the browser gate, shared by `POST /mcp`
/// and `GET /info` (a GET carries no body, so no Content-Type check).
fn refuse_browser_origin(headers: &HeaderMap, loopback_bound: bool) -> Option<EarlyRefusal> {
    let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap_or(""));
    let refuse = |status: StatusCode, message: String| {
        Some(EarlyRefusal::new(
            status,
            McpError::invalid_request(message),
        ))
    };
    if let Some(origin) = header("origin") {
        if !is_loopback_origin(origin) {
            return refuse(
                StatusCode::FORBIDDEN,
                format!("origin not allowed: {origin}"),
            );
        }
    }
    if loopback_bound {
        if let Some(host) = header("host") {
            if !is_loopback_host(host_of_authority(host)) {
                return refuse(StatusCode::FORBIDDEN, format!("host not allowed: {host}"));
            }
        }
    }
    None
}

/// A JSON reply with a status.
fn json_reply(status: StatusCode, body: &impl serde::Serialize) -> warp::reply::Response {
    warp::reply::with_status(warp::reply::json(body), status).into_response()
}

/// `202 Accepted`, no body: the answer to notifications and client responses.
fn accepted() -> warp::reply::Response {
    warp::reply::with_status(warp::reply(), StatusCode::ACCEPTED).into_response()
}

/// The id of a JSON-RPC message, for echoing on an error: `null` when absent.
fn id_of(message: &Value) -> Value {
    message.get("id").cloned().unwrap_or(Value::Null)
}

/// The header-only checks of a POST to `/mcp`: browser-borne requests
/// (Origin/Host/Content-Type), then auth. Any request while a token is
/// configured must carry it: 401, not a JSON-RPC-level error, so HTTP
/// clients and proxies see the refusal for what it is. The body is not read
/// yet, so the error carries a null id.
fn gate_headers(
    headers: &HeaderMap,
    loopback_bound: bool,
    security: &SecurityValidator,
) -> Result<(), EarlyRefusal> {
    if let Some(refusal) = refuse_browser_request(headers, loopback_bound) {
        return Err(refusal);
    }
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    if let Err(message) = security.validate_auth(bearer_of(&authorization)) {
        return Err(EarlyRefusal::new(
            StatusCode::UNAUTHORIZED,
            McpError::unauthorized(message),
        ));
    }
    Ok(())
}

/// One authenticated POST to `/mcp`: parse, then single message or batch.
async fn handle_post(
    service: Arc<AppLyMcpService>,
    security: SecurityValidator,
    body: &[u8],
) -> warp::reply::Response {
    let parsed: Result<Value, _> = serde_json::from_slice(body);

    let message = match parsed {
        Ok(message) => message,
        Err(e) => {
            return json_reply(
                StatusCode::BAD_REQUEST,
                &McpResponse::unaddressed_error(McpError::parse_error(format!("parse error: {e}"))),
            )
        }
    };

    match message {
        Value::Array(batch) => {
            if batch.is_empty() {
                return json_reply(
                    StatusCode::BAD_REQUEST,
                    &McpResponse::unaddressed_error(McpError::invalid_request("empty batch")),
                );
            }
            if batch.len() > MAX_BATCH_LEN {
                return json_reply(
                    StatusCode::BAD_REQUEST,
                    &McpResponse::unaddressed_error(McpError::invalid_request(format!(
                        "batch too large: at most {MAX_BATCH_LEN} messages"
                    ))),
                );
            }
            let mut responses = Vec::new();
            for message in batch {
                if let Some(response) = handle_message(&service, &security, message).await {
                    responses.push(response);
                }
            }
            if responses.is_empty() {
                accepted()
            } else {
                json_reply(StatusCode::OK, &responses)
            }
        }
        message => match handle_message(&service, &security, message).await {
            Some(response) => json_reply(StatusCode::OK, &response),
            None => accepted(),
        },
    }
}

/// Dispatch one JSON-RPC message. `None` means nothing to answer: a
/// notification, or a client's response to a server request.
pub(crate) async fn handle_message(
    service: &AppLyMcpService,
    security: &SecurityValidator,
    message: Value,
) -> Option<McpResponse> {
    let Value::Object(object) = &message else {
        return Some(McpResponse::unaddressed_error(McpError::invalid_request(
            "a JSON-RPC message must be an object",
        )));
    };
    let has_id = object.contains_key("id");
    let id = id_of(&message);

    let Some(method) = object.get("method").and_then(Value::as_str) else {
        // A client's response to a server request (we send none) carries
        // `result`/`error` and no method: accept it silently.
        if object.contains_key("result") || object.contains_key("error") {
            return None;
        }
        return Some(McpResponse::error(
            id,
            McpError::invalid_request("missing method"),
        ));
    };

    // Notifications (`notifications/initialized`, `notifications/cancelled`,
    // ...) have no id and get no answer.
    if !has_id {
        return None;
    }

    let params = object.get("params").cloned();
    Some(match dispatch(service, security, method, params).await {
        Ok(result) => McpResponse::success(id, result),
        Err(error) => McpResponse::error(id, error),
    })
}

fn parse_params<T: serde::de::DeserializeOwned>(
    method: &str,
    params: Option<Value>,
) -> Result<T, McpError> {
    let params =
        params.ok_or_else(|| McpError::invalid_params(format!("missing params for {method}")))?;
    serde_json::from_value(params)
        .map_err(|e| McpError::invalid_params(format!("invalid {method} params: {e}")))
}

fn to_value(value: impl serde::Serialize) -> Result<Value, McpError> {
    serde_json::to_value(value).map_err(|e| McpError::internal_error(format!("encode result: {e}")))
}

/// One request: method → result value, or a JSON-RPC error.
async fn dispatch(
    service: &AppLyMcpService,
    security: &SecurityValidator,
    method: &str,
    params: Option<Value>,
) -> Result<Value, McpError> {
    match method {
        MCP_REQUEST_INITIALIZE => {
            // Every field is optional: a client without params still gets
            // an answer in the newest supported version.
            let request: McpInitializeRequest = match params {
                Some(params) => serde_json::from_value(params).map_err(|e| {
                    McpError::invalid_params(format!("invalid initialize params: {e}"))
                })?,
                None => McpInitializeRequest::default(),
            };
            let mut response = McpService::initialize(service, request.clone()).await?;
            response.protocol_version =
                negotiate_protocol_version(request.protocol_version.as_deref()).to_string();
            to_value(response)
        }
        MCP_REQUEST_PING => Ok(json!({})),
        MCP_REQUEST_TOOLS_LIST => to_value(McpToolsListResponse {
            tools: McpService::tools(service),
        }),
        MCP_REQUEST_TOOLS_CALL => {
            let call: McpToolCallRequest = parse_params(method, params)?;
            McpService::call_tool(service, &call.name, call.arguments.unwrap_or_default())
                .await
                .and_then(to_value)
        }
        MCP_REQUEST_RESOURCES_LIST => to_value(McpResourcesListResponse {
            resources: McpService::resources(service),
        }),
        MCP_REQUEST_RESOURCE_TEMPLATES_LIST => Ok(json!({ "resourceTemplates": [] })),
        MCP_REQUEST_RESOURCES_READ => {
            let read: McpResourceReadRequest = parse_params(method, params)?;
            if !service.is_app_resource(&read.uri) {
                security
                    .validate_resource_access(&read.uri)
                    .map_err(McpError::invalid_params)?;
            }
            McpService::read_resource(service, &read.uri)
                .await
                .and_then(to_value)
        }
        method => Err(McpError::method_not_found(format!(
            "unknown method: {method}"
        ))),
    }
}

/// The bearer token a request carried. The scheme is case-insensitive.
fn bearer_of(header: &Option<String>) -> Option<&str> {
    let (scheme, token) = header.as_deref()?.trim_start().split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::mcp_service::AppLyMcpService;
    use crate::config::McpSecurityConfig;
    use std::path::PathBuf;

    fn service() -> Arc<AppLyMcpService> {
        Arc::new(AppLyMcpService::new(
            super::super::security::default_security_validator(PathBuf::from("/tmp")),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        ))
    }

    fn server(security: SecurityValidator) -> McpServer {
        McpServer::new(service(), security)
    }

    fn secured(token: Option<&str>, require_auth: bool) -> McpServer {
        let config = McpSecurityConfig {
            require_auth: Some(require_auth),
            ..Default::default()
        };
        server(SecurityValidator::from_mcp_config(
            &Some(config),
            Vec::new(),
            PathBuf::from("/tmp"),
            token.map(str::to_string),
        ))
    }

    async fn post(
        routes: &(impl Filter<Extract = (warp::reply::Response,), Error = warp::Rejection>
              + Clone
              + 'static),
        body: Value,
    ) -> (u16, Value) {
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Authorization", "Bearer s3cret")
            .header("Accept", "application/json, text/event-stream")
            .json(&body)
            .reply(routes)
            .await;
        let status = response.status().as_u16();
        let body = if response.body().is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(response.body()).unwrap()
        };
        (status, body)
    }

    #[test]
    fn server_needs_an_address_to_start() {
        let security = super::super::security::default_security_validator(PathBuf::from("/tmp"));
        assert!(server(security).addr.is_none());
    }

    #[test]
    fn bearer_extraction_strips_the_scheme() {
        assert_eq!(
            bearer_of(&Some("Bearer secret".to_string())),
            Some("secret")
        );
        assert_eq!(bearer_of(&Some("Basic abc".to_string())), None);
        assert_eq!(bearer_of(&None), None);
        // The scheme is case-insensitive.
        assert_eq!(bearer_of(&Some("bearer abc".to_string())), Some("abc"));
        assert_eq!(bearer_of(&Some("BEARER  abc".to_string())), Some("abc"));
        assert_eq!(bearer_of(&Some("Bearer ".to_string())), None);
    }

    #[test]
    fn origins_and_hosts_must_be_loopback() {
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
            assert!(is_loopback_host(host_of_authority(host)), "{host}");
        }
        for host in ["evil.example", "evil.example:3000", "192.168.1.2:3000"] {
            assert!(!is_loopback_host(host_of_authority(host)), "{host}");
        }
        assert!(is_json_content_type("application/json"));
        assert!(is_json_content_type("Application/JSON; charset=utf-8"));
        assert!(!is_json_content_type("text/plain"));
        assert!(!is_json_content_type("application/x-www-form-urlencoded"));
    }

    #[test]
    fn non_loopback_binds_need_a_token() {
        let lan: SocketAddr = "0.0.0.0:3000".parse().unwrap();
        let loopback: SocketAddr = "127.0.0.1:3000".parse().unwrap();
        assert!(check_exposure(&lan, false).is_err());
        assert!(check_exposure(&lan, true).is_ok());
        assert!(check_exposure(&loopback, false).is_ok());
        assert!(check_exposure(&"[::1]:3000".parse().unwrap(), false).is_ok());

        let security = super::super::security::default_security_validator(PathBuf::from("/tmp"));
        let error = server(security).with_addr(lan).start().unwrap_err();
        assert!(error.contains("without a token"), "{error}");

        assert_eq!(resolve_bind_addr("localhost", 3000).unwrap(), loopback);
        assert_eq!(resolve_bind_addr("::1", 1).unwrap().to_string(), "[::1]:1");
        assert_eq!(resolve_bind_addr("0.0.0.0", 3000).unwrap(), lan);
    }

    #[tokio::test]
    async fn browser_requests_are_refused() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });

        // A cross-site Origin: 403, before auth.
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Origin", "https://evil.example")
            .header("Authorization", "Bearer s3cret")
            .json(&ping)
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 403);

        // A rebound DNS name in Host: 403.
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Host", "rebind.evil.example:3000")
            .header("Authorization", "Bearer s3cret")
            .json(&ping)
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 403);

        // A simple-request body (no preflight): 415.
        for content_type in [
            None,
            Some("text/plain"),
            Some("application/x-www-form-urlencoded"),
        ] {
            let mut request = warp::test::request()
                .method("POST")
                .path("/mcp")
                .header("Authorization", "Bearer s3cret")
                .body(ping.to_string());
            if let Some(content_type) = content_type {
                request = request.header("Content-Type", content_type);
            }
            let response = request.reply(&routes).await;
            assert_eq!(response.status(), 415, "{content_type:?}");
        }

        // A loopback page with the right headers is admitted.
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Origin", "http://localhost:5173")
            .header("Host", "127.0.0.1:3000")
            .header("Authorization", "bearer s3cret")
            .json(&ping)
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    async fn a_non_loopback_bind_does_not_check_host() {
        let security = SecurityValidator::from_mcp_config(
            &None,
            Vec::new(),
            PathBuf::from("/tmp"),
            Some("s3cret".to_string()),
        );
        let routes = server(security)
            .with_addr("0.0.0.0:3000".parse().unwrap())
            .create_routes();
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Host", "my-machine.lan:3000")
            .header("Authorization", "Bearer s3cret")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    async fn mcp_without_a_token_is_rejected() {
        let routes = secured(Some("s3cret"), false).create_routes();

        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .reply(&routes)
            .await;

        assert_eq!(response.status(), 401);
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(body["error"]["code"], -32001);
        // Auth runs before the body is read, so the id is not echoed.
        assert!(body["id"].is_null());
        assert!(body.get("result").is_none());
    }

    #[tokio::test]
    async fn auth_is_checked_before_the_body_is_parsed() {
        let routes = secured(Some("s3cret"), false).create_routes();
        // Garbage that would be a 400 parse error once authenticated.
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer wrong")
            .body("{not json")
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 401);

        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer s3cret")
            .body("{not json")
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 400);
    }

    #[tokio::test]
    async fn batches_are_capped() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let batch = |n: usize| {
            Value::Array(
                (0..n)
                    .map(|id| json!({ "jsonrpc": "2.0", "id": id, "method": "ping" }))
                    .collect(),
            )
        };
        let (status, body) = post(&routes, batch(MAX_BATCH_LEN)).await;
        assert_eq!(status, 200);
        assert_eq!(body.as_array().unwrap().len(), MAX_BATCH_LEN);

        let (status, body) = post(&routes, batch(MAX_BATCH_LEN + 1)).await;
        assert_eq!(status, 400);
        assert!(body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("batch too large"));
    }

    #[test]
    fn page_tools_refuse_to_start_without_a_token() {
        let gated = |token: Option<&str>| {
            SecurityValidator::from_mcp_config(
                &Some(McpSecurityConfig {
                    allow_element_interaction: Some(true),
                    ..Default::default()
                }),
                Vec::new(),
                PathBuf::from("/tmp"),
                token.map(str::to_string),
            )
        };
        let error = check_page_tools_need_token(&gated(None)).unwrap_err();
        assert!(error.contains("allowElementInteraction"), "{error}");
        assert!(check_page_tools_need_token(&gated(Some("t"))).is_ok());
        // Without the gate no token is needed.
        let plain =
            SecurityValidator::from_mcp_config(&None, Vec::new(), PathBuf::from("/tmp"), None);
        assert!(check_page_tools_need_token(&plain).is_ok());

        // `start` applies it (before binding anything).
        let mut server = server(gated(None)).with_addr(SocketAddr::from(([127, 0, 0, 1], 0)));
        assert!(server.start().unwrap_err().contains("requires a token"));
    }

    #[test]
    fn token_precedence_is_cli_then_env_then_config() {
        assert_eq!(
            pick_token(Some("cli"), Some("env"), Some("cfg")).as_deref(),
            Some("cli")
        );
        assert_eq!(
            pick_token(None, Some("env"), Some("cfg")).as_deref(),
            Some("env")
        );
        assert_eq!(pick_token(None, None, Some("cfg")).as_deref(), Some("cfg"));
        // Empty values count as absent.
        assert_eq!(
            pick_token(Some(""), Some("  "), Some("cfg")).as_deref(),
            Some("cfg")
        );
        assert_eq!(pick_token(None, None, None), None);
    }

    #[tokio::test]
    async fn mcp_with_the_token_answers() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let (status, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": "abc", "method": "tools/list" }),
        )
        .await;
        assert_eq!(status, 200);
        // String ids round-trip.
        assert_eq!(body["id"], "abc");
        assert!(body["result"]["tools"].is_array());
        assert!(body.get("error").is_none());
    }

    #[tokio::test]
    async fn tokenless_config_admits_everything() {
        let routes = secured(None, false).create_routes();

        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .json(&json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }))
            .reply(&routes)
            .await;

        assert_eq!(response.status(), 200);
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(body["id"], 7);
        // ping answers an empty object, never a null result.
        assert_eq!(body["result"], json!({}));
    }

    #[tokio::test]
    async fn health_stays_open_and_info_needs_the_token() {
        let routes = secured(Some("s3cret"), false).create_routes();

        let health = warp::test::request().path("/health").reply(&routes).await;
        assert_eq!(health.status(), 200);
        let body: Value = serde_json::from_slice(health.body()).unwrap();
        assert_eq!(
            body,
            json!({ "status": "ok", "service": "app-ly-mcp", "protocol": "mcp" })
        );

        let info = warp::test::request().path("/info").reply(&routes).await;
        assert_eq!(info.status(), 401);
        let body: Value = serde_json::from_slice(info.body()).unwrap();
        assert!(body.get("name").is_none());
        assert_eq!(body["error"]["code"], -32001);

        let info = warp::test::request()
            .path("/info")
            .header("Authorization", "Bearer wrong")
            .reply(&routes)
            .await;
        assert_eq!(info.status(), 401);

        let info = warp::test::request()
            .path("/info")
            .header("Authorization", "Bearer s3cret")
            .reply(&routes)
            .await;
        assert_eq!(info.status(), 200);
        let body: Value = serde_json::from_slice(info.body()).unwrap();
        assert_eq!(body["name"], "app-ly");

        // Browser-borne requests are refused before auth, like /mcp.
        let info = warp::test::request()
            .path("/info")
            .header("Origin", "https://evil.example")
            .header("Authorization", "Bearer s3cret")
            .reply(&routes)
            .await;
        assert_eq!(info.status(), 403);
        let info = warp::test::request()
            .path("/info")
            .header("Host", "rebind.evil.example:3000")
            .header("Authorization", "Bearer s3cret")
            .reply(&routes)
            .await;
        assert_eq!(info.status(), 403);

        // Without a token, /info answers like /mcp does: openly.
        let routes = secured(None, false).create_routes();
        let info = warp::test::request().path("/info").reply(&routes).await;
        assert_eq!(info.status(), 200);
    }

    /// The exact sequence Claude Code / opencode / rmcp (codex) clients send.
    #[tokio::test]
    async fn real_client_handshake_replays() {
        let routes = secured(Some("s3cret"), false).create_routes();

        // 1. initialize, with standard client params and no serverInfo.
        let (status, body) = post(
            &routes,
            json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "roots": {}, "elicitation": {} },
                    "clientInfo": { "name": "claude-code", "version": "2.1.0" }
                }
            }),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 0);
        assert!(body.get("error").is_none());
        let result = &body["result"];
        assert_eq!(result["protocolVersion"], "2025-06-18");
        assert_eq!(result["serverInfo"]["name"], "app-ly");
        assert!(result["serverInfo"]["version"].is_string());
        assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
        assert!(result["capabilities"]["resources"].is_object());

        // 2. notifications/initialized: 202, empty body.
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Authorization", "Bearer s3cret")
            .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 202);
        assert!(response.body().is_empty());

        // 3. tools/list: every tool has an object input schema.
        let (status, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        )
        .await;
        assert_eq!(status, 200);
        let tools = body["result"]["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(tool["inputSchema"]["properties"].is_object(), "{tool}");
            assert!(tool.get("description").is_none_or(Value::is_string));
        }

        // 4. tools/call: a tool with no args answers text content.
        let (status, body) = post(
            &routes,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "get_config", "arguments": {} }
            }),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["id"], 2);
        assert_eq!(body["result"]["content"][0]["type"], "text");
        assert!(body["result"]["content"][0]["text"].is_string());
        assert!(body["result"]["structuredContent"].is_object());

        // 5. an unknown tool is a JSON-RPC error that echoes the id.
        let (status, body) = post(
            &routes,
            json!({
                "jsonrpc": "2.0", "id": "x-9", "method": "tools/call",
                "params": { "name": "no_such_tool", "arguments": {} }
            }),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["id"], "x-9");
        assert_eq!(body["error"]["code"], -32602);
        assert!(body.get("result").is_none());

        // 6. a refused call is an in-band tool error, id echoed.
        let (_, body) = post(
            &routes,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "execute_command", "arguments": { "name": "uname" } }
            }),
        )
        .await;
        assert_eq!(body["id"], 3);
        assert_eq!(body["result"]["isError"], true);
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("not in agent allowlist"), "{text}");

        // 7. unknown methods echo the id.
        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 4, "method": "nope/nope" }),
        )
        .await;
        assert_eq!(body["id"], 4);
        assert_eq!(body["error"]["code"], -32601);
    }

    /// Replays the sequence of an rmcp streamable-HTTP client (codex-cli):
    /// initialize, initialized, optional SSE GET, calls, DELETE on shutdown.
    /// The rmcp source was not available offline; this follows the spec
    /// (2025-06-18): a server without an SSE stream or sessions answers 405
    /// to GET and DELETE, and clients must tolerate that.
    #[tokio::test]
    async fn rmcp_client_handshake_replays() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let request = |method: &str, version: Option<&str>| {
            let mut builder = warp::test::request()
                .method(method)
                .path("/mcp")
                .header("Authorization", "Bearer s3cret")
                .header("User-Agent", "rmcp/0.8 codex-cli")
                .header("Accept", "application/json, text/event-stream");
            if let Some(version) = version {
                builder = builder.header("MCP-Protocol-Version", version);
            }
            builder
        };

        // 1. initialize: JSON reply, no Mcp-Session-Id (stateless server).
        let response = request("POST", None)
            .json(&json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "codex-mcp-client", "version": "0.170.0" }
                }
            }))
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 200);
        assert!(response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json"));
        assert!(response.headers().get("mcp-session-id").is_none());
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(body["id"], 0);
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(body["result"]["serverInfo"]["name"], "app-ly");

        // 2. notifications/initialized: 202, empty body.
        let response = request("POST", Some("2025-06-18"))
            .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 202);
        assert!(response.body().is_empty());

        // 3. SSE GET: 405 with Allow, a clean refusal.
        let response = request("GET", Some("2025-06-18"))
            .header("Accept", "text/event-stream")
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 405);
        assert_eq!(response.headers()["allow"], "POST");

        // 4. tools/list and tools/call over JSON replies.
        let response = request("POST", Some("2025-06-18"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 200);
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert!(!body["result"]["tools"].as_array().unwrap().is_empty());

        let response = request("POST", Some("2025-06-18"))
            .json(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "get_config", "arguments": {} }
            }))
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 200);
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(body["id"], 2);
        assert_eq!(body["result"]["content"][0]["type"], "text");

        // 5. DELETE on shutdown: 405 is the spec-sanctioned answer.
        let response = request("DELETE", Some("2025-06-18")).reply(&routes).await;
        assert_eq!(response.status(), 405);
    }

    #[tokio::test]
    async fn older_protocol_versions_are_echoed() {
        let routes = secured(Some("s3cret"), false).create_routes();
        for version in ["2025-03-26", "2024-11-05"] {
            let (_, body) = post(
                &routes,
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": { "protocolVersion": version, "capabilities": {},
                                "clientInfo": { "name": "rmcp", "version": "0.1" } }
                }),
            )
            .await;
            assert_eq!(body["result"]["protocolVersion"], version);
        }
        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": { "protocolVersion": "2099-01-01" } }),
        )
        .await;
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
    }

    #[tokio::test]
    async fn parse_errors_answer_with_a_null_id() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let response = warp::test::request()
            .method("POST")
            .path("/mcp")
            .header("Authorization", "Bearer s3cret")
            .header("Content-Type", "application/json")
            .body("{not json")
            .reply(&routes)
            .await;
        assert_eq!(response.status(), 400);
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(body["error"]["code"], -32700);
        assert!(body.get("id").is_some());
        assert_eq!(body["id"], Value::Null);
    }

    #[tokio::test]
    async fn invalid_params_echo_the_id() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/call" }),
        )
        .await;
        assert_eq!(body["id"], 11);
        assert_eq!(body["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn batches_answer_requests_and_skip_notifications() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let (status, body) = post(
            &routes,
            json!([
                { "jsonrpc": "2.0", "method": "notifications/initialized" },
                { "jsonrpc": "2.0", "id": 1, "method": "ping" },
                { "jsonrpc": "2.0", "id": 2, "method": "tools/list" }
            ]),
        )
        .await;
        assert_eq!(status, 200);
        let responses = body.as_array().unwrap();
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(responses[1]["id"], 2);

        let (status, _) = post(
            &routes,
            json!([{ "jsonrpc": "2.0", "method": "notifications/initialized" }]),
        )
        .await;
        assert_eq!(status, 202);
    }

    #[tokio::test]
    async fn get_and_delete_are_not_allowed() {
        let routes = secured(Some("s3cret"), false).create_routes();
        for method in ["GET", "DELETE"] {
            let response = warp::test::request()
                .method(method)
                .path("/mcp")
                .header("Authorization", "Bearer s3cret")
                .header("Accept", "text/event-stream")
                .reply(&routes)
                .await;
            assert_eq!(response.status(), 405, "{method}");
            assert_eq!(response.headers()["allow"], "POST");
        }
    }

    #[tokio::test]
    async fn resources_list_and_read() {
        let routes = secured(Some("s3cret"), false).create_routes();
        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "resources/list" }),
        )
        .await;
        let resources = body["result"]["resources"].as_array().unwrap();
        assert!(resources.iter().all(|r| r["name"].is_string()));

        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/read",
                    "params": { "uri": "app://config" } }),
        )
        .await;
        assert_eq!(body["result"]["contents"][0]["uri"], "app://config");
        assert!(body["result"]["contents"][0]["text"].is_string());

        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/read",
                    "params": { "uri": "file:///etc/passwd" } }),
        )
        .await;
        assert_eq!(body["id"], 3);
        assert!(body["error"].is_object());
    }

    #[tokio::test]
    async fn headless_server_hides_and_refuses_gated_tools() {
        let security = SecurityValidator::from_mcp_config(
            &None,
            Vec::new(),
            PathBuf::from("/tmp"),
            Some("s3cret".to_string()),
        );
        let service = Arc::new(AppLyMcpService::new(
            security.clone(),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        ));
        let routes = McpServer::new(service, security).create_routes();
        let (_, body) = post(
            &routes,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .await;
        let names: Vec<&str> = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for tool in ["http_fetch", "read_clipboard", "write_clipboard"] {
            assert!(!names.contains(&tool), "{tool}");
            let (_, body) = post(
                &routes,
                json!({
                    "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": { "name": tool, "arguments": { "url": "http://169.254.169.254/", "text": "x" } }
                }),
            )
            .await;
            assert_eq!(body["result"]["isError"], true, "{tool}");
        }
        assert!(names.contains(&"db_query"));
    }
}
