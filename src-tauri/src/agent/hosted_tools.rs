//! The tool set served to hosted harnesses (Pattern 1): the app's JS tools
//! plus the app-ly built-ins `[agent.security]` turns on.
//!
//! agent-manager takes one in-process MCP service per run. This composes
//! the JS tool registry (`tools.rs`, unchanged: app tools plus
//! `app_list_resources` / `app_read_resource`) with the Pattern 2 service
//! (`mcp_service.rs`) built over a deny-most validator
//! (`SecurityValidator::for_hosted_agent`). Names cannot collide:
//! `validate_tool_name` refuses every built-in name for JS tools, and the
//! built-in service is built without the JS registry (`allowAppTools` off),
//! so it never lists app tools a second time.

use super::mcp::McpService as _;
use super::mcp_service::{is_builtin_tool, AppLyMcpService};
use super::tools::JsToolRegistry;
use agent_manager::mcp::{McpService, ToolDef};
use anyhow::anyhow;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// JS tools + gated built-ins, as one agent-manager `McpService`.
#[derive(Clone)]
pub struct HostedToolService {
    registry: Arc<JsToolRegistry>,
    /// The Pattern 2 service over `[agent.security]`. Absent: JS tools only
    /// (tests, and any manager built without the app context).
    builtin: Option<Arc<AppLyMcpService>>,
}

impl HostedToolService {
    pub fn new(registry: Arc<JsToolRegistry>, builtin: Option<AppLyMcpService>) -> Self {
        Self {
            registry,
            builtin: builtin.map(Arc::new),
        }
    }

    /// The gated built-in tool definitions (GUI-only tools only when the
    /// service has a window, as for Pattern 2).
    fn builtin_defs(&self) -> Vec<ToolDef> {
        let Some(builtin) = &self.builtin else {
            return Vec::new();
        };
        builtin
            .tools()
            .into_iter()
            .map(|tool| ToolDef {
                name: tool.name,
                description: tool.description.unwrap_or_default(),
                input_schema: tool.input_schema,
            })
            .collect()
    }

    /// Run one built-in call. The in-process MCP server calls from its own
    /// plain thread, so blocking on the app runtime here is safe.
    fn call_builtin(
        builtin: &AppLyMcpService,
        name: &str,
        arguments: Value,
    ) -> agent_manager::Result<Value> {
        let args: HashMap<String, Value> = match arguments {
            Value::Object(map) => map.into_iter().collect(),
            Value::Null => HashMap::new(),
            _ => return Err(anyhow!("tool arguments must be an object")),
        };
        let response = tauri::async_runtime::block_on(builtin.call_tool(name, args))
            .map_err(|e| anyhow!(e.message))?;
        if response.is_error == Some(true) {
            return Err(anyhow!(match response.data() {
                Value::String(text) => text,
                other => other.to_string(),
            }));
        }
        Ok(response.data())
    }
}

impl McpService for HostedToolService {
    fn tools(&self) -> Vec<ToolDef> {
        let mut defs = self.registry.tools();
        defs.extend(self.builtin_defs());
        defs
    }

