mod agent;
mod ai;
mod auth;
mod cli;
mod commands;
mod config;
mod db;
mod keyring;
mod menu;
mod paths;
mod process;
mod server;
mod transfer;
mod webdriver;

use agent::commands::{
    shell_agent_answer_permission, shell_agent_cancel, shell_agent_chat_open, shell_agent_config,
    shell_agent_initialize, shell_agent_is_enabled, shell_agent_list_harnesses,
    shell_agent_list_resources, shell_agent_list_sessions, shell_agent_list_tools,
    shell_agent_register_resource, shell_agent_register_tool, shell_agent_remove_harness,
    shell_agent_send, shell_agent_setup_harness, shell_agent_start, shell_agent_stop,
    shell_agent_tool_result, shell_agent_unregister_resource, shell_agent_unregister_tool,
    shell_agent_window_close, shell_agent_window_list, shell_agent_window_open, AgentCommandState,
};
use agent::commands::{
    shell_agent_delete, shell_agent_list_history, shell_agent_list_models,
    shell_agent_list_thinking, shell_agent_read_transcript, shell_agent_resume,
    shell_agent_set_config_option,
};
use agent::mcp_server::McpServer;
use agent::mcp_service::AppLyMcpService;
use agent::security::SecurityValidator;
use ai::{
    shell_ai_cancel, shell_ai_generate, shell_ai_generate_object, shell_ai_info, shell_ai_stream,
    shell_ai_tool_result, AiSettings, AiState,
};
use auth::shell_auth_via_browser;
use commands::{
    shell_close_window, shell_delete_file, shell_eval_result, shell_eval_window, shell_fetch,
    shell_get_screen_at, shell_get_screens, shell_get_window_body, shell_get_window_position,
    shell_get_window_size, shell_list_windows, shell_log, shell_minimize_window, shell_notify,
    shell_open_file, shell_open_file_location, shell_open_window, shell_read_file,
    shell_rename_file, shell_save_file, shell_set_window_position, shell_set_window_size,
    shell_toggle_devtools, EvalState, ShellState,
};
use config::{
    config_fallback_html, default_show_dev_menu, discover_config, effective_show_dev_menu,
    load_settings, missing_config_message, AgentConfig, AiConfig, CommandEntry, DiscoverError,
    McpConfig, PopupPolicy, WebDriverConfig,
};
use db::{shell_db_close, shell_db_execute, shell_db_query, DbState};
use http::{
    header::{CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
    Response, StatusCode,
};
use keyring::{shell_secret_delete, shell_secret_get, shell_secret_set, KeychainState};
use paths::resolve_paths;
use process::{
    shell_list_commands, shell_process_close_stdin, shell_process_exit, shell_process_kill,
    shell_process_set_timeout, shell_process_write, shell_run, shell_spawn, ProcessState,
};
use server::{
    shell_http_respond, shell_http_start, shell_http_stop, shell_ws_close, shell_ws_send,
    shell_ws_start, shell_ws_stop, HttpServerState, WsServerState,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use transfer::{shell_read_clipboard, shell_write_clipboard};

/// The script every app/agent window runs before page scripts: the
/// `window.shell` API plus the flags and `[settings]` (which merge `.env`)
/// it reads. All of it sits behind an origin check, so a document that is
/// not app content — `main` or an agent window navigated to a remote page,
/// a remote iframe on Windows (WebView2 injects into subframes) — gets
/// neither the settings nor the API surface. `location` is compared as
/// `scheme//host` (the host carries any non-default port, so
/// `http://shell.localhost:8080` does not match).
fn shell_init_script(
    show_dev_menu: bool,
    agent_enabled: bool,
    settings: &HashMap<String, String>,
) -> String {
    let settings_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
    let origins_json =
        serde_json::to_string(commands::SHELL_ORIGINS).unwrap_or_else(|_| "[]".into());
    format!(
        "if ({}.includes(window.location.protocol + \"//\" + window.location.host)) {{\nwindow.__SHELL_DEV__ = {};\nwindow.__SHELL_AGENT__ = {};\nwindow.__SHELL_SETTINGS__ = {};\n{}\n{}\n{}\n}}\n",
        origins_json,
        show_dev_menu,
        agent_enabled,
        settings_json,
        include_str!("../scripts/shell-api.js"),
        include_str!("../scripts/shell-agent.js"),
        include_str!("../scripts/shell-shortcuts.js"),
    )
}

/// `Content-Security-Policy` sent with app content when `app.toml` sets no
/// `contentSecurityPolicy`. Compatibility first — existing apps use inline
/// `<script>`/`<style>`, and the eval bridge (`shell.evalWindow`, WebDriver
/// execute, MCP `eval_window`, the popup prompt) builds an `AsyncFunction`
/// in the page — so it does not stop inline-script XSS; what it stops is
/// loading script, style, fonts or frames' parents from elsewhere, plugin
/// content, `<base>` hijacking, form posts and page-level network calls to
/// remote hosts (use `shell.fetch`). Apps that can should set a stricter
/// policy (no `'unsafe-inline'`). Per directive:
/// - `default-src 'self' shell:` — everything not listed below comes from
///   app content only. `shell:` is spelled out because `'self'` matching a
///   custom scheme is not reliable across engines (on Windows the origin is
///   `http://shell.localhost`, which `'self'` covers).
/// - `script-src ... 'unsafe-inline' 'unsafe-eval'` — inline scripts (the
///   example app and most single-file apps) and the eval bridge. No remote
///   script hosts.
/// - `style-src ... 'unsafe-inline'` — inline `<style>` and `style=""`.
/// - `img-src` / `media-src ... data: blob: https: http:` — remote and
///   generated images/media keep working.
/// - `font-src 'self' shell: data:` — bundled and inlined fonts.
/// - `connect-src 'self' shell: ipc: http://ipc.localhost https://ipc.localhost`
///   — Tauri IPC: `invoke` POSTs to `ipc://localhost/<cmd>` (WebKit) or
///   `http(s)://ipc.localhost/<cmd>` (WebView2) and falls back to
///   `postMessage` if that is blocked. Plus loopback `http`/`ws` on any port,
///   so a page can talk to its own `shell.httpStart` / `shell.wsStart`
///   servers.
/// - `frame-src 'self' shell: https: http:` — app iframes and remote embeds.
/// - `worker-src 'self' shell: blob:` — workers from app files or blobs.
/// - `object-src 'none'` — no plugins.
/// - `base-uri 'self'` — no `<base>` pointing elsewhere (`'self'` rather than
///   `'none'` so SPA builds with `<base href="/">` keep working).
/// - `form-action 'self'` — forms cannot post to remote hosts.
pub const DEFAULT_CONTENT_SECURITY_POLICY: &str = "default-src 'self' shell:; \
script-src 'self' 'unsafe-inline' 'unsafe-eval' shell:; \
style-src 'self' 'unsafe-inline' shell:; \
img-src 'self' shell: data: blob: https: http:; \
media-src 'self' shell: data: blob: https: http:; \
font-src 'self' shell: data:; \
connect-src 'self' shell: ipc: http://ipc.localhost https://ipc.localhost \
http://127.0.0.1:* http://localhost:* ws://127.0.0.1:* ws://localhost:*; \
frame-src 'self' shell: https: http:; \
worker-src 'self' shell: blob:; \
object-src 'none'; \
base-uri 'self'; \
form-action 'self'";

/// Policy for resources embedded under `__app-ly__/` (the agent chat page),
/// not affected by `contentSecurityPolicy`: its inline script renders
/// harness output, so nothing may leave through images, frames, forms or
/// network calls — only Tauri IPC. `'unsafe-eval'` keeps the eval bridge
/// (WebDriver, `shell.evalWindow`) working on agent windows.
pub const EMBEDDED_CONTENT_SECURITY_POLICY: &str = "default-src 'none'; \
script-src 'self' 'unsafe-inline' 'unsafe-eval' shell:; \
style-src 'self' 'unsafe-inline' shell:; \
img-src 'self' shell: data: blob:; \
font-src 'self' shell: data:; \
connect-src ipc: http://ipc.localhost https://ipc.localhost; \
frame-src 'none'; \
object-src 'none'; \
base-uri 'none'; \
form-action 'none'";

/// The policy app content is served with, given `app.toml`
/// `contentSecurityPolicy`: absent → [`DEFAULT_CONTENT_SECURITY_POLICY`];
/// `""` or `"off"` (any case) → no header; anything else → that policy.
/// A value that cannot be a header (control characters) falls back to the
/// default with a warning rather than serving pages without one.
pub fn resolve_content_security_policy(configured: Option<&str>) -> Option<String> {
    let Some(value) = configured.map(str::trim) else {
        return Some(DEFAULT_CONTENT_SECURITY_POLICY.to_string());
    };
    if value.is_empty() || value.eq_ignore_ascii_case("off") {
        return None;
    }
    if http::HeaderValue::from_str(value).is_err() {
        eprintln!("contentSecurityPolicy is not a valid header value; using the default policy");
        return Some(DEFAULT_CONTENT_SECURITY_POLICY.to_string());
    }
    Some(value.to_string())
}

#[derive(Clone)]
struct ProtocolState {
    contents_dir: PathBuf,
    fallback_html: Option<String>,
    /// The loaded `app.toml`, never served even if it sits in the web root
    /// under another name (`--config other.toml`).
    config_path: Option<PathBuf>,
    /// `Content-Security-Policy` for app content; `None` sends none.
    content_security_policy: Option<String>,
}

fn load_window_icon(path: &std::path::Path) -> Result<tauri::image::Image<'static>, String> {
    let image = image::open(path).map_err(|e| format!("open icon: {e}"))?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(tauri::image::Image::new_owned(
        rgba.into_raw(),
        width,
        height,
    ))
}

fn mime_for_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// Resources embedded in the executable, served under the reserved
/// `__app-ly__/` protocol prefix. The app's `contents/` cannot shadow them:
/// the prefix is checked before the contents directory. The chat page sits
/// at `__app-ly__/agent-chat`, so its relative `agent-chat/...` references
/// resolve to the subresources below (same prefix, same CSP).
fn embedded_asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    match path {
        agent::agent_window::BUILTIN_CHAT_PATH => Some((
            include_bytes!("../ui/agent-chat.html").as_slice(),
            "text/html",
        )),
        "agent-chat/style.css" => Some((
            include_bytes!("../ui/agent-chat/style.css").as_slice(),
            "text/css",
        )),
        "agent-chat/lib.js" => Some((
            include_bytes!("../ui/agent-chat/lib.js").as_slice(),
            "text/javascript",
        )),
        "agent-chat/bridge.js" => Some((
            include_bytes!("../ui/agent-chat/bridge.js").as_slice(),
            "text/javascript",
        )),
        _ => None,
    }
}

