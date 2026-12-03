//! Tauri commands for the agent JS API (`window.shell.agent`).
//!
//! Pattern 1 only: hosting harnesses through agent-manager. The external
//! agent surface (Pattern 2) lives in `mcp_server` / `mcp_service`.

use crate::agent::agent_window::{AgentWindowConfig, AgentWindowManager, AgentWindowState};
use crate::agent::history::Attachment;
use crate::agent::mcp_service::AppLyMcpService;
use crate::agent::session::{
    discover, isolation_supported, AgentSessionManager, Discovery, IsolateRequest, ResumeOverrides,
    SessionInfo, StartOptions,
};
use crate::agent::tools::{validate_resource_uri, validate_tool_name, JsToolRegistry};
use crate::config::{AgentConfig, HarnessConfig};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, State};

/// Agent state managed by Tauri: one session manager plus the window state.
pub struct AgentCommandState {
    manager: Arc<AgentSessionManager>,
    tools: Arc<JsToolRegistry>,
    window_state: Arc<AgentWindowState>,
    /// The shell init script, injected into agent windows too.
    init_script: String,
    /// Whether the `[mcp]` endpoint is on: the tool registry is shared with
    /// it, so registering tools works with either `[agent]` or `[mcp]`.
    mcp_enabled: bool,
}

impl AgentCommandState {
    pub fn new(
        config: AgentConfig,
        data_root: std::path::PathBuf,
        app: AppHandle,
        init_script: String,
        mcp_enabled: bool,
        builtin_tools: Option<AppLyMcpService>,
    ) -> Self {
        let timeout = Duration::from_millis(config.tool_timeout_ms.unwrap_or(30_000));
        let tools = Arc::new(JsToolRegistry::new(app, timeout));
        let window_state = Arc::new(AgentWindowState::new());
        let mut manager = AgentSessionManager::new(
            config,
            data_root,
            tools.clone(),
            window_state.builtin.clone(),
        );
        // `[agent.security]`: the built-ins hosted harnesses get besides the
        // JS tools.
        if let Some(builtin) = builtin_tools {
            manager = manager.with_builtin_tools(builtin);
        }
        Self {
            manager: Arc::new(manager),
            tools,
            window_state,
            init_script,
            mcp_enabled,
        }
    }

    /// The JS tool/resource registry, shared by Pattern 1 (in-process MCP
    /// to hosted harnesses) and Pattern 2 (the `[mcp]` server).
    pub fn tools(&self) -> Arc<JsToolRegistry> {
        self.tools.clone()
    }

    /// Open the built-in agent chat window from Rust callers (app menu,
    /// keyboard shortcut). The Tauri command below is the JS entry point.
    pub fn open_chat(&self, app: &AppHandle) -> Result<String, String> {
        if !self.manager.is_enabled() {
            return Err("agent hosting is not enabled".to_string());
        }
        AgentWindowManager::new(
            app.clone(),
            self.window_state.clone(),
            self.init_script.clone(),
        )
        .open_builtin_chat()
    }
}

/// Run blocking session work (file I/O, harness spawn, bridge requests)
/// off the main thread.
async fn blocking<T, F>(state: &AgentCommandState, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&AgentSessionManager) -> Result<T, String> + Send + 'static,
{
    let manager = state.manager.clone();
    tauri::async_runtime::spawn_blocking(move || work(&manager))
        .await
        .map_err(|e| format!("agent task: {e}"))?
}

/// Whether agent hosting is enabled at all.
#[tauri::command]
pub fn shell_agent_is_enabled(state: State<'_, AgentCommandState>) -> bool {
    state.manager.is_enabled()
}

/// The one rejection every gated command answers with when there is no
/// usable `[agent]` table.
fn ensure_enabled(state: &AgentCommandState) -> Result<(), String> {
    if state.manager.is_enabled() {
        Ok(())
    } else {
        Err("agent hosting is not enabled".to_string())
    }
}

/// The gate for the tool/resource registry: it serves hosted harnesses
/// (`[agent]`) and external agents (`[mcp]`), so either one enables it.
fn ensure_tools_enabled(state: &AgentCommandState) -> Result<(), String> {
    if state.manager.is_enabled() || state.mcp_enabled {
        Ok(())
    } else {
        Err("tool registration needs an [agent] or [mcp] table in app.toml".to_string())
    }
}

/// The harness registry plus built-in harnesses, with capabilities.
fn harness_report(state: &AgentCommandState) -> Value {
    json!({
        "harnesses": state.manager.list_harnesses(),
        "builtin": state.manager.builtin_harnesses(),
        "supportsIsolation": isolation_supported(),
    })
}

