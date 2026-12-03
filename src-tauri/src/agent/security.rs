//! Security validation for the external agent surface (Pattern 2).
//!
//! Every MCP tool call and resource read coming in over the MCP server or
//! the CLI gateway passes through here: command allowlists, file access
//! restricted to the data root, opt-in gates for page/window, fetch,
//! clipboard and database tools, and bearer token auth.

use crate::config::{CommandEntry, McpSecurityConfig};
use serde_json::Value;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};

/// Resolve `.` and `..` in a path without touching the filesystem. Symlinks
/// are left alone: containment here is lexical, not resolved.
fn lexical_absolute(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    resolved.push("..");
                }
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// Security validator for external agent operations.
#[derive(Debug, Clone)]
pub struct SecurityValidator {
    /// Allowed commands from app.toml
    allowed_commands: HashSet<String>,
    /// Commands allowed for external agents (subset of allowed_commands)
    agent_allowed_commands: HashSet<String>,
    /// Data root directory
    data_root: PathBuf,
    /// Whether to restrict file access to data root
    restrict_file_access: bool,
    /// Whether to allow element interaction (UI automation)
    allow_element_interaction: bool,
    /// Whether tools/resources registered from JS are served
    allow_app_tools: bool,
    /// Whether `http_fetch` is served (`allowFetch`)
    allow_fetch: bool,
    /// Whether `http_fetch` may reach loopback/private/link-local targets
    /// (`fetchAllowPrivate`)
    allow_fetch_private: bool,
    /// Whether `read_clipboard`/`write_clipboard` are served (`allowClipboard`)
    allow_clipboard: bool,
    /// Whether `db_query`/`db_execute`/`db_close` are served (`allowDatabase`)
    allow_database: bool,
    /// Authentication token (Pattern 2)
    auth_token: Option<String>,
    /// Whether authentication is required
    require_auth: bool,
    /// The app.toml table refusals point at (`mcp.security` or
    /// `agent.security`).
    table: &'static str,
}

impl SecurityValidator {
    /// Create a validator from the `[mcp.security]` table.
    pub fn from_mcp_config(
        config: &Option<McpSecurityConfig>,
        allowed_commands: Vec<CommandEntry>,
        data_root: PathBuf,
        token: Option<String>,
    ) -> Self {
        let mcp_config = config.as_ref();

        let allowed_command_names: HashSet<String> =
            allowed_commands.iter().map(|c| c.name.clone()).collect();

        // Absent (or empty) means external agents may run no command; names
        // outside `[[allowedCommands]]` are ignored by `allows_command`.
        let agent_allowed: HashSet<String> = mcp_config
            .and_then(|c| c.allowed_commands.as_ref())
            .map(|cmds| cmds.iter().cloned().collect())
            .unwrap_or_default();

        // A configured token is always enforced; requireAuth additionally
        // demands a token that matches, and without one denies everything.
        let require_auth =
            mcp_config.and_then(|c| c.require_auth).unwrap_or(false) || token.is_some();

        Self {
            allowed_commands: allowed_command_names,
            agent_allowed_commands: agent_allowed,
            data_root,
            restrict_file_access: mcp_config
                .and_then(|c| c.restrict_file_access)
                .unwrap_or(true),
            allow_element_interaction: mcp_config
                .and_then(|c| c.allow_element_interaction)
                .unwrap_or(false),
            allow_app_tools: mcp_config.and_then(|c| c.allow_app_tools).unwrap_or(false),
            allow_fetch: mcp_config.and_then(|c| c.allow_fetch).unwrap_or(false),
            allow_fetch_private: mcp_config
                .and_then(|c| c.fetch_allow_private)
                .unwrap_or(false),
            allow_clipboard: mcp_config.and_then(|c| c.allow_clipboard).unwrap_or(false),
            allow_database: mcp_config.and_then(|c| c.allow_database).unwrap_or(true),
            auth_token: token,
            require_auth,
            table: "mcp.security",
        }
    }

    /// The validator for the built-in tools served to hosted harnesses
    /// (Pattern 1), from `[agent].security`. Same keys as `[mcp.security]`,
    /// deny-most: an absent table or an unset key leaves the gate off —
    /// databases included, unlike `[mcp.security]`. Keys that do not apply
    /// in-process are ignored: `requireAuth` (no endpoint, no token) and
    /// `allowAppTools` (hosted harnesses always get the JS tools, from the
    /// registry itself). `restrictFileAccess` is always true: the file
    /// tools run in the unconfined app process, even for an isolated run.
    pub fn for_hosted_agent(
        config: &Option<McpSecurityConfig>,
        allowed_commands: Vec<CommandEntry>,
        data_root: PathBuf,
    ) -> Self {
        let table = config.clone().unwrap_or_default();
        let off = |value: Option<bool>| Some(value.unwrap_or(false));
        let hosted = McpSecurityConfig {
            require_auth: None,
            allowed_commands: table.allowed_commands,
            restrict_file_access: Some(true),
            allow_element_interaction: off(table.allow_element_interaction),
            allow_app_tools: Some(false),
            allow_fetch: off(table.allow_fetch),
            fetch_allow_private: off(table.fetch_allow_private),
            allow_clipboard: off(table.allow_clipboard),
            allow_database: off(table.allow_database),
        };
        let mut validator = Self::from_mcp_config(&Some(hosted), allowed_commands, data_root, None);
        validator.table = "agent.security";
        validator
    }

    /// Validate a bearer token, when `[mcp.security] requireAuth` is on.
    pub fn validate_auth(&self, token: Option<&str>) -> Result<(), String> {
        if !self.require_auth {
            return Ok(());
        }

        let provided_token = token.ok_or("Authentication required")?;
        let expected_token = self
            .auth_token
            .as_ref()
            .ok_or("Authentication not configured")?;

        if !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes()) {
            return Err("Invalid authentication token".to_string());
        }

