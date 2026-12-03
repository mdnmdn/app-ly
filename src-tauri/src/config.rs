use crate::paths::{bundled_resource_app_toml, deploy_folder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tauri::path::BaseDirectory;
use tauri::{App, Manager};

#[derive(Debug, Clone, Deserialize)]
pub struct ShellConfig {
    pub icon: String,
    pub name: String,
    pub contents: String,
    #[serde(rename = "dataPath")]
    pub data_path: String,
    #[serde(rename = "showDevMenu", default)]
    pub show_dev_menu: Option<bool>,
    #[serde(rename = "keychainPrefix", default)]
    pub keychain_prefix: Option<String>,
    #[serde(default)]
    pub settings: Option<HashMap<String, String>>,
    #[serde(rename = "allowedCommands", default)]
    pub allowed_commands: Vec<CommandEntry>,
    #[serde(default)]
    pub ai: Option<AiConfig>,
    #[serde(default)]
    pub webdriver: Option<WebDriverConfig>,
    #[serde(default)]
    pub agent: Option<AgentConfig>,
    #[serde(default)]
    pub mcp: Option<McpConfig>,
    /// What the main window does with `window.open(...)` / `target="_blank"`.
    /// Absent: `browser` (external links open in the system browser).
    #[serde(default)]
    pub popups: Option<PopupPolicy>,
    /// Initial state of View → Allow Popups (default true). False starts with
    /// popups blocked: each request asks the user first. Independent of
    /// `popups`; runtime toggles are not persisted.
    #[serde(rename = "allowPopups", default)]
    pub allow_popups: Option<bool>,
    /// Managed child windows open at once (openWindow, popups, WebDriver
    /// new windows, menu New Window); `main` and agent chat windows don't
    /// count. Absent: 6. Must be at least 1.
    #[serde(rename = "maxWindows", default)]
    pub max_windows: Option<usize>,
    /// `Content-Security-Policy` sent with every `shell://` response.
    /// Absent: the built-in default policy. `""` or `"off"` (any case): no
    /// header. Anything else: used as the policy verbatim.
    #[serde(rename = "contentSecurityPolicy", default)]
    pub content_security_policy: Option<String>,
    /// Only meaningful in a bundled `app.toml`: lets an `app.toml` beside the
    /// `.app` / executable replace it. Default false — a bundled config
    /// wins, so a file dropped next to the app cannot take over its identity.
    #[serde(rename = "allowSiblingConfig", default)]
    pub allow_sibling_config: Option<bool>,
}

/// How a webview's new-window requests (`window.open`, `target="_blank"`)
/// are handled. Unknown values fail config parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PopupPolicy {
    /// Open as a managed child window (`shell-window-N`).
    Window,
    /// Hand http(s) URLs to the system default browser.
    Browser,
    /// Refuse the request.
    Deny,
}

impl PopupPolicy {
    /// Parses the JS/MCP spelling (`"window"`, `"browser"`, `"deny"`).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "window" => Ok(PopupPolicy::Window),
            "browser" => Ok(PopupPolicy::Browser),
            "deny" => Ok(PopupPolicy::Deny),
            other => Err(format!(
                "invalid popups policy \"{other}\"; expected \"window\", \"browser\" or \"deny\""
            )),
        }
    }
}

/// The optional `[ai]` table. Absent means "all defaults, feature on".
/// Every field is optional so a partial table still parses, and unknown keys
/// are ignored so a newer app.toml stays loadable by an older shell.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub tool_timeout_ms: Option<u64>,
}

/// The optional `[webdriver]` table. Absent means the endpoint stays off;
/// present but without `enabled` means on, since writing the table at all is
/// how you ask for it. Every field is optional so a partial table still
/// parses, and CLI flags override whatever lands here.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct WebDriverConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub token: Option<String>,
}

