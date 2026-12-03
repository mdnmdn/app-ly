//! The agent chat windows: separate Tauri windows the host app (or the app
//! menu / keyboard shortcut) opens for agent conversations, served over the
//! same `shell://` protocol as the main window and injected with the same
//! init script, so they get the full `window.shell` API including
//! `window.shell.agent`.
//!
//! The built-in chat UI is embedded in the executable and served under the
//! reserved `__app-ly__/` protocol prefix — it exists even when the app's
//! `contents/` ships no chat page of its own. Apps that want a custom chat
//! UI can still point `shell.agent.openWindow({ url })` at their own
//! contents file. Agent windows hold the full `window.shell` API, so they
//! only ever load `shell://` pages: `openWindow` refuses any other URL and a
//! navigation guard keeps the window on the shell origin.

use crate::agent::session::PrivilegedWindows;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder};

/// Reserved protocol prefix for resources embedded in the executable.
pub const EMBEDDED_PREFIX: &str = "__app-ly__/";
/// Path of the built-in chat page under [`EMBEDDED_PREFIX`].
pub const BUILTIN_CHAT_PATH: &str = "agent-chat";

/// The URL the built-in chat window loads.
pub fn builtin_chat_url() -> String {
    format!("shell://localhost/{EMBEDDED_PREFIX}{BUILTIN_CHAT_PATH}")
}

/// Whether `url` is on the shell origin: `shell://localhost/...`, or the
/// `http(s)://shell.localhost/...` form Windows and Android map the custom
/// protocol to (no port, no userinfo). Agent windows may load and navigate
/// to nothing else; `about:blank` / `about:srcdoc` stay allowed for frames.
pub fn agent_window_url_allowed(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return false;
    }
    match url.scheme() {
        "shell" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("shell.localhost"),
        "about" => matches!(url.path(), "blank" | "srcdoc"),
        _ => false,
    }
}

/// The path under the reserved [`EMBEDDED_PREFIX`], when `url` points
/// there (the protocol handler strips any run of leading slashes).
fn embedded_path(url: &Url) -> Option<&str> {
    url.path()
        .trim_start_matches('/')
        .strip_prefix(EMBEDDED_PREFIX)
}

/// Whether `url` is the embedded built-in chat page on the shell origin.
pub fn is_builtin_chat_url(url: &Url) -> bool {
    url.scheme() != "about"
        && agent_window_url_allowed(url)
        && embedded_path(url) == Some(BUILTIN_CHAT_PATH)
}

/// What kind of agent window a URL opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentWindowKind {
    /// The embedded chat: cross-session privilege (it can drive and sees
    /// every session). Its content is the executable's own page, which app
    /// script cannot change.
    BuiltinChat,
    /// An app contents page: an ordinary app window that only drives the
    /// sessions it starts.
    Custom,
}

impl AgentWindowKind {
    /// Where a window of this kind may navigate. The built-in chat stays on
    /// its page; a custom window stays on the shell origin, off the reserved
    /// prefix (the privilege is tied to the label, never to the URL, but a
    /// custom window has no business loading embedded pages).
    pub fn navigation_allowed(self, url: &Url) -> bool {
        match self {
            Self::BuiltinChat => is_builtin_chat_url(url),
            Self::Custom => agent_window_url_allowed(url) && embedded_path(url).is_none(),
        }
    }
}

/// Parse and check the URL `openWindow({ url })` asked for: the built-in
/// chat page (the default), or an app contents page on `shell://localhost/`.
/// Any other embedded `__app-ly__/` page and every non-shell URL is refused.
pub fn parse_agent_window_url(raw: &str) -> Result<(Url, AgentWindowKind), String> {
    let url: Url = raw
        .parse()
        .map_err(|e| format!("invalid agent window url: {e}"))?;
    if url.scheme() != "shell" {
        return Err(format!(
            "agent window url must be a shell://localhost/ page, got '{raw}'"
        ));
    }
    if is_builtin_chat_url(&url) {
        Ok((url, AgentWindowKind::BuiltinChat))
    } else if AgentWindowKind::Custom.navigation_allowed(&url) {
        Ok((url, AgentWindowKind::Custom))
    } else {
        Err(format!(
            "agent window url must be a shell://localhost/ page, got '{raw}'"
        ))
    }
}

/// Configuration for one agent chat window. Every field is optional: JS may
/// send a partial config (or none) and the defaults apply.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AgentWindowConfig {
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default = "default_width")]
    pub width: f64,
    #[serde(default = "default_height")]
    pub height: f64,
    #[serde(default = "default_true")]
    pub center: bool,
    #[serde(default = "default_true")]
    pub resizable: bool,
    #[serde(default = "default_url")]
    pub url: String,
}

