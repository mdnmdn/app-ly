//! MCP (Model Context Protocol) types for external agent integration
//!
//! The wire types for Pattern 2, where external agents connect to app-ly's
//! MCP server over Streamable HTTP. Shapes follow the MCP specification
//! (2025-06-18; 2025-03-26 and 2024-11-05 clients are answered in their own
//! dated version): optional fields are omitted rather than sent as `null`,
//! and a JSON-RPC response carries exactly one of `result` / `error`.
//!
//! Based on the MCP specification: https://modelcontextprotocol.io/specification

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

/// MCP Request types
pub const MCP_REQUEST_INITIALIZE: &str = "initialize";
pub const MCP_REQUEST_TOOLS_LIST: &str = "tools/list";
pub const MCP_REQUEST_TOOLS_CALL: &str = "tools/call";
pub const MCP_REQUEST_RESOURCES_LIST: &str = "resources/list";
pub const MCP_REQUEST_RESOURCES_READ: &str = "resources/read";
pub const MCP_REQUEST_RESOURCE_TEMPLATES_LIST: &str = "resources/templates/list";
pub const MCP_REQUEST_PING: &str = "ping";

/// Protocol versions this server speaks, newest first. A client asking for
/// one of these gets it echoed back; anything else gets the newest.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// The protocol version to answer an `initialize` with.
pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|version| {
            SUPPORTED_PROTOCOL_VERSIONS
                .iter()
                .find(|supported| **supported == version)
                .copied()
        })
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0])
}

/// Server description, served at `/info` and summarised in `initialize`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerInfo {
    pub name: String,
    pub version: String,
    pub capabilities: McpServerCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

impl McpServerInfo {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            capabilities: McpServerCapabilities::default(),
            instructions: None,
        }
    }

    pub fn with_capabilities(mut self, capabilities: McpServerCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
}

/// Which feature families the server offers. Rendered into the spec's
/// capability objects by [`McpServerCapabilities::to_wire`].
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpServerCapabilities {
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub resources: bool,
    #[serde(default)]
    pub prompts: bool,
}

impl McpServerCapabilities {
    /// The spec's `ServerCapabilities` object: one sub-object per offered
    /// feature. There is no server-to-client stream (no SSE), so nothing is
    /// ever announced as changing.
    pub fn to_wire(&self) -> Value {
        let mut capabilities = serde_json::Map::new();
        if self.tools {
            capabilities.insert("tools".into(), json!({ "listChanged": false }));
        }
        if self.resources {
            capabilities.insert(
                "resources".into(),
                json!({ "subscribe": false, "listChanged": false }),
            );
        }
        if self.prompts {
            capabilities.insert("prompts".into(), json!({ "listChanged": false }));
        }
        Value::Object(capabilities)
    }
}

/// `initialize` params as clients send them. Every field is optional so an
/// older or sloppier client still gets an answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpInitializeRequest {
    #[serde(default)]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Value>,
    #[serde(default)]
    pub client_info: Option<McpClientInfo>,
}

/// MCP client (or server) implementation info.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpClientInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
}

/// `initialize` result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpInitializeResponse {
    pub protocol_version: String,
    pub capabilities: Value,
    pub server_info: McpClientInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// The input schema every tool without arguments advertises: the spec
/// requires an object schema.
pub fn empty_object_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// Coerce a schema into the object schema MCP requires: a missing, non-object
/// or untyped schema becomes (or gains) `"type": "object"`.
pub fn object_schema(schema: Option<Value>) -> Value {
    match schema {
        Some(Value::Object(mut map)) => {
            map.entry("type").or_insert_with(|| json!("object"));
            if map.get("type") == Some(&json!("object")) {
                map.entry("properties").or_insert_with(|| json!({}));
            }
            Value::Object(map)
        }
        _ => empty_object_schema(),
    }
}

/// MCP Tool definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