/// Harness configuration for agent hosting.
/// Defines how to run a specific agent harness.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConfig {
    /// Name of the harness (e.g., "claude", "codex")
    pub name: String,
    /// Optional path to the executable. If not provided, will look in PATH.
    #[serde(default)]
    pub executable: Option<String>,
    /// Environment variables to inject when running the harness. Values
    /// often carry API keys: serializing (to JS or JSON output) keeps the
    /// keys and replaces every value with `***`.
    #[serde(default, serialize_with = "serialize_redacted_env")]
    pub env: Option<HashMap<String, String>>,
    /// Run the harness against its real config home (`~/.codex`, `~/.claude`)
    /// instead of an isolated ephemeral dir — existing logins work, so
    /// harnesses that need an account (codex, claude) answer without a fresh
    /// sign-in. Unset: true for the claude and codex families (`claude-code`,
    /// `claude-code-acp`, `codex`, `codex-acp`, by any alias) on an
    /// unisolated run, false for every other harness and for isolated runs
    /// (an isolated native run could write the real config home). An
    /// explicit value always wins, isolated or not.
    #[serde(default)]
    pub native_config: Option<bool>,
}

/// The optional `[agent]` table for Pattern 1 (internal agent hosting).
/// Backed by the agent-manager crate: harnesses are provisioned per run
/// and driven over their structured I/O bridge.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub allowed_harnesses: Option<Vec<String>>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// isol8 profile to confine every run in. Absent = no sandbox.
    #[serde(default)]
    pub isolate: Option<String>,
    /// How long a JS tool handler may take to answer a harness tool call.
    #[serde(default)]
    pub tool_timeout_ms: Option<u64>,
    /// Harness configurations. JS `setupHarness` may add entries under
    /// other names, never replace these.
    #[serde(default)]
    pub harnesses: Option<Vec<HarnessConfig>>,
    /// Let JS `setupHarness` set `executable` and `env`. Default false:
    /// page script cannot choose the binary or the environment a harness
    /// runs with.
    #[serde(default)]
    pub allow_js_harness_config: Option<bool>,
    /// Let JS `start({ isolate })` turn a configured `isolate` off or pick
    /// another profile. Default false: a configured `isolate` is a floor.
    #[serde(default)]
    pub allow_js_isolation_override: Option<bool>,
    /// Permission modes `start({ permissionMode })` may pick. Absent: every
    /// mode the harness lists except the unattended ones (`bypassPermissions`,
    /// `dontAsk`, `auto`, `danger-full-access`, ...). Present: exactly these.
    #[serde(default)]
    pub allowed_permission_modes: Option<Vec<String>>,
    /// `[agent.security]`: which app-ly built-in tools (page/window, files,
    /// commands, fetch, clipboard, databases) hosted harnesses get next to
    /// the JS tools. Same keys as `[mcp.security]`, but deny-most: absent
    /// table or unset key = off (see `SecurityValidator::for_hosted_agent`).
    /// `requireAuth` and `allowAppTools` are ignored (in-process, and JS
    /// tools are always served); `restrictFileAccess` is always true.
    #[serde(default)]
    pub security: Option<McpSecurityConfig>,
}

/// Serialize an env map with every value replaced by `***`.
pub fn serialize_redacted_env<S: serde::Serializer>(
    env: &Option<HashMap<String, String>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match env {
        None => serializer.serialize_none(),
        Some(env) => serialize_redacted_map(env, serializer),
    }
}

/// Serialize a map with every value replaced by `***`.
pub fn serialize_redacted_map<S: serde::Serializer>(
    env: &HashMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let mut keys: Vec<&String> = env.keys().collect();
    keys.sort();
    let mut map = serializer.serialize_map(Some(keys.len()))?;
    for key in keys {
        map.serialize_entry(key, "***")?;
    }
    map.end()
}

/// The optional `[mcp]` table for Pattern 2 (external agent access).
/// Controls the MCP server that exposes app-ly features to external agents.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub security: Option<McpSecurityConfig>,
}

/// Security configuration for MCP server.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSecurityConfig {
    #[serde(default)]
    pub require_auth: Option<bool>,
    /// Commands external agents may run: names from `[[allowedCommands]]`
    /// (other names are ignored). Absent or empty = none.
    #[serde(default)]
    pub allowed_commands: Option<Vec<String>>,
    #[serde(default)]
    pub restrict_file_access: Option<bool>,
    /// Page interaction tools (`eval_window`, `query_elements`,
    /// `click_element`, `fill_element`, `get_window_body`, `navigate`).
    /// Default false: not listed, calls refused.
    #[serde(default)]
    pub allow_element_interaction: Option<bool>,
    /// Tools and resources the app registers from JS (`shell.tools.register`)
    /// are served to external agents. Default false: not listed, calls
    /// refused.
    #[serde(default)]
    pub allow_app_tools: Option<bool>,
    /// `http_fetch` is served. Default false: not listed, calls refused.
    #[serde(default)]
    pub allow_fetch: Option<bool>,
    /// `http_fetch` may reach loopback, private and link-local addresses.
    /// Default false. Non-http(s) schemes are refused either way.
    #[serde(default)]
    pub fetch_allow_private: Option<bool>,
    /// `read_clipboard` / `write_clipboard` are served. Default false.
    #[serde(default)]
    pub allow_clipboard: Option<bool>,
    /// `db_query` / `db_execute` / `db_close` are served (databases stay in
    /// `dataPath`). Default true.
    #[serde(default)]
    pub allow_database: Option<bool>,
}

