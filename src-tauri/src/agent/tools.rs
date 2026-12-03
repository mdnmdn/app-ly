//! JS-registered tools and resources, served to the harness.
//!
//! The webview registers tool definitions through `window.shell.agent` and
//! keeps the handler functions on the JS side. This registry holds the
//! definitions in Rust; when the harness calls a tool (through the
//! in-process MCP server agent-manager hosts for this service) the call is
//! forwarded to the webview as a `shell://agent-tool-call` event and the
//! JS handler's answer comes back through the `shell_agent_tool_result`
//! command, over a bounded wait.
//!
//! Resources use the same registry. MCP's tool vocabulary has no resources,
//! so they are served to the harness as two built-in tools,
//! `app_list_resources` and `app_read_resource`, backed by the same
//! JS round trip.

use agent_manager::mcp::{McpService, ToolDef};
use anyhow::anyhow;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, EventTarget, Manager};

/// Event name tool and resource calls are delivered under.
pub const TOOL_CALL_EVENT: &str = "shell://agent-tool-call";

/// One call awaiting a JS answer: the window it was delivered to (only
/// that window may answer it) and the sender waking the blocked call.
struct PendingCall {
    window: String,
    sender: Sender<ToolAnswer>,
}

/// The pending-call map: request id -> the call awaiting its answer.
type PendingMap = Arc<Mutex<HashMap<String, PendingCall>>>;
/// A JS handler's answer: the result value, or its error message.
type ToolAnswer = Result<Value, String>;
/// Test-only delivery hook: stands in for the webview event emit.
#[cfg(test)]
type TestSink = Arc<dyn Fn(&str, Value) -> anyhow::Result<()> + Send + Sync>;

/// A tool definition registered from JS. The handler stays in JS — in the
/// webview window that registered it, tracked by label — and Rust only
/// keeps the schema and brokers the calls.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JsTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// The webview window holding the JS handler, and the only window that
    /// owns the name: calls are emitted to it alone, only it may answer
    /// them or unregister the tool, and the entry is dropped when it
    /// navigates, reloads or closes.
    pub window: String,
    pub registered_at: i64,
}

/// A resource definition registered from JS.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JsResource {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
    pub window: String,
    pub registered_at: i64,
}

/// Name of the built-in tool listing registered resources.
pub const LIST_RESOURCES_TOOL: &str = "app_list_resources";
/// Name of the built-in tool reading one registered resource.
pub const READ_RESOURCE_TOOL: &str = "app_read_resource";

/// Registry of JS-registered tools/resources plus the pending tool calls
/// awaiting a JS answer.
///
/// `call` runs on the in-process MCP server's request thread, which the
/// crate serves one request at a time: one slow JS handler delays every
/// subsequent harness tool call by up to `timeout`.
#[derive(Clone)]
pub struct JsToolRegistry {
    tools: Arc<Mutex<HashMap<String, JsTool>>>,
    resources: Arc<Mutex<HashMap<String, JsResource>>>,
    pending: PendingMap,
    app: Option<AppHandle>,
    /// How long a tool call waits for the JS handler before giving up.
    pub timeout: Duration,
    #[cfg(test)]
    test_sink: Option<TestSink>,
}

impl std::fmt::Debug for JsToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsToolRegistry")
            .field("tools", &self.tools)
            .field("resources", &self.resources)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Names a JS tool may not take: the meta tools served to hosted harnesses
/// and every built-in tool of the Pattern 2 MCP server (one registry feeds
/// both surfaces, so a JS tool must not shadow either).
pub fn validate_tool_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("tool must have a name".to_string());
    }
    if name.len() > 64
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Err(format!(
            "invalid tool name '{name}': use 1-64 characters from A-Z a-z 0-9 _ - ."
        ));
    }
    if name == LIST_RESOURCES_TOOL
        || name == READ_RESOURCE_TOOL
        || crate::agent::mcp_service::is_builtin_tool(name)
        || crate::agent::security::is_special_cased_tool(name)
    {
        return Err(format!(
            "tool name '{name}' collides with a built-in app-ly tool; choose another name"
        ));
    }
    Ok(())
}

/// Resource URIs a JS resource may not take: app-ly's own `app://`
/// resources, which external agents read from the built-in handlers.
pub fn validate_resource_uri(uri: &str) -> Result<(), String> {
    if uri.trim().is_empty() {
        return Err("resource must have a uri".to_string());
    }
    if crate::agent::mcp_service::is_builtin_resource(uri) {
        return Err(format!(
            "resource uri '{uri}' collides with a built-in app-ly resource; choose another uri"
        ));
    }
    Ok(())
}