/// Builds a protocol response. Every response carries
/// `X-Content-Type-Options: nosniff` (a `.txt` an app wrote is never run as
/// script or rendered as HTML by sniffing) and, when given, a
/// `Content-Security-Policy`.
fn shell_response(
    status: StatusCode,
    content_type: Option<&str>,
    csp: Option<&str>,
    body: Vec<u8>,
) -> Response<Vec<u8>> {
    let mut builder = Response::builder()
        .status(status)
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff");
    if let Some(content_type) = content_type {
        builder = builder.header(CONTENT_TYPE, content_type);
    }
    if let Some(csp) = csp {
        builder = builder.header(CONTENT_SECURITY_POLICY, csp);
    }
    builder.body(body).unwrap_or_else(|_| {
        let mut fallback = Response::new(Vec::new());
        *fallback.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        fallback
    })
}

fn not_found() -> Response<Vec<u8>> {
    shell_response(StatusCode::NOT_FOUND, None, None, Vec::new())
}

/// Whether one path segment names something the web root must never serve:
/// a dot-file or dot-directory (`.env`, `.git/`, ...), `app.toml` (case-
/// insensitive — macOS and Windows file systems are), or a segment carrying
/// `:` (Windows drive or alternate data stream) or `\\` (a Windows
/// separator hidden inside one URL segment).
fn is_forbidden_segment(segment: &str) -> bool {
    segment.starts_with('.')
        || segment.eq_ignore_ascii_case("app.toml")
        || segment.contains(':')
        || segment.contains('\\')
}

