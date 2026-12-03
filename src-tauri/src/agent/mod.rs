//! Agent integration module for app-ly.
//!
//! Two independent patterns, two protocols:
//!
//! ## Pattern 1 (internal): app-ly hosts an agent
//! - `session` — real harness sessions through the **agent-manager**
//!   crate: `RunSpec` → `provision` → structured I/O bridge, with the
//!   harness's events projected onto the ACP shape for the JS side
//! - `tools` — the JS tool/resource registry, served to the harness as an
//!   in-process MCP server (agent-manager's `inproc-mcp`)
//! - `agent_window` — a separate chat window over the same `shell://`
//!   protocol
//! - `commands` — the `window.shell.agent` JS API
//!
//! ## Pattern 2 (external): external agents connect to app-ly
//! - `mcp` / `mcp_server` / `mcp_service` — an MCP (Model Context Protocol)
//!   JSON-RPC server exposing app-ly features (files, commands, windows,
//!   eval) to external agents, plus the headless `app-ly agent` CLI gateway
//!
//! `security` is shared by Pattern 2's server and CLI paths.

pub mod agent_window;
pub mod commands;
pub mod history;
pub mod hosted_tools;
pub mod mcp;
pub mod mcp_server;
pub mod mcp_service;
pub mod security;
pub mod session;
pub mod tools;

#[cfg(test)]
mod tests {
    use crate::config::AgentConfig;

    #[test]
    fn present_agent_table_defaults_to_enabled() {
        // No keys at all: hosting is on, everything else defaults.
        let config: AgentConfig = toml::from_str("").unwrap();
        assert!(config.enabled.unwrap_or(true));
        assert!(config.allowed_harnesses.is_none());
        assert!(config.isolate.is_none());
        assert!(config.harnesses.is_none());
    }

    #[test]
    fn agent_table_parses_harnesses_and_isolation() {
        let config: AgentConfig = toml::from_str(
            r#"
            enabled = false
            isolate = "dev"
            toolTimeoutMs = 5000
            defaultModel = "sonnet"
            allowedHarnesses = ["claude"]

            [[harnesses]]
            name = "claude"
            executable = "/opt/claude"

            [harnesses.env]
            KEY = "value"
            "#,
        )
        .unwrap();
        assert_eq!(config.enabled, Some(false));
        assert_eq!(config.isolate.as_deref(), Some("dev"));
        assert_eq!(config.tool_timeout_ms, Some(5000));
        assert_eq!(config.default_model.as_deref(), Some("sonnet"));
        assert_eq!(config.allowed_harnesses.unwrap(), ["claude"]);
        let harnesses = config.harnesses.unwrap();
        assert_eq!(harnesses.len(), 1);
        assert_eq!(harnesses[0].name, "claude");
        assert_eq!(harnesses[0].executable.as_deref(), Some("/opt/claude"));
        assert_eq!(harnesses[0].env.as_ref().unwrap()["KEY"], "value");
    }
}