        Ok(())
    }

    /// Whether a token is configured (the server refuses to listen on a
    /// non-loopback address without one).
    pub fn has_token(&self) -> bool {
        self.auth_token.is_some()
    }

    /// Narrow this validator by a `[mcp.security]` table: every gate ends up
    /// on only if it is on here *and* in the table, so the result is never
    /// more permissive than either. The CLI gateway uses this over its
    /// deny-most default.
    pub fn narrowed_by(mut self, config: &Option<McpSecurityConfig>) -> Self {
        let Some(config) = config.as_ref() else {
            return self;
        };
        let and =
            |current: bool, value: Option<bool>, default: bool| current && value.unwrap_or(default);
        if let Some(commands) = &config.allowed_commands {
            self.agent_allowed_commands
                .retain(|name| commands.contains(name));
        }
        self.restrict_file_access |= config.restrict_file_access.unwrap_or(true);
        self.allow_element_interaction = and(
            self.allow_element_interaction,
            config.allow_element_interaction,
            false,
        );
        self.allow_app_tools = and(self.allow_app_tools, config.allow_app_tools, false);
        self.allow_fetch = and(self.allow_fetch, config.allow_fetch, false);
        self.allow_fetch_private = and(self.allow_fetch_private, config.fetch_allow_private, false);
        self.allow_clipboard = and(self.allow_clipboard, config.allow_clipboard, false);
        self.allow_database = and(self.allow_database, config.allow_database, true);
        self
    }

    /// Validate a tool call by name: command execution, file operations,
    /// fetch targets and the opt-in gates get real checks; everything else
    /// passes.
    pub fn validate_tool_call(&self, name: &str, args: &Value) -> Result<(), String> {
        match name {
            name if COMMAND_TOOLS.contains(&name) => self.validate_command_execution(args),
            name if FILE_TOOLS.contains(&name) => {
                self.validate_file_operation(args)?;
                if MUTATING_FILE_TOOLS.contains(&name) {
                    validate_not_reserved(file_name_arg(args)?)?;
                }
                Ok(())
            }
            name if is_element_interaction_tool(name) => self.validate_element_interaction(name),
            name => {
                self.validate_gate(name)?;
                if FETCH_TOOLS.contains(&name) {
                    let url = args
                        .get("url")
                        .and_then(Value::as_str)
                        .ok_or("Missing url")?;
                    check_fetch_url(url, self.allow_fetch_private)?;
                }
                Ok(())
            }
        }
    }

    /// The `[mcp.security]` key that gates `name`, when that gate is off.
    /// `None` means the tool is not behind a closed gate (page tools are
    /// reported by `validate_element_interaction`).
    fn closed_gate(&self, name: &str) -> Option<&'static str> {
        let closed = |open: bool, key| (!open).then_some(key);
        if WINDOW_MANAGEMENT_TOOLS.contains(&name) {
            closed(self.allow_element_interaction, "allowElementInteraction")
        } else if FETCH_TOOLS.contains(&name) {
            closed(self.allow_fetch, "allowFetch")
        } else if CLIPBOARD_TOOLS.contains(&name) {
            closed(self.allow_clipboard, "allowClipboard")
        } else if DATABASE_TOOLS.contains(&name) {
            closed(self.allow_database, "allowDatabase")
        } else {
            None
        }
    }

    /// Refuse a tool whose gate is off.
    fn validate_gate(&self, name: &str) -> Result<(), String> {
        match self.closed_gate(name) {
            Some(key) => Err(format!(
                "{name} is not enabled for this agent; set [{}] {key} = true",
                self.table
            )),
            None => Ok(()),
        }
    }

    /// Whether a built-in tool's gate lets it be listed and called. Page
    /// tools follow `allowElementInteraction`; ungated tools always pass.
    pub fn allows_tool(&self, name: &str) -> bool {
        if is_element_interaction_tool(name) {
            return self.allow_element_interaction;
        }
        self.closed_gate(name).is_none()
    }

    /// Whether `http_fetch` may reach loopback/private/link-local targets.
    pub fn allows_private_fetch(&self) -> bool {
        self.allow_fetch_private
    }

    /// Whether page interaction tools are on (`[mcp.security]
    /// allowElementInteraction`).
    pub fn allows_element_interaction(&self) -> bool {
        self.allow_element_interaction
    }

    /// Whether JS-registered app tools and resources are served
    /// (`[mcp.security] allowAppTools`).
    pub fn allows_app_tools(&self) -> bool {
        self.allow_app_tools
    }

    /// Refuse an app tool call unless `allowAppTools` is on.
    pub fn validate_app_tool(&self, tool_name: &str) -> Result<(), String> {
        if !self.allow_app_tools {
            return Err(format!(
                "App tools are not enabled for this agent (tool: {tool_name}); set [{}] allowAppTools = true",
                self.table
            ));
        }
        Ok(())
    }

    /// Whether external agents may run the command `name`: in both the
    /// application allowlist and the `[mcp.security] allowedCommands` subset.
    pub fn allows_command(&self, name: &str) -> bool {
        self.agent_allowed_commands.contains(name) && self.allowed_commands.contains(name)
    }

    /// Validate a command execution tool call.
    pub fn validate_command_execution(&self, args: &Value) -> Result<(), String> {
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .ok_or("Missing command name")?
            .to_string();

        if !self.agent_allowed_commands.contains(&name) {
            return Err(format!("Command '{name}' not in agent allowlist"));
        }

        if !self.allowed_commands.contains(&name) {
            return Err(format!("Command '{name}' not in application allowlist"));
        }

        Ok(())
    }

    /// Validate a file operation tool call.
    pub fn validate_file_operation(&self, args: &Value) -> Result<(), String> {
        let filename = file_name_arg(args)?;

        // Containment first, in restricted mode: this is the check a
        // traversal actually exercises. Lexical here — a not-yet-existing
        // file cannot be canonicalized; the resolved check follows below.
        let joined = self.data_root.join(filename);
        if self.restrict_file_access {
            let root = lexical_absolute(&self.data_root);
            let resolved = lexical_absolute(&joined);
            if !resolved.starts_with(&root) {
                return Err("Path escape attempt detected".to_string());
            }
        }

        // Then the shape of the name itself: a plain filename, no
        // separators, no null bytes, no reserved names.
        validate_filename(filename)?;

        // Finally the resolved path: a symlink inside the data root must
        // not lead out of it.
        if self.restrict_file_access {
            check_resolved_containment(&self.data_root, &joined)?;
        }

        Ok(())
    }

    /// Validate that element interaction (UI automation) is allowed.
    pub fn validate_element_interaction(&self, tool_name: &str) -> Result<(), String> {
        if !self.allow_element_interaction {
            return Err(format!(
                "Element interaction not allowed (tool: {tool_name}); set [{}] allowElementInteraction = true",
                self.table
            ));
        }
        Ok(())
    }

    /// Validate a resource access. `app://` resources are allowed; anything
    /// else is denied.
    pub fn validate_resource_access(&self, uri: &str) -> Result<(), String> {
        if uri.starts_with("app://") {
            return Ok(());
        }
        Err(format!("Resource access not allowed: {uri}"))
    }
}