/// Whether a request path (already stripped of its leading `/`) may be
/// served at all, before touching the file system.
fn request_path_allowed(path: &str) -> bool {
    !path.split('/').any(is_forbidden_segment)
}

fn serve_shell_request(state: &ProtocolState, request_path: &str) -> Response<Vec<u8>> {
    let path = request_path.trim_start_matches('/');
    let csp = state.content_security_policy.as_deref();

    // Reserved prefix for resources embedded in the executable, checked
    // before the app's contents so they cannot be shadowed.
    if let Some(asset_path) = path.strip_prefix(agent::agent_window::EMBEDDED_PREFIX) {
        return match embedded_asset(asset_path) {
            Some((bytes, content_type)) => shell_response(
                StatusCode::OK,
                Some(content_type),
                Some(EMBEDDED_CONTENT_SECURITY_POLICY),
                bytes.to_vec(),
            ),
            None => not_found(),
        };
    }

    if let Some(html) = &state.fallback_html {
        if path.is_empty() || path == "index.html" {
            return shell_response(
                StatusCode::OK,
                Some("text/html"),
                csp,
                html.as_bytes().to_vec(),
            );
        }
        return not_found();
    }

    // Config and secrets never leave through the web root, whatever the
    // contents layout (with `contents` pointing at an HTML file, the web
    // root is the directory that also holds `app.toml` and `.env`).
    if !request_path_allowed(path) {
        return not_found();
    }

    let requested = if path.is_empty() {
        state.contents_dir.join("index.html")
    } else {
        state.contents_dir.join(path)
    };

    let canonical_root =
        std::fs::canonicalize(&state.contents_dir).unwrap_or_else(|_| state.contents_dir.clone());
    let file_path = match std::fs::canonicalize(&requested) {
        Ok(path) if path.starts_with(&canonical_root) => path,
        _ => return not_found(),
    };

    // The same rules on the resolved path: a symlink with an innocent name
    // must not reach a dot-file or the config either.
    let resolved_forbidden = file_path
        .strip_prefix(&canonical_root)
        .map(|relative| {
            relative
                .components()
                .any(|part| is_forbidden_segment(&part.as_os_str().to_string_lossy()))
        })
        .unwrap_or(true);
    let is_config = state
        .config_path
        .as_ref()
        .and_then(|config| std::fs::canonicalize(config).ok())
        .is_some_and(|config| config == file_path);
    if resolved_forbidden || is_config || !file_path.is_file() {
        return not_found();
    }

    let bytes = match std::fs::read(&file_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return shell_response(StatusCode::INTERNAL_SERVER_ERROR, None, None, Vec::new());
        }
    };

    shell_response(StatusCode::OK, Some(mime_for_path(&file_path)), csp, bytes)
}

struct StartupPlan {
    window_title: String,
    entry_filename: String,
    icon: Option<PathBuf>,
    data_root: PathBuf,
    contents_dir: PathBuf,
    fallback_html: Option<String>,
    show_dev_menu: bool,
    keychain_prefix: String,
    settings: HashMap<String, String>,
    allowed_commands: Vec<CommandEntry>,
    ai: Option<AiConfig>,
    webdriver: Option<WebDriverConfig>,
    agent: Option<AgentConfig>,
    mcp: Option<McpConfig>,
    popups: PopupPolicy,
    allow_popups: bool,
    max_windows: usize,
    config_dir: PathBuf,
    config_path: Option<PathBuf>,
    /// Resolved `contentSecurityPolicy` (`None` = no header).
    content_security_policy: Option<String>,
}

fn fallback_data_root(app: &tauri::App) -> Result<PathBuf, String> {
    let data_root = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("resolve app data dir: {e}"))?;
    std::fs::create_dir_all(&data_root).map_err(|e| format!("create data dir: {e}"))?;
    std::fs::create_dir_all(data_root.join("logs")).map_err(|e| format!("create logs dir: {e}"))?;
    Ok(data_root)
}

