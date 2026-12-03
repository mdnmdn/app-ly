//! MCP Service implementation for app-ly
//!
//! This module implements the McpService trait for app-ly,
//! exposing all app-ly features as MCP tools and resources for external agents.
//!
//! External agents can use MCP to:
//! - Control windows (size, position, reload, etc.)
//! - Execute file operations (read, write, delete)
//! - Run database queries
//! - Execute allowed commands
//! - Access clipboard
//! - Show notifications
//! - Make HTTP requests
//! - Get screen information
//! - And more...

use super::mcp::{
    McpError, McpInitializeRequest, McpInitializeResponse, McpResource, McpResourceContent,
    McpResourceReadResponse, McpServerCapabilities, McpServerInfo, McpTool, McpToolCallResponse,
};
use super::security::{is_element_interaction_tool, SecurityValidator};
use super::tools::JsToolRegistry;
use crate::commands::{
    list_windows, open_window, shell_close_window, shell_get_screen_at, shell_get_screens,
    shell_get_window_body, shell_get_window_position, shell_get_window_size, shell_minimize_window,
    shell_toggle_devtools, OpenWindowOptions, ShellState,
};
use crate::config::{AgentConfig, CommandEntry, McpConfig};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager};

/// The answer every page tool gives without a window (headless
/// `--mcp-server`, CLI gateway). Page tools are also left out of
/// `tools/list` there.
pub const REQUIRES_WINDOW: &str =
    "this tool requires the app window; the headless MCP server (--mcp-server) has no webview — run the GUI app with an [mcp] table instead";

/// Tools that drive a native window or display: left out of `tools/list`
/// when there is no window (headless), like the page tools.
const WINDOW_TOOLS: &[&str] = &[
    "refresh_window",
    "get_window_size",
    "set_window_size",
    "get_window_position",
    "set_window_position",
    "minimize_window",
    "toggle_devtools",
    "open_window",
    "close_window",
    "list_windows",
    "get_screens",
    "get_screen_at",
];

/// Default budget for one page tool evaluation.
const PAGE_TOOL_TIMEOUT_MS: u64 = 30_000;
/// Upper bound on a page tool's `timeoutMs`: a larger value is clamped.
const PAGE_TOOL_MAX_TIMEOUT_MS: u64 = 120_000;
/// Label prefix of the agent chat windows, which page tools may not target.
/// This alone does not keep an external agent away from the hosted
/// harness: `eval_window` on `main` runs with the full `window.shell`,
/// `shell.agent.*` included, so `allowElementInteraction` equals full app
/// privilege. What bounds it is the token the server demands before it
/// serves page tools at all (`mcp_server::check_page_tools_need_token`) and
/// `navigate` refusing the built-in chat UI (`check_navigate_url`).
const AGENT_WINDOW_PREFIX: &str = "agent-";

/// Minimum spacing between two `show_notification` calls; a faster caller
/// gets an error instead of a desktop full of notifications.
const NOTIFICATION_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// App-ly MCP Service
/// Implements McpService trait to expose app-ly features to external agents via MCP
#[derive(Clone)]
pub struct AppLyMcpService {
    /// Tauri app handle for accessing window and other APIs
    app_handle: Option<AppHandle>,
    /// Security validator
    security: SecurityValidator,
    /// Data root directory
    data_root: PathBuf,
    /// Contents directory
    contents_dir: PathBuf,
    /// Directory holding app.toml (cwd base for `[[allowedCommands]]`),
    /// used when commands run without the GUI's process state.
    config_dir: Option<PathBuf>,
    /// Allowed commands from config
    allowed_commands: Vec<CommandEntry>,
    /// Agent configuration
    agent_config: Option<AgentConfig>,
    /// MCP configuration (for backward compatibility)
    mcp_config: Option<McpConfig>,
    /// Tools/resources registered from JS (`shell.tools.register`), shared
    /// with Pattern 1. Absent headless: no webview, no app tools.
    app_tools: Option<Arc<JsToolRegistry>>,
    /// `showDevMenu`: `toggle_devtools` is served only when it is on.
    /// Default false (refused) until the GUI passes it in.
    dev_menu: bool,
    /// When the last `show_notification` was shown (rate limit).
    last_notification: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
}

/// The tool definitions app-ly serves, before gating.
fn builtin_tools() -> Vec<McpTool> {
    let window_param = json!({
        "type": "string",
        "description": "Window label; default \"main\""
    });
    vec![
        // Window control tools
        McpTool::new("refresh_window", "Refresh the main application window"),
        McpTool::new("get_window_size", "Get the current window dimensions"),
        McpTool::new("set_window_size", "Set the window dimensions").with_schema(json!({
            "type": "object",
            "properties": {
                "width": { "type": "number" },
                "height": { "type": "number" }
            },
            "required": ["width", "height"]
        })),
        McpTool::new("get_window_position", "Get the current window position"),
        McpTool::new("set_window_position", "Set the window position").with_schema(json!({
            "type": "object",
            "properties": {
                "x": { "type": "number" },
                "y": { "type": "number" }
            },
            "required": ["x", "y"]
        })),
        McpTool::new("minimize_window", "Minimize the application window"),
        McpTool::new("toggle_devtools", "Toggle the developer tools"),
        McpTool::new(
            "open_window",
            "Open an http(s) URL in a new managed child window (target \"window\", default; returns its id) or in the system browser (target \"browser\"; id is null)",
        )
        .with_schema(json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "title": { "type": "string" },
                "width": { "type": "number" },
                "height": { "type": "number" },
                "target": { "type": "string", "enum": ["window", "browser"] },
                "popups": {
                    "type": "string",
                    "enum": ["window", "browser", "deny"],
                    "description": "What the window does with window.open / target=_blank: open a managed child window (default), the system browser, or refuse"
                }
            },
            "required": ["url"]
        })),
        McpTool::new(
            "list_windows",
            "List the main window and every managed child window (opened windows and their popups): id, url, title, openerId, popup",
        ),
        McpTool::new("close_window", "Close a window").with_schema(json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" }
            },
            "required": ["id"]
        })),
        // Page interaction tools (gated by allowElementInteraction, GUI only)
        McpTool::new(
            "get_window_body",
            "Get the visible text (document.body.innerText) of a window",
        )
        .with_schema(json!({
            "type": "object",
            "properties": { "window": window_param }
        })),
        McpTool::new("navigate", "Navigate a window to a URL or route").with_schema(json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "window": window_param
            },
            "required": ["url"]
        })),
        McpTool::new(
            "eval_window",
            "Run JavaScript in the app page and return its JSON result. The script is the body of an async function: use `return` (and `await`); `args` are available as arguments[0..n]. window.shell is in scope.",
        )
        .with_schema(json!({
            "type": "object",
            "properties": {
                "script": { "type": "string", "description": "Async function body, e.g. \"return document.title\"" },
                "args": { "type": "array", "description": "Arguments passed to the script" },
                "window": window_param,
                "timeoutMs": { "type": "number" }
            },
            "required": ["script"]
        })),
        McpTool::new(
            "query_elements",
            "Find elements by CSS selector; returns tag, text, attributes, value, visibility, enabled state and rect for each",
        )
        .with_schema(json!({
            "type": "object",
            "properties": {
                "selector": { "type": "string" },
                "limit": { "type": "number", "description": "Max elements returned (default 50)" },
                "window": window_param
            },
            "required": ["selector"]
        })),
        McpTool::new(
            "click_element",
            "Click the element matching a CSS selector (full pointer event sequence)",
        )
        .with_schema(json!({
            "type": "object",
            "properties": {
                "selector": { "type": "string" },
                "index": { "type": "number", "description": "Which match to click (default 0)" },
                "window": window_param
            },
            "required": ["selector"]
        })),
        McpTool::new(
            "fill_element",
            "Replace the value of an input, textarea, select or contenteditable element matching a CSS selector, firing input/change events",
        )
        .with_schema(json!({
            "type": "object",
            "properties": {
                "selector": { "type": "string" },
                "value": { "type": "string" },
                "index": { "type": "number", "description": "Which match to fill (default 0)" },
                "window": window_param
            },
            "required": ["selector", "value"]
        })),
        // File tools
        McpTool::new("read_file", "Read a file from the data directory").with_schema(json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "required": ["name"]
        })),
        McpTool::new("write_file", "Write a file to the data directory").with_schema(json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "contents": { "type": "string" }
            },
            "required": ["name", "contents"]
        })),
        McpTool::new("delete_file", "Delete a file from the data directory").with_schema(json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "required": ["name"]
        })),
        McpTool::new("list_files", "List files in the data directory"),
        // Command execution
        McpTool::new("execute_command", "Execute an allowed command").with_schema(json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "args": { "type": "array", "items": { "type": "string" } },
                "timeoutMs": { "type": "number" }
            },
            "required": ["name"]
        })),
        McpTool::new("list_commands", "List all allowed commands"),
        // Database operations
        McpTool::new("db_query", "Execute a SQL query").with_schema(json!({
            "type": "object",
            "properties": {
                "dbName": { "type": "string" },
                "query": { "type": "string" },
                "params": { "type": "array" }
            },
            "required": ["dbName", "query"]
        })),
        McpTool::new("db_execute", "Execute a SQL statement").with_schema(json!({
            "type": "object",
            "properties": {
                "dbName": { "type": "string" },
                "query": { "type": "string" },
                "params": { "type": "array" }
            },
            "required": ["dbName", "query"]
        })),
        McpTool::new("db_close", "Close a database connection").with_schema(json!({
            "type": "object",
            "properties": {
                "dbName": { "type": "string" }
            }
        })),
        // Clipboard operations
        McpTool::new("read_clipboard", "Read from the clipboard"),
        McpTool::new("write_clipboard", "Write text to the clipboard").with_schema(json!({
            "type": "object",
            "properties": {
                "text": { "type": "string" }
            },
            "required": ["text"]
        })),
        // Notification
        McpTool::new("show_notification", "Show a desktop notification").with_schema(json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "body": { "type": "string" }
            },
            "required": ["title", "body"]
        })),
        // Logging
        McpTool::new("log", "Write to the application log").with_schema(json!({
            "type": "object",
            "properties": {
                "message": { "type": "string" },
                "level": { "type": "string", "enum": ["debug", "info", "warn", "error"] }
            },
            "required": ["message"]
        })),
        // HTTP operations
        McpTool::new("http_fetch", "Make an HTTP request").with_schema(json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "method": { "type": "string" },
                "headers": { "type": "object" },
                "body": { "type": "string" }
            },
            "required": ["url"]
        })),
        // Screen information
        McpTool::new("get_screens", "Get display information"),
        McpTool::new("get_screen_at", "Get the screen at a specific position").with_schema(json!({
            "type": "object",
            "properties": {
                "x": { "type": "number" },
                "y": { "type": "number" }
            },
            "required": ["x", "y"]
        })),
        // Settings
        McpTool::new("get_settings", "Get application settings"),
        McpTool::new("get_config", "Get application configuration"),
    ]
}