/// The effective `[agent]` configuration.
#[tauri::command]
pub fn shell_agent_config(state: State<'_, AgentCommandState>) -> AgentConfig {
    state.manager.config().clone()
}

/// One-time initialization from JS: reports the harness registry and the
/// harness ids agent-manager supports.
#[tauri::command]
pub fn shell_agent_initialize(state: State<'_, AgentCommandState>) -> Result<Value, String> {
    ensure_enabled(&state)?;
    let mut report = harness_report(&state);
    report["success"] = json!(true);
    Ok(report)
}

/// Register or replace a JS harness entry. `executable` / `env` need
/// `[agent] allowJsHarnessConfig`; config entries cannot be replaced.
#[tauri::command]
pub fn shell_agent_setup_harness(
    state: State<'_, AgentCommandState>,
    config: HarnessConfig,
) -> Result<Value, String> {
    ensure_enabled(&state)?;
    let entry = state.manager.setup_harness(&config)?;
    Ok(json!({ "success": true, "harness": entry }))
}

/// Remove a JS-registered harness (config entries stay).
#[tauri::command]
pub fn shell_agent_remove_harness(
    state: State<'_, AgentCommandState>,
    name: String,
) -> Result<Value, String> {
    ensure_enabled(&state)?;
    let removed = state.manager.remove_harness(&name);
    Ok(json!({ "success": removed, "harness": name }))
}

/// The harness registry: config entries plus JS-registered ones.
#[tauri::command]
pub fn shell_agent_list_harnesses(state: State<'_, AgentCommandState>) -> Result<Value, String> {
    Ok(harness_report(&state))
}

/// Register a tool from JS. The handler stays in JS — in the window that
/// registers it — and tool calls are delivered back to that window only.
/// A name another live window owns is refused.
#[tauri::command]
pub fn shell_agent_register_tool(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    tool: Value,
) -> Result<Value, String> {
    ensure_tools_enabled(&state)?;
    let name = tool
        .get("name")
        .and_then(Value::as_str)
        .ok_or("tool must have a name")?;
    validate_tool_name(name)?;
    let description = tool
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let input_schema = crate::agent::mcp::object_schema(tool.get("inputSchema").cloned());
    let registered = state
        .tools
        .register_tool(name, description, input_schema, window.label())?;
    Ok(json!({ "success": true, "tool": registered }))
}

/// Remove a registered tool, when the calling window owns it.
#[tauri::command]
pub fn shell_agent_unregister_tool(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    name: String,
) -> Result<Value, String> {
    ensure_tools_enabled(&state)?;
    let removed = state.tools.unregister_tool(&name, window.label());
    Ok(json!({ "success": removed, "tool": name }))
}

/// The registered tool definitions.
#[tauri::command]
pub fn shell_agent_list_tools(state: State<'_, AgentCommandState>) -> Result<Value, String> {
    ensure_tools_enabled(&state)?;
    Ok(json!({ "tools": state.tools.list_tools() }))
}

/// Register a resource from JS; the harness reads it through the
/// built-in `app_read_resource` tool.
#[tauri::command]
pub fn shell_agent_register_resource(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    resource: Value,
) -> Result<Value, String> {
    ensure_tools_enabled(&state)?;
    let uri = resource
        .get("uri")
        .and_then(Value::as_str)
        .ok_or("resource must have a uri")?;
    validate_resource_uri(uri)?;
    let name = resource.get("name").and_then(Value::as_str).unwrap_or(uri);
    let description = resource
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mime_type = resource
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("application/json");
    let registered =
        state
            .tools
            .register_resource(uri, name, description, mime_type, window.label())?;
    Ok(json!({ "success": true, "resource": registered }))
}

/// Remove a registered resource, when the calling window owns it.
#[tauri::command]
pub fn shell_agent_unregister_resource(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    uri: String,
) -> Result<Value, String> {
    ensure_tools_enabled(&state)?;
    let removed = state.tools.unregister_resource(&uri, window.label());
    Ok(json!({ "success": removed, "resource": uri }))
}

/// The registered resource definitions.
#[tauri::command]
pub fn shell_agent_list_resources(state: State<'_, AgentCommandState>) -> Result<Value, String> {
    ensure_tools_enabled(&state)?;
    Ok(json!({ "resources": state.tools.list_resources() }))
}