/// The file name argument of a file tool call (`name`, `filename` or `path`).
fn file_name_arg(args: &Value) -> Result<&str, String> {
    args.get("name")
        .or_else(|| args.get("filename"))
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing file name".to_string())
}

/// Refuse `path` when it exists and its canonical form (symlinks resolved)
/// is outside the canonical `root`. A path that does not exist yet is fine:
/// file names carry no separators, so its parent is the root itself. A
/// dangling symlink is refused (a write would create its target).
fn check_resolved_containment(root: &Path, path: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let escape = || "Path escape attempt detected (resolves outside the data root)".to_string();
    let root = root.canonicalize().map_err(|_| escape())?;
    let resolved = path.canonicalize().map_err(|_| escape())?;
    if !resolved.starts_with(&root) {
        return Err(escape());
    }
    Ok(())
}

/// Names Pattern 2 file tools may not create, overwrite or delete in the
/// data root: files a hosted harness reads from its cwd there (instructions,
/// MCP/tool config, which harnesses also look up in parent directories of
/// their `dataPath/agent/work/<id>` cwd), the `agent` directory itself, and
/// the chat window's former settings file. Compared
/// case-insensitively; any dot-file is refused as well.
const RESERVED_DATA_NAMES: &[&str] = &[
    "claude.md",
    "claude.local.md",
    "agents.md",
    "opencode.json",
    "opencode.jsonc",
    ".mcp.json",
    "agent-chat-settings.json",
    ".claude",
    ".codex",
    // The harness work tree (`dataPath/agent/work/<id>`) lives under it.
    "agent",
];

/// Refuse a reserved data-root name (see `RESERVED_DATA_NAMES`). Trailing
/// dots and spaces are ignored, as Windows ignores them when opening.
pub fn validate_not_reserved(filename: &str) -> Result<(), String> {
    let normalized = filename.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    if filename.starts_with('.')
        || normalized.starts_with('.')
        || RESERVED_DATA_NAMES.contains(&normalized.as_str())
    {
        return Err(format!(
            "'{filename}' is reserved in the data directory (agent configuration or dot-file)"
        ));
    }
    Ok(())
}

/// Longest log line kept, in bytes; the rest is cut with a marker.
pub const MAX_LOG_LINE_BYTES: usize = 8 * 1024;

/// Make untrusted text safe for a one-line log record: control characters
/// (newlines included, so a message cannot forge extra records) and bidi
/// overrides become spaces, and the result is capped at
/// `MAX_LOG_LINE_BYTES` on a character boundary.
pub fn sanitize_log_line(message: &str) -> String {
    let mut line = String::with_capacity(message.len().min(MAX_LOG_LINE_BYTES + 16));
    for c in message.chars() {
        if line.len() + c.len_utf8() > MAX_LOG_LINE_BYTES {
            line.push_str(" [truncated]");
            return line;
        }
        let unsafe_char =
            c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        line.push(if unsafe_char { ' ' } else { c });
    }
    line
}

/// Reserved path prefix of the built-in UI (agent chat) under `shell://`.
const BUILTIN_UI_SEGMENT: &str = "__app-ly__";

/// Check a `navigate` target for the window `label` and return it as an
/// absolute URL. A relative URL is resolved against `base` (the window's
/// current URL). Allowed:
/// - app pages: `shell://localhost/...`, or the Windows form
///   `http(s)://shell.localhost/...` (no explicit port), anywhere except
///   the built-in UI under `__app-ly__/`;
/// - any other `http(s)` URL, but only in a child window, never in `main`
///   (which holds the full `window.shell`).
///
/// Everything else (`javascript:`, `data:`, `file:`, other hosts on
/// `shell:`) is refused.
pub fn check_navigate_url(url: &str, base: Option<&str>, label: &str) -> Result<String, String> {
    // Joining an absolute URL onto a base yields the absolute URL itself.
    let parsed = match base.and_then(|base| reqwest::Url::parse(base).ok()) {
        Some(base) => base.join(url),
        None => reqwest::Url::parse(url),
    }
    .map_err(|e| format!("invalid url: {e}"))?;
    let host = parsed
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let app_page = match parsed.scheme() {
        "shell" => {
            if host != "localhost" {
                return Err(format!(
                    "navigate: only shell://localhost is allowed ({parsed})"
                ));
            }
            true
        }
        "http" | "https" if host == "shell.localhost" => {
            if parsed.port().is_some() {
                return Err(format!(
                    "navigate: shell.localhost with an explicit port is refused ({parsed})"
                ));
            }
            true
        }
        "http" | "https" => false,
        other => return Err(format!("navigate: the {other}: scheme is not allowed")),
    };
    let decoded = percent_decode_lossy(parsed.path()).to_ascii_lowercase();
    if app_page && decoded.contains(BUILTIN_UI_SEGMENT) {
        return Err(format!(
            "navigate: the built-in UI ({BUILTIN_UI_SEGMENT}/) cannot be targeted"
        ));
    }
    if !app_page && label == "main" {
        return Err(format!(
            "navigate: the main window may only load app pages (shell://localhost/...), not {parsed}"
        ));
    }
    Ok(parsed.to_string())
}