    fn call(&self, name: &str, arguments: Value) -> agent_manager::Result<Value> {
        match &self.builtin {
            // Built-in names never reach the registry: a gated-off built-in
            // is refused by the built-in service's own validator (absent
            // from tools/list, and an in-band error naming the key).
            Some(builtin) if is_builtin_tool(name) => Self::call_builtin(builtin, name, arguments),
            _ => self.registry.call(name, arguments),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::security::SecurityValidator;
    use crate::agent::tools::{LIST_RESOURCES_TOOL, READ_RESOURCE_TOOL};
    use crate::config::McpSecurityConfig;
    use serde_json::json;
    use std::path::PathBuf;
    use std::time::Duration;

    fn registry() -> Arc<JsToolRegistry> {
        let registry = JsToolRegistry::new_without_app(Duration::from_millis(50));
        registry
            .register_tool("app_notes", "Notes", json!({}), "main")
            .unwrap();
        Arc::new(registry)
    }

    fn service(config: Option<McpSecurityConfig>) -> HostedToolService {
        let data = PathBuf::from("/tmp/app-ly-hosted-tools-test");
        let security = SecurityValidator::for_hosted_agent(&config, Vec::new(), data.clone());
        let builtin = AppLyMcpService::new(security, data, PathBuf::from("/tmp"), Vec::new());
        HostedToolService::new(registry(), Some(builtin))
    }

    fn names(service: &HostedToolService) -> Vec<String> {
        service.tools().into_iter().map(|t| t.name).collect()
    }

    fn windowed_names(config: Option<McpSecurityConfig>) -> Vec<String> {
        let service = service(config);
        let mut names: Vec<String> = service
            .registry
            .tools()
            .into_iter()
            .map(|t| t.name)
            .collect();
        names.extend(
            service
                .builtin
                .unwrap()
                .tools_for(true)
                .into_iter()
                .map(|t| t.name),
        );
        names
    }

    const GATED: &[&str] = &[
        "eval_window",
        "query_elements",
        "click_element",
        "fill_element",
        "get_window_body",
        "navigate",
        "open_window",
        "list_windows",
        "close_window",
        "toggle_devtools",
        "http_fetch",
        "read_clipboard",
        "write_clipboard",
        "db_query",
        "db_execute",
        "db_close",
    ];

    #[test]
    fn absent_table_serves_js_tools_and_only_ungated_builtins() {
        for listed in [names(&service(None)), windowed_names(None)] {
            for tool in ["app_notes", LIST_RESOURCES_TOOL, READ_RESOURCE_TOOL] {
                assert!(listed.contains(&tool.to_string()), "{tool}: {listed:?}");
            }
            for tool in GATED {
                assert!(!listed.contains(&tool.to_string()), "{tool}: {listed:?}");
            }
            // Files (restricted to dataPath), logging, settings stay on.
            for tool in ["read_file", "list_files", "log", "get_settings"] {
                assert!(listed.contains(&tool.to_string()), "{tool}: {listed:?}");
            }
        }
        // An empty table is the same as an absent one.
        assert_eq!(
            windowed_names(Some(McpSecurityConfig::default())),
            windowed_names(None)
        );
    }

    #[test]
    fn element_interaction_lists_page_and_window_tools_with_a_window_only() {
        let config = McpSecurityConfig {
            allow_element_interaction: Some(true),
            allow_fetch: Some(false),
            allowed_commands: Some(Vec::new()),
            ..Default::default()
        };
        let listed = windowed_names(Some(config.clone()));
        for tool in [
            "eval_window",
            "query_elements",
            "click_element",
            "fill_element",
            "get_window_body",
            "navigate",
            "open_window",
            "list_windows",
            "close_window",
            "app_notes",
        ] {
            assert!(listed.contains(&tool.to_string()), "{tool}: {listed:?}");
        }
        // toggle_devtools also needs showDevMenu; fetch/clipboard/db stay off.
        for tool in [
            "toggle_devtools",
            "http_fetch",
            "read_clipboard",
            "db_query",
        ] {
            assert!(!listed.contains(&tool.to_string()), "{tool}: {listed:?}");
        }
        // Without a window (no GUI) page and window tools are absent.
        let headless = names(&service(Some(config)));
        for tool in [
            "query_elements",
            "eval_window",
            "list_windows",
            "get_window_size",
        ] {
            assert!(
                !headless.contains(&tool.to_string()),
                "{tool}: {headless:?}"
            );
        }
        assert!(headless.contains(&"app_notes".to_string()));
    }

    #[test]
    fn gated_off_builtins_are_refused_with_the_agent_table_named() {
        let service = service(None);
        for tool in ["query_elements", "http_fetch", "db_query", "open_window"] {
            let error = service
                .call(
                    tool,
                    json!({ "url": "https://example.com", "selector": "a" }),
                )
                .unwrap_err()
                .to_string();
            assert!(error.contains("[agent.security]"), "{tool}: {error}");
        }
        let error = service
            .call("execute_command", json!({ "name": "git" }))
            .unwrap_err()
            .to_string();
        assert!(error.contains("not in agent allowlist"), "{error}");
    }

    #[test]
    fn page_tools_refuse_agent_windows() {
        let service = service(Some(McpSecurityConfig {
            allow_element_interaction: Some(true),
            ..Default::default()
        }));
        for tool in [
            "eval_window",
            "query_elements",
            "get_window_body",
            "navigate",
        ] {
            let error = service
                .call(
                    tool,
                    json!({ "window": "agent-chat", "script": "1", "selector": "a", "url": "shell://localhost/" }),
                )
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("cannot target agent windows"),
                "{tool}: {error}"
            );
        }
        // The default target is `main`: refused here only for want of a window.
        let error = service
            .call("query_elements", json!({ "selector": "a" }))
            .unwrap_err()
            .to_string();
        assert!(!error.contains("agent windows"), "{error}");
    }

    #[test]
    fn js_tools_still_reach_the_registry() {
        let service = service(None);
        // No webview behind the test registry: the call reaches it and
        // fails there, not as an unknown built-in.
        let error = service
            .call("app_notes", json!({}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("webview"), "{error}");
        let resources = service.call(LIST_RESOURCES_TOOL, json!({})).unwrap();
        assert_eq!(resources, json!([]));
        // Without built-ins the service is exactly the registry.
        let plain = HostedToolService::new(registry(), None);
        assert_eq!(
            names(&plain),
            ["app_notes", LIST_RESOURCES_TOOL, READ_RESOURCE_TOOL]
        );
    }
}