/// One `[[allowedCommands]]` entry. `program`, `cwd` and `env` come from
/// config only — the webview can never supply them.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEntry {
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub extra_args: Option<String>,
    #[serde(default)]
    pub max_args: Option<usize>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
}

pub fn default_show_dev_menu() -> bool {
    cfg!(debug_assertions)
}

pub fn effective_show_dev_menu(config: &ShellConfig) -> bool {
    config.show_dev_menu.unwrap_or_else(default_show_dev_menu)
}

impl ShellConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("read config: {e}"))?;
        Self::parse(&text)
    }

    /// Parses and validates config text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| format!("parse config: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    /// Value checks serde can't express.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_windows == Some(0) {
            return Err("parse config: maxWindows must be at least 1".into());
        }
        // An empty prefix would drop keychain namespacing altogether; refuse
        // it rather than guess. Omit the key for the default.
        if self
            .keychain_prefix
            .as_deref()
            .is_some_and(|prefix| prefix.trim().is_empty())
        {
            return Err(
                "parse config: keychainPrefix must not be empty (omit it for the default)".into(),
            );
        }
        Ok(())
    }
}

/// `KEY=VALUE` lines only — no multi-line values, no `\n`-style escapes.
/// Good enough for the local-secrets use case `.env` exists for; reach for a
/// real dotenv crate if you need more.
fn parse_dotenv(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let mut value = value.trim();
        if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            value = &value[1..value.len() - 1];
        }
        values.insert(key.trim().to_string(), value.to_string());
    }
    values
}

/// Merges `[settings]` from `app.toml` with a `.env` file beside it, if present.
/// `.env` wins on key collisions — it's the local-override layer.
pub fn load_settings(config: &ShellConfig, config_dir: &Path) -> HashMap<String, String> {
    let mut settings = config.settings.clone().unwrap_or_default();
    if let Ok(text) = std::fs::read_to_string(config_dir.join(".env")) {
        settings.extend(parse_dotenv(&text));
    }
    settings
}

#[derive(Debug, Clone)]
pub struct ConfigSearch {
    pub label: String,
    pub path: PathBuf,
    pub exists: bool,
}

#[derive(Debug, Clone)]
pub struct ConfigDiscovery {
    pub config: ShellConfig,
    pub config_dir: PathBuf,
    pub config_path: PathBuf,
}