fn plan_startup(app: &tauri::App) -> Result<StartupPlan, String> {
    let discovery = match discover_config(app) {
        Ok(discovery) => discovery,
        Err(DiscoverError::Missing(searched)) => {
            let message = missing_config_message(&searched);
            eprintln!("{message}");
            return Ok(StartupPlan {
                window_title: "Missing app.toml".into(),
                entry_filename: "index.html".into(),
                icon: None,
                data_root: fallback_data_root(app)?,
                contents_dir: PathBuf::from("."),
                fallback_html: Some(config_fallback_html("Missing app.toml", &message)),
                show_dev_menu: default_show_dev_menu(),
                keychain_prefix: "app-ly".into(),
                settings: HashMap::new(),
                allowed_commands: Vec::new(),
                ai: None,
                webdriver: None,
                agent: None,
                mcp: None,
                popups: commands::DEFAULT_MAIN_POPUPS,
                allow_popups: true,
                max_windows: commands::DEFAULT_MAX_WINDOWS,
                config_dir: PathBuf::from("."),
                config_path: None,
                content_security_policy: resolve_content_security_policy(None),
            });
        }
        Err(DiscoverError::Failed(message)) => {
            eprintln!("{message}");
            return Ok(StartupPlan {
                window_title: "Config error".into(),
                entry_filename: "index.html".into(),
                icon: None,
                data_root: fallback_data_root(app)?,
                contents_dir: PathBuf::from("."),
                fallback_html: Some(config_fallback_html("Config error", &message)),
                show_dev_menu: default_show_dev_menu(),
                keychain_prefix: "app-ly".into(),
                settings: HashMap::new(),
                allowed_commands: Vec::new(),
                ai: None,
                webdriver: None,
                agent: None,
                mcp: None,
                popups: commands::DEFAULT_MAIN_POPUPS,
                allow_popups: true,
                max_windows: commands::DEFAULT_MAX_WINDOWS,
                config_dir: PathBuf::from("."),
                config_path: None,
                content_security_policy: resolve_content_security_policy(None),
            });
        }
    };

    let show_dev_menu = effective_show_dev_menu(&discovery.config);

    let resolved = match resolve_paths(&discovery.config, &discovery.config_dir) {
        Ok(resolved) => resolved,
        Err(message) => {
            eprintln!("{message}");
            return Ok(StartupPlan {
                window_title: "Config error".into(),
                entry_filename: "index.html".into(),
                icon: None,
                data_root: fallback_data_root(app)?,
                contents_dir: PathBuf::from("."),
                fallback_html: Some(config_fallback_html("Config error", &message)),
                show_dev_menu,
                keychain_prefix: "app-ly".into(),
                settings: HashMap::new(),
                allowed_commands: Vec::new(),
                ai: None,
                webdriver: None,
                agent: None,
                mcp: None,
                popups: commands::DEFAULT_MAIN_POPUPS,
                allow_popups: true,
                max_windows: commands::DEFAULT_MAX_WINDOWS,
                config_dir: PathBuf::from("."),
                config_path: None,
                content_security_policy: resolve_content_security_policy(None),
            });
        }
    };

    let settings = load_settings(&discovery.config, &discovery.config_dir);

    let keychain_prefix = discovery
        .config
        .keychain_prefix
        .clone()
        .unwrap_or_else(|| "app-ly".into());

    Ok(StartupPlan {
        window_title: discovery.config.name,
        entry_filename: resolved.entry_filename,
        icon: if resolved.icon.exists() {
            Some(resolved.icon)
        } else {
            None
        },
        data_root: resolved.data_root,
        contents_dir: resolved.contents_dir,
        fallback_html: None,
        show_dev_menu,
        keychain_prefix,
        settings,
        allowed_commands: discovery.config.allowed_commands,
        ai: discovery.config.ai,
        webdriver: discovery.config.webdriver,
        agent: discovery.config.agent,
        mcp: discovery.config.mcp,
        popups: discovery
            .config
            .popups
            .unwrap_or(commands::DEFAULT_MAIN_POPUPS),
        allow_popups: discovery.config.allow_popups.unwrap_or(true),
        max_windows: discovery
            .config
            .max_windows
            .unwrap_or(commands::DEFAULT_MAX_WINDOWS),
        content_security_policy: resolve_content_security_policy(
            discovery.config.content_security_policy.as_deref(),
        ),
        config_dir: discovery.config_dir,
        config_path: Some(discovery.config_path),
    })
}

const DEFAULT_WINDOW_SCREEN_FRACTION: f64 = 0.6;

fn default_inner_size(app: &tauri::App) -> (f64, f64) {
    let Some(monitor) = app.primary_monitor().ok().flatten() else {
        return (1024.0, 768.0);
    };

    let scale = monitor.scale_factor();
    let work_area = monitor.work_area();
    let width = work_area.size.width as f64 / scale * DEFAULT_WINDOW_SCREEN_FRACTION;
    let height = work_area.size.height as f64 / scale * DEFAULT_WINDOW_SCREEN_FRACTION;
    (width, height)
}

fn create_builder() -> tauri::Builder<tauri::Wry> {
    tauri::Builder::default()
}