impl McpTool {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: Some(description.into()),
            input_schema: empty_object_schema(),
        }
    }

    pub fn with_schema(mut self, schema: Value) -> Self {
        self.input_schema = object_schema(Some(schema));
        self
    }
}

/// MCP Resource definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

impl McpResource {
    pub fn new(uri: impl Into<String>) -> Self {
        let uri = uri.into();
        Self {
            name: uri.clone(),
            uri,
            description: None,
            mime_type: None,
            size: None,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }
}

/// MCP Tools List response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolsListResponse {
    pub tools: Vec<McpTool>,
}

/// MCP Resources List response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourcesListResponse {
    pub resources: Vec<McpResource>,
}

/// MCP Tool Call request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallRequest {
    pub name: String,
    #[serde(default)]
    pub arguments: Option<HashMap<String, Value>>,
}

/// MCP Tool Call result: content blocks, plus `structuredContent` when the
/// tool returned a JSON object. `isError: true` marks an in-band tool
/// failure the model gets to see, per the spec.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallResponse {
    pub content: Vec<McpContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(rename = "isError", default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl McpToolCallResponse {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.content.push(McpContent::Text { text: text.into() });
        self
    }

    /// A JSON result: serialized as a text block (what every client can show
    /// the model) and, when it is an object, also as `structuredContent`.
    pub fn with_data(mut self, data: Value) -> Self {
        let text = match &data {
            Value::String(text) => text.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        self.content.push(McpContent::Text { text });
        if data.is_object() {
            self.structured_content = Some(data);
        }
        self
    }

    /// An in-band tool error.
    pub fn error(message: impl Into<String>) -> Self {
        let mut response = Self::new().with_text(message);
        response.is_error = Some(true);
        response
    }

    /// The result as one JSON value, for the CLI gateway: the structured
    /// content when present, else the text blocks (parsed as JSON when they
    /// are JSON).
    pub fn data(&self) -> Value {
        if let Some(structured) = &self.structured_content {
            return structured.clone();
        }
        let texts: Vec<Value> = self
            .content
            .iter()
            .map(|McpContent::Text { text }| {
                serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
            })
            .collect();
        match texts.len() {
            0 => Value::Null,
            1 => texts.into_iter().next().unwrap(),
            _ => Value::Array(texts),
        }
    }
}

/// MCP content blocks. Only text is produced: JSON results travel as text
/// plus `structuredContent`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum McpContent {
    Text { text: String },
}

/// MCP Resource Read request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceReadRequest {
    pub uri: String,
}

/// MCP Resource Read response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceReadResponse {
    pub contents: Vec<McpResourceContent>,
}

/// MCP text resource contents.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceContent {
    pub uri: String,
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub text: String,
}

/// JSON-RPC error object.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl McpError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(-32700, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(-32600, message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(-32602, message)
    }

    pub fn method_not_found(message: impl Into<String>) -> Self {
        Self::new(-32601, message)
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(-32603, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(-32001, message)
    }

    pub fn resource_not_found(message: impl Into<String>) -> Self {
        Self::new(-32002, message)
    }
}

/// JSON-RPC response: exactly one of `result` / `error` is serialized.
/// `id` is always present — `null` when the request's id could not be read.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResponse {
    #[serde(rename = "jsonrpc")]
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<McpError>,
}

impl McpResponse {
    pub fn success(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: Value, error: McpError) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// The response for a request whose id could not be read at all, per
    /// JSON-RPC: null id on the error path.
    pub fn unaddressed_error(error: McpError) -> Self {
        Self::error(Value::Null, error)
    }
}

/// Trait for MCP service implementations
#[async_trait::async_trait]
pub trait McpService: Send + Sync {
    /// Get server info
    fn server_info(&self) -> McpServerInfo;

    /// Get the list of available tools
    fn tools(&self) -> Vec<McpTool>;

    /// Get the list of available resources
    fn resources(&self) -> Vec<McpResource>;