impl JsToolRegistry {
    pub fn new(app: AppHandle, timeout: Duration) -> Self {
        Self {
            tools: Arc::new(Mutex::new(HashMap::new())),
            resources: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            app: Some(app),
            timeout,
            #[cfg(test)]
            test_sink: None,
        }
    }

    /// A registry with no webview behind it — tests only. Every call that
    /// needs a webview fails with "no webview", which is itself testable.
    #[cfg(test)]
    pub(crate) fn new_without_app(timeout: Duration) -> Self {
        Self {
            tools: Arc::new(Mutex::new(HashMap::new())),
            resources: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            app: None,
            timeout,
            test_sink: None,
        }
    }

    /// Tests only: deliver calls to `sink` instead of a webview, so the
    /// pending-call round trip can be driven without JS.
    #[cfg(test)]
    pub(crate) fn with_test_sink(mut self, sink: TestSink) -> Self {
        self.test_sink = Some(sink);
        self
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    /// Whether a window still exists. Without an app (tests) every owner
    /// counts as live, so ownership conflicts stay testable.
    fn window_alive(&self, label: &str) -> bool {
        match &self.app {
            Some(app) => app.get_webview_window(label).is_some(),
            None => true,
        }
    }

    /// The refusal for a name another live window owns.
    fn owned_elsewhere(&self, kind: &str, key: &str, owner: &str, window: &str) -> Option<String> {
        (owner != window && self.window_alive(owner)).then(|| {
            format!("{kind} '{key}' is already registered by window '{owner}'; unregister it there first")
        })
    }

    /// Register (or, from the owning window, replace) a tool. A name
    /// another live window owns is refused rather than taken over.
    pub fn register_tool(
        &self,
        name: &str,
        description: &str,
        input_schema: Value,
        window: &str,
    ) -> Result<JsTool, String> {
        let tool = JsTool {
            name: name.to_string(),
            description: description.to_string(),
            input_schema,
            window: window.to_string(),
            registered_at: Self::now(),
        };
        let mut tools = self.tools.lock().unwrap();
        if let Some(existing) = tools.get(name) {
            if let Some(error) = self.owned_elsewhere("tool", name, &existing.window, window) {
                return Err(error);
            }
        }
        tools.insert(tool.name.clone(), tool.clone());
        Ok(tool)
    }

    /// Remove a tool, when `window` owns it. `false`: no such tool, or
    /// another window's.
    pub fn unregister_tool(&self, name: &str, window: &str) -> bool {
        let mut tools = self.tools.lock().unwrap();
        match tools.get(name) {
            Some(tool) if tool.window == window => tools.remove(name).is_some(),
            _ => false,
        }
    }

    /// Forget everything a window registered, and fail the calls still
    /// waiting on it: called when the window navigates, reloads or closes,
    /// since its handlers are gone with the page.
    pub fn drop_window(&self, window: &str) {
        self.tools
            .lock()
            .unwrap()
            .retain(|_, tool| tool.window != window);
        self.resources
            .lock()
            .unwrap()
            .retain(|_, resource| resource.window != window);
        let orphaned: Vec<PendingCall> = {
            let mut pending = self.pending.lock().unwrap();
            let ids: Vec<String> = pending
                .iter()
                .filter(|(_, call)| call.window == window)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| pending.remove(&id))
                .collect()
        };
        for call in orphaned {
            let _ = call.sender.send(Err(
                "the window that registered this handler closed or navigated away".to_string(),
            ));
        }
    }

    pub fn list_tools(&self) -> Vec<JsTool> {
        let mut tools: Vec<JsTool> = self.tools.lock().unwrap().values().cloned().collect();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        tools
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.lock().unwrap().contains_key(name)
    }

    pub fn get_resource(&self, uri: &str) -> Option<JsResource> {
        self.resources.lock().unwrap().get(uri).cloned()
    }

    /// Register (or, from the owning window, replace) a resource. A uri
    /// another live window owns is refused rather than taken over.
    pub fn register_resource(
        &self,
        uri: &str,
        name: &str,
        description: &str,
        mime_type: &str,
        window: &str,
    ) -> Result<JsResource, String> {
        let resource = JsResource {
            uri: uri.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            mime_type: mime_type.to_string(),
            window: window.to_string(),
            registered_at: Self::now(),
        };
        let mut resources = self.resources.lock().unwrap();
        if let Some(existing) = resources.get(uri) {
            if let Some(error) = self.owned_elsewhere("resource", uri, &existing.window, window) {
                return Err(error);
            }
        }
        resources.insert(resource.uri.clone(), resource.clone());
        Ok(resource)
    }