/// Start a harness session. Returns its session info; events follow on
/// `shell://agent-event`. Off the main thread: it provisions and spawns the
/// harness.
#[tauri::command]
pub async fn shell_agent_start(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
    window: tauri::WebviewWindow,
    request: Value,
) -> Result<SessionInfo, String> {
    ensure_enabled(&state)?;
    let harness = request
        .get("harness")
        .and_then(Value::as_str)
        .ok_or("harness is required")?;
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .map(String::from);
    let instructions = request
        .get("instructions")
        .and_then(Value::as_str)
        .map(String::from);
    let isolate = IsolateRequest::from_value(request.get("isolate"))?;
    let permission_mode = request
        .get("permissionMode")
        .and_then(Value::as_str)
        .map(String::from);
    let thinking = match request.get("thinking") {
        None | Some(Value::Null) => None,
        Some(Value::String(level)) => Some(level.clone()),
        Some(_) => return Err("thinking must be a string".to_string()),
    };
    let harness = harness.to_string();
    let caller = window.label().to_string();
    let options = StartOptions {
        model,
        instructions,
        isolate,
        permission_mode,
        thinking,
    };
    blocking(&state, move |manager| {
        manager.start_session(&app, &caller, &harness, options)
    })
    .await
}

// Session control (stop / send / cancel / answerPermission) and listing
// are bound to the window that started the session, plus the built-in chat
// windows (by label, assigned when the chat opens); any other window —
// including a custom `openWindow` agent window — sees "no agent session".

/// End a session (graceful shutdown, kill as backstop).
#[tauri::command]
pub fn shell_agent_stop(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
    window: tauri::WebviewWindow,
    session_id: String,
) -> Result<(), String> {
    state
        .manager
        .stop_session(&app, window.label(), &session_id)
}

/// The live sessions the calling window may drive.
#[tauri::command]
pub fn shell_agent_list_sessions(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
) -> Result<Vec<SessionInfo>, String> {
    Ok(state.manager.list_sessions(window.label()))
}

/// Send one prompt turn: text plus optional files
/// (`[{ name, mime, data: base64 }]`, at most 10 files / 10 MB in total).
/// Off the main thread: attachments are decoded and written to disk.
#[tauri::command]
pub async fn shell_agent_send(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    session_id: String,
    text: Option<String>,
    files: Option<Vec<Attachment>>,
) -> Result<(), String> {
    let caller = window.label().to_string();
    blocking(&state, move |manager| {
        manager.send_prompt(
            &caller,
            &session_id,
            text.as_deref().unwrap_or(""),
            files.as_deref().unwrap_or(&[]),
        )
    })
    .await
}

/// Change a harness-advertised config option on a live session. Off the
/// main thread: an ACP bridge waits for the agent's answer.
#[tauri::command]
pub async fn shell_agent_set_config_option(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    session_id: String,
    config_id: String,
    value: Value,
) -> Result<(), String> {
    let caller = window.label().to_string();
    blocking(&state, move |manager| {
        manager.set_config_option(&caller, &session_id, &config_id, &value)
    })
    .await
}

/// Run one discovery off the main thread (it spawns the harness CLI).
async fn run_discovery(
    state: &AgentCommandState,
    harness: &str,
    what: Discovery,
) -> Result<Value, String> {
    ensure_enabled(state)?;
    let harness_id = state.manager.startable_harness_id(harness)?;
    let cache = state.manager.discovery_cache();
    tauri::async_runtime::spawn_blocking(move || discover(&cache, &harness_id, what))
        .await
        .map_err(|e| format!("model discovery: {e}"))?
}

/// The models a harness offers: `[{ id, description, default }]`. Spawns
/// the harness CLI on first use (cached for the process lifetime).
#[tauri::command]
pub async fn shell_agent_list_models(
    state: State<'_, AgentCommandState>,
    harness: String,
) -> Result<Value, String> {
    run_discovery(&state, &harness, Discovery::Models).await
}

/// The thinking levels per model:
/// `{ models: { <model>: { levels: [{ value, label, description }], defaultLevel } } }`.
#[tauri::command]
pub async fn shell_agent_list_thinking(
    state: State<'_, AgentCommandState>,
    harness: String,
) -> Result<Value, String> {
    run_discovery(&state, &harness, Discovery::Thinking).await
}

/// Stored sessions the calling window may see, most recent first.
#[tauri::command]
pub fn shell_agent_list_history(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
) -> Result<Vec<Value>, String> {
    ensure_enabled(&state)?;
    Ok(state.manager.list_history(window.label()))
}

/// A stored session's events, as the `{ sessionId, event }` envelopes
/// `onUpdate` delivers. Off the main thread (reads the whole transcript).
#[tauri::command]
pub async fn shell_agent_read_transcript(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    session_id: String,
) -> Result<Vec<Value>, String> {
    ensure_enabled(&state)?;
    let caller = window.label().to_string();
    blocking(&state, move |manager| {
        manager.read_transcript(&caller, &session_id)
    })
    .await
}