fn config_dir_for(path: &Path) -> PathBuf {
    path.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn display_path(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

fn record_search(
    searched: &mut Vec<ConfigSearch>,
    label: impl Into<String>,
    path: PathBuf,
) -> bool {
    let exists = path.exists();
    searched.push(ConfigSearch {
        label: label.into(),
        path: display_path(path.clone()),
        exists,
    });
    exists
}

fn loaded(config: ShellConfig, path: PathBuf) -> ConfigDiscovery {
    let config_path = display_path(path);
    let config_dir = config_dir_for(&config_path);
    ConfigDiscovery {
        config,
        config_dir,
        config_path,
    }
}

fn try_cli_config(searched: &mut Vec<ConfigSearch>) -> Result<Option<ConfigDiscovery>, String> {
    let args: Vec<String> = std::env::args().collect();
    for (index, arg) in args.iter().enumerate() {
        if arg == "--config" {
            let Some(path_value) = args.get(index + 1) else {
                return Err("--config requires a path".into());
            };
            let path = PathBuf::from(path_value);
            record_search(searched, "--config flag", path.clone());
            let config = ShellConfig::load(&path)?;
            return Ok(Some(loaded(config, path)));
        }
    }
    Ok(None)
}

const SIBLING_LABEL: &str = "folder containing app-ly.app (sibling app.toml)";

/// Path of the `app.toml` beside the `.app` / executable, recorded as a
/// search. `None` when the deploy folder cannot be resolved.
fn sibling_config_path(searched: &mut Vec<ConfigSearch>) -> Option<(PathBuf, bool)> {
    match deploy_folder() {
        Ok(folder) => {
            let path = folder.join("app.toml");
            let exists = record_search(searched, SIBLING_LABEL, path.clone());
            Some((path, exists))
        }
        Err(error) => {
            searched.push(ConfigSearch {
                label: SIBLING_LABEL.into(),
                path: PathBuf::from(format!("<unresolved> ({error})")),
                exists: false,
            });
            None
        }
    }
}

/// Which file a release build loads once `--config` is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseChoice {
    Sibling,
    Bundled,
    Missing,
}

/// Release discovery rule. `bundled` is `None` when there is no bundled
/// `app.toml`, otherwise its `allowSiblingConfig`. A bundled config wins
/// unless it opts in; a sibling file alone is used only when nothing is
/// bundled.
fn choose_release_config(sibling_exists: bool, bundled: Option<bool>) -> ReleaseChoice {
    match bundled {
        Some(true) if sibling_exists => ReleaseChoice::Sibling,
        Some(_) => ReleaseChoice::Bundled,
        None if sibling_exists => ReleaseChoice::Sibling,
        None => ReleaseChoice::Missing,
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    display_path(a.to_path_buf()) == display_path(b.to_path_buf())
}

fn try_cwd_config(searched: &mut Vec<ConfigSearch>) -> Result<Option<ConfigDiscovery>, String> {
    let Ok(cwd) = std::env::current_dir() else {
        return Ok(None);
    };
    let path = cwd.join("app.toml");
    if record_search(searched, "current directory (./app.toml)", path.clone()) {
        let config = ShellConfig::load(&path)?;
        return Ok(Some(loaded(config, path)));
    }
    Ok(None)
}

fn try_dev_fallback(searched: &mut Vec<ConfigSearch>) -> Result<ConfigDiscovery, String> {
    let dev_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../app.toml");
    record_search(searched, "project root (dev fallback)", dev_path.clone());
    let config = ShellConfig::load(&dev_path)?;
    Ok(loaded(config, dev_path))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn config_fallback_html(title: &str, message: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{title}</title>
  <style>
    :root {{ color-scheme: light dark; }}
    body {{
      margin: 0;
      min-height: 100vh;
      display: grid;
      place-items: center;
      font: 15px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      background: #f4f4f5;
      color: #18181b;
    }}
    .card {{
      width: min(720px, calc(100vw - 48px));
      background: #fff;
      border: 1px solid #e4e4e7;
      border-radius: 12px;
      padding: 28px 32px;
      box-shadow: 0 10px 30px rgba(0, 0, 0, 0.06);
    }}
    h1 {{ margin: 0 0 12px; font-size: 1.35rem; }}
    p {{ margin: 0 0 16px; color: #52525b; }}
    pre {{
      margin: 0;
      padding: 16px;
      border-radius: 8px;
      background: #fafafa;
      border: 1px solid #e4e4e7;
      white-space: pre-wrap;
      word-break: break-word;
      font: 13px/1.55 ui-monospace, SFMono-Regular, Menlo, monospace;
    }}
    @media (prefers-color-scheme: dark) {{
      body {{ background: #09090b; color: #fafafa; }}
      .card {{ background: #18181b; border-color: #3f3f46; box-shadow: none; }}
      p {{ color: #a1a1aa; }}
      pre {{ background: #09090b; border-color: #3f3f46; }}
    }}
  </style>
</head>
<body>
  <main class="card">
    <h1>{title}</h1>
    <p>The shell could not start because configuration is missing or invalid.</p>
    <pre>{body}</pre>
  </main>
</body>
</html>"#,
        title = escape_html(title),
        body = escape_html(message),
    )
}

pub fn missing_config_message(searched: &[ConfigSearch]) -> String {
    let mut message = String::from(
        "Missing app.toml\n\n\
         Place app.toml in the folder that contains app-ly.app (not inside the bundle),\n\
         or pass --config <path>. A bundled app.toml, when present, takes precedence\n\
         over that folder's file unless it sets allowSiblingConfig = true.\n\
         Do not edit files inside the .app bundle — macOS code signing will block the app.\n",
    );

    message.push_str("\nSearched:\n");
    for entry in searched {
        let status = if entry.exists { "found" } else { "not found" };
        message.push_str(&format!(
            "  • {} — {}\n    {}\n",
            entry.label,
            status,
            entry.path.display()
        ));
    }

    message
}

pub enum DiscoverError {
    Missing(Vec<ConfigSearch>),
    Failed(String),
}

fn found(
    result: Result<Option<ConfigDiscovery>, String>,
) -> Result<Option<ConfigDiscovery>, DiscoverError> {
    result.map_err(DiscoverError::Failed)
}

fn discover_rest(
    mut searched: Vec<ConfigSearch>,
    bundled: Option<PathBuf>,
) -> Result<ConfigDiscovery, DiscoverError> {
    let sibling = sibling_config_path(&mut searched);

    if !cfg!(debug_assertions) {
        let bundled_path = match bundled {
            Some(path) => {
                let exists = record_search(&mut searched, "bundled resource", path.clone());
                exists.then_some(path)
            }
            None => {
                searched.push(ConfigSearch {
                    label: "bundled resource".into(),
                    path: PathBuf::from("<unresolved>"),
                    exists: false,
                });
                None
            }
        };
        let bundled_config = match &bundled_path {
            Some(path) => Some(ShellConfig::load(path).map_err(DiscoverError::Failed)?),
            None => None,
        };
        // Where the resource dir is the executable's own folder (Windows,
        // portable Linux) the "sibling" is the bundled file itself.
        let sibling = sibling.filter(|(path, exists)| {
            *exists
                && !bundled_path
                    .as_deref()
                    .is_some_and(|bundled| same_file(path, bundled))
        });
        let allow = bundled_config
            .as_ref()
            .map(|config| config.allow_sibling_config.unwrap_or(false));
        return match choose_release_config(sibling.is_some(), allow) {
            ReleaseChoice::Sibling => {
                let (path, _) = sibling.expect("sibling exists");
                let config = ShellConfig::load(&path).map_err(DiscoverError::Failed)?;
                Ok(loaded(config, path))
            }
            ReleaseChoice::Bundled => {
                if let Some((path, _)) = &sibling {
                    eprintln!(
                        "ignoring {}: the bundled app.toml does not set allowSiblingConfig = true",
                        path.display()
                    );
                }
                let path = bundled_path.expect("bundled exists");
                let config = bundled_config.expect("bundled loaded");
                Ok(loaded(config, path))
            }
            ReleaseChoice::Missing => Err(DiscoverError::Missing(searched)),
        };
    }

    // Debug: the bundled resource is skipped, so the sibling file (tried so
    // `app-ly.app/Contents/MacOS/app-ly run …` picks up that folder's
    // app.toml) comes first, then ./app.toml, then the project root.
    if let Some((path, true)) = sibling {
        let config = ShellConfig::load(&path).map_err(DiscoverError::Failed)?;
        return Ok(loaded(config, path));
    }

    if let Some(path) = bundled {
        searched.push(ConfigSearch {
            label: "bundled resource (skipped in dev)".into(),
            path: display_path(path),
            exists: false,
        });
    }

    if let Some(discovery) = found(try_cwd_config(&mut searched))? {
        return Ok(discovery);
    }

    try_dev_fallback(&mut searched).map_err(DiscoverError::Failed)
}

/// Same search order as the GUI, without needing a Tauri `App`.
/// `config_override` is `--config` already parsed by the CLI.
pub fn discover_config_headless(
    config_override: Option<&Path>,
) -> Result<ConfigDiscovery, DiscoverError> {
    let mut searched = Vec::new();

    if let Some(path) = config_override {
        let path = path.to_path_buf();
        record_search(&mut searched, "--config flag", path.clone());
        let config = ShellConfig::load(&path).map_err(DiscoverError::Failed)?;
        return Ok(loaded(config, path));
    }

    discover_rest(searched, bundled_resource_app_toml())
}

pub fn discover_config(app: &App) -> Result<ConfigDiscovery, DiscoverError> {
    let mut searched = Vec::new();

    if let Some(discovery) = found(try_cli_config(&mut searched))? {
        return Ok(discovery);
    }

    let bundled = match app.path().resolve("app.toml", BaseDirectory::Resource) {
        Ok(path) => Some(path),
        Err(_) => bundled_resource_app_toml(),
    };

    discover_rest(searched, bundled)
}

#[cfg(test)]
mod tests {
    use super::{choose_release_config, parse_dotenv, PopupPolicy, ReleaseChoice, ShellConfig};

    #[test]
    fn release_discovery_prefers_bundled_unless_it_opts_in() {
        use ReleaseChoice::*;
        // (sibling exists, bundled: None = absent / Some(allowSiblingConfig))
        assert_eq!(choose_release_config(false, None), Missing);
        assert_eq!(choose_release_config(true, None), Sibling);
        assert_eq!(choose_release_config(false, Some(false)), Bundled);
        assert_eq!(choose_release_config(true, Some(false)), Bundled);
        assert_eq!(choose_release_config(false, Some(true)), Bundled);
        assert_eq!(choose_release_config(true, Some(true)), Sibling);
    }

    #[test]
    fn content_security_policy_and_allow_sibling_parse() {
        let config = ShellConfig::parse(BASE).unwrap();
        assert_eq!(config.content_security_policy, None);
        assert_eq!(config.allow_sibling_config, None);
        let config = ShellConfig::parse(&format!(
            "contentSecurityPolicy = \"default-src 'self'\"\nallowSiblingConfig = true\n{BASE}"
        ))
        .unwrap();
        assert_eq!(
            config.content_security_policy.as_deref(),
            Some("default-src 'self'")
        );
        assert_eq!(config.allow_sibling_config, Some(true));
        for off in ["", "off", "OFF"] {
            let config =
                ShellConfig::parse(&format!("contentSecurityPolicy = \"{off}\"\n{BASE}")).unwrap();
            assert_eq!(config.content_security_policy.as_deref(), Some(off));
            assert_eq!(
                crate::resolve_content_security_policy(config.content_security_policy.as_deref()),
                None
            );
        }
        assert!(ShellConfig::parse(&format!("contentSecurityPolicy = 1\n{BASE}")).is_err());
        assert!(ShellConfig::parse(&format!("allowSiblingConfig = \"yes\"\n{BASE}")).is_err());
    }

    #[test]
    fn empty_keychain_prefix_is_rejected() {
        assert!(ShellConfig::parse(&format!("keychainPrefix = \"acme\"\n{BASE}")).is_ok());
        for empty in ["", "  "] {
            let err =
                ShellConfig::parse(&format!("keychainPrefix = \"{empty}\"\n{BASE}")).unwrap_err();
            assert!(err.contains("keychainPrefix must not be empty"), "{err}");
        }
    }

    const BASE: &str = "icon = \"i.png\"\nname = \"n\"\ncontents = \"c\"\ndataPath = \"d\"\n";

    #[test]
    fn agent_security_keys_parse_and_default_off() {
        let config: ShellConfig = toml::from_str(&format!("{BASE}[agent]\n")).unwrap();
        let agent = config.agent.unwrap();
        assert_eq!(agent.allow_js_harness_config, None);
        assert_eq!(agent.allow_js_isolation_override, None);
        assert_eq!(agent.allowed_permission_modes, None);
        let config: ShellConfig = toml::from_str(&format!(
            "{BASE}[agent]\nallowJsHarnessConfig = true\nallowJsIsolationOverride = true\n\
             allowedPermissionModes = [\"plan\", \"bypassPermissions\"]\n"
        ))
        .unwrap();
        let agent = config.agent.unwrap();
        assert_eq!(agent.allow_js_harness_config, Some(true));
        assert_eq!(agent.allow_js_isolation_override, Some(true));
        assert_eq!(
            agent.allowed_permission_modes,
            Some(vec!["plan".to_string(), "bypassPermissions".to_string()])
        );
    }

    #[test]
    fn agent_security_table_parses_and_is_absent_by_default() {
        let config = ShellConfig::parse(&format!("{BASE}[agent]\n")).unwrap();
        assert!(config.agent.unwrap().security.is_none());
        let config = ShellConfig::parse(&format!(
            "{BASE}[agent]\nenabled = true\n\n[agent.security]\n\
             allowElementInteraction = true\nallowFetch = false\nallowedCommands = []\n"
        ))
        .unwrap();
        let security = config.agent.unwrap().security.unwrap();
        assert_eq!(security.allow_element_interaction, Some(true));
        assert_eq!(security.allow_fetch, Some(false));
        assert_eq!(security.allowed_commands, Some(Vec::new()));
        // Unset keys stay unset: the deny-most defaults live in the validator.
        assert_eq!(security.allow_database, None);
        assert_eq!(security.allow_clipboard, None);
        assert!(
            ShellConfig::parse(&format!("{BASE}[agent.security]\nallowFetch = \"yes\"\n")).is_err()
        );
    }

    #[test]
    fn harness_env_values_are_redacted_when_serialized() {
        let config: ShellConfig = toml::from_str(&format!(
            "{BASE}[agent]\n[[agent.harnesses]]\nname = \"claude\"\n\
             env = {{ ANTHROPIC_API_KEY = \"sk-secret\", B = \"x\" }}\n"
        ))
        .unwrap();
        let agent = config.agent.unwrap();
        let value = serde_json::to_value(&agent).unwrap();
        let env = &value["harnesses"][0]["env"];
        assert_eq!(env["ANTHROPIC_API_KEY"], "***");
        assert_eq!(env["B"], "***");
        assert!(!value.to_string().contains("sk-secret"));
        // The real values stay available to the launcher.
        let harness = &agent.harnesses.unwrap()[0];
        assert_eq!(
            harness.env.as_ref().unwrap()["ANTHROPIC_API_KEY"],
            "sk-secret"
        );
    }

    #[test]
    fn popups_defaults_to_absent_and_parses_each_policy() {
        let config: ShellConfig = toml::from_str(BASE).unwrap();
        assert_eq!(config.popups, None);
        for (text, policy) in [
            ("window", PopupPolicy::Window),
            ("browser", PopupPolicy::Browser),
            ("deny", PopupPolicy::Deny),
        ] {
            let config: ShellConfig =
                toml::from_str(&format!("popups = \"{text}\"\n{BASE}")).unwrap();
            assert_eq!(config.popups, Some(policy));
            assert_eq!(PopupPolicy::parse(text), Ok(policy));
        }
    }

    #[test]
    fn allow_popups_parses_and_defaults_to_absent() {
        let config: ShellConfig = toml::from_str(BASE).unwrap();
        assert_eq!(config.allow_popups, None);
        let config: ShellConfig = toml::from_str(&format!("allowPopups = false\n{BASE}")).unwrap();
        assert_eq!(config.allow_popups, Some(false));
        assert!(toml::from_str::<ShellConfig>(&format!("allowPopups = \"no\"\n{BASE}")).is_err());
    }

    #[test]
    fn max_windows_parses_and_must_be_positive() {
        assert_eq!(ShellConfig::parse(BASE).unwrap().max_windows, None);
        let config = ShellConfig::parse(&format!("maxWindows = 3\n{BASE}")).unwrap();
        assert_eq!(config.max_windows, Some(3));
        let zero = ShellConfig::parse(&format!("maxWindows = 0\n{BASE}")).unwrap_err();
        assert!(zero.contains("maxWindows must be at least 1"), "{zero}");
        assert!(ShellConfig::parse(&format!("maxWindows = -1\n{BASE}")).is_err());
        assert!(ShellConfig::parse(&format!("maxWindows = \"6\"\n{BASE}")).is_err());
    }

    #[test]
    fn unknown_popups_policy_is_rejected() {
        assert!(toml::from_str::<ShellConfig>(&format!("popups = \"tab\"\n{BASE}")).is_err());
        assert!(PopupPolicy::parse("Window").is_err());
    }

    #[test]
    fn parses_dotenv_lines() {
        let text = "\
# comment
export FOO=bar
BAZ = \"quoted value\"
SINGLE='also quoted'
EMPTY=

MALFORMED_LINE_NO_EQUALS
";
        let values = parse_dotenv(text);
        assert_eq!(values.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(values.get("BAZ").map(String::as_str), Some("quoted value"));
        assert_eq!(
            values.get("SINGLE").map(String::as_str),
            Some("also quoted")
        );
        assert_eq!(values.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(values.len(), 4);
    }
}