fn default_title() -> String {
    "Agent Chat".to_string()
}
fn default_width() -> f64 {
    800.0
}
fn default_height() -> f64 {
    600.0
}
fn default_true() -> bool {
    true
}
fn default_url() -> String {
    builtin_chat_url()
}

impl Default for AgentWindowConfig {
    fn default() -> Self {
        Self {
            title: "Agent Chat".to_string(),
            width: 800.0,
            height: 600.0,
            center: true,
            resizable: true,
            url: builtin_chat_url(),
        }
    }
}

/// Tracks the open agent windows.
#[derive(Debug, Default)]
pub struct AgentWindowState {
    pub windows: Arc<Mutex<HashMap<String, AgentWindowConfig>>>,
    /// Labels of the built-in chat windows, assigned at creation. Shared
    /// with the session manager, where it grants cross-session privilege.
    pub builtin: PrivilegedWindows,
}

impl AgentWindowState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop a tracked agent window from the map and close it, if it is
    /// still open. Any other id (`main`, child windows, unknown) is refused.
    pub fn remove(&self, app: &AppHandle, window_id: &str) -> Result<(), String> {
        self.untrack(window_id)?;
        if let Some(window) = app.get_webview_window(window_id) {
            window
                .close()
                .map_err(|e| format!("close agent window: {e}"))?;
        }
        Ok(())
    }

    /// Drop `window_id` from the map; an error unless it is a tracked
    /// agent window.
    fn untrack(&self, window_id: &str) -> Result<(), String> {
        if window_id.starts_with("agent-")
            && self.windows.lock().unwrap().remove(window_id).is_some()
        {
            self.builtin.lock().unwrap().remove(window_id);
            Ok(())
        } else {
            Err(format!("'{window_id}' is not an open agent window"))
        }
    }

    /// The open agent window ids.
    pub fn list(&self) -> Vec<String> {
        self.windows.lock().unwrap().keys().cloned().collect()
    }
}

/// Creates and tracks agent chat windows.
pub struct AgentWindowManager {
    app: AppHandle,
    state: Arc<AgentWindowState>,
    /// The shell init script every app window is injected with.
    init_script: String,
}

impl AgentWindowManager {
    pub fn new(app: AppHandle, state: Arc<AgentWindowState>, init_script: String) -> Self {
        Self {
            app,
            state,
            init_script,
        }
    }

    /// Open a new agent window. Returns its window id. The built-in chat
    /// URL (the default) opens a built-in chat window; an app page opens a
    /// custom one without cross-session privilege.
    pub fn open_agent_window(&self, config: AgentWindowConfig) -> Result<String, String> {
        let window_id = format!("agent-{}", uuid::Uuid::new_v4());
        let (url, kind) = parse_agent_window_url(&config.url)?;
        // Registered before the page loads, so the chat's first
        // `listSessions()` already sees every session.
        if kind == AgentWindowKind::BuiltinChat {
            self.state.builtin.lock().unwrap().insert(window_id.clone());
        }

        let nav_label = window_id.clone();
        let mut builder =
            WebviewWindowBuilder::new(&self.app, &window_id, WebviewUrl::External(url))
                .title(&config.title)
                .inner_size(config.width, config.height)
                .initialization_script(&self.init_script)
                // The init script (settings, `window.shell`) must never
                // reach a remote document: stay on the shell origin.
                .on_navigation(move |url| {
                    let allowed = kind.navigation_allowed(url);
                    if !allowed {
                        log::warn!("agent window {nav_label}: navigation to {url} refused");
                    }
                    allowed
                });
        // The built-in chat attaches files through HTML5 dragover/drop. The
        // native handler would swallow those drops (and the native
        // `shell://file-drop` event only reaches `main`), so turn it off
        // there; Tauri documents this as required for HTML5 drag and drop
        // on Windows. Custom windows keep the default.
        if kind == AgentWindowKind::BuiltinChat {
            builder = builder.disable_drag_drop_handler();
        }
        if config.center {
            builder = builder.center();
        }
        builder = builder.resizable(config.resizable);
        if let Err(e) = builder.build() {
            self.state.builtin.lock().unwrap().remove(&window_id);
            return Err(format!("create agent window: {e}"));
        }

        self.state
            .windows
            .lock()
            .unwrap()
            .insert(window_id.clone(), config);

        // Track the window going away on its own (user closes it).
        let state = self.state.clone();
        let closed_id = window_id.clone();
        if let Some(window) = self.app.get_webview_window(&window_id) {
            window.on_window_event(move |event| {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    state.windows.lock().unwrap().remove(&closed_id);
                    state.builtin.lock().unwrap().remove(&closed_id);
                }
            });
        }