/// `%XX` decoding (repeated until stable, so double encoding cannot hide a
/// segment); invalid escapes are kept as is.
fn percent_decode_lossy(input: &str) -> String {
    let mut current = input.to_string();
    for _ in 0..4 {
        let bytes = current.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                if let Some(value) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(value);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        let next = String::from_utf8_lossy(&out).into_owned();
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// Tool names whose calls get the command allowlist check.
const COMMAND_TOOLS: &[&str] = &["execute_command", "shell_run", "shell_spawn"];
/// Tool names whose calls get the file containment check.
const FILE_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "delete_file",
    "save_file",
    "open_file",
];

/// File tools that create, overwrite or delete: they also refuse reserved
/// names (`validate_not_reserved`).
const MUTATING_FILE_TOOLS: &[&str] = &["write_file", "delete_file", "save_file"];

/// Window management tools, gated together with the page tools by
/// `allowElementInteraction`: `list_windows` reveals child-window URLs (an
/// OAuth flow's code), `open_window` loads remote pages into app-managed
/// windows (or the system browser), `close_window` ends a flow, and
/// `toggle_devtools` opens the inspector on `main` (also needs `showDevMenu`,
/// checked by the service).
const WINDOW_MANAGEMENT_TOOLS: &[&str] = &[
    "open_window",
    "list_windows",
    "close_window",
    "toggle_devtools",
];
/// Gated by `allowFetch`: a CORS-free request from the app's network
/// position.
const FETCH_TOOLS: &[&str] = &["http_fetch"];
/// Gated by `allowClipboard`: the pasteboard holds whatever the user copied.
const CLIPBOARD_TOOLS: &[&str] = &["read_clipboard", "write_clipboard"];
/// Gated by `allowDatabase` (on by default; databases stay in the data root).
const DATABASE_TOOLS: &[&str] = &["db_query", "db_execute", "db_close"];

/// Check an `http_fetch` URL: http(s) only, and unless `allow_private`, no
/// loopback/private/link-local IP literal or `localhost` name. Domain
/// names that resolve to such addresses are refused at connect time by the
/// fetch's resolver; redirects are checked hop by hop.
pub fn check_fetch_url(url: &str, allow_private: bool) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid url: {e}"))?;
    check_fetch_target(&parsed, allow_private)
}

/// `check_fetch_url` on a parsed URL (also used for each redirect hop).
pub fn check_fetch_target(url: &reqwest::Url, allow_private: bool) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are allowed".to_string());
    }
    if allow_private {
        return Ok(());
    }
    let refused = || {
        Err(format!(
            "refusing to fetch a loopback, private or link-local address ({url}); set [mcp.security] fetchAllowPrivate = true"
        ))
    };
    let host = url.host_str().ok_or("url has no host")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if is_public_ip(ip) { Ok(()) } else { refused() };
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return refused();
    }
    Ok(())
}

/// Whether an address is globally routable: not loopback, private,
/// link-local (cloud metadata), CGNAT, unspecified, multicast, broadcast,
/// reserved or documentation space. IPv6 forms embedding an IPv4 address
/// (mapped, compatible, NAT64, 6to4) are judged by that address.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // CGNAT 100.64/10
        || (a == 192 && b == 0 && c == 0) // IETF 192.0.0/24
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast 192.88.99/24
        || (a == 198 && (b == 18 || b == 19)) // benchmarking 198.18/15
        || a >= 240) // reserved 240/4
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let s = ip.segments();
    // IPv4-translated ::ffff:0:a.b.c.d (RFC 2765) embeds one too.
    if s[..4].iter().all(|&x| x == 0) && s[4] == 0xffff && s[5] == 0 {
        return is_public_v4(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            s[6] as u8,
            (s[7] >> 8) as u8,
            s[7] as u8,
        ));
    }
    // Deprecated IPv4-compatible ::a.b.c.d (also covers :: and ::1).
    if s[..6].iter().all(|&x| x == 0) {
        return !ip.is_unspecified()
            && !ip.is_loopback()
            && is_public_v4(Ipv4Addr::new(
                (s[6] >> 8) as u8,
                s[6] as u8,
                (s[7] >> 8) as u8,
                s[7] as u8,
            ));
    }
    // NAT64 64:ff9b::/96 embeds an IPv4 address in the low 32 bits.
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0) {
        return is_public_v4(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            s[6] as u8,
            (s[7] >> 8) as u8,
            s[7] as u8,
        ));
    }
    // 6to4 2002::/16 embeds one in bits 16..48.
    if s[0] == 0x2002 {
        return is_public_v4(Ipv4Addr::new(
            (s[1] >> 8) as u8,
            s[1] as u8,
            (s[2] >> 8) as u8,
            s[2] as u8,
        ));
    }
    !(ip.is_multicast()
        || (s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1) // local-use NAT64 64:ff9b:1::/48
        || (s[0] == 0x2001 && s[1] == 0) // Teredo 2001::/32 (tunnels to an obfuscated IPv4)
        || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0 // site-local fec0::/10
        || (s[0] == 0x2001 && s[1] == 0x0db8)) // documentation
}