/// Continue a stored session under its own id. Off the main thread: it
/// provisions and spawns the harness, and may wait for a stopped run's
/// event pump.
#[tauri::command]
pub async fn shell_agent_resume(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
    window: tauri::WebviewWindow,
    session_id: String,
    overrides: Option<Value>,
) -> Result<SessionInfo, String> {
    ensure_enabled(&state)?;
    let caller = window.label().to_string();
    let overrides = ResumeOverrides::from_value(overrides.as_ref())?;
    blocking(&state, move |manager| {
        manager.resume_session(&app, &caller, &session_id, overrides)
    })
    .await
}

/// Stop (when live) and delete a stored session. Off the main thread: it
/// waits for the run's event pump and removes directories.
#[tauri::command]
pub async fn shell_agent_delete(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
    window: tauri::WebviewWindow,
    session_id: String,
) -> Result<bool, String> {
    ensure_enabled(&state)?;
    let caller = window.label().to_string();
    blocking(&state, move |manager| {
        manager.delete_session(&app, &caller, &session_id)
    })
    .await
}

/// Cancel the turn in flight; the session survives.
#[tauri::command]
pub fn shell_agent_cancel(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    session_id: String,
) -> Result<(), String> {
    state.manager.cancel_turn(window.label(), &session_id)
}

/// Answer a pending permission request. `option_id: null` cancels.
#[tauri::command]
pub fn shell_agent_answer_permission(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    session_id: String,
    request_id: String,
    option_id: Option<String>,
    updated_input: Option<Value>,
) -> Result<(), String> {
    state.manager.answer_permission(
        window.label(),
        &session_id,
        &request_id,
        option_id,
        updated_input,
    )
}

/// A JS handler's answer to a tool call. Only the window the call was
/// delivered to can resolve it.
#[tauri::command]
pub fn shell_agent_tool_result(
    state: State<'_, AgentCommandState>,
    window: tauri::WebviewWindow,
    request_id: String,
    result: Option<Value>,
    error: Option<String>,
) -> Result<bool, String> {
    let answer = match (error, result) {
        (Some(message), _) => Err(message),
        (None, Some(result)) => Ok(result),
        (None, None) => Ok(Value::Null),
    };
    Ok(state
        .tools
        .resolve_tool_result(&request_id, window.label(), answer))
}

/// Open a separate agent chat window.
#[tauri::command]
pub fn shell_agent_window_open(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
    config: Option<AgentWindowConfig>,
) -> Result<String, String> {
    ensure_enabled(&state)?;
    let config = config.unwrap_or_default();
    let manager =
        AgentWindowManager::new(app, state.window_state.clone(), state.init_script.clone());
    manager.open_agent_window(config)
}

/// Open the built-in agent chat window (embedded UI). Used by the menu item,
/// the keyboard shortcut, and `shell.agent.openChat()`.
#[tauri::command]
pub fn shell_agent_chat_open(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
) -> Result<String, String> {
    ensure_enabled(&state)?;
    state.open_chat(&app)
}

/// Close an agent chat window. Only windows this API opened (tracked
/// `agent-*` windows) can be closed — never `main` or a child window.
#[tauri::command]
pub fn shell_agent_window_close(
    state: State<'_, AgentCommandState>,
    app: AppHandle,
    window_id: String,
) -> Result<(), String> {
    state.window_state.remove(&app, &window_id)
}

/// The open agent chat windows.
#[tauri::command]
pub fn shell_agent_window_list(state: State<'_, AgentCommandState>) -> Result<Vec<String>, String> {
    Ok(state.window_state.list())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_config_parses() {
        let config: HarnessConfig = serde_json::from_value(json!({
            "name": "claude",
            "executable": "/usr/local/bin/claude",
            "env": { "KEY": "value" },
        }))
        .unwrap();
        assert_eq!(config.name, "claude");
        assert_eq!(config.executable.as_deref(), Some("/usr/local/bin/claude"));
        assert_eq!(config.env.unwrap()["KEY"], "value");
        assert!(config.native_config.is_none());
    }

    /// shell-agent.js sends `nativeConfig: null` when the page omits it;
    /// that must stay unset so the per-harness default applies.
    #[test]
    fn harness_config_null_native_config_is_unset() {
        let config: HarnessConfig = serde_json::from_value(json!({
            "name": "codex",
            "executable": null,
            "env": {},
            "nativeConfig": null,
        }))
        .unwrap();
        assert!(config.native_config.is_none());
        let config: HarnessConfig =
            serde_json::from_value(json!({ "name": "codex", "nativeConfig": false })).unwrap();
        assert_eq!(config.native_config, Some(false));
    }

    #[test]
    fn agent_config_defaults_are_permissive() {
        let config: AgentConfig = toml::from_str("").unwrap();
        assert!(config.enabled.is_none());
        assert!(config.isolate.is_none());
        assert!(config.harnesses.is_none());
    }
}