        Ok(window_id)
    }

    /// Open the built-in chat window (embedded UI, default size and title).
    /// Returns its window id.
    pub fn open_builtin_chat(&self) -> Result<String, String> {
        self.open_agent_window(AgentWindowConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_targets_the_agent_page() {
        let config = AgentWindowConfig::default();
        assert_eq!(config.url, builtin_chat_url());
        assert!(config.url.contains(EMBEDDED_PREFIX));
        assert!(config.center);
    }

    fn url(raw: &str) -> Url {
        raw.parse().unwrap()
    }

    #[test]
    fn agent_windows_stay_on_the_shell_origin() {
        for allowed in [
            "shell://localhost/__app-ly__/agent-chat",
            "shell://localhost/agent-index.html",
            "shell://localhost/",
            "http://shell.localhost/index.html",
            "https://shell.localhost/__app-ly__/agent-chat",
            "about:blank",
            "about:srcdoc",
        ] {
            assert!(agent_window_url_allowed(&url(allowed)), "{allowed}");
        }
        for refused in [
            "https://example.com/",
            "http://localhost:3000/",
            "http://127.0.0.1/",
            "http://shell.localhost:8080/",
            "http://user@shell.localhost/",
            "shell://evil.com/",
            "shell://localhost:1/",
            "file:///etc/passwd",
            "data:text/html,hi",
            "javascript:alert(1)",
            "tauri://localhost/",
            "about:config",
        ] {
            assert!(!agent_window_url_allowed(&url(refused)), "{refused}");
        }
    }

    #[test]
    fn open_window_accepts_only_shell_pages() {
        let kind = |raw: &str| parse_agent_window_url(raw).map(|(_, kind)| kind);
        assert_eq!(kind(&builtin_chat_url()), Ok(AgentWindowKind::BuiltinChat));
        assert_eq!(
            kind("shell://localhost/agent-index.html"),
            Ok(AgentWindowKind::Custom)
        );
        assert_eq!(kind("shell://localhost/"), Ok(AgentWindowKind::Custom));
        for refused in [
            "https://example.com/",
            "http://shell.localhost/x.html",
            "about:blank",
            "not a url",
            "agent-index.html",
            // Other embedded pages are never openable.
            "shell://localhost/__app-ly__/other",
            "shell://localhost/__app-ly__/",
            "shell://localhost//__app-ly__/x",
        ] {
            assert!(parse_agent_window_url(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn builtin_chat_windows_stay_on_the_chat_page() {
        let chat = AgentWindowKind::BuiltinChat;
        assert!(chat.navigation_allowed(&url(&builtin_chat_url())));
        assert!(chat.navigation_allowed(&url("shell://localhost//__app-ly__/agent-chat")));
        assert!(chat.navigation_allowed(&url("http://shell.localhost/__app-ly__/agent-chat")));
        for refused in [
            "shell://localhost/index.html",
            "shell://localhost/__app-ly__/other",
            "https://example.com/__app-ly__/agent-chat",
            "about:blank",
        ] {
            assert!(!chat.navigation_allowed(&url(refused)), "{refused}");
        }
    }

    #[test]
    fn custom_windows_cannot_reach_embedded_pages() {
        let custom = AgentWindowKind::Custom;
        assert!(custom.navigation_allowed(&url("shell://localhost/index.html")));
        assert!(custom.navigation_allowed(&url("about:blank")));
        for refused in [
            "shell://localhost/__app-ly__/agent-chat",
            "shell://localhost//__app-ly__/agent-chat",
            "http://shell.localhost/__app-ly__/agent-chat",
            "https://example.com/",
        ] {
            assert!(!custom.navigation_allowed(&url(refused)), "{refused}");
        }
    }

    #[test]
    fn only_tracked_agent_windows_can_be_untracked() {
        let state = AgentWindowState::new();
        state
            .windows
            .lock()
            .unwrap()
            .insert("agent-1".into(), AgentWindowConfig::default());
        assert!(state.untrack("main").is_err());
        assert!(state.untrack("shell-window-1").is_err());
        assert!(state.untrack("agent-2").is_err());
        state.builtin.lock().unwrap().insert("agent-1".into());
        assert!(state.untrack("agent-1").is_ok());
        // Closing drops the privilege with the window.
        assert!(state.builtin.lock().unwrap().is_empty());
        assert!(state.untrack("agent-1").is_err());
    }

    #[test]
    fn window_state_lists_and_removes() {
        let state = AgentWindowState::new();
        state
            .windows
            .lock()
            .unwrap()
            .insert("agent-1".into(), AgentWindowConfig::default());
        assert_eq!(state.list(), vec!["agent-1".to_string()]);
        state.windows.lock().unwrap().remove("agent-1");
        assert!(state.list().is_empty());
    }
}