/// Whether `validate_tool_call` special-cases `name`: a JS tool may not
/// take such a name, or it would be validated as something it is not.
pub fn is_special_cased_tool(name: &str) -> bool {
    COMMAND_TOOLS.contains(&name) || FILE_TOOLS.contains(&name) || is_element_interaction_tool(name)
}

/// Compare two byte strings in time independent of where they differ.
/// The length is not secret (it leaks through the request size anyway).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Tools that read or drive the page, gated by `allowElementInteraction`.
pub const ELEMENT_INTERACTION_TOOLS: &[&str] = &[
    "eval_window",
    "query_elements",
    "click_element",
    "fill_element",
    "get_window_body",
    "navigate",
    // Legacy names, kept refused unless the gate is on.
    "ui/click",
    "ui/type",
    "ui/read",
    "ui/screenshot",
];

/// Whether `name` is a page interaction tool.
pub fn is_element_interaction_tool(name: &str) -> bool {
    ELEMENT_INTERACTION_TOOLS.contains(&name)
}

/// Validate a filename: no separators, no null bytes, no reserved names.
/// Prevents directory traversal from tool arguments.
pub fn validate_filename(filename: &str) -> Result<(), String> {
    if filename.contains('/') || filename.contains('\\') {
        return Err("Filename cannot contain path separators".to_string());
    }

    if filename.contains('\0') {
        return Err("Filename cannot contain null bytes".to_string());
    }

    let forbidden_chars = ['<', '>', ':', '"', '|', '?', '*'];
    if filename.chars().any(|c| forbidden_chars.contains(&c)) {
        return Err("Filename contains forbidden characters".to_string());
    }

    if filename.trim().is_empty() {
        return Err("Filename cannot be empty or whitespace".to_string());
    }

    let reserved_names = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    if reserved_names.contains(&filename.to_uppercase().as_str()) {
        return Err("Filename is a reserved name".to_string());
    }

    Ok(())
}