    /// Call a tool. `Err` is a protocol-level failure (unknown tool, bad
    /// params); a tool that ran and failed answers `Ok` with `isError`.
    async fn call_tool(
        &self,
        name: &str,
        args: HashMap<String, Value>,
    ) -> Result<McpToolCallResponse, McpError>;

    /// Read a resource
    async fn read_resource(&self, uri: &str) -> Result<McpResourceReadResponse, McpError>;

    /// Handle initialize request
    async fn initialize(
        &self,
        request: McpInitializeRequest,
    ) -> Result<McpInitializeResponse, McpError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_call_response_carries_text_and_structured_data() {
        let response = McpToolCallResponse::new()
            .with_text("success")
            .with_data(json!({"result": "ok"}));

        assert_eq!(response.content.len(), 2);
        assert!(response.is_error.is_none());
        let wire = serde_json::to_value(&response).unwrap();
        assert_eq!(
            wire["content"][0],
            json!({"type": "text", "text": "success"})
        );
        assert_eq!(wire["content"][1]["type"], "text");
        assert_eq!(wire["structuredContent"]["result"], "ok");
        // No isError key at all on success.
        assert!(wire.get("isError").is_none());
    }

    #[test]
    fn tool_errors_are_in_band() {
        let wire = serde_json::to_value(McpToolCallResponse::error("boom")).unwrap();
        assert_eq!(wire["isError"], true);
        assert_eq!(wire["content"][0]["text"], "boom");
    }

    #[test]
    fn errors_carry_json_rpc_codes() {
        let error = McpError::method_not_found("Tool not found");
        assert_eq!(error.code, -32601);
        assert_eq!(error.message, "Tool not found");

        let error = McpError::invalid_params("Invalid parameters");
        assert_eq!(error.code, -32602);
    }

    #[test]
    fn responses_carry_exactly_one_of_result_and_error() {
        let ok =
            serde_json::to_value(McpResponse::success(json!(1), json!({"tools": []}))).unwrap();
        assert_eq!(ok["id"], 1);
        assert!(ok.get("result").is_some());
        assert!(ok.get("error").is_none());

        let err = serde_json::to_value(McpResponse::error(
            json!("a"),
            McpError::invalid_params("Invalid parameters"),
        ))
        .unwrap();
        assert_eq!(err["id"], "a");
        assert!(err.get("result").is_none());
        assert_eq!(err["error"]["code"], -32602);
        assert!(err["error"].get("data").is_none());

        let unaddressed = serde_json::to_value(McpResponse::unaddressed_error(
            McpError::parse_error("bad json"),
        ))
        .unwrap();
        assert_eq!(unaddressed["id"], Value::Null);
    }

    #[test]
    fn protocol_versions_are_echoed_when_supported() {
        assert_eq!(negotiate_protocol_version(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_protocol_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_protocol_version(Some("2024-11-05")), "2024-11-05");
        assert_eq!(negotiate_protocol_version(Some("1999-01-01")), "2025-06-18");
        assert_eq!(negotiate_protocol_version(None), "2025-06-18");
    }

    #[test]
    fn schemas_are_coerced_to_objects() {
        assert_eq!(object_schema(None), empty_object_schema());
        assert_eq!(object_schema(Some(json!({}))), empty_object_schema());
        assert_eq!(object_schema(Some(json!("nope"))), empty_object_schema());
        let schema = object_schema(Some(json!({"properties": {"a": {"type": "string"}}})));
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["a"]["type"], "string");
    }

    #[test]
    fn initialize_accepts_standard_client_params() {
        let request: McpInitializeRequest = serde_json::from_value(json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "roots": { "listChanged": true } },
            "clientInfo": { "name": "claude-code", "version": "2.1.0" }
        }))
        .unwrap();
        assert_eq!(request.protocol_version.as_deref(), Some("2025-06-18"));
        assert_eq!(request.client_info.unwrap().name, "claude-code");
    }
}