    /// Remove a resource, when `window` owns it.
    pub fn unregister_resource(&self, uri: &str, window: &str) -> bool {
        let mut resources = self.resources.lock().unwrap();
        match resources.get(uri) {
            Some(resource) if resource.window == window => resources.remove(uri).is_some(),
            _ => false,
        }
    }

    pub fn list_resources(&self) -> Vec<JsResource> {
        let mut resources: Vec<JsResource> =
            self.resources.lock().unwrap().values().cloned().collect();
        resources.sort_by(|a, b| a.uri.cmp(&b.uri));
        resources
    }

    /// Deliver a JS handler's answer to a pending tool call. Only the
    /// window the call was delivered to may answer it; `false` means no
    /// such pending call (already answered, timed out, unknown id) or an
    /// answer from another window, which leaves the call pending.
    pub fn resolve_tool_result(&self, request_id: &str, window: &str, result: ToolAnswer) -> bool {
        let call = {
            let mut pending = self.pending.lock().unwrap();
            match pending.get(request_id) {
                Some(call) if call.window == window => pending.remove(request_id),
                _ => None,
            }
        };
        match call {
            Some(call) => call.sender.send(result).is_ok(),
            None => false,
        }
    }

    /// Forward one call to a JS handler and wait for its answer.
    /// Runs on the in-process MCP server's request thread, which may block.
    /// The event goes to the window that registered the tool or resource;
    /// with more than one agent window open, a broadcast would let a window
    /// without the handler race a spurious error answer against the real one.
    fn forward_to_js(
        &self,
        request_id: &str,
        window_label: &str,
        payload: Value,
    ) -> agent_manager::Result<Value> {
        let (tx, rx): (Sender<ToolAnswer>, Receiver<ToolAnswer>) = channel();

        let mut event = json!({ "requestId": request_id });
        if let (Value::Object(event), Value::Object(source)) = (&mut event, &payload) {
            for (key, value) in source {
                event.insert(key.clone(), value.clone());
            }
        }

        self.pending.lock().unwrap().insert(
            request_id.to_string(),
            PendingCall {
                window: window_label.to_string(),
                sender: tx,
            },
        );
        if let Err(e) = self.deliver(window_label, event) {
            self.pending.lock().unwrap().remove(request_id);
            return Err(e);
        }

        match rx.recv_timeout(self.timeout) {
            Ok(answer) => answer.map_err(|message| anyhow!("JS handler failed: {message}")),
            // A late answer finds nothing to resolve into; the entry is
            // removed so the map cannot grow without bound.
            Err(_) => {
                self.pending.lock().unwrap().remove(request_id);
                Err(anyhow!(
                    "call timed out after {} ms",
                    self.timeout.as_millis()
                ))
            }
        }
    }

    /// Emit one call event to the window holding the handler.
    fn deliver(&self, window_label: &str, event: Value) -> agent_manager::Result<()> {
        #[cfg(test)]
        if let Some(sink) = &self.test_sink {
            return sink(window_label, event);
        }
        let app = match &self.app {
            Some(app) => app,
            None => anyhow::bail!("no webview to deliver the call to"),
        };
        if app.get_webview_window(window_label).is_none() {
            anyhow::bail!("the window that registered this handler is closed");
        }
        // Targeted, not `emit`: in Tauri 2 `emit` on a window still
        // broadcasts to every webview. shell-agent.js listens with the
        // matching target, and ignores calls for names it did not register.
        app.emit_to(
            EventTarget::webview_window(window_label),
            TOOL_CALL_EVENT,
            event,
        )
        .map_err(|_| anyhow!("no webview to deliver the call to"))
    }

    /// Call one JS-registered tool.
    pub(crate) fn call_js_tool(
        &self,
        name: &str,
        arguments: Value,
    ) -> agent_manager::Result<Value> {
        let window = self
            .tools
            .lock()
            .unwrap()
            .get(name)
            .map(|tool| tool.window.clone())
            .ok_or_else(|| anyhow!("unknown tool: {name}"))?;
        let request_id = uuid::Uuid::new_v4().to_string();
        self.forward_to_js(
            &request_id,
            &window,
            json!({ "kind": "tool", "name": name, "arguments": arguments }),
        )
    }