/// If argv is a recognised CLI command, run it headless and return an exit
/// code. `None` means launch the desktop app.
pub fn maybe_run_cli() -> Option<i32> {
    cli::maybe_run()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Initialize tokio runtime for async operations
    let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");

    rt.block_on(async {
        create_builder()
            .register_uri_scheme_protocol("shell", |ctx, request| {
                let state = ctx.app_handle().state::<ProtocolState>();
                serve_shell_request(&state, request.uri().path())
            })
            // A page's JS tool/resource handlers die with the page: when any
            // window starts loading a document (navigation, reload) or is
            // destroyed, drop what it registered so calls fail fast instead
            // of waiting out the tool timeout, and its names free up.
            .on_page_load(|webview, payload| {
                // Window menu labels follow titles/URLs.
                if payload.event() == tauri::webview::PageLoadEvent::Finished {
                    menu::refresh_window_menu(webview.app_handle());
                }
                if payload.event() == tauri::webview::PageLoadEvent::Started {
                    if let Some(state) = webview.try_state::<AgentCommandState>() {
                        state.tools().drop_window(webview.label());
                    }
                }
            })
            .on_window_event(|window, event| {
                // Window menu: list and focus mark follow opens/closes/focus.
                if matches!(
                    event,
                    tauri::WindowEvent::Destroyed | tauri::WindowEvent::Focused(_)
                ) {
                    menu::refresh_window_menu(window.app_handle());
                }
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    // Managed child windows: registry cleanup + window-closed.
                    commands::window_destroyed(window.app_handle(), window.label());
                    if let Some(state) = window.try_state::<AgentCommandState>() {
                        state.tools().drop_window(window.label());
                    }
                }
            })
            .setup(|app| {
                let plan = plan_startup(app)?;
                // Before the menu is built: it reads this for its checkbox.
                commands::set_popups_allowed_flag(plan.allow_popups);
                commands::set_max_windows(plan.max_windows);
                // `shell_toggle_devtools` refuses unless this is on.
                commands::set_dev_menu_enabled(plan.show_dev_menu);

                app.manage(ShellState {
                    data_root: plan.data_root.clone(),
                });
                app.manage(DbState::new());
                app.manage(EvalState::default());
                app.manage(KeychainState {
                    prefix: plan.keychain_prefix.clone(),
                });
                app.manage(auth::AuthState::new());
                app.manage(HttpServerState::default());
                app.manage(WsServerState::default());
                app.manage(ProcessState::new(
                    plan.allowed_commands.clone(),
                    plan.config_dir.clone(),
                ));
                app.manage(AiState::new(AiSettings::from_config(plan.ai.as_ref())));

                // Pattern 1: harness sessions through agent-manager. The state
                // is always managed — without an `[agent]` table it carries an
                // explicitly-disabled config, so the JS API exists and answers
                // `shell.agent.isEnabled()` false and rejects everything else
                // with a clean "not enabled" instead of an opaque missing-state
                // error. The init script is shared with agent windows.
                let agent_enabled = plan
                    .agent
                    .as_ref()
                    .and_then(|c| c.enabled)
                    .unwrap_or(plan.agent.is_some());
                let init_script =
                    shell_init_script(plan.show_dev_menu, agent_enabled, &plan.settings);
                let resolved_agent_config = plan.agent.clone().unwrap_or_else(|| AgentConfig {
                    enabled: Some(false),
                    ..Default::default()
                });
                // A present [mcp] table means on unless it says enabled = false.
                // The JS tool registry serves it too, so either table enables
                // `shell.tools.register`.
                let mcp_enabled = plan
                    .mcp
                    .as_ref()
                    .and_then(|c| c.enabled)
                    .unwrap_or(plan.mcp.is_some());
                // Pattern 1 built-ins: the Pattern 2 service over the deny-most
                // `[agent.security]` validator, composed with the JS tools for
                // every hosted run. Config only; page JS cannot widen it.
                let hosted_builtins = AppLyMcpService::new(
                    SecurityValidator::for_hosted_agent(
                        &resolved_agent_config.security,
                        plan.allowed_commands.clone(),
                        plan.data_root.clone(),
                    ),
                    plan.data_root.clone(),
                    plan.contents_dir.clone(),
                    plan.allowed_commands.clone(),
                )
                .with_app_handle(app.handle().clone())
                .with_agent_config(resolved_agent_config.clone())
                .with_config_dir(plan.config_dir.clone())
                .with_dev_menu(plan.show_dev_menu);
                if resolved_agent_config
                    .security
                    .as_ref()
                    .and_then(|s| s.allow_element_interaction)
                    == Some(true)
                {
                    eprintln!(
                        "[agent.security] allowElementInteraction is on: hosted agents can run JS in app windows with full window.shell access (and, until the in-process MCP server gets auth, so can any local process that finds its port while a session runs)"
                    );
                }
                let hosted_builtins = match &plan.mcp {
                    Some(mcp_config) => hosted_builtins.with_mcp_config(mcp_config.clone()),
                    None => hosted_builtins,
                };
                let agent_state = AgentCommandState::new(
                    resolved_agent_config.clone(),
                    plan.data_root.clone(),
                    app.handle().clone(),
                    init_script.clone(),
                    mcp_enabled,
                    Some(hosted_builtins),
                );
                let app_tools = agent_state.tools();
                app.manage(agent_state);
                app.manage(ProtocolState {
                    contents_dir: plan.contents_dir.clone(),
                    fallback_html: plan.fallback_html.clone(),
                    config_path: plan.config_path.clone(),
                    content_security_policy: plan.content_security_policy.clone(),
                });

                let entry_url = format!("shell://localhost/{}", plan.entry_filename);
                let url = entry_url
                    .parse()
                    .map_err(|e| format!("invalid shell url: {e}"))?;

                let (width, height) = default_inner_size(app);

                let mut window_builder =
                    WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                        .title(&plan.window_title)
                        .inner_size(width, height)
                        .center()
                        .initialization_script(&init_script)
                        // `window.open` / `target="_blank"` from the app: the
                        // `popups` policy from app.toml (default: system browser).
                        .on_new_window(commands::new_window_handler(
                            app.handle().clone(),
                            "main".into(),
                            plan.popups,
                        ));

                // Windows: keep `main` on app content (top-level navigations
                // only; see `main_navigation_handler` for why not elsewhere).
                #[cfg(windows)]
                {
                    window_builder = window_builder.on_navigation(
                        commands::main_navigation_handler(app.handle().clone(), plan.popups),
                    );
                }

                if let Some(icon_path) = &plan.icon {
                    if let Ok(icon) = load_window_icon(icon_path) {
                        window_builder = window_builder.icon(icon)?;
                    }
                }

                let window = window_builder.build()?;
                transfer::listen_file_drop(&window);
                menu::setup_app_menu(app, &plan.window_title, plan.show_dev_menu, agent_enabled)?;

                // Started last so the endpoint only ever answers once the window
                // it drives exists. CLI flags win over the `[webdriver]` table.
                let overrides = webdriver::parse_cli_overrides(std::env::args());
                let wd_settings = webdriver::resolve_settings(plan.webdriver.as_ref(), &overrides);
                webdriver::start(app.handle().clone(), plan.window_title.clone(), wd_settings);

                // Start MCP server if enabled (Pattern 2: external agents connect
                // to app-ly over MCP).
                if mcp_enabled {
                    if let Some(mcp_config) = &plan.mcp {
                        let addr = mcp_config
                            .host
                            .clone()
                            .unwrap_or_else(|| "127.0.0.1".to_string());
                        let port = mcp_config.port.unwrap_or(3000);
                        let token = agent::mcp_server::resolve_token(
                            None,
                            mcp_config.token.as_deref(),
                        );

                        let security = SecurityValidator::from_mcp_config(
                            &mcp_config.security,
                            plan.allowed_commands.clone(),
                            plan.data_root.clone(),
                            token.clone(),
                        );

                        let service = AppLyMcpService::new(
                            security.clone(),
                            plan.data_root.clone(),
                            plan.contents_dir.clone(),
                            plan.allowed_commands.clone(),
                        )
                        .with_app_handle(app.handle().clone())
                        .with_agent_config(resolved_agent_config.clone())
                        .with_mcp_config(mcp_config.clone())
                        .with_config_dir(plan.config_dir.clone())
                        .with_app_tools(app_tools.clone())
                        .with_dev_menu(plan.show_dev_menu);

                        // `host` may be a name (`localhost`) or an IP; an
                        // unresolvable one falls back to loopback. A
                        // non-loopback address without a token is refused
                        // in `start` (the GUI keeps running).
                        let bind = agent::mcp_server::resolve_bind_addr(&addr, port)
                            .unwrap_or_else(|e| {
                                eprintln!("Invalid MCP server address {addr}:{port} ({e}); using 127.0.0.1:{port}");
                                std::net::SocketAddr::from(([127, 0, 0, 1], port))
                            });
                        let mut mcp_server =
                            McpServer::new(Arc::new(service), security).with_addr(bind);

                        tokio::spawn(async move {
                            match mcp_server.start() {
                                Ok(bound) => {
                                    eprintln!(
                                        "MCP server started on {} (for external agents)",
                                        bound
                                    )
                                }
                                Err(e) => eprintln!("Failed to start MCP server: {}", e),
                            }
                        });
                    }
                }

                // Pattern 1 needs no startup work beyond the managed state:
                // sessions are provisioned on demand when JS starts a harness.

                Ok(())
            })
            .invoke_handler(tauri::generate_handler![
                shell_save_file,
                shell_read_file,
                shell_delete_file,
                shell_rename_file,
                shell_open_file,
                shell_open_file_location,
                shell_read_clipboard,
                shell_write_clipboard,
                shell_log,
                shell_notify,
                shell_fetch,
                shell_get_window_position,
                shell_set_window_position,
                shell_get_window_size,
                shell_set_window_size,
                shell_minimize_window,
                shell_get_screens,
                shell_get_screen_at,
                shell_db_query,
                shell_db_execute,
                shell_db_close,
                shell_toggle_devtools,
                shell_open_window,
                shell_close_window,
                shell_list_windows,
                commands::shell_get_popups_allowed,
                commands::shell_set_popups_allowed,
                shell_get_window_body,
                shell_eval_window,
                shell_eval_result,
                shell_auth_via_browser,
                shell_secret_set,
                shell_secret_get,
                shell_secret_delete,
                shell_http_start,
                shell_http_respond,
                shell_http_stop,
                shell_ws_start,
                shell_ws_send,
                shell_ws_close,
                shell_ws_stop,
                shell_run,
                shell_spawn,
                shell_process_write,
                shell_process_close_stdin,
                shell_process_kill,
                shell_process_exit,
                shell_process_set_timeout,
                shell_list_commands,
                shell_ai_info,
                shell_ai_generate,
                shell_ai_generate_object,
                shell_ai_stream,
                shell_ai_tool_result,
                shell_ai_cancel,
                // Agent commands (Pattern 1: window.shell.agent)
                shell_agent_is_enabled,
                shell_agent_config,
                shell_agent_initialize,
                shell_agent_setup_harness,
                shell_agent_remove_harness,
                shell_agent_list_harnesses,
                shell_agent_register_tool,
                shell_agent_unregister_tool,
                shell_agent_list_tools,
                shell_agent_register_resource,
                shell_agent_unregister_resource,
                shell_agent_list_resources,
                shell_agent_start,
                shell_agent_stop,
                shell_agent_list_sessions,
                shell_agent_send,
                shell_agent_cancel,
                shell_agent_answer_permission,
                shell_agent_tool_result,
                shell_agent_chat_open,
                shell_agent_window_open,
                shell_agent_window_close,
                shell_agent_window_list,
                shell_agent_list_models,
                shell_agent_list_thinking,
                shell_agent_set_config_option,
                shell_agent_list_history,
                shell_agent_read_transcript,
                shell_agent_resume,
                shell_agent_delete,
            ])
            .build(tauri::generate_context!())
            .expect("error while building tauri application")
            .run(|_app, event| {
                if let tauri::RunEvent::Exit = event {
                    // Children are otherwise left running, and files staged
                    // for the pasteboard would stay in the temp directory.
                    process::kill_all();
                    transfer::cleanup_clipboard_staging();
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> ProtocolState {
        ProtocolState {
            contents_dir: PathBuf::from("does-not-exist"),
            fallback_html: None,
            config_path: None,
            content_security_policy: resolve_content_security_policy(None),
        }
    }

    /// A web root laid out like `contents = "index.html"`: the page beside
    /// `app.toml`, `.env`, a dot-directory and an alternate config.
    fn root_with_config() -> (PathBuf, ProtocolState) {
        let dir = std::env::temp_dir().join(format!(
            "app-ly-protocol-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("index.html"), "<p>hi</p>").unwrap();
        std::fs::write(dir.join("sub/page.html"), "<p>sub</p>").unwrap();
        std::fs::write(dir.join("app.toml"), "name = \"x\"").unwrap();
        std::fs::write(dir.join(".env"), "TOKEN=secret").unwrap();
        std::fs::write(dir.join(".git/config"), "[core]").unwrap();
        std::fs::write(dir.join("other.toml"), "name = \"y\"").unwrap();
        let state = ProtocolState {
            contents_dir: dir.clone(),
            fallback_html: None,
            config_path: Some(dir.join("other.toml")),
            content_security_policy: resolve_content_security_policy(None),
        };
        (dir, state)
    }

    #[test]
    fn config_and_dot_files_are_never_served() {
        let (dir, state) = root_with_config();
        assert_eq!(serve_shell_request(&state, "/").status(), StatusCode::OK);
        assert_eq!(
            serve_shell_request(&state, "/sub/page.html").status(),
            StatusCode::OK
        );
        for path in [
            "/app.toml",
            "/APP.TOML",
            "/sub/../app.toml",
            "/.env",
            "/sub/../.env",
            "/.git/config",
            "/.git/",
            "/./index.html",
            "/other.toml",
            "/sub\\..\\.env",
            "/C:/x",
        ] {
            assert_eq!(
                serve_shell_request(&state, path).status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_dot_file_is_not_served() {
        let (dir, state) = root_with_config();
        std::os::unix::fs::symlink(dir.join(".env"), dir.join("innocent.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("app.toml"), dir.join("config.txt")).unwrap();
        assert_eq!(
            serve_shell_request(&state, "/innocent.txt").status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            serve_shell_request(&state, "/config.txt").status(),
            StatusCode::NOT_FOUND
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_content_carries_csp_and_nosniff() {
        let (dir, state) = root_with_config();
        let response = serve_shell_request(&state, "/index.html");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            DEFAULT_CONTENT_SECURITY_POLICY
        );
        assert_eq!(
            response.headers().get(X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(
            serve_shell_request(&state, "/missing.js")
                .headers()
                .get(X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );

        // An app override replaces the policy; "" / "off" drop the header.
        let custom = ProtocolState {
            content_security_policy: resolve_content_security_policy(Some("default-src 'self'")),
            ..state.clone()
        };
        let response = serve_shell_request(&custom, "/index.html");
        assert_eq!(
            response.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            "default-src 'self'"
        );
        let off = ProtocolState {
            content_security_policy: resolve_content_security_policy(Some("off")),
            ..state.clone()
        };
        let response = serve_shell_request(&off, "/index.html");
        assert!(response.headers().get(CONTENT_SECURITY_POLICY).is_none());
        assert_eq!(
            response.headers().get(X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn csp_override_resolution() {
        assert_eq!(
            resolve_content_security_policy(None).as_deref(),
            Some(DEFAULT_CONTENT_SECURITY_POLICY)
        );
        assert_eq!(resolve_content_security_policy(Some("")), None);
        assert_eq!(resolve_content_security_policy(Some("  ")), None);
        assert_eq!(resolve_content_security_policy(Some("OFF")), None);
        assert_eq!(
            resolve_content_security_policy(Some(" script-src 'self' ")).as_deref(),
            Some("script-src 'self'")
        );
        // Not a valid header value: keep the default rather than none.
        assert_eq!(
            resolve_content_security_policy(Some("a\nb")).as_deref(),
            Some(DEFAULT_CONTENT_SECURITY_POLICY)
        );
        // The built-in policies are valid header values.
        assert!(http::HeaderValue::from_str(DEFAULT_CONTENT_SECURITY_POLICY).is_ok());
        assert!(http::HeaderValue::from_str(EMBEDDED_CONTENT_SECURITY_POLICY).is_ok());
    }

    #[test]
    fn default_csp_keeps_ipc_inline_scripts_and_eval_bridge_working() {
        let policy = DEFAULT_CONTENT_SECURITY_POLICY;
        let directive = |name: &str| -> String {
            policy
                .split(';')
                .map(str::trim)
                .find(|d| d.starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("{name} missing"))
                .to_string()
        };
        let connect = directive("connect-src");
        for source in ["ipc:", "http://ipc.localhost", "https://ipc.localhost"] {
            assert!(connect.split(' ').any(|s| s == source), "{source}");
        }
        let script = directive("script-src");
        assert!(script.contains("'unsafe-inline'") && script.contains("'unsafe-eval'"));
        assert!(!script.contains("https:") && !script.contains("http:"));
        assert_eq!(directive("object-src"), "object-src 'none'");
        let embedded = EMBEDDED_CONTENT_SECURITY_POLICY;
        assert!(embedded.contains("connect-src ipc: http://ipc.localhost https://ipc.localhost;"));
        // No scheme-wide remote sources anywhere in the embedded policy.
        assert!(!embedded
            .split([' ', ';'])
            .any(|token| token == "https:" || token == "http:" || token == "*"));
    }

    #[test]
    fn embedded_chat_page_gets_the_strict_policy_regardless_of_override() {
        let state = ProtocolState {
            content_security_policy: None,
            ..test_state()
        };
        let response = serve_shell_request(&state, "/__app-ly__/agent-chat");
        assert_eq!(
            response.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            EMBEDDED_CONTENT_SECURITY_POLICY
        );
    }

    #[test]
    fn init_script_runs_only_on_the_shell_origin() {
        let mut settings = HashMap::new();
        settings.insert("TOKEN".to_string(), "secret".to_string());
        let script = shell_init_script(false, false, &settings);
        let guard = format!(
            "if ({}.includes(window.location.protocol + \"//\" + window.location.host)) {{\n",
            serde_json::to_string(commands::SHELL_ORIGINS).unwrap()
        );
        assert!(script.starts_with(&guard), "{}", &script[..200]);
        assert!(script.trim_end().ends_with('}'));
        // The settings literal sits inside the guarded block only.
        let secret_at = script.find("\"secret\"").unwrap();
        assert!(secret_at > guard.len());
    }

    #[test]
    fn embedded_chat_page_serves_under_the_reserved_prefix() {
        let state = test_state();
        let response = serve_shell_request(&state, "/__app-ly__/agent-chat");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(CONTENT_TYPE).unwrap(), "text/html");
        let body = String::from_utf8(response.body().clone()).unwrap();
        assert!(body.contains("Agent Chat"));
    }

    #[test]
    fn embedded_chat_subresources_serve_with_mime_and_strict_policy() {
        let state = ProtocolState {
            content_security_policy: None,
            ..test_state()
        };
        for (path, mime) in [
            ("agent-chat/style.css", "text/css"),
            ("agent-chat/lib.js", "text/javascript"),
            ("agent-chat/bridge.js", "text/javascript"),
        ] {
            let response = serve_shell_request(&state, &format!("/__app-ly__/{path}"));
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers().get(CONTENT_TYPE).unwrap(),
                mime,
                "{path}"
            );
            assert_eq!(
                response.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
                EMBEDDED_CONTENT_SECURITY_POLICY,
                "{path}"
            );
            assert_eq!(
                response.headers().get(X_CONTENT_TYPE_OPTIONS).unwrap(),
                "nosniff"
            );
        }
        let lib = serve_shell_request(&state, "/__app-ly__/agent-chat/lib.js");
        assert!(String::from_utf8_lossy(lib.body()).contains("AC.mountChat"));
    }

    #[test]
    fn chat_page_relative_refs_resolve_under_the_reserved_prefix() {
        // The page is `__app-ly__/agent-chat` (no trailing slash), so its
        // `agent-chat/lib.js` reference resolves beside it, on every form of
        // the shell origin.
        for base in [
            agent::agent_window::builtin_chat_url(),
            format!(
                "http://shell.localhost/{}{}",
                agent::agent_window::EMBEDDED_PREFIX,
                agent::agent_window::BUILTIN_CHAT_PATH
            ),
        ] {
            let base = tauri::Url::parse(&base).unwrap();
            for asset in [
                "agent-chat/style.css",
                "agent-chat/lib.js",
                "agent-chat/bridge.js",
            ] {
                let url = base.join(asset).unwrap();
                assert_eq!(url.path(), format!("/__app-ly__/{asset}"));
                let response = serve_shell_request(&test_state(), url.path());
                assert_eq!(response.status(), StatusCode::OK, "{url}");
            }
        }
    }

    #[test]
    fn unknown_embedded_paths_are_404_even_when_contents_has_the_file() {
        // The contents dir would serve `agent-chat` as a file if the prefix
        // fell through; the reserved prefix answers 404 before that.
        let state = test_state();
        let response = serve_shell_request(&state, "/__app-ly__/no-such-asset");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn builtin_chat_url_matches_the_reserved_prefix() {
        let url = agent::agent_window::builtin_chat_url();
        let path = url
            .trim_start_matches("shell://localhost")
            .trim_start_matches('/');
        assert!(path.starts_with(agent::agent_window::EMBEDDED_PREFIX));
        let response = serve_shell_request(&test_state(), &format!("/{path}"));
        assert_eq!(response.status(), StatusCode::OK);
    }
}