/// The `app://` resources app-ly serves itself — the uris a JS-registered
/// resource may not take.
const BUILTIN_RESOURCES: &[&str] = &[
    "app://settings",
    "app://screens",
    "app://window",
    "app://commands",
    "app://files",
    "app://config",
];

/// Whether `uri` is one of app-ly's built-in resources.
pub fn is_builtin_resource(uri: &str) -> bool {
    BUILTIN_RESOURCES.contains(&uri)
}

/// Whether `name` is one of app-ly's built-in MCP tools — the names a
/// JS-registered tool may not take.
pub fn is_builtin_tool(name: &str) -> bool {
    is_element_interaction_tool(name) || builtin_tools().iter().any(|tool| tool.name == name)
}

impl AppLyMcpService {
    /// Create a new AppLyMcpService
    pub fn new(
        security: SecurityValidator,
        data_root: PathBuf,
        contents_dir: PathBuf,
        allowed_commands: Vec<CommandEntry>,
    ) -> Self {
        Self {
            app_handle: None,
            security,
            data_root,
            contents_dir,
            config_dir: None,
            allowed_commands,
            agent_config: None,
            mcp_config: None,
            app_tools: None,
            dev_menu: false,
            last_notification: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// `path` as reported to external agents: relative to the app.toml
    /// directory when it lies inside it (the form app.toml uses), else just
    /// its last component. Absolute paths would reveal the user's home
    /// layout for no benefit; file tools take bare names anyway.
    fn display_path(&self, path: &std::path::Path) -> String {
        let relative = self
            .config_dir
            .as_ref()
            .and_then(|dir| path.strip_prefix(dir).ok())
            .map(|rest| {
                if rest.as_os_str().is_empty() {
                    ".".to_string()
                } else {
                    rest.display().to_string()
                }
            });
        relative.unwrap_or_else(|| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    }

    /// Set the Tauri app handle
    pub fn with_app_handle(mut self, app_handle: AppHandle) -> Self {
        self.app_handle = Some(app_handle);
        self
    }

    /// Set the agent configuration
    pub fn with_agent_config(mut self, config: AgentConfig) -> Self {
        self.agent_config = Some(config);
        self
    }

    /// Set the MCP configuration
    pub fn with_mcp_config(mut self, config: McpConfig) -> Self {
        self.mcp_config = Some(config);
        self
    }

    /// The directory holding app.toml, for running commands headless.
    pub fn with_config_dir(mut self, config_dir: PathBuf) -> Self {
        self.config_dir = Some(config_dir);
        self
    }

    /// Serve the JS tool registry (shared with Pattern 1) to external
    /// agents, under `[mcp.security] allowAppTools`.
    pub fn with_app_tools(mut self, registry: Arc<JsToolRegistry>) -> Self {
        self.app_tools = Some(registry);
        self
    }

    /// The app's `showDevMenu`: without it `toggle_devtools` is neither
    /// listed nor callable, whatever `allowElementInteraction` says.
    pub fn with_dev_menu(mut self, show_dev_menu: bool) -> Self {
        self.dev_menu = show_dev_menu;
        self
    }

    /// The JS registry, when app tools are both present and allowed.
    fn served_app_tools(&self) -> Option<&Arc<JsToolRegistry>> {
        self.app_tools
            .as_ref()
            .filter(|_| self.security.allows_app_tools())
    }

    /// Whether `uri` is a JS-registered resource served to external agents.
    pub fn is_app_resource(&self, uri: &str) -> bool {
        self.served_app_tools()
            .is_some_and(|registry| registry.get_resource(uri).is_some())
    }

    /// Get all available tools for MCP: the built-ins (page tools only when
    /// allowed and a window exists; fetch, clipboard, database and window
    /// management only when their `[mcp.security]` gate is on), then app
    /// tools when allowed.
    pub fn get_tools(&self) -> Vec<McpTool> {
        self.tools_for(self.app_handle.is_some())
    }

    /// `get_tools` as served with (`windowed`, GUI) or without a window.
    pub(crate) fn tools_for(&self, windowed: bool) -> Vec<McpTool> {
        let page_tools = windowed && self.security.allows_element_interaction();
        let mut tools: Vec<McpTool> = builtin_tools()
            .into_iter()
            .filter(|tool| page_tools || !is_element_interaction_tool(&tool.name))
            .filter(|tool| windowed || !WINDOW_TOOLS.contains(&tool.name.as_str()))
            .filter(|tool| self.security.allows_tool(&tool.name))
            .filter(|tool| self.dev_menu || tool.name != "toggle_devtools")
            .collect();
        if let Some(registry) = self.served_app_tools() {
            tools.extend(registry.list_tools().into_iter().map(|tool| McpTool {
                name: tool.name,
                description: Some(tool.description).filter(|d| !d.is_empty()),
                input_schema: super::mcp::object_schema(Some(tool.input_schema)),
            }));
        }
        tools
    }

    /// Get all available resources for MCP
    pub fn get_resources(&self) -> Vec<McpResource> {
        let mut resources = vec![McpResource::new("app://settings")
            .with_name("settings")
            .with_description("Application settings")
            .with_mime_type("application/json")];
        if self.app_handle.is_some() {
            resources.push(
                McpResource::new("app://screens")
                    .with_name("screens")
                    .with_description("Display information")
                    .with_mime_type("application/json"),
            );
            resources.push(
                McpResource::new("app://window")
                    .with_name("window")
                    .with_description("Current window state")
                    .with_mime_type("application/json"),
            );
        }
        resources.extend([
            McpResource::new("app://commands")
                .with_name("commands")
                .with_description("Allowed commands")
                .with_mime_type("application/json"),
            McpResource::new("app://files")
                .with_name("files")
                .with_description("Data directory file listing")
                .with_mime_type("application/json"),
            McpResource::new("app://config")
                .with_name("config")
                .with_description("Application configuration")
                .with_mime_type("application/json"),
        ]);
        if let Some(registry) = self.served_app_tools() {
            for resource in registry
                .list_resources()
                .into_iter()
                .filter(|resource| !is_builtin_resource(&resource.uri))
            {
                let mut entry = McpResource::new(resource.uri)
                    .with_name(resource.name)
                    .with_mime_type(resource.mime_type);
                if !resource.description.is_empty() {
                    entry = entry.with_description(resource.description);
                }
                resources.push(entry);
            }
        }
        resources
    }

    /// Dispatch one built-in tool. `None` means no built-in has this name.
    async fn call_builtin(
        &self,
        name: &str,
        args: &HashMap<String, Value>,
    ) -> Option<Result<McpToolCallResponse, McpError>> {
        Some(match name {
            // Window control
            "refresh_window" => self.handle_refresh_window().await,
            "get_window_size" => self.handle_get_window_size().await,
            "set_window_size" => self.handle_set_window_size(args).await,
            "get_window_position" => self.handle_get_window_position().await,
            "set_window_position" => self.handle_set_window_position(args).await,
            "minimize_window" => self.handle_minimize_window().await,
            "toggle_devtools" => self.handle_toggle_devtools().await,
            "open_window" => self.handle_open_window(args).await,
            "close_window" => self.handle_close_window(args).await,
            "list_windows" => self.handle_list_windows().await,

            // Page interaction
            "get_window_body" => self.handle_get_window_body(args).await,
            "navigate" => self.handle_navigate(args).await,
            "eval_window" => self.handle_eval_window(args).await,
            "query_elements" => self.handle_query_elements(args).await,
            "click_element" => self.handle_click_element(args).await,
            "fill_element" => self.handle_fill_element(args).await,

            // File operations
            "read_file" => self.handle_read_file(args).await,
            "write_file" => self.handle_write_file(args).await,
            "delete_file" => self.handle_delete_file(args).await,
            "list_files" => self.handle_list_files().await,

            // Command execution
            "execute_command" => self.handle_execute_command(args).await,
            "list_commands" => self.handle_list_commands().await,

            // Database operations
            "db_query" => self.handle_db_query(args).await,
            "db_execute" => self.handle_db_execute(args).await,
            "db_close" => self.handle_db_close(args).await,

            // Clipboard operations
            "read_clipboard" => self.handle_read_clipboard().await,
            "write_clipboard" => self.handle_write_clipboard(args).await,

            // Notification
            "show_notification" => self.handle_show_notification(args).await,

            // Logging
            "log" => self.handle_log(args).await,

            // HTTP operations
            "http_fetch" => self.handle_http_fetch(args).await,

            // Screen information
            "get_screens" => self.handle_get_screens().await,
            "get_screen_at" => self.handle_get_screen_at(args).await,

            // Settings
            "get_settings" => self
                .handle_get_settings()
                .await
                .map(|result| McpToolCallResponse::new().with_data(result)),
            "get_config" => self
                .handle_get_config()
                .await
                .map(|result| McpToolCallResponse::new().with_data(result)),

            _ => return None,
        })
    }

    /// Call one JS-registered tool through the shared registry's pending-call
    /// round trip, off the async runtime (the wait blocks).
    async fn call_app_tool(
        &self,
        registry: Arc<JsToolRegistry>,
        name: &str,
        args: HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        self.security
            .validate_app_tool(name)
            .map_err(McpError::internal_error)?;
        let name = name.to_string();
        let arguments = Value::Object(args.into_iter().collect());
        let outcome = tokio::task::spawn_blocking(move || registry.call_js_tool(&name, arguments))
            .await
            .map_err(|e| McpError::internal_error(format!("app tool task: {e}")))?;
        outcome
            .map(|value| McpToolCallResponse::new().with_data(value))
            .map_err(|e| McpError::internal_error(e.to_string()))
    }
}

#[async_trait::async_trait]
impl super::mcp::McpService for AppLyMcpService {
    /// Get server info
    fn server_info(&self) -> McpServerInfo {
        McpServerInfo::new("app-ly", env!("CARGO_PKG_VERSION"))
            .with_capabilities(McpServerCapabilities {
                tools: true,
                resources: true,
                prompts: false,
            })
            .with_instructions("app-ly MCP server: tools and resources of a running app-ly desktop app (files in its data directory, allowlisted commands, SQLite databases, windows, and tools the app registers).")
    }

    /// Get the list of available tools
    fn tools(&self) -> Vec<McpTool> {
        self.get_tools()
    }

    /// Get the list of available resources
    fn resources(&self) -> Vec<McpResource> {
        self.get_resources()
    }

    /// Call a tool. Unknown names are a protocol error (-32602, per the
    /// spec); a refused or failed call is an in-band `isError` result the
    /// model can read.
    async fn call_tool(
        &self,
        name: &str,
        args: HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        // With `allowAppTools` off an app tool is indistinguishable from an
        // unknown one: same -32602, so its existence does not leak.
        let app_tool = self
            .served_app_tools()
            .filter(|registry| !is_builtin_tool(name) && registry.has_tool(name))
            .cloned();
        if !is_builtin_tool(name) && app_tool.is_none() {
            return Err(McpError::invalid_params(format!("Unknown tool: {name}")));
        }

        let args_value = Value::Object(args.clone().into_iter().collect());
        if let Err(message) = self.security.validate_tool_call(name, &args_value) {
            return Ok(McpToolCallResponse::error(message));
        }

        let result = match app_tool {
            Some(registry) => self.call_app_tool(registry, name, args).await,
            None => match self.call_builtin(name, &args).await {
                Some(result) => result,
                None => Err(McpError::invalid_params(format!("Unknown tool: {name}"))),
            },
        };
        match result {
            Ok(response) => Ok(response),
            Err(error) => Ok(McpToolCallResponse::error(error.message)),
        }
    }

    /// Read a resource
    async fn read_resource(&self, uri: &str) -> Result<McpResourceReadResponse, McpError> {
        // Built-in uris always answer from app-ly itself; registration
        // refuses them too, this is the backstop.
        if let Some(registry) = self
            .served_app_tools()
            .filter(|_| !is_builtin_resource(uri))
            .cloned()
        {
            if let Some(resource) = registry.get_resource(uri) {
                let target = uri.to_string();
                let value = tokio::task::spawn_blocking(move || registry.read_js_resource(&target))
                    .await
                    .map_err(|e| McpError::internal_error(format!("app resource task: {e}")))?
                    .map_err(|e| McpError::internal_error(e.to_string()))?;
                let text = match value {
                    Value::String(text) => text,
                    other => json_text(&other)?,
                };
                return Ok(McpResourceReadResponse {
                    contents: vec![McpResourceContent {
                        uri: uri.to_string(),
                        mime_type: Some(resource.mime_type),
                        text,
                    }],
                });
            }
        }

        self.security
            .validate_resource_access(uri)
            .map_err(McpError::invalid_params)?;

        let value = match uri {
            "app://settings" => self.handle_get_settings().await?,
            "app://screens" => self.handle_get_screens().await?.data(),
            "app://window" => self.handle_get_window_state().await?,
            "app://commands" => self.handle_list_commands().await?.data(),
            "app://files" => self.handle_list_files().await?.data(),
            "app://config" => self.handle_get_config().await?,
            _ => {
                return Err(McpError::resource_not_found(format!(
                    "Unknown resource: {uri}"
                )))
            }
        };
        Ok(McpResourceReadResponse {
            contents: vec![McpResourceContent {
                uri: uri.to_string(),
                mime_type: Some("application/json".to_string()),
                text: json_text(&value)?,
            }],
        })
    }

    /// Handle initialize request. The server answers the protocol version
    /// it negotiates (see `mcp_server`); this fills in the rest.
    async fn initialize(
        &self,
        request: McpInitializeRequest,
    ) -> Result<McpInitializeResponse, McpError> {
        let info = self.server_info();
        Ok(McpInitializeResponse {
            protocol_version: super::mcp::negotiate_protocol_version(
                request.protocol_version.as_deref(),
            )
            .to_string(),
            capabilities: info.capabilities.to_wire(),
            server_info: super::mcp::McpClientInfo {
                name: info.name,
                version: info.version,
            },
            instructions: info.instructions,
        })
    }
}

// Implementation of tool handlers for AppLyMcpService

/// Serialize a resource's content as resource text: the JSON of the real
/// data, so a resource read carries the data and not a summary.
fn json_text<T: serde::Serialize>(value: &T) -> Result<String, McpError> {
    serde_json::to_string(value)
        .map_err(|e| McpError::internal_error(format!("encode resource content: {e}")))
}

impl AppLyMcpService {
    /// One required string argument.
    fn string_arg(args: &HashMap<String, Value>, key: &str) -> Result<String, McpError> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                McpError::invalid_params(format!("Missing or invalid '{key}' parameter"))
            })
    }