/// A deny-most validator for paths where no `[mcp.security]` table applies:
/// no commands, no element interaction, files restricted to `data_root`.
pub fn default_security_validator(data_root: PathBuf) -> SecurityValidator {
    SecurityValidator {
        allowed_commands: HashSet::new(),
        agent_allowed_commands: HashSet::new(),
        data_root,
        restrict_file_access: true,
        allow_element_interaction: false,
        allow_app_tools: false,
        allow_fetch: false,
        allow_fetch_private: false,
        allow_clipboard: false,
        allow_database: true,
        auth_token: None,
        require_auth: false,
        table: "mcp.security",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command_entry(name: &str) -> CommandEntry {
        CommandEntry {
            name: name.to_string(),
            program: name.to_string(),
            args: None,
            extra_args: None,
            max_args: None,
            cwd: None,
            timeout_ms: None,
            env: None,
        }
    }

    #[test]
    fn validate_filename_rejects_traversal() {
        assert!(validate_filename("test.txt").is_ok());
        assert!(validate_filename("my-file.json").is_ok());
        assert!(validate_filename("../test.txt").is_err());
        assert!(validate_filename("test/../file.txt").is_err());
        assert!(validate_filename("test\\file.txt").is_err());
        assert!(validate_filename("").is_err());
        assert!(validate_filename("   ").is_err());
        assert!(validate_filename("CON").is_err());
        assert!(validate_filename("file\0name.txt").is_err());
    }

    #[test]
    fn command_calls_respect_the_allowlist() {
        let config = McpSecurityConfig {
            allowed_commands: Some(vec!["git".to_string()]),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(config),
            vec![command_entry("git")],
            PathBuf::from("/tmp/data"),
            None,
        );

        let git = json!({"name": "git", "args": ["status"]});
        assert!(validator
            .validate_tool_call("execute_command", &git)
            .is_ok());

        let rm = json!({"name": "rm", "args": ["-rf", "/"]});
        assert!(validator
            .validate_tool_call("execute_command", &rm)
            .is_err());
    }

    #[test]
    fn file_calls_stay_in_the_data_root() {
        let validator =
            SecurityValidator::from_mcp_config(&None, Vec::new(), PathBuf::from("/tmp"), None);

        // A plain name in a data root that exists on macOS but is a symlink
        // (/tmp -> /private/tmp): containment must hold for files that do
        // not exist yet, without canonicalizing.
        let plain = json!({ "name": "test.txt" });
        assert!(validator.validate_tool_call("read_file", &plain).is_ok());

        // A traversal is caught by the lexical containment check — and
        // reports the escape, not just "path separators".
        let escape = json!({ "name": "../etc/passwd" });
        let error = validator
            .validate_tool_call("read_file", &escape)
            .unwrap_err();
        assert!(error.contains("escape"), "unexpected error: {error}");

        // An absolute path is an escape too.
        let absolute = json!({ "name": "/etc/passwd" });
        assert!(validator
            .validate_tool_call("read_file", &absolute)
            .is_err());

        // Dot-dot that stays inside is still an escape at the boundary,
        // and a name that only looks tricky passes.
        let tricky = json!({ "name": "..weird..txt" });
        assert!(validator.validate_tool_call("read_file", &tricky).is_ok());
    }

    #[test]
    fn lexical_absolute_resolves_dots() {
        assert_eq!(
            lexical_absolute(Path::new("/a/b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(lexical_absolute(Path::new("/a/./b")), PathBuf::from("/a/b"));
        // Rooted `..` cannot climb past the root: the `..` stays in the
        // path (conservative — such a root contains only itself).
        assert_eq!(lexical_absolute(Path::new("/../x")), PathBuf::from("/../x"));
    }

    #[test]
    fn page_and_app_tools_are_gated_by_default() {
        let validator =
            SecurityValidator::from_mcp_config(&None, Vec::new(), PathBuf::from("/tmp"), None);
        for tool in [
            "eval_window",
            "query_elements",
            "click_element",
            "fill_element",
            "get_window_body",
            "navigate",
        ] {
            assert!(
                validator.validate_tool_call(tool, &json!({})).is_err(),
                "{tool}"
            );
        }
        assert!(validator.validate_app_tool("my_tool").is_err());

        let config = McpSecurityConfig {
            allow_element_interaction: Some(true),
            allow_app_tools: Some(true),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(config),
            Vec::new(),
            PathBuf::from("/tmp"),
            None,
        );
        assert!(validator
            .validate_tool_call("eval_window", &json!({}))
            .is_ok());
        assert!(validator.validate_app_tool("my_tool").is_ok());
    }

    #[test]
    fn token_comparison_is_exact() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(is_special_cased_tool("shell_spawn"));
        assert!(is_special_cased_tool("open_file"));
        assert!(!is_special_cased_tool("get_notes"));
    }

    #[test]
    fn auth_is_optional_until_a_token_is_configured() {
        let validator =
            SecurityValidator::from_mcp_config(&None, Vec::new(), PathBuf::from("/tmp"), None);
        assert!(validator.validate_auth(None).is_ok());

        // A configured token is enforced even without requireAuth.
        let validator = SecurityValidator::from_mcp_config(
            &None,
            Vec::new(),
            PathBuf::from("/tmp"),
            Some("secret".to_string()),
        );
        assert!(validator.validate_auth(None).is_err());
        assert!(validator.validate_auth(Some("wrong")).is_err());
        assert!(validator.validate_auth(Some("secret")).is_ok());
    }

    fn all_gates_on() -> McpSecurityConfig {
        McpSecurityConfig {
            allow_element_interaction: Some(true),
            allow_fetch: Some(true),
            allow_clipboard: Some(true),
            allow_database: Some(true),
            ..Default::default()
        }
    }

    const GATED_OFF_BY_DEFAULT: &[&str] = &[
        "toggle_devtools",
        "http_fetch",
        "read_clipboard",
        "write_clipboard",
        "open_window",
        "list_windows",
        "close_window",
    ];

    #[test]
    fn fetch_clipboard_and_window_tools_are_gated_by_default() {
        let validator =
            SecurityValidator::from_mcp_config(&None, Vec::new(), PathBuf::from("/tmp"), None);
        let args = json!({ "url": "https://example.com", "text": "x" });
        for tool in GATED_OFF_BY_DEFAULT {
            assert!(!validator.allows_tool(tool), "{tool}");
            let error = validator.validate_tool_call(tool, &args).unwrap_err();
            assert!(error.contains("[mcp.security]"), "{tool}: {error}");
        }
        assert!(validator
            .validate_tool_call("http_fetch", &args)
            .unwrap_err()
            .contains("allowFetch"));
        assert!(validator
            .validate_tool_call("read_clipboard", &args)
            .unwrap_err()
            .contains("allowClipboard"));
        assert!(validator
            .validate_tool_call("list_windows", &args)
            .unwrap_err()
            .contains("allowElementInteraction"));
        // Databases stay on by default; ungated tools pass.
        for tool in [
            "db_query",
            "db_execute",
            "db_close",
            "list_files",
            "get_config",
        ] {
            assert!(validator.allows_tool(tool), "{tool}");
            assert!(
                validator.validate_tool_call(tool, &json!({})).is_ok(),
                "{tool}"
            );
        }

        let validator = SecurityValidator::from_mcp_config(
            &Some(all_gates_on()),
            Vec::new(),
            PathBuf::from("/tmp"),
            None,
        );
        for tool in GATED_OFF_BY_DEFAULT {
            assert!(validator.allows_tool(tool), "{tool}");
            assert!(validator.validate_tool_call(tool, &args).is_ok(), "{tool}");
        }

        let config = McpSecurityConfig {
            allow_database: Some(false),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(config),
            Vec::new(),
            PathBuf::from("/tmp"),
            None,
        );
        for tool in ["db_query", "db_execute", "db_close"] {
            assert!(!validator.allows_tool(tool), "{tool}");
            let error = validator.validate_tool_call(tool, &json!({})).unwrap_err();
            assert!(error.contains("allowDatabase"), "{tool}: {error}");
        }
    }

    #[test]
    fn fetch_refuses_other_schemes_and_private_targets() {
        let config = McpSecurityConfig {
            allow_fetch: Some(true),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(config),
            Vec::new(),
            PathBuf::from("/tmp"),
            None,
        );
        let fetch = |url: &str| validator.validate_tool_call("http_fetch", &json!({ "url": url }));
        assert!(fetch("https://example.com/x").is_ok());
        assert!(fetch("http://93.184.216.34/").is_ok());
        assert!(fetch("http://[2606:4700::1111]/").is_ok());
        for url in [
            "file:///etc/passwd",
            "ftp://example.com/",
            "data:text/plain,x",
            "not a url",
        ] {
            assert!(fetch(url).is_err(), "{url}");
        }
        for url in [
            "http://127.0.0.1:3000/mcp",
            "http://localhost/",
            "http://LOCALHOST./",
            "http://api.localhost/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/",
            "http://172.16.5.4/",
            "http://192.168.1.1/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://[::1]/",
            "http://[::]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[64:ff9b::a00:1]/",
            "http://[2002:7f00:1::]/",
        ] {
            let error = fetch(url).unwrap_err();
            assert!(error.contains("fetchAllowPrivate"), "{url}: {error}");
        }
        assert!(validator
            .validate_tool_call("http_fetch", &json!({}))
            .is_err());

        // fetchAllowPrivate opens private targets, never other schemes.
        let config = McpSecurityConfig {
            allow_fetch: Some(true),
            fetch_allow_private: Some(true),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(config),
            Vec::new(),
            PathBuf::from("/tmp"),
            None,
        );
        assert!(validator.allows_private_fetch());
        let fetch = |url: &str| validator.validate_tool_call("http_fetch", &json!({ "url": url }));
        assert!(fetch("http://127.0.0.1:8080/").is_ok());
        assert!(fetch("http://localhost/").is_ok());
        assert!(fetch("file:///etc/passwd").is_err());
    }

    #[test]
    fn public_ip_classification() {
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111", "2a00:1450::1"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.31.0.1",
            "192.168.0.1",
            "169.254.169.254",
            "100.100.0.1",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "240.0.0.1",
            "192.0.0.8",
            "198.18.0.1",
            "::1",
            "::",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:a00:1::",
            "2001:db8::1",
            "192.88.99.1",
            "::ffff:0:7f00:1",
            "::ffff:0:a00:1",
            "64:ff9b:1::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn the_gateway_default_is_never_widened_by_config() {
        // Everything on in config: the deny-most default keeps fetch,
        // clipboard, page/window tools and app tools off.
        let config = McpSecurityConfig {
            allow_app_tools: Some(true),
            fetch_allow_private: Some(true),
            restrict_file_access: Some(false),
            allowed_commands: Some(vec!["git".to_string()]),
            ..all_gates_on()
        };
        let validator =
            default_security_validator(PathBuf::from("/tmp")).narrowed_by(&Some(config));
        for tool in GATED_OFF_BY_DEFAULT {
            assert!(!validator.allows_tool(tool), "{tool}");
        }
        assert!(!validator.allows_tool("eval_window"));
        assert!(!validator.allows_app_tools());
        assert!(!validator.allows_private_fetch());
        assert!(validator.restrict_file_access);
        assert!(validator
            .validate_tool_call("execute_command", &json!({ "name": "git" }))
            .is_err());
        assert!(validator.allows_tool("db_query"));

        // A config that turns databases off narrows the gateway too.
        let config = McpSecurityConfig {
            allow_database: Some(false),
            ..Default::default()
        };
        let validator =
            default_security_validator(PathBuf::from("/tmp")).narrowed_by(&Some(config));
        assert!(!validator.allows_tool("db_query"));
        assert!(validator
            .validate_tool_call("db_execute", &json!({}))
            .is_err());

        // narrowed_by on a permissive validator intersects command lists.
        let wide = McpSecurityConfig {
            allowed_commands: Some(vec!["git".to_string(), "ls".to_string()]),
            ..Default::default()
        };
        let config = McpSecurityConfig {
            allowed_commands: Some(vec!["git".to_string()]),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(wide),
            vec![command_entry("git"), command_entry("ls")],
            PathBuf::from("/tmp"),
            None,
        )
        .narrowed_by(&Some(config));
        assert!(validator
            .validate_tool_call("execute_command", &json!({ "name": "git" }))
            .is_ok());
        assert!(validator
            .validate_tool_call("execute_command", &json!({ "name": "ls" }))
            .is_err());
    }

    #[test]
    fn hosted_agent_validator_is_deny_most_and_opt_in() {
        // Absent table: every gate off, databases included; files restricted.
        let validator =
            SecurityValidator::for_hosted_agent(&None, vec![command_entry("git")], "/tmp".into());
        for tool in GATED_OFF_BY_DEFAULT {
            assert!(!validator.allows_tool(tool), "{tool}");
        }
        assert!(!validator.allows_tool("eval_window"));
        assert!(!validator.allows_tool("db_query"));
        assert!(!validator.allows_app_tools());
        assert!(!validator.allows_private_fetch());
        assert!(validator.restrict_file_access);
        assert!(!validator.allows_command("git"));
        assert!(validator.validate_auth(None).is_ok());
        let error = validator
            .validate_tool_call("http_fetch", &json!({ "url": "https://example.com" }))
            .unwrap_err();
        assert!(error.contains("[agent.security] allowFetch"), "{error}");

        // Keys turn gates on; keys that do not apply in-process are ignored.
        let config = McpSecurityConfig {
            require_auth: Some(true),
            allow_app_tools: Some(true),
            restrict_file_access: Some(false),
            allowed_commands: Some(vec!["git".to_string(), "rm".to_string()]),
            ..all_gates_on()
        };
        let validator = SecurityValidator::for_hosted_agent(
            &Some(config),
            vec![command_entry("git")],
            "/tmp".into(),
        );
        assert!(validator.allows_tool("eval_window"));
        assert!(validator.allows_tool("db_query"));
        assert!(validator.allows_tool("http_fetch"));
        assert!(validator.allows_command("git"));
        assert!(!validator.allows_command("rm"));
        assert!(!validator.allows_app_tools());
        assert!(validator.restrict_file_access);
        assert!(validator.validate_auth(None).is_ok());
    }

    #[test]
    fn allows_command_needs_both_allowlists() {
        let config = McpSecurityConfig {
            allowed_commands: Some(vec!["git".to_string(), "rm".to_string()]),
            ..Default::default()
        };
        let validator = SecurityValidator::from_mcp_config(
            &Some(config),
            vec![command_entry("git"), command_entry("ls")],
            PathBuf::from("/tmp"),
            None,
        );
        assert!(validator.allows_command("git"));
        assert!(!validator.allows_command("ls")); // not in the agent subset
        assert!(!validator.allows_command("rm")); // not in the app allowlist
    }

    #[test]
    fn absent_or_empty_allowed_commands_means_none() {
        let commands = vec![command_entry("git"), command_entry("ls")];
        let empty = McpSecurityConfig {
            allowed_commands: Some(Vec::new()),
            ..Default::default()
        };
        for config in [None, Some(McpSecurityConfig::default()), Some(empty)] {
            let validator = SecurityValidator::from_mcp_config(
                &config,
                commands.clone(),
                PathBuf::from("/tmp"),
                None,
            );
            assert!(!validator.allows_command("git"));
            assert!(validator
                .validate_tool_call("execute_command", &json!({ "name": "git" }))
                .is_err());
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "app-ly-sec-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mutating_file_tools_refuse_reserved_names() {
        let validator =
            SecurityValidator::from_mcp_config(&None, Vec::new(), PathBuf::from("/tmp"), None);
        for name in [
            "CLAUDE.md",
            "claude.md",
            "Agents.MD",
            "opencode.json",
            ".mcp.json",
            "agent-chat-settings.json",
            ".claude",
            ".codex",
            ".env",
            ".bashrc",
            "CLAUDE.md.",
            "CLAUDE.md  ",
            "CLAUDE.local.md",
            "opencode.jsonc",
            "agent",
            "Agent",
        ] {
            for tool in ["write_file", "delete_file", "save_file"] {
                assert!(
                    validator
                        .validate_tool_call(tool, &json!({ "name": name }))
                        .is_err(),
                    "{tool} {name}"
                );
            }
        }
        for tool in ["write_file", "delete_file"] {
            assert!(validator
                .validate_tool_call(tool, &json!({ "name": "notes.md" }))
                .is_ok());
        }
        // Reading is not a write: it stays allowed.
        assert!(validator
            .validate_tool_call("read_file", &json!({ "name": "CLAUDE.md" }))
            .is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_data_root_are_refused() {
        let base = scratch("link");
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(base.join("secret.txt"), "s").unwrap();
        std::fs::write(data.join("inside.txt"), "i").unwrap();
        std::os::unix::fs::symlink(base.join("secret.txt"), data.join("out")).unwrap();
        std::os::unix::fs::symlink(data.join("inside.txt"), data.join("in")).unwrap();
        std::os::unix::fs::symlink(base.join("missing"), data.join("dangling")).unwrap();

        let validator = SecurityValidator::from_mcp_config(&None, Vec::new(), data.clone(), None);
        let call =
            |tool: &str, name: &str| validator.validate_tool_call(tool, &json!({ "name": name }));
        assert!(call("read_file", "out").is_err());
        assert!(call("write_file", "out").is_err());
        assert!(call("write_file", "dangling").is_err());
        assert!(call("read_file", "in").is_ok());
        assert!(call("read_file", "inside.txt").is_ok());
        assert!(call("write_file", "new.txt").is_ok());

        // restrictFileAccess = false keeps its meaning: no containment.
        let open = SecurityValidator::from_mcp_config(
            &Some(McpSecurityConfig {
                restrict_file_access: Some(false),
                ..Default::default()
            }),
            Vec::new(),
            data.clone(),
            None,
        );
        assert!(open
            .validate_tool_call("read_file", &json!({ "name": "out" }))
            .is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn log_lines_are_single_line_and_capped() {
        assert_eq!(sanitize_log_line("a\nb\rc\td"), "a b c d");
        assert_eq!(sanitize_log_line("x\u{1b}[31my"), "x [31my");
        assert_eq!(sanitize_log_line("rtl\u{202E}txt"), "rtl txt");
        let long = sanitize_log_line(&"é".repeat(MAX_LOG_LINE_BYTES));
        assert!(long.ends_with(" [truncated]"));
        assert!(long.len() <= MAX_LOG_LINE_BYTES + " [truncated]".len());
        assert_eq!(sanitize_log_line("plain"), "plain");
    }

    #[test]
    fn navigate_targets_are_restricted() {
        let ok = |url: &str, base: Option<&str>, label: &str| check_navigate_url(url, base, label);
        let app = Some("shell://localhost/index.html");

        // App pages, both forms, anywhere but the built-in UI.
        assert_eq!(
            ok("shell://localhost/page.html", None, "main").unwrap(),
            "shell://localhost/page.html"
        );
        assert!(ok("http://shell.localhost/page.html", None, "main").is_ok());
        assert!(ok("https://shell.localhost/page.html", None, "main").is_ok());
        assert_eq!(
            ok("other.html#x", app, "main").unwrap(),
            "shell://localhost/other.html#x"
        );
        for reserved in [
            "shell://localhost/__app-ly__/agent-chat.html",
            "shell://localhost/a/../__app-ly__/agent-chat.html",
            "shell://localhost/%5F%5Fapp-ly%5F%5F/agent-chat.html",
            "shell://localhost/%255F%255Fapp-ly__/agent-chat.html",
            "shell://localhost/__APP-LY__/agent-chat.html",
            "http://shell.localhost/__app-ly__/agent-chat.html",
        ] {
            assert!(ok(reserved, None, "main").is_err(), "{reserved}");
            assert!(ok(reserved, None, "shell-window-1").is_err(), "{reserved}");
        }
        assert!(ok("__app-ly__/agent-chat.html", app, "main").is_err());
        assert!(ok("/__app-ly__/agent-chat.html", app, "main").is_err());

        // Remote pages: child windows only.
        assert!(ok("https://example.com/", None, "main").is_err());
        assert!(ok("https://example.com/", None, "shell-window-1").is_ok());
        assert!(ok("//example.com/x", app, "main").is_err());

        // Other schemes, hosts and ports are refused.
        for bad in [
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "file:///etc/passwd",
            "shell://evil/page.html",
            "http://shell.localhost:8080/page.html",
            "about:blank",
        ] {
            assert!(ok(bad, None, "shell-window-1").is_err(), "{bad}");
            assert!(ok(bad, app, "main").is_err(), "{bad}");
        }
        assert!(ok("relative.html", None, "main").is_err());
    }
}