    /// Read one resource through its JS handler, same round trip as tools.
    pub(crate) fn read_js_resource(&self, uri: &str) -> agent_manager::Result<Value> {
        let window = self
            .resources
            .lock()
            .unwrap()
            .get(uri)
            .map(|resource| resource.window.clone())
            .ok_or_else(|| anyhow!("unknown resource: {uri}"))?;
        let request_id = uuid::Uuid::new_v4().to_string();
        self.forward_to_js(
            &request_id,
            &window,
            json!({ "kind": "resource", "uri": uri }),
        )
    }
}

impl McpService for JsToolRegistry {
    fn tools(&self) -> Vec<ToolDef> {
        let mut defs: Vec<ToolDef> = self
            .list_tools()
            .into_iter()
            .map(|tool| ToolDef {
                name: tool.name,
                description: tool.description,
                input_schema: tool.input_schema,
            })
            .collect();
        defs.push(ToolDef {
            name: LIST_RESOURCES_TOOL.to_string(),
            description: "List the resources this app registered for the agent.".to_string(),
            input_schema: json!({ "type": "object", "properties": {}, "required": [] }),
        });
        defs.push(ToolDef {
            name: READ_RESOURCE_TOOL.to_string(),
            description: "Read one registered app resource by uri.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "uri": { "type": "string" } },
                "required": ["uri"],
            }),
        });
        defs
    }

    fn call(&self, name: &str, arguments: Value) -> agent_manager::Result<Value> {
        match name {
            LIST_RESOURCES_TOOL => Ok(json!(self.list_resources())),
            READ_RESOURCE_TOOL => {
                let uri = arguments
                    .get("uri")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing uri argument"))?;
                self.read_js_resource(uri)
            }
            name => self.call_js_tool(name, arguments),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_without_a_webview_leave_no_pending_entry() {
        let registry = JsToolRegistry::new_without_app(Duration::from_millis(50));
        registry
            .register_tool("t", "test tool", json!({}), "main")
            .unwrap();
        assert!(registry.list_tools().len() == 1);
        assert_eq!(registry.list_tools()[0].window, "main");

        // The call cannot be delivered, and the pending entry is gone
        // rather than leaking for a late answer to find.
        let result = registry.call_js_tool("t", json!({}));
        assert!(result.is_err());
        assert!(registry.pending.lock().unwrap().is_empty());

        // So a very late answer resolves nothing.
        assert!(!registry.resolve_tool_result("req-late", "main", Ok(json!(null))));
    }

    #[test]
    fn pending_answers_resolve_exactly_once() {
        let registry = JsToolRegistry::new_without_app(Duration::from_millis(50));
        let (tx, rx): (Sender<ToolAnswer>, Receiver<ToolAnswer>) = channel();
        registry.pending.lock().unwrap().insert(
            "req-1".to_string(),
            PendingCall {
                window: "main".to_string(),
                sender: tx,
            },
        );

        // Another window cannot answer the call...
        assert!(!registry.resolve_tool_result("req-1", "agent-x", Ok(json!({ "ok": false }))));
        // ...the first answer from its window wins and the entry is consumed...
        assert!(registry.resolve_tool_result("req-1", "main", Ok(json!({ "ok": true }))));
        match rx.recv() {
            Ok(Ok(value)) => assert_eq!(value["ok"], Value::Bool(true)),
            other => panic!("unexpected reply: {other:?}"),
        }
        // ...the second is a no-op.
        assert!(!registry.resolve_tool_result("req-1", "main", Ok(Value::Null)));
    }

    #[test]
    fn unknown_tools_and_resources_reject() {
        let registry = JsToolRegistry::new_without_app(Duration::from_millis(50));
        assert!(registry.call("missing", json!({})).is_err());
        assert!(!registry.unregister_tool("missing", "main"));
        registry
            .register_resource("notes://x", "x", "", "application/json", "main")
            .unwrap();
        assert_eq!(registry.list_resources().len(), 1);
        assert!(registry.unregister_resource("notes://x", "main"));
    }

    #[test]
    fn tool_names_must_not_shadow_builtins() {
        assert!(validate_tool_name("get_notes").is_ok());
        assert!(validate_tool_name("").is_err());
        assert!(validate_tool_name("has space").is_err());
        for reserved in [
            "read_file",
            "eval_window",
            "execute_command",
            "shell_run",
            "shell_spawn",
            "save_file",
            "open_file",
            LIST_RESOURCES_TOOL,
        ] {
            let error = validate_tool_name(reserved).unwrap_err();
            assert!(error.contains("collides"), "{reserved}: {error}");
        }
    }

    #[test]
    fn a_delivered_call_resolves_through_the_pending_map() {
        let registry = JsToolRegistry::new_without_app(Duration::from_secs(2));
        let answering = registry.clone();
        let registry = registry.with_test_sink(Arc::new(move |window, event| {
            assert_eq!(window, "main");
            let answering = answering.clone();
            std::thread::spawn(move || {
                let id = event["requestId"].as_str().unwrap().to_string();
                let echoed = json!({ "echo": event["arguments"].clone() });
                answering.resolve_tool_result(&id, "main", Ok(echoed));
            });
            Ok(())
        }));
        registry
            .register_tool("echo", "", json!({}), "main")
            .unwrap();
        let value = registry.call_js_tool("echo", json!({ "x": 1 })).unwrap();
        assert_eq!(value["echo"]["x"], 1);
        assert!(registry.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn mcp_surface_exposes_the_meta_tools() {
        let registry = JsToolRegistry::new_without_app(Duration::from_millis(50));
        registry
            .register_tool("t", "test tool", json!({}), "main")
            .unwrap();
        let names: Vec<String> = registry.tools().into_iter().map(|def| def.name).collect();
        assert!(names.contains(&"t".to_string()));
        assert!(names.contains(&LIST_RESOURCES_TOOL.to_string()));
        assert!(names.contains(&READ_RESOURCE_TOOL.to_string()));
    }

    #[test]
    fn resource_uris_must_not_shadow_builtins() {
        assert!(validate_resource_uri("notes://all").is_ok());
        assert!(validate_resource_uri("app://notes").is_ok());
        assert!(validate_resource_uri("").is_err());
        for reserved in [
            "app://settings",
            "app://screens",
            "app://window",
            "app://commands",
            "app://files",
            "app://config",
        ] {
            let error = validate_resource_uri(reserved).unwrap_err();
            assert!(error.contains("collides"), "{reserved}: {error}");
        }
    }

    #[test]
    fn a_name_belongs_to_the_window_that_registered_it() {
        let registry = JsToolRegistry::new_without_app(Duration::from_millis(50));
        registry
            .register_tool("t", "v1", json!({}), "main")
            .unwrap();
        // The owner may replace its own tool...
        let replaced = registry
            .register_tool("t", "v2", json!({}), "main")
            .unwrap();
        assert_eq!(replaced.description, "v2");
        // ...another live window may not take it over...
        let error = registry
            .register_tool("t", "stolen", json!({}), "agent-1")
            .unwrap_err();
        assert!(error.contains("already registered"), "{error}");
        assert_eq!(registry.list_tools()[0].window, "main");
        // ...nor unregister it.
        assert!(!registry.unregister_tool("t", "agent-1"));
        assert!(registry.has_tool("t"));
        assert!(registry.unregister_tool("t", "main"));

        registry
            .register_resource("notes://all", "notes", "", "application/json", "main")
            .unwrap();
        assert!(registry
            .register_resource("notes://all", "notes", "", "application/json", "agent-1")
            .is_err());
        assert!(!registry.unregister_resource("notes://all", "agent-1"));
        assert!(registry.get_resource("notes://all").is_some());
    }

    #[test]
    fn dropping_a_window_forgets_its_entries_and_fails_its_calls() {
        let registry = JsToolRegistry::new_without_app(Duration::from_secs(5));
        registry
            .register_tool("mine", "", json!({}), "main")
            .unwrap();
        registry
            .register_tool("theirs", "", json!({}), "agent-1")
            .unwrap();
        registry
            .register_resource("notes://all", "notes", "", "application/json", "main")
            .unwrap();
        let (tx, rx): (Sender<ToolAnswer>, Receiver<ToolAnswer>) = channel();
        registry.pending.lock().unwrap().insert(
            "req-1".to_string(),
            PendingCall {
                window: "main".to_string(),
                sender: tx,
            },
        );

        registry.drop_window("main");

        let names: Vec<String> = registry.list_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["theirs"]);
        assert!(registry.list_resources().is_empty());
        // The in-flight call fails now rather than at the timeout.
        assert!(rx
            .recv_timeout(Duration::from_millis(100))
            .unwrap()
            .is_err());
        assert!(registry.pending.lock().unwrap().is_empty());
        // And the name is free for another window.
        registry
            .register_tool("mine", "", json!({}), "agent-1")
            .unwrap();
    }
}