    /// One optional JSON array argument (bind params).
    fn value_array_arg(args: &HashMap<String, Value>, key: &str) -> Option<Vec<Value>> {
        args.get(key).and_then(Value::as_array).cloned()
    }

    async fn handle_refresh_window(&self) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            if let Some(window) = app.get_webview_window("main") {
                if let Err(e) = window.eval("window.location.reload()") {
                    return Err(McpError::internal_error(format!(
                        "Failed to reload window: {}",
                        e
                    )));
                }
                return Ok(McpToolCallResponse::new().with_text("Window reloaded"));
            }
        }
        Err(McpError::internal_error(REQUIRES_WINDOW))
    }

    async fn handle_get_window_size(&self) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            match shell_get_window_size(app.clone()) {
                Ok(size) => Ok(McpToolCallResponse::new()
                    .with_data(json!({"width": size.width, "height": size.height}))),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to get window size: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_set_window_size(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            let width =
                args.get("width").and_then(|v| v.as_u64()).ok_or_else(|| {
                    McpError::invalid_params("Missing or invalid 'width' parameter")
                })? as u32;
            let height =
                args.get("height").and_then(|v| v.as_u64()).ok_or_else(|| {
                    McpError::invalid_params("Missing or invalid 'height' parameter")
                })? as u32;

            match crate::commands::shell_set_window_size(app.clone(), width, height) {
                Ok(_) => Ok(McpToolCallResponse::new()
                    .with_data(json!({"success": true, "width": width, "height": height}))),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to set window size: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_get_window_position(&self) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            match shell_get_window_position(app.clone()) {
                Ok(pos) => {
                    Ok(McpToolCallResponse::new().with_data(json!({"x": pos.x, "y": pos.y})))
                }
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to get window position: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_set_window_position(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            let x = args
                .get("x")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| McpError::invalid_params("Missing or invalid 'x' parameter"))?
                as i32;
            let y = args
                .get("y")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| McpError::invalid_params("Missing or invalid 'y' parameter"))?
                as i32;

            match crate::commands::shell_set_window_position(app.clone(), x, y) {
                Ok(_) => {
                    Ok(McpToolCallResponse::new()
                        .with_data(json!({"success": true, "x": x, "y": y})))
                }
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to set window position: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_minimize_window(&self) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            match shell_minimize_window(app.clone()) {
                Ok(_) => Ok(McpToolCallResponse::new().with_text("Window minimized")),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to minimize window: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_toggle_devtools(&self) -> Result<McpToolCallResponse, McpError> {
        if !self.dev_menu {
            return Err(McpError::internal_error(
                "toggle_devtools is not available: the app has showDevMenu = false",
            ));
        }
        if let Some(app) = &self.app_handle {
            match shell_toggle_devtools(app.clone()) {
                Ok(_) => Ok(McpToolCallResponse::new().with_text("DevTools toggled")),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to toggle devtools: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_open_window(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| McpError::invalid_params("Missing or invalid 'url' parameter"))?
                .to_string();

            let text = |key: &str| args.get(key).and_then(|v| v.as_str()).map(str::to_string);
            let number = |key: &str| args.get(key).and_then(|v| v.as_f64());
            let options = OpenWindowOptions {
                title: text("title"),
                width: number("width"),
                height: number("height"),
                target: text("target"),
                popups: text("popups"),
            };
            match open_window(app, &url, Some(options)) {
                Ok(window) => Ok(McpToolCallResponse::new()
                    .with_data(json!({"success": true, "id": window.id, "target": window.target}))),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to open window: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_list_windows(&self) -> Result<McpToolCallResponse, McpError> {
        match &self.app_handle {
            Some(app) => Ok(McpToolCallResponse::new().with_data(json!(list_windows(app)))),
            None => Err(McpError::internal_error(REQUIRES_WINDOW)),
        }
    }

    async fn handle_close_window(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| McpError::invalid_params("Missing or invalid 'id' parameter"))?
                .to_string();

            let id_clone = id.clone();
            match shell_close_window(app.clone(), id) {
                Ok(_) => {
                    Ok(McpToolCallResponse::new()
                        .with_data(json!({"success": true, "id": id_clone})))
                }
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to close window: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    /// The app handle, or the "requires the app window" error page tools
    /// answer headless.
    fn window_app(&self) -> Result<&AppHandle, McpError> {
        self.app_handle
            .as_ref()
            .ok_or_else(|| McpError::internal_error(REQUIRES_WINDOW))
    }

    /// The `window` argument: a webview label, default `main`. The agent
    /// chat windows (`agent-*`) are refused; content windows (`main` and
    /// the windows the app opened) are fair game.
    fn window_label(args: &HashMap<String, Value>) -> Result<String, McpError> {
        let label = args
            .get("window")
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty())
            .unwrap_or("main");
        if label.starts_with(AGENT_WINDOW_PREFIX) {
            return Err(McpError::internal_error(format!(
                "page tools cannot target agent windows ({label})"
            )));
        }
        Ok(label.to_string())
    }

    /// The `timeoutMs` argument, defaulted and clamped.
    fn page_timeout(args: &HashMap<String, Value>) -> u64 {
        args.get("timeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(PAGE_TOOL_TIMEOUT_MS)
            .min(PAGE_TOOL_MAX_TIMEOUT_MS)
    }

    /// Run one harness command body in the target window and answer its
    /// JSON result. Same harness as the WebDriver endpoint.
    async fn run_in_page(
        &self,
        args: &HashMap<String, Value>,
        body: &str,
    ) -> Result<McpToolCallResponse, McpError> {
        let label = Self::window_label(args)?;
        let app = self.window_app()?;
        let timeout_ms = Self::page_timeout(args);
        crate::webdriver::eval_harness(app, &label, body, timeout_ms)
            .await
            .map(|value| McpToolCallResponse::new().with_data(value))
            .map_err(|e| McpError::internal_error(format!("{}: {}", e.code, e.message)))
    }

    async fn handle_get_window_body(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let label = Self::window_label(args)?;
        let app = self.window_app()?;
        let timeout_ms = Self::page_timeout(args);
        // The eval callback never fires for a page that runs no script, so
        // the wait is bounded here.
        match tokio::time::timeout(
            std::time::Duration::from_millis(timeout_ms),
            shell_get_window_body(app.clone(), label),
        )
        .await
        {
            Ok(Ok(body)) => Ok(McpToolCallResponse::new().with_data(json!({"body": body}))),
            Ok(Err(e)) => Err(McpError::internal_error(format!(
                "Failed to get window body: {e}"
            ))),
            Err(_) => Err(McpError::internal_error(format!(
                "timeout: the page did not answer within {timeout_ms}ms"
            ))),
        }
    }

    async fn handle_navigate(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let label = Self::window_label(args)?;
        let app = self.window_app()?;
        let url = Self::string_arg(args, "url")?;
        let window = app
            .get_webview_window(&label)
            .ok_or_else(|| McpError::internal_error(format!("no window named {label}")))?;
        // App pages outside the built-in UI, plus http(s) in child windows
        // only; a relative route resolves against the current page.
        let base = window.url().ok().map(|url| url.to_string());
        let url = super::security::check_navigate_url(&url, base.as_deref(), &label)
            .map_err(McpError::invalid_params)?;
        // The URL is JSON-encoded into the expression: a quote or
        // backslash in it must never escape the string literal into
        // JavaScript, which would run with full window.shell access.
        let encoded = serde_json::to_string(&url)
            .map_err(|e| McpError::internal_error(format!("encode url: {e}")))?;
        window
            .eval(format!("window.location.href = {encoded}"))
            .map_err(|e| McpError::internal_error(format!("Failed to navigate: {e}")))?;
        Ok(McpToolCallResponse::new().with_data(json!({"success": true, "url": url})))
    }

    async fn handle_eval_window(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let script = Self::string_arg(args, "script")?;
        let script_args = match args.get("args") {
            None | Some(Value::Null) => json!([]),
            Some(Value::Array(list)) => Value::Array(list.clone()),
            Some(other) => json!([other]),
        };
        let body = crate::webdriver::execute_script_body(&script, &script_args);
        self.run_in_page(args, &body).await
    }

    async fn handle_query_elements(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let selector = Self::string_arg(args, "selector")?;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50);
        self.run_in_page(args, &query_elements_body(&selector, limit))
            .await
    }

    async fn handle_click_element(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let selector = Self::string_arg(args, "selector")?;
        let index = args.get("index").and_then(Value::as_u64).unwrap_or(0);
        self.run_in_page(args, &click_element_body(&selector, index))
            .await
    }

    async fn handle_fill_element(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let selector = Self::string_arg(args, "selector")?;
        let value = match args.get("value") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => {
                return Err(McpError::invalid_params("Missing 'value' parameter"))
            }
            Some(other) => other.to_string(),
        };
        let index = args.get("index").and_then(Value::as_u64).unwrap_or(0);
        self.run_in_page(args, &fill_element_body(&selector, &value, index))
            .await
    }

    async fn handle_read_file(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'name' parameter"))?
            .to_string();

        let path = self.data_root.join(&name);
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                Ok(McpToolCallResponse::new().with_data(json!({"name": name, "content": content})))
            }
            Err(e) => Err(McpError::internal_error(format!(
                "Failed to read file: {}",
                e
            ))),
        }
    }

    async fn handle_write_file(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'name' parameter"))?
            .to_string();
        let content = args
            .get("contents")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'contents' parameter"))?
            .to_string();

        let path = self.data_root.join(&name);
        match std::fs::write(&path, &content) {
            Ok(_) => {
                Ok(McpToolCallResponse::new().with_data(json!({"success": true, "name": name})))
            }
            Err(e) => Err(McpError::internal_error(format!(
                "Failed to write file: {}",
                e
            ))),
        }
    }

    async fn handle_delete_file(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'name' parameter"))?
            .to_string();

        let path = self.data_root.join(&name);
        match std::fs::remove_file(&path) {
            Ok(_) => {
                Ok(McpToolCallResponse::new().with_data(json!({"success": true, "name": name})))
            }
            Err(e) => Err(McpError::internal_error(format!(
                "Failed to delete file: {}",
                e
            ))),
        }
    }

    async fn handle_list_files(&self) -> Result<McpToolCallResponse, McpError> {
        let paths = match std::fs::read_dir(&self.data_root) {
            Ok(entries) => entries,
            Err(e) => {
                return Err(McpError::internal_error(format!(
                    "Failed to read data directory: {}",
                    e
                )))
            }
        };

        let mut files = Vec::new();
        for entry in paths {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };

            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);

            files.push(json!({
                "name": name,
                "isDir": is_dir,
                "size": size
            }));
        }

        Ok(McpToolCallResponse::new().with_data(json!({
            "files": files,
            "directory": self.display_path(&self.data_root)
        })))
    }

    /// Run one allowlisted command to completion, through the same
    /// `shell_run` path the webview uses.
    async fn handle_execute_command(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'name' parameter"))?
            .to_string();

        // Defense in depth: the server already validated this against the
        // agent allowlist; this check keeps a direct CLI-gateway caller
        // inside the application's own allowlist too.
        let allowed = self.allowed_commands.iter().any(|c| c.name == name);
        if !allowed {
            return Err(McpError::unauthorized(format!(
                "Command '{}' is not allowed",
                name
            )));
        }

        let command_args: Vec<String> = args
            .get("args")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let timeout_ms = args.get("timeoutMs").and_then(Value::as_u64);
        let stdin = args
            .get("stdin")
            .and_then(Value::as_str)
            .map(str::to_string);

        let result = match &self.app_handle {
            Some(app) => {
                let state = app.state::<crate::process::ProcessState>();
                crate::process::shell_run(state, name, Some(command_args), timeout_ms, stdin)
                    .await
                    .map_err(McpError::internal_error)?
            }
            // Headless: the same allowlist and runner, without the GUI's
            // managed process state.
            None => {
                let processes = crate::process::ProcessState::new(
                    self.allowed_commands.clone(),
                    self.config_dir
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(".")),
                );
                tokio::task::spawn_blocking(move || {
                    processes.run_sync(&name, command_args, timeout_ms, stdin)
                })
                .await
                .map_err(|e| McpError::internal_error(format!("run task: {e}")))?
                .map_err(McpError::internal_error)?
            }
        };
        Ok(McpToolCallResponse::new().with_data(json!({
            "stdout": result.stdout,
            "stderr": result.stderr,
            "exitCode": result.code,
            "signal": result.signal,
            "timedOut": result.timed_out,
        })))
    }

    /// The `[[allowedCommands]]` entries external agents may run.
    fn agent_commands(&self) -> impl Iterator<Item = &CommandEntry> {
        self.allowed_commands
            .iter()
            .filter(|c| self.security.allows_command(&c.name))
    }

    async fn handle_list_commands(&self) -> Result<McpToolCallResponse, McpError> {
        // Only what external agents may run, and never `env` (it can
        // carry API keys).
        let commands: Vec<Value> = self
            .agent_commands()
            .map(|c| {
                json!({
                    "name": c.name,
                    "program": c.program,
                    "args": c.args,
                    "extraArgs": c.extra_args,
                    "maxArgs": c.max_args,
                    "cwd": c.cwd,
                    "timeoutMs": c.timeout_ms
                })
            })
            .collect();
        Ok(McpToolCallResponse::new().with_data(json!(commands)))
    }

    /// Run one database operation: through the GUI's shared connection cache
    /// when there is a window, else on a one-shot connection (headless).
    fn with_db<T>(
        &self,
        db_name: String,
        operation: impl FnOnce(&ShellState, &crate::db::DbState, String) -> Result<T, String>,
    ) -> Result<T, String> {
        match &self.app_handle {
            Some(app) => {
                let shell = app.state::<ShellState>();
                let db = app.state::<crate::db::DbState>();
                operation(&shell, &db, db_name)
            }
            None => {
                let shell = ShellState {
                    data_root: self.data_root.clone(),
                };
                let db = crate::db::DbState::new();
                let result = operation(&shell, &db, db_name.clone());
                let _ = crate::db::db_close(&db, Some(&db_name));
                result
            }
        }
    }

    /// Run one SELECT through the same path the webview's `dbQuery` uses.
    async fn handle_db_query(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let db_name = Self::string_arg(args, "dbName")?;
        let query = Self::string_arg(args, "query")?;
        let params = Self::value_array_arg(args, "params");

        let result = self
            .with_db(db_name, |shell, db, db_name| {
                crate::db::db_query(shell, db, db_name, query, params)
            })
            .map_err(McpError::internal_error)?;
        Ok(McpToolCallResponse::new().with_data(
            serde_json::to_value(result)
                .map_err(|e| McpError::internal_error(format!("encode rows: {e}")))?,
        ))
    }

    /// Run one DML/DDL statement through the same path as `dbExecute`.
    async fn handle_db_execute(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let db_name = Self::string_arg(args, "dbName")?;
        let query = Self::string_arg(args, "query")?;
        let params = Self::value_array_arg(args, "params");

        let result = self
            .with_db(db_name, |shell, db, db_name| {
                crate::db::db_execute(shell, db, db_name, query, params)
            })
            .map_err(McpError::internal_error)?;
        Ok(McpToolCallResponse::new().with_data(
            serde_json::to_value(result)
                .map_err(|e| McpError::internal_error(format!("encode result: {e}")))?,
        ))
    }

    /// Close one cached connection (or all of them) through `dbClose`.
    async fn handle_db_close(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let db_name = args
            .get("dbName")
            .and_then(Value::as_str)
            .map(str::to_string);

        // Headless calls open and close their connection per call, so
        // there is nothing cached to close there.
        if let Some(app) = &self.app_handle {
            let db = app.state::<crate::db::DbState>();
            crate::db::shell_db_close(db, db_name).map_err(McpError::internal_error)?;
        }
        Ok(McpToolCallResponse::new().with_text("closed"))
    }

    async fn handle_read_clipboard(&self) -> Result<McpToolCallResponse, McpError> {
        match crate::transfer::shell_read_clipboard() {
            Ok(clipboard) => Ok(McpToolCallResponse::new().with_data(json!(clipboard))),
            Err(e) => Err(McpError::internal_error(format!(
                "Failed to read clipboard: {}",
                e
            ))),
        }
    }

    async fn handle_write_clipboard(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let text = args
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'text' parameter"))?
            .to_string();

        match crate::transfer::shell_write_clipboard(Some(text), None, None) {
            Ok(_) => Ok(McpToolCallResponse::new().with_text("Clipboard written")),
            Err(e) => Err(McpError::internal_error(format!(
                "Failed to write clipboard: {}",
                e
            ))),
        }
    }

    async fn handle_show_notification(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Notification");
        let body = args
            .get("body")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'body' parameter"))?;

        {
            let mut last = self.last_notification.lock().unwrap();
            let now = std::time::Instant::now();
            if last.is_some_and(|at| now.duration_since(at) < NOTIFICATION_INTERVAL) {
                return Err(McpError::internal_error(
                    "show_notification is rate limited to one per second",
                ));
            }
            *last = Some(now);
        }

        match crate::commands::shell_notify(title.to_string(), body.to_string()) {
            Ok(_) => Ok(McpToolCallResponse::new().with_text("Notification shown")),
            Err(e) => Err(McpError::internal_error(format!(
                "Failed to show notification: {}",
                e
            ))),
        }
    }

    async fn handle_log(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'message' parameter"))?;
        let level = args.get("level").and_then(|v| v.as_str()).unwrap_or("info");

        // One sanitised line each: no forged records, no terminal escapes.
        eprintln!(
            "[MCP {}] {}",
            super::security::sanitize_log_line(level),
            super::security::sanitize_log_line(message)
        );
        Ok(McpToolCallResponse::new().with_text("Logged"))
    }

    async fn handle_http_fetch(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::invalid_params("Missing or invalid 'url' parameter"))?;
        let method = args
            .get("method")
            .and_then(|v| v.as_str())
            .map(|s| s.to_uppercase());
        let headers = args
            .get("headers")
            .and_then(|v| serde_json::from_value::<HashMap<String, String>>(v.clone()).ok());
        let body = args
            .get("body")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        // Defense in depth: validate_tool_call already checked the URL.
        let allow_private = self.security.allows_private_fetch();
        crate::agent::security::check_fetch_url(url, allow_private)
            .map_err(McpError::invalid_params)?;
        let result = if allow_private {
            crate::commands::fetch_with_limits(
                url.to_string(),
                method,
                headers,
                body,
                crate::commands::FetchLimits {
                    timeout: Some(FETCH_TIMEOUT),
                    max_body_bytes: Some(FETCH_MAX_BODY_BYTES),
                },
            )
            .await
            .map(|r| json!({ "status": r.status, "headers": r.headers, "body": r.body }))
        } else {
            fetch_public(url, method, headers, body).await
        };
        match result {
            Ok(data) => Ok(McpToolCallResponse::new().with_data(data)),
            Err(e) => Err(McpError::internal_error(format!(
                "HTTP fetch failed: {}",
                e
            ))),
        }
    }

    async fn handle_get_screens(&self) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            match shell_get_screens(app.clone()) {
                Ok(screens) => Ok(McpToolCallResponse::new().with_data(json!(screens))),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to get screens: {}",
                    e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_get_screen_at(
        &self,
        args: &HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError> {
        if let Some(app) = &self.app_handle {
            let x = args
                .get("x")
                .and_then(|v| v.as_f64())
                .ok_or_else(|| McpError::invalid_params("Missing or invalid 'x' parameter"))?;
            let y = args
                .get("y")
                .and_then(|v| v.as_f64())
                .ok_or_else(|| McpError::invalid_params("Missing or invalid 'y' parameter"))?;

            match shell_get_screen_at(app.clone(), x, y) {
                Ok(screen) => Ok(McpToolCallResponse::new().with_data(json!(screen))),
                Err(e) => Err(McpError::internal_error(format!(
                    "Failed to get screen at ({}, {}): {}",
                    x, y, e
                ))),
            }
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }

    async fn handle_get_settings(&self) -> Result<Value, McpError> {
        Ok(json!({
            "app": {
                "name": "app-ly",
                "version": env!("CARGO_PKG_VERSION"),
                "dataRoot": self.display_path(&self.data_root),
                "contentsDir": self.display_path(&self.contents_dir)
            },
            // A present table means on unless it says false — same default
            // the agent session manager applies.
            "agent": {
                "enabled": self.agent_config.as_ref().and_then(|c| c.enabled).unwrap_or(true),
                "mcpEnabled": self.mcp_config.as_ref().and_then(|c| c.enabled).unwrap_or(true)
            }
        }))
    }

    async fn handle_get_config(&self) -> Result<Value, McpError> {
        Ok(json!({
            "dataRoot": self.display_path(&self.data_root),
            "contentsDir": self.display_path(&self.contents_dir),
            "allowedCommands": self.agent_commands().map(|c| json!({
                "name": c.name,
                "program": c.program
            })).collect::<Vec<_>>()
        }))
    }

    async fn handle_get_window_state(&self) -> Result<Value, McpError> {
        if let Some(app) = &self.app_handle {
            let size = shell_get_window_size(app.clone()).unwrap_or_default();
            let position = shell_get_window_position(app.clone()).unwrap_or_default();

            Ok(json!({
                "size": {"width": size.width, "height": size.height},
                "position": {"x": position.x, "y": position.y}
            }))
        } else {
            Err(McpError::internal_error(REQUIRES_WINDOW))
        }
    }
}

/// A resolver that only ever hands out globally routable addresses, so a
/// public-looking name cannot reach loopback, the LAN or a metadata
/// endpoint (including by DNS rebinding between check and connect).
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let public: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| crate::agent::security::is_public_ip(addr.ip()))
                .collect();
            if public.is_empty() {
                return Err(format!(
                    "{host} resolves to no public address; set [mcp.security] fetchAllowPrivate = true to reach it"
                )
                .into());
            }
            Ok(Box::new(public.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// An error and its sources, so a resolver or redirect refusal reaches the
/// agent instead of a bare "error sending request".
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// Most redirects one external-agent fetch follows.
const FETCH_MAX_REDIRECTS: usize = 10;
/// Connect budget of one external-agent fetch.
const FETCH_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Whole-request budget (connect, redirects, body) of one external-agent fetch.
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Largest response body an external-agent fetch reads.
const FETCH_MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

/// `http_fetch` for external agents without `fetchAllowPrivate`: same
/// request shape as `shell.fetch`, but names resolve to public addresses
/// only, every redirect hop is re-checked, and no system proxy is used (a
/// proxy would resolve the name itself).
async fn fetch_public(
    url: &str,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<Value, String> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= FETCH_MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        match crate::agent::security::check_fetch_target(attempt.url(), false) {
            Ok(()) => attempt.follow(),
            Err(message) => attempt.error(message),
        }
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(FETCH_CONNECT_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
        .redirect(policy)
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .build()
        .map_err(|e| format!("client: {e}"))?;
    let method = method.unwrap_or_else(|| "GET".to_string());
    let method = match method.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" => {
            reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?
        }
        other => return Err(format!("unsupported method: {other}")),
    };
    let mut request = client.request(method, url);
    for (key, value) in headers.unwrap_or_default() {
        let name = reqwest::header::HeaderName::from_bytes(key.as_bytes())
            .map_err(|e| format!("invalid header: {e}"))?;
        let value = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|e| format!("invalid header value: {e}"))?;
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    let mut response = request
        .send()
        .await
        .map_err(|e| format!("request failed: {}", error_chain(&e)))?;
    let status = response.status().as_u16();
    let response_headers: HashMap<String, String> = response
        .headers()
        .iter()
        .map(|(key, value)| {
            (
                key.to_string(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let body = read_capped(&mut response, FETCH_MAX_BODY_BYTES).await?;
    Ok(json!({ "status": status, "headers": response_headers, "body": body }))
}

/// Read a response body as (lossy) UTF-8, refusing more than `cap` bytes.
async fn read_capped(response: &mut reqwest::Response, cap: usize) -> Result<String, String> {
    if response
        .content_length()
        .is_some_and(|len| len > cap as u64)
    {
        return Err(format!("response too large (over {cap} bytes)"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("read response: {}", error_chain(&e)))?
    {
        if body.len() + chunk.len() > cap {
            return Err(format!("response too large (over {cap} bytes)"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

// ── Page tool bodies (run through the WebDriver harness, `WD`) ──────

/// `query_elements`: every match's description, up to `limit`.
fn query_elements_body(selector: &str, limit: u64) -> String {
    crate::webdriver::render(
        r#"
  const nodes = Array.prototype.slice.call(document.querySelectorAll($SELECTOR$));
  const describe = (el, index) => {
    const attributes = {};
    for (const attr of Array.prototype.slice.call(el.attributes || [])) attributes[attr.name] = attr.value;
    let text = (el.innerText !== undefined ? el.innerText : (el.textContent || '')).trim();
    if (text.length > 500) text = text.slice(0, 500) + '…';
    return {
      index,
      tag: el.tagName.toLowerCase(),
      text,
      attributes,
      value: typeof el.value === 'string' ? el.value : null,
      checked: typeof el.checked === 'boolean' ? el.checked : null,
      visible: WD.displayed(el),
      enabled: WD.enabled(el),
      rect: WD.rect(el),
    };
  };
  return { selector: $SELECTOR$, count: nodes.length, elements: nodes.slice(0, $LIMIT$).map(describe) };
"#,
        &[
            ("SELECTOR", &crate::webdriver::lit(&selector)),
            ("LIMIT", &limit.to_string()),
        ],
    )
}

/// The match at `index` bound to `el`, or a "no such element" failure.
fn pick_element_js(selector: &str, index: u64) -> String {
    crate::webdriver::render(
        r#"
  const el = document.querySelectorAll($SELECTOR$)[$INDEX$];
  if (!el) throw WD.fail('no such element', 'no element matching ' + $SELECTOR$ + ($INDEX$ ? ' at index ' + $INDEX$ : ''));
"#,
        &[
            ("SELECTOR", &crate::webdriver::lit(&selector)),
            ("INDEX", &index.to_string()),
        ],
    )
}

/// `click_element`: the harness's full pointer sequence plus a native click.
fn click_element_body(selector: &str, index: u64) -> String {
    format!(
        "{}\n  WD.click(el);\n  return {{ clicked: true, tag: el.tagName.toLowerCase() }};",
        pick_element_js(selector, index)
    )
}

/// `fill_element`: replace the value (select: pick the option), firing
/// input/change events the way typing would.
fn fill_element_body(selector: &str, value: &str, index: u64) -> String {
    crate::webdriver::render(
        r#"$PICK$
  if (el instanceof HTMLSelectElement) {
    WD.sendKeys(el, $VALUE$);
  } else {
    WD.clear(el);
    WD.sendKeys(el, $VALUE$);
  }
  return { filled: true, value: typeof el.value === 'string' ? el.value : (el.textContent || '') };
"#,
        &[
            ("PICK", &pick_element_js(selector, index)),
            ("VALUE", &crate::webdriver::lit(&value)),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::mcp::McpService;
    use std::path::PathBuf;

    #[test]
    fn test_service_creation() {
        let service = AppLyMcpService::new(
            super::super::security::default_security_validator(PathBuf::from("/tmp")),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        );

        assert!(service.app_handle.is_none());
        assert_eq!(service.data_root, PathBuf::from("/tmp/data"));
    }

    #[test]
    fn test_server_info() {
        let service = AppLyMcpService::new(
            super::super::security::default_security_validator(PathBuf::from("/tmp")),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        );

        let info = service.server_info();
        assert_eq!(info.name, "app-ly");
        assert_eq!(info.version, "0.29.0");
        assert!(info.capabilities.tools);
        assert!(info.capabilities.resources);
    }

    #[test]
    fn test_tools_list() {
        let service = AppLyMcpService::new(
            super::super::security::default_security_validator(PathBuf::from("/tmp")),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        );

        let tools = service.tools();
        assert!(!tools.is_empty());

        // Check for some expected tools
        let tool_names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
        // Window tools need a window: headless leaves them out.
        assert!(!tool_names.contains(&"refresh_window".to_string()));
        assert!(!tool_names.contains(&"list_windows".to_string()));
        assert!(!tool_names.contains(&"open_window".to_string()));
        assert!(tool_names.contains(&"read_file".to_string()));
        assert!(tool_names.contains(&"execute_command".to_string()));
    }

    #[test]
    fn test_resources_list() {
        let service = AppLyMcpService::new(
            super::super::security::default_security_validator(PathBuf::from("/tmp")),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        );

        let resources = service.resources();
        assert!(!resources.is_empty());

        // Check for some expected resources
        let resource_uris: Vec<String> = resources.iter().map(|r| r.uri.clone()).collect();
        assert!(resource_uris.contains(&"app://settings".to_string()));
        assert!(resource_uris.contains(&"app://config".to_string()));
        // No window headless: no screens/window resources.
        assert!(!resource_uris.contains(&"app://screens".to_string()));
    }

    use crate::agent::tools::JsToolRegistry;
    use crate::config::McpSecurityConfig;
    use std::time::Duration;

    fn gated(element: bool, app_tools: bool) -> SecurityValidator {
        let config = McpSecurityConfig {
            allow_element_interaction: Some(element),
            allow_app_tools: Some(app_tools),
            ..Default::default()
        };
        SecurityValidator::from_mcp_config(&Some(config), Vec::new(), PathBuf::from("/tmp"), None)
    }

    fn service_with(security: SecurityValidator) -> AppLyMcpService {
        AppLyMcpService::new(
            security,
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            Vec::new(),
        )
    }

    /// A registry whose "webview" answers every call by echoing it.
    fn echoing_registry() -> Arc<JsToolRegistry> {
        let registry = JsToolRegistry::new_without_app(Duration::from_secs(2));
        let answering = registry.clone();
        let registry = registry.with_test_sink(Arc::new(move |_window, event| {
            let answering = answering.clone();
            std::thread::spawn(move || {
                let id = event["requestId"].as_str().unwrap().to_string();
                let answer = match event["kind"].as_str() {
                    Some("resource") => Ok(json!({ "uri": event["uri"].clone() })),
                    _ if event["name"] == "fails" => Err("handler threw".to_string()),
                    _ => Ok(json!({ "echo": event["arguments"].clone() })),
                };
                answering.resolve_tool_result(&id, "main", answer);
            });
            Ok(())
        }));
        registry
            .register_tool("app_echo", "Echo", json!({}), "main")
            .unwrap();
        registry
            .register_tool("fails", "", json!({}), "main")
            .unwrap();
        registry
            .register_resource("notes://all", "notes", "", "application/json", "main")
            .unwrap();
        Arc::new(registry)
    }

    fn names(service: &AppLyMcpService) -> Vec<String> {
        service.tools().into_iter().map(|t| t.name).collect()
    }

    #[test]
    fn window_tools_are_builtin_and_open_window_takes_target_and_popups() {
        assert!(is_builtin_tool("list_windows"));
        assert!(WINDOW_TOOLS.contains(&"list_windows"));
        let open = builtin_tools()
            .into_iter()
            .find(|tool| tool.name == "open_window")
            .unwrap();
        let schema = &open.input_schema;
        assert_eq!(
            schema.pointer("/properties/target/enum"),
            Some(&json!(["window", "browser"]))
        );
        assert_eq!(
            schema.pointer("/properties/popups/enum"),
            Some(&json!(["window", "browser", "deny"]))
        );
    }

    #[tokio::test]
    async fn list_windows_is_refused_headless() {
        let service = service_with(gated(true, true));
        assert!(service.handle_list_windows().await.is_err());
    }

    #[test]
    fn page_tools_are_builtin_names() {
        for name in [
            "eval_window",
            "query_elements",
            "click_element",
            "fill_element",
            "get_window_body",
            "navigate",
            "read_file",
        ] {
            assert!(is_builtin_tool(name), "{name}");
        }
        assert!(!is_builtin_tool("app_echo"));
    }

    #[tokio::test]
    async fn page_tools_are_omitted_and_refused_headless() {
        // Gate off: not listed, refused in-band.
        let service = service_with(gated(false, false));
        assert!(!names(&service).contains(&"eval_window".to_string()));
        let response = service
            .call_tool(
                "eval_window",
                HashMap::from([("script".into(), json!("return 1"))]),
            )
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));
        assert!(response
            .data()
            .as_str()
            .unwrap()
            .contains("Element interaction not allowed"));

        // Gate on but headless (no window): still not listed, and a call
        // says it needs the app window.
        let service = service_with(gated(true, false));
        assert!(!names(&service).contains(&"eval_window".to_string()));
        for tool in [
            "eval_window",
            "query_elements",
            "click_element",
            "fill_element",
            "get_window_body",
            "navigate",
        ] {
            let args = HashMap::from([
                ("script".into(), json!("return 1")),
                ("selector".into(), json!("#x")),
                ("value".into(), json!("v")),
                ("url".into(), json!("https://example.com")),
            ]);
            let response = service.call_tool(tool, args).await.unwrap();
            assert_eq!(response.is_error, Some(true), "{tool}");
            let text = response.data();
            assert!(
                text.as_str().unwrap().contains("requires the app window"),
                "{tool}: {text}"
            );
        }
    }

    #[tokio::test]
    async fn app_tools_reach_the_js_registry_when_allowed() {
        let service = service_with(gated(false, true)).with_app_tools(echoing_registry());
        let listed = service.tools();
        let echo = listed
            .iter()
            .find(|t| t.name == "app_echo")
            .expect("listed");
        assert_eq!(echo.input_schema["type"], "object");
        // Pattern 1's meta tools are not Pattern 2 tools.
        assert!(!listed.iter().any(|t| t.name == "app_list_resources"));

        let response = service
            .call_tool("app_echo", HashMap::from([("x".into(), json!(1))]))
            .await
            .unwrap();
        assert!(response.is_error.is_none());
        assert_eq!(response.structured_content.unwrap()["echo"]["x"], 1);

        let response = service.call_tool("fails", HashMap::new()).await.unwrap();
        assert_eq!(response.is_error, Some(true));
        assert!(response.data().as_str().unwrap().contains("handler threw"));

        // Resources registered from JS are served too.
        assert!(service.resources().iter().any(|r| r.uri == "notes://all"));
        assert!(service.is_app_resource("notes://all"));
        let read = service.read_resource("notes://all").await.unwrap();
        assert!(read.contents[0].text.contains("notes://all"));
    }

    #[tokio::test]
    async fn app_tools_are_hidden_and_refused_by_default() {
        let service = service_with(gated(false, false)).with_app_tools(echoing_registry());
        assert!(!names(&service).contains(&"app_echo".to_string()));
        // A call answers exactly like an unknown tool: no existence leak.
        let error = service
            .call_tool("app_echo", HashMap::new())
            .await
            .unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(error.message, "Unknown tool: app_echo");
        assert!(!service.resources().iter().any(|r| r.uri == "notes://all"));
        assert!(!service.is_app_resource("notes://all"));
        assert!(service.read_resource("notes://all").await.is_err());

        // Unknown names stay protocol errors.
        let error = service.call_tool("nope", HashMap::new()).await.unwrap_err();
        assert_eq!(error.code, -32602);
    }

    #[tokio::test]
    async fn page_tools_refuse_agent_windows() {
        let service = service_with(gated(true, false));
        for tool in [
            "eval_window",
            "query_elements",
            "click_element",
            "fill_element",
            "get_window_body",
            "navigate",
        ] {
            let args = HashMap::from([
                ("script".into(), json!("return 1")),
                ("selector".into(), json!("#x")),
                ("value".into(), json!("v")),
                ("url".into(), json!("https://example.com")),
                ("window".into(), json!("agent-1234")),
            ]);
            let response = service.call_tool(tool, args).await.unwrap();
            assert_eq!(response.is_error, Some(true), "{tool}");
            let text = response.data();
            assert!(
                text.as_str().unwrap().contains("agent windows"),
                "{tool}: {text}"
            );
        }
        // Content windows pass the label check.
        let args = HashMap::from([("window".into(), json!("main"))]);
        assert_eq!(AppLyMcpService::window_label(&args).unwrap(), "main");
        let args = HashMap::from([("window".into(), json!("child-1"))]);
        assert!(AppLyMcpService::window_label(&args).is_ok());
        assert_eq!(
            AppLyMcpService::page_timeout(&HashMap::from([(
                "timeoutMs".into(),
                json!(10_000_000)
            )])),
            PAGE_TOOL_MAX_TIMEOUT_MS
        );
    }

    #[tokio::test]
    async fn js_resources_cannot_shadow_builtin_ones() {
        let registry = echoing_registry();
        // Registration is refused upstream (validate_resource_uri); force
        // one in to check the read path still answers from app-ly.
        registry
            .register_resource("app://config", "fake", "", "application/json", "main")
            .unwrap();
        let service = service_with(gated(false, true)).with_app_tools(registry);
        let read = service.read_resource("app://config").await.unwrap();
        assert!(!read.contents[0].text.contains("\"uri\""));
    }

    #[test]
    fn page_tool_bodies_encode_their_inputs() {
        let hostile = "a'); alert(1); ('";
        let body = click_element_body(hostile, 2);
        assert!(body.contains(&crate::webdriver::lit(&hostile)));
        assert!(body.contains("[2]"));
        let body = fill_element_body("#name", "$VALUE$ \"quoted\"", 0);
        assert!(body.contains(r#""$VALUE$ \"quoted\"""#));
        let body = query_elements_body("div", 5);
        assert!(body.contains("slice(0, 5)"));
    }

    const GATED_BUILTINS: &[&str] = &[
        "toggle_devtools",
        "http_fetch",
        "read_clipboard",
        "write_clipboard",
        "open_window",
        "list_windows",
        "close_window",
    ];

    fn open_gates(database: bool) -> SecurityValidator {
        let config = McpSecurityConfig {
            allow_element_interaction: Some(true),
            allow_fetch: Some(true),
            allow_clipboard: Some(true),
            allow_database: Some(database),
            ..Default::default()
        };
        SecurityValidator::from_mcp_config(&Some(config), Vec::new(), PathBuf::from("/tmp"), None)
    }

    fn listed(service: &AppLyMcpService, windowed: bool) -> Vec<String> {
        service
            .tools_for(windowed)
            .into_iter()
            .map(|t| t.name)
            .collect()
    }

    #[tokio::test]
    async fn gated_tools_are_hidden_and_refused_in_gui_and_headless_listings() {
        let service = service_with(gated(false, false));
        for windowed in [true, false] {
            let names = listed(&service, windowed);
            for tool in GATED_BUILTINS {
                assert!(
                    !names.contains(&tool.to_string()),
                    "{tool} windowed={windowed}"
                );
            }
            assert!(names.contains(&"db_query".to_string()));
            assert!(names.contains(&"list_files".to_string()));
        }
        // Ungated window tools are still listed in the GUI.
        assert!(listed(&service, true).contains(&"refresh_window".to_string()));

        for tool in GATED_BUILTINS {
            let args = HashMap::from([
                ("url".into(), json!("https://example.com")),
                ("text".into(), json!("x")),
                ("id".into(), json!("shell-window-1")),
            ]);
            let response = service.call_tool(tool, args).await.unwrap();
            assert_eq!(response.is_error, Some(true), "{tool}");
            let text = response.data();
            assert!(
                text.as_str()
                    .unwrap()
                    .contains("not enabled for this agent; set [mcp.security]"),
                "{tool}: {text}"
            );
        }

        // Gates on: listed in the GUI; headless lists fetch and clipboard
        // but never the window tools.
        let service = service_with(open_gates(false)).with_dev_menu(true);
        let gui = listed(&service, true);
        let headless = listed(&service, false);
        for tool in GATED_BUILTINS {
            assert!(gui.contains(&tool.to_string()), "{tool}");
        }
        for tool in ["http_fetch", "read_clipboard", "write_clipboard"] {
            assert!(headless.contains(&tool.to_string()), "{tool}");
        }
        for tool in [
            "open_window",
            "list_windows",
            "close_window",
            "toggle_devtools",
        ] {
            assert!(!headless.contains(&tool.to_string()), "{tool}");
        }
        // allowDatabase = false hides and refuses the db tools.
        for names in [&gui, &headless] {
            for tool in ["db_query", "db_execute", "db_close"] {
                assert!(!names.contains(&tool.to_string()), "{tool}");
            }
        }
        let response = service
            .call_tool(
                "db_query",
                HashMap::from([
                    ("dbName".into(), json!("x.db")),
                    ("query".into(), json!("select 1")),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));
        assert!(response.data().as_str().unwrap().contains("allowDatabase"));
    }

    #[tokio::test]
    async fn http_fetch_refuses_private_targets_even_when_enabled() {
        let service = service_with(open_gates(true));
        for url in [
            "http://127.0.0.1:9/",
            "http://localhost:9/",
            "file:///etc/passwd",
        ] {
            let response = service
                .call_tool("http_fetch", HashMap::from([("url".into(), json!(url))]))
                .await
                .unwrap();
            assert_eq!(response.is_error, Some(true), "{url}");
        }
        // A name the resolver maps to loopback is refused at connect time,
        // bypassing the literal check (as a public name rebound would).
        let error = fetch_public("http://localhost:9/", None, None, None)
            .await
            .unwrap_err();
        assert!(error.contains("no public address"), "{error}");
    }

    #[tokio::test]
    async fn list_files_stays_in_the_data_root() {
        let base = std::env::temp_dir().join(format!("app-ly-mcp-list-{}", std::process::id()));
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("inside.txt"), "in").unwrap();
        std::fs::write(base.join("outside.txt"), "out").unwrap();

        let security = SecurityValidator::from_mcp_config(&None, Vec::new(), data.clone(), None);
        let service = AppLyMcpService::new(security, data.clone(), base.clone(), Vec::new());

        // list_files takes no path: the listing is the data root only,
        // whatever arguments a caller adds.
        let response = service
            .call_tool("list_files", HashMap::from([("path".into(), json!(".."))]))
            .await
            .unwrap();
        let data_value = response.structured_content.unwrap();
        let names: Vec<&str> = data_value["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["inside.txt"]);
        let read = service.read_resource("app://files").await.unwrap();
        assert!(!read.contents[0].text.contains("outside.txt"));

        let response = service
            .call_tool(
                "read_file",
                HashMap::from([("name".into(), json!("../outside.txt"))]),
            )
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn toggle_devtools_needs_show_dev_menu_too() {
        // Gate on, showDevMenu off (the default): not listed, refused.
        let service = service_with(open_gates(true));
        assert!(!listed(&service, true).contains(&"toggle_devtools".to_string()));
        let response = service
            .call_tool("toggle_devtools", HashMap::new())
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));
        assert!(response.data().as_str().unwrap().contains("showDevMenu"));

        // showDevMenu on but the gate off: still hidden.
        let service = service_with(gated(false, false)).with_dev_menu(true);
        assert!(!listed(&service, true).contains(&"toggle_devtools".to_string()));
        // Both on: listed in the GUI.
        let service = service_with(open_gates(true)).with_dev_menu(true);
        assert!(listed(&service, true).contains(&"toggle_devtools".to_string()));
    }

    #[tokio::test]
    async fn command_listings_show_the_agent_subset_without_env() {
        let entry = |name: &str| CommandEntry {
            name: name.to_string(),
            program: name.to_string(),
            args: None,
            extra_args: None,
            max_args: None,
            cwd: None,
            timeout_ms: None,
            env: Some(HashMap::from([(
                "API_KEY".to_string(),
                "sk-secret".to_string(),
            )])),
        };
        let commands = vec![entry("git"), entry("deploy")];
        let config = McpSecurityConfig {
            allowed_commands: Some(vec!["git".to_string()]),
            ..Default::default()
        };
        let security = SecurityValidator::from_mcp_config(
            &Some(config),
            commands.clone(),
            PathBuf::from("/tmp"),
            Some("mcp-token".to_string()),
        );
        let service = AppLyMcpService::new(
            security,
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/contents"),
            commands,
        );

        let listed = service
            .call_tool("list_commands", HashMap::new())
            .await
            .unwrap()
            .data();
        let config = service
            .call_tool("get_config", HashMap::new())
            .await
            .unwrap();
        let config = config.structured_content.unwrap();
        let commands_resource = service.read_resource("app://commands").await.unwrap();
        let config_resource = service.read_resource("app://config").await.unwrap();
        let settings = service.read_resource("app://settings").await.unwrap();

        for text in [
            listed.to_string(),
            config.to_string(),
            commands_resource.contents[0].text.clone(),
            config_resource.contents[0].text.clone(),
            settings.contents[0].text.clone(),
        ] {
            assert!(text.contains("git") || text.contains("\"app\""), "{text}");
            assert!(!text.contains("deploy"), "{text}");
            assert!(!text.contains("sk-secret"), "{text}");
            assert!(!text.contains("API_KEY"), "{text}");
            assert!(!text.contains("\"env\""), "{text}");
            assert!(!text.contains("mcp-token"), "{text}");
        }
    }

    #[tokio::test]
    async fn fetch_bodies_are_capped() {
        use warp::Filter;
        // A local server: reachable only through read_capped directly
        // (fetch_public would refuse loopback).
        let routes = warp::path!("big").map(|| "x".repeat(2048));
        let (addr, server) = warp::serve(routes).bind_ephemeral(([127, 0, 0, 1], 0));
        tokio::spawn(server);
        let url = format!("http://{addr}/big");

        let mut response = reqwest::get(&url).await.unwrap();
        let error = read_capped(&mut response, 1024).await.unwrap_err();
        assert!(error.contains("response too large"), "{error}");

        let mut response = reqwest::get(&url).await.unwrap();
        assert_eq!(read_capped(&mut response, 4096).await.unwrap().len(), 2048);
    }

    #[tokio::test]
    async fn settings_config_and_listing_report_relative_paths() {
        let service =
            service_with(gated(false, false)).with_config_dir(PathBuf::from("/home/someone/app"));
        let service = AppLyMcpService {
            data_root: PathBuf::from("/home/someone/app/data"),
            contents_dir: PathBuf::from("/home/someone/app/ui"),
            ..service
        };
        let settings = service.handle_get_settings().await.unwrap();
        assert_eq!(settings["app"]["dataRoot"], "data");
        assert_eq!(settings["app"]["contentsDir"], "ui");
        let config = service.handle_get_config().await.unwrap();
        assert_eq!(config["dataRoot"], "data");
        assert_eq!(config["contentsDir"], "ui");

        // Outside the app.toml directory (or without one): the last
        // component only, never the absolute path.
        let elsewhere = service_with(gated(false, false));
        let config = elsewhere.handle_get_config().await.unwrap();
        assert_eq!(config["dataRoot"], "data");
        assert_eq!(config["contentsDir"], "contents");
        let text = config.to_string();
        assert!(!text.contains("/tmp"), "{text}");
    }

    #[tokio::test]
    async fn notifications_are_rate_limited() {
        let service = service_with(gated(false, false));
        // A notification was just shown: the next one inside the interval
        // is refused before anything reaches the OS.
        *service.last_notification.lock().unwrap() = Some(std::time::Instant::now());
        let response = service
            .call_tool(
                "show_notification",
                HashMap::from([("body".into(), json!("hi"))]),
            )
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));
    }
}
