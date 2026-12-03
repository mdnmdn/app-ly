//! Sessions over real agent harnesses, driven through agent-manager.
//!
//! One session = one provisioned harness run. The flow per session:
//!
//! 1. resolve the harness (`agent_manager::harness::resolve`) from the
//!    `[agent]` config table and JS-registered entries;
//! 2. build a `RunSpec` (structured I/O, ephemeral config dir, optional
//!    isol8 sandbox) with the JS tool registry injected as an in-process
//!    MCP server so the harness can call app functions;
//! 3. provision, optionally confine (`isolate`), and open the structured
//!    I/O bridge;
//! 4. pump harness events on a dedicated thread, projecting each onto the
//!    ACP shape (`agent_manager::io::to_acp`) before emitting it to the
//!    webview as `shell://agent-event`.
//!
//! The three protocol-level events ACP does not model (`SessionStarted`,
//! `PermissionRequest`, `TurnEnded`) are emitted as their own event types so
//! the JS side can render them and answer permissions.

use crate::agent::history::{self, Attachment, Recording, StoredSession};
use crate::agent::hosted_tools::HostedToolService;
use crate::agent::mcp_service::AppLyMcpService;
use crate::agent::tools::JsToolRegistry;
use crate::config::{AgentConfig, HarnessConfig};
use agent_manager::harness::FsTemplateStore;
use agent_manager::harness::Harness;
use agent_manager::io::{to_acp, AgentEvent, AgentInput, Content, IoBridge};
use agent_manager::isolate;
use agent_manager::provision;
use agent_manager::spec::{
    ConfigStrategy, InProcessMcpHandle, Instructions, IoModes, Isolation, McpRef, Policy, RunSpec,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, EventTarget, Manager};

/// Event name every agent event is emitted under.
pub const AGENT_EVENT: &str = "shell://agent-event";

/// Where a harness entry came from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HarnessSource {
    Config,
    Js,
}

/// One entry of the harness registry: a name to start plus optional
/// executable path and environment overrides.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessEntry {
    pub name: String,
    pub executable: Option<String>,
    /// Serialized with every value replaced by `***`: values often carry
    /// API keys and the registry is listed to page JS.
    #[serde(serialize_with = "crate::config::serialize_redacted_map")]
    pub env: HashMap<String, String>,
    /// Run against the harness's real config home (`~/.codex`, `~/.claude`)
    /// so existing logins answer, instead of an isolated ephemeral dir.
    /// Resolved for an unisolated run (see [`native_config_for_run`]).
    pub native_config: bool,
    /// The `nativeConfig` value as configured (`None` = unset), kept so an
    /// isolated run can drop the default but honour an explicit opt-in.
    #[serde(skip)]
    pub native_config_setting: Option<bool>,
    pub source: HarnessSource,
    /// Permission modes `start({ permissionMode })` accepts for this harness.
    pub permission_modes: Vec<ModeEntry>,
    /// Whether `start({ isolate })` can confine a run on this platform.
    pub supports_isolation: bool,
    #[serde(flatten)]
    pub io: IoCapabilities,
}

/// What a harness's structured bridge can do, from agent-manager's
/// `Harness::io_support()` (known before anything is spawned).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IoCapabilities {
    /// A prompt sent while a turn runs steers that turn (Codex
    /// `turn/steer`) instead of queueing behind it.
    pub steer: bool,
    /// The process takes further prompts after its first answer. False:
    /// one-shot (one turn per process; `resume` continues it).
    pub multi_turn: bool,
    /// `send(id, { text, files })` works: files are written into the
    /// harness's working dir and named in the prompt text.
    pub supports_attachments: bool,
    /// Images also reach the model inline (an ACP bridge); otherwise the
    /// harness gets the file paths only.
    pub inline_attachments: bool,
    /// `resume(id)` can continue a stored session of this harness.
    pub supports_resume: bool,
    /// `setConfigOption` changes model / thinking / mode on the running
    /// process (Codex's native bridge and ACP bridges). False (Claude Code's
    /// stream-json bridge, which refuses it): a change needs a restart —
    /// `stop` then `resume(id, { model, thinking, permissionMode })`.
    pub live_config: bool,
}

impl IoCapabilities {
    pub fn of(harness: &dyn Harness) -> Self {
        let io = harness.io_support();
        Self {
            steer: io.structured && io.multi_turn && io.steer,
            multi_turn: io.structured && io.multi_turn,
            supports_attachments: io.structured,
            inline_attachments: io.structured && io.acp,
            supports_resume: io.structured,
            live_config: io.structured && io.multi_turn && (io.acp || harness.id() == "codex"),
        }
    }
}

/// One permission mode a harness accepts, for a picker.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModeEntry {
    pub id: String,
    pub label: String,
}

/// A built-in harness agent-manager knows, with its capabilities.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinHarness {
    pub id: String,
    pub permission_modes: Vec<ModeEntry>,
    pub supports_isolation: bool,
    #[serde(flatten)]
    pub io: IoCapabilities,
}

/// What `start({ isolate })` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolateRequest {
    /// `false`: no isolation, even when `[agent] isolate` sets a profile.
    Off,
    /// `true`: `[agent] isolate` when set, else agent-manager's base profile.
    Default,
    /// A profile name.
    Profile(String),
}

impl IsolateRequest {
    /// Parse the JS value: boolean or profile name. `null`/absent = `None`
    /// (config behaviour). An empty string means the default profile.
    pub fn from_value(value: Option<&Value>) -> Result<Option<Self>, String> {
        match value {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(false)) => Ok(Some(Self::Off)),
            Some(Value::Bool(true)) => Ok(Some(Self::Default)),
            Some(Value::String(name)) if name.trim().is_empty() => Ok(Some(Self::Default)),
            Some(Value::String(name)) => Ok(Some(Self::Profile(name.trim().to_string()))),
            Some(other) => Err(format!(
                "isolate must be a boolean or a profile name, got {other}"
            )),
        }
    }
}

/// Options for one `start()` beyond the harness name.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub isolate: Option<IsolateRequest>,
    pub permission_mode: Option<String>,
    /// Reasoning effort in the harness's own vocabulary (`spec.thinking`),
    /// checked by [`validate_thinking`].
    pub thinking: Option<String>,
}

/// What `resume(id, overrides)` may change for the resumed run: `None` keeps
/// the stored value, a blank string goes back to the harness default. No
/// isolation field: a resume always runs under the stored isolation.
#[derive(Debug, Clone, Default)]
pub struct ResumeOverrides {
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub permission_mode: Option<String>,
}

impl ResumeOverrides {
    /// Parse the JS object: `model`, `thinking`, `permissionMode`, each a
    /// string or `null` (= keep). Any other key is refused, `isolate`
    /// included.
    pub fn from_value(value: Option<&Value>) -> Result<Self, String> {
        let map = match value {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(Value::Object(map)) => map,
            Some(_) => return Err("resume overrides must be an object".to_string()),
        };
        let mut out = Self::default();
        for (key, value) in map {
            let text = match value {
                Value::Null => None,
                Value::String(text) => Some(text.clone()),
                _ => return Err(format!("{key} must be a string")),
            };
            match key.as_str() {
                "model" => out.model = text,
                "thinking" => out.thinking = text,
                "permissionMode" => out.permission_mode = text,
                other => {
                    return Err(format!(
                        "resume cannot change '{}' (only model, thinking, permissionMode)",
                        other.escape_debug()
                    ))
                }
            }
        }
        Ok(out)
    }
}

/// A thinking level as page JS may pass it: a short token
/// (`[A-Za-z0-9][A-Za-z0-9._-]{0,31}`), never a flag. Blank = none.
pub fn validate_thinking(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let mut chars = value.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    if !first_ok
        || value.len() > 32
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "thinking must be a short level name (letters, digits, . _ -), got '{}'",
            value.escape_debug()
        ));
    }
    Ok(Some(value.to_string()))
}

/// A config option id or value from page JS: 1-64 / 1-256 printable
/// characters, no control characters.
pub fn validate_config_token(what: &str, value: &str, max: usize) -> Result<(), String> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(format!("invalid {what}"));
    }
    Ok(())
}

/// The isolation a run gets. `Sandboxed("")` is agent-manager's base layer
/// set with no extra profile.
///
/// A configured `[agent] isolate` is a floor: unless `allow_override`
/// (`[agent] allowJsIsolationOverride`), a request for no isolation or for
/// another profile is ignored and the run gets the configured profile.
/// Without a configured profile the request decides (JS may opt into
/// isolation). The flag is true when a request was ignored, for a log line.
pub fn resolve_isolation(
    config: Option<&str>,
    request: Option<&IsolateRequest>,
    allow_override: bool,
) -> (Isolation, bool) {
    if let Some(profile) = config {
        if !allow_override {
            let ignored = match request {
                None | Some(IsolateRequest::Default) => false,
                Some(IsolateRequest::Off) => true,
                Some(IsolateRequest::Profile(name)) => name != profile,
            };
            return (Isolation::Sandboxed(profile.to_string()), ignored);
        }
    }
    let isolation = match request {
        None => match config {
            Some(profile) => Isolation::Sandboxed(profile.to_string()),
            None => Isolation::None,
        },
        Some(IsolateRequest::Off) => Isolation::None,
        Some(IsolateRequest::Default) => {
            Isolation::Sandboxed(config.unwrap_or_default().to_string())
        }
        Some(IsolateRequest::Profile(name)) => Isolation::Sandboxed(name.clone()),
    };
    (isolation, false)
}

/// Whether runs can be confined here: agent-manager renders an isolated
/// launch on macOS (`sandbox-exec`); Windows needs a confine shim this
/// binary does not wire, and Linux has no backend for a caller-owned stdio
/// run. A process that is itself sandboxed cannot nest one either.
pub fn isolation_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| cfg!(target_os = "macos") && isolate::ensure_can_confine().is_ok())
}

/// The permission modes a harness accepts, from agent-manager's fixed
/// per-harness list (both claude variants report Claude Code's six).
pub fn permission_modes(harness: &dyn Harness) -> Vec<ModeEntry> {
    harness
        .modes()
        .into_iter()
        .map(|mode| ModeEntry {
            id: mode.id,
            label: mode.label,
        })
        .collect()
}

/// The permission mode to put on the run's policy, or `None` with a
/// warning when the harness has no such mode (or no modes at all).
pub fn accepted_permission_mode(harness: &dyn Harness, mode: Option<&str>) -> Option<String> {
    let mode = mode.map(str::trim).filter(|mode| !mode.is_empty())?;
    let known = permission_modes(harness);
    let accepted = !known.is_empty()
        && (known.iter().any(|m| m.id.eq_ignore_ascii_case(mode)) || harness.accepts_mode(mode));
    if accepted {
        // The harness's own spelling, when the request differed in case.
        let id = known
            .into_iter()
            .find(|m| m.id.eq_ignore_ascii_case(mode))
            .map(|m| m.id)
            .unwrap_or_else(|| mode.to_string());
        Some(id)
    } else {
        let message = format!(
            "agent: permission mode '{mode}' is not supported by harness '{}'; ignored",
            harness.id()
        );
        log::warn!("{message}");
        eprintln!("{message}");
        None
    }
}

/// The permission modes known to keep the user answering prompts, per
/// resolved harness id — an allowlist, so a mode agent-manager adds later
/// is refused until it is reviewed here or listed in
/// `[agent] allowedPermissionModes`. Left out on purpose: Claude Code and
/// Grok `bypassPermissions` / `dontAsk` (Grok maps both onto
/// `--always-approve`), Claude Code `auto` (a classifier answers instead of
/// the user), Codex `danger-full-access` (approval `never`).
pub fn attended_modes(harness_id: &str) -> &'static [&'static str] {
    match harness_id {
        "claude-code" | "claude-code-acp" => &["default", "acceptEdits", "manual", "plan"],
        // `restricted` is Codex's documented alias of `read-only`.
        "codex" | "codex-acp" => &["read-only", "workspace-write", "restricted"],
        "grok" => &["default", "acceptEdits", "plan"],
        _ => &[],
    }
}

/// Whether page JS may pick `mode` (an id the harness accepts), per
/// `[agent] allowedPermissionModes`: absent, only the harness's
/// [`attended_modes`]; present, exactly the listed ids (case-insensitive).
pub fn permission_mode_allowed(
    harness: &dyn Harness,
    mode: &str,
    allowed: Option<&[String]>,
) -> bool {
    match allowed {
        Some(allowed) => allowed.iter().any(|m| m.eq_ignore_ascii_case(mode)),
        None => attended_modes(&harness.id())
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mode)),
    }
}

/// Labels of the built-in chat windows (opened by `openChat`, the menu or
/// the shortcut): the only windows with cross-session privilege. Shared
/// between the window manager, which fills it at creation, and the session
/// manager. Custom `openWindow` windows are never in it.
pub type PrivilegedWindows = Arc<Mutex<HashSet<String>>>;

/// Whether `caller` (a window label) may drive a session `owner` started:
/// the starting window itself, or a built-in chat window (`privileged`).
/// The label prefix grants nothing: app content can open `agent-*` windows.
pub fn may_control_session(owner: &str, caller: &str, privileged: &HashSet<String>) -> bool {
    caller == owner || privileged.contains(caller)
}

/// The windows a session's events go to: its owner plus every live
/// built-in chat window.
pub fn session_event_targets<I: IntoIterator<Item = String>>(
    owner: &str,
    labels: I,
    privileged: &HashSet<String>,
) -> Vec<String> {
    let mut targets: Vec<String> = labels
        .into_iter()
        .filter(|label| label != owner && privileged.contains(label))
        .collect();
    targets.sort();
    targets.insert(0, owner.to_string());
    targets
}

/// Emit one agent event envelope to the session's owner and the built-in
/// chat windows only (never a broadcast).
fn emit_session_event(
    app: &AppHandle,
    privileged: &PrivilegedWindows,
    owner: &str,
    payload: Value,
) {
    let labels = app.webview_windows().into_keys();
    let targets = session_event_targets(owner, labels, &privileged.lock().unwrap());
    for label in targets {
        let _ = app.emit_to(
            EventTarget::webview_window(label),
            AGENT_EVENT,
            payload.clone(),
        );
    }
}

/// Harness ids whose runs are bound to an account login in the harness's
/// own config home (`~/.claude`, `~/.codex`): in an ephemeral dir they 401
/// or appear logged out.
const ACCOUNT_BOUND_HARNESSES: &[&str] = &["claude-code", "claude-code-acp", "codex", "codex-acp"];

/// Whether a registry entry runs against the harness's real config home.
/// An explicit `nativeConfig` wins; unset defaults to `true` for the
/// account-bound harnesses (decided by the resolved harness id, so every
/// alias follows its harness) and `false` for everything else.
pub fn resolve_native_config(name: &str, configured: Option<bool>) -> bool {
    native_config_for_run(name, configured, false)
}

/// Whether one run uses the native config home. An explicit setting always
/// wins. Unset, an isolated run stays ephemeral: agent-manager grants an
/// isolated native run read-write to the real config home, where a
/// confined agent could plant hooks or MCP servers that run unconfined
/// later. Otherwise the per-harness default of [`resolve_native_config`].
pub fn native_config_for_run(name: &str, configured: Option<bool>, isolated: bool) -> bool {
    configured.unwrap_or_else(|| {
        !isolated
            && agent_manager::harness::resolve(name)
                .is_some_and(|harness| ACCOUNT_BOUND_HARNESSES.contains(&harness.id().as_str()))
    })
}

/// The `nativeConfig` setting one run honours. An isolated native run gets
/// read-write access to the real config home, so on an isolated run only a
/// config entry's explicit `true` counts; a JS entry's `true` is dropped
/// (an explicit `false` always holds).
pub fn native_setting_for_run(
    setting: Option<bool>,
    source: &HarnessSource,
    isolated: bool,
) -> Option<bool> {
    if isolated && *source == HarnessSource::Js && setting == Some(true) {
        None
    } else {
        setting
    }
}

/// The working directory runs of `harness_id` get:
/// `dataPath/agent/work/<harness-id>`. Stable per harness, not per session:
/// harnesses key project state by cwd (Claude Code's trust prompt and
/// `~/.claude/projects/<cwd>` history under a native config home, Codex
/// trust), so one dir per harness keeps that coherent and leaves no dir per
/// run. What matters for safety is that Pattern 2 file tools (top level of
/// `dataPath` only) cannot reach it.
pub fn work_dir(data_root: &std::path::Path, harness_id: &str) -> PathBuf {
    data_root.join("agent").join("work").join(harness_id)
}

/// The working dir of one run. Unconfined: the shared [`work_dir`].
/// Isolated: `dataPath/agent/work-isolated/<harness-id>/<session-id>`, a
/// per-session dir no unconfined run ever uses. isol8 grants the cwd
/// read-write, so a confined agent sharing the unconfined dir could plant
/// `.claude/settings.json` hooks, `CLAUDE.md` or `.mcp.json` that a later
/// unconfined (native-config) run loads, and reach other sessions'
/// attachments. `dataPath/agent` is reserved from the Pattern 2 file tools,
/// so they reach neither tree.
pub fn run_work_dir(
    data_root: &std::path::Path,
    harness_id: &str,
    session_id: &str,
    isolated: bool,
) -> Result<PathBuf, String> {
    let safe_id = !harness_id.is_empty()
        && !harness_id.starts_with('.')
        && harness_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !safe_id {
        return Err(format!(
            "invalid harness id '{}'",
            harness_id.escape_debug()
        ));
    }
    if isolated {
        let id = history::validate_session_id(session_id)?;
        Ok(data_root
            .join("agent")
            .join("work-isolated")
            .join(harness_id)
            .join(id))
    } else {
        Ok(work_dir(data_root, harness_id))
    }
}

/// `dir` relative to `data_root`, `/`-separated, as the sidecar stores it.
fn relative_work_dir(data_root: &std::path::Path, dir: &std::path::Path) -> Option<String> {
    let rel = dir.strip_prefix(data_root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// How long `resume` / `delete` wait for a stopped session's event pump to
/// finish (record its last events, finalize the sidecar, drop the run dir).
pub const PUMP_WAIT: Duration = Duration::from_secs(5);

/// The session ids that have a run in progress: claimed by `launch` before
/// anything touches the session's files and held by its event pump until
/// the pump has finished the recording. `stop` drops a session from the
/// live map at once while its pump may still be writing; `resume` and
/// `delete` claim the id too, so they wait for that pump instead of racing
/// it (a stale `finish` can then never overwrite a newer run's sidecar).
#[derive(Default)]
pub struct PumpRegistry {
    running: Mutex<HashSet<String>>,
    released: Condvar,
}

impl PumpRegistry {
    /// Claim `id`, waiting up to `timeout` for a current holder to let go.
    pub fn claim(self: &Arc<Self>, id: &str, timeout: Duration) -> Result<PumpClaim, String> {
        let deadline = std::time::Instant::now() + timeout;
        let mut running = self.running.lock().unwrap();
        while running.contains(id) {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "agent session '{id}' is still shutting down; try again in a moment"
                ));
            }
            running = self
                .released
                .wait_timeout(running, deadline - now)
                .unwrap()
                .0;
        }
        running.insert(id.to_string());
        Ok(PumpClaim {
            registry: self.clone(),
            id: id.to_string(),
        })
    }
}

/// A claim on a session id (see [`PumpRegistry`]); released on drop.
pub struct PumpClaim {
    registry: Arc<PumpRegistry>,
    id: String,
}

impl Drop for PumpClaim {
    fn drop(&mut self) {
        self.registry.running.lock().unwrap().remove(&self.id);
        self.registry.released.notify_all();
    }
}

/// Config option ids that always mean the permission mode, whatever the
/// harness advertised (Codex's `mode`, ACP's legacy `modes` block).
const PERMISSION_MODE_OPTION_IDS: &[&str] = &[
    "mode",
    "permissionmode",
    "permission_mode",
    "permission-mode",
];

/// What an advertised config option is for, as far as page JS may set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionKind {
    Model,
    Thinking,
    /// The permission mode.
    Mode,
}

/// The settable options a harness advertised (`ConfigOptionUpdate`), keyed
/// by lowercase id: the harness's own spelling of the id and its kind.
pub type AdvertisedOptions = HashMap<String, (String, OptionKind)>;

/// One checked `setConfigOption`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChange {
    /// The id to send: the harness's own spelling.
    pub config_id: String,
    /// `Some(mode)`: a permission mode change to this mode (the harness's
    /// own spelling), to send as the value and record.
    pub permission_mode: Option<String>,
    /// What the option is for: a model / thinking change is recorded too.
    pub kind: OptionKind,
}

/// The refusal for a permission mode page JS may not pick.
fn mode_refused(harness: &dyn Harness, mode: &str) -> String {
    format!(
        "permission mode '{mode}' is not allowed for harness '{}'; \
         list it in [agent] allowedPermissionModes to enable it",
        harness.id()
    )
}

/// Refuse `text` when it names one of the harness's permission modes that
/// [`permission_mode_allowed`] does not admit — whatever field it came in.
pub fn refuse_disallowed_mode_name(
    harness: &dyn Harness,
    text: &str,
    allowed: Option<&[String]>,
) -> Result<(), String> {
    let text = text.trim();
    match permission_modes(harness)
        .into_iter()
        .find(|mode| mode.id.eq_ignore_ascii_case(text))
    {
        Some(mode) if !permission_mode_allowed(harness, &mode.id, allowed) => {
            Err(mode_refused(harness, &mode.id))
        }
        _ => Ok(()),
    }
}

/// Check one `setConfigOption` from page JS. An allowlist: only `model`,
/// `thinking`, the permission mode ids ([`PERMISSION_MODE_OPTION_IDS`]) and
/// ids the harness advertised with category model / thought level / mode
/// (`advertised`, matched case-insensitively) are settable; anything else is
/// refused. Before the harness's first `ConfigOptionUpdate` only the fixed
/// ids work, which is what Codex and the ACP legacy blocks use anyway.
///
/// A permission mode change must name a mode the harness accepts that
/// [`permission_mode_allowed`] admits, or a value
/// `[agent] allowedPermissionModes` lists explicitly (an ACP agent's own
/// mode agent-manager does not know) — the rules `start({ permissionMode })`
/// applies. Under a model / thinking id, a value naming a disallowed
/// permission mode is refused too, so a mode cannot be smuggled in through
/// another option.
pub fn check_config_change(
    harness: &dyn Harness,
    config_id: &str,
    value: &agent_manager::io::ConfigSetting,
    advertised: &AdvertisedOptions,
    allowed: Option<&[String]>,
) -> Result<ConfigChange, String> {
    use agent_manager::io::ConfigSetting;
    let lower = config_id.to_ascii_lowercase();
    let fixed_mode = PERMISSION_MODE_OPTION_IDS.contains(&lower.as_str());
    let (config_id, kind) = match advertised.get(&lower) {
        // A fixed mode id is the mode whatever category it came with.
        Some((id, _)) if fixed_mode => (id.clone(), OptionKind::Mode),
        Some((id, kind)) => (id.clone(), *kind),
        None if fixed_mode => ("mode".to_string(), OptionKind::Mode),
        None if lower == "model" => ("model".to_string(), OptionKind::Model),
        None if lower == "thinking" => ("thinking".to_string(), OptionKind::Thinking),
        None => {
            return Err(format!(
                "config option '{}' is not settable from page JS",
                config_id.escape_debug()
            ))
        }
    };
    let text = match (value, kind) {
        (ConfigSetting::Text(text), _) => text.trim(),
        (ConfigSetting::Flag(_), OptionKind::Mode) => {
            return Err(format!(
                "config option '{config_id}' is the permission mode; it takes a mode id"
            ));
        }
        (ConfigSetting::Flag(_), _) => {
            return Ok(ConfigChange {
                config_id,
                permission_mode: None,
                kind,
            })
        }
    };
    if kind != OptionKind::Mode {
        refuse_disallowed_mode_name(harness, text, allowed)?;
        return Ok(ConfigChange {
            config_id,
            permission_mode: None,
            kind,
        });
    }
    let known = permission_modes(harness);
    let accepted = known
        .iter()
        .find(|mode| mode.id.eq_ignore_ascii_case(text))
        .map(|mode| mode.id.clone())
        .or_else(|| (!known.is_empty() && harness.accepts_mode(text)).then(|| text.to_string()));
    let mode = match accepted {
        Some(mode) if permission_mode_allowed(harness, &mode, allowed) => mode,
        None if allowed.is_some_and(|list| list.iter().any(|m| m.eq_ignore_ascii_case(text))) => {
            text.to_string()
        }
        Some(mode) => return Err(mode_refused(harness, &mode)),
        None => return Err(mode_refused(harness, text)),
    };
    Ok(ConfigChange {
        config_id,
        permission_mode: Some(mode),
        kind,
    })
}

/// Capabilities of a registry entry, from the harness it resolves to. The
/// modes are those page JS may pick (see [`permission_mode_allowed`]).
fn entry_capabilities(
    name: &str,
    allowed_modes: Option<&[String]>,
) -> (Vec<ModeEntry>, bool, IoCapabilities) {
    match agent_manager::harness::resolve(name) {
        Some(harness) => (
            permission_modes(&*harness)
                .into_iter()
                .filter(|mode| permission_mode_allowed(&*harness, &mode.id, allowed_modes))
                .collect(),
            isolation_supported(),
            IoCapabilities::of(&*harness),
        ),
        None => (Vec::new(), false, IoCapabilities::default()),
    }
}

/// The resolved agent-manager harness id for a registry name, if any.
fn resolved_id(name: &str) -> Option<String> {
    agent_manager::harness::resolve(name).map(|harness| harness.id())
}

/// Removes directories on drop unless disarmed (`.0` cleared).
struct CleanupDir(Vec<PathBuf>);

impl Drop for CleanupDir {
    fn drop(&mut self) {
        for dir in self.0.drain(..) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A live (or recently ended) session.
pub struct SessionHandle {
    pub id: String,
    /// The resolved agent-manager harness id (e.g. `claude-code`).
    pub harness_id: String,
    /// The registry name it was started under.
    pub name: String,
    /// The current model / thinking level: the run's, or the last ones
    /// `setConfigOption` set.
    model: Mutex<Option<String>>,
    thinking: Mutex<Option<String>>,
    pub started_at: String,
    /// The current permission mode: the one the run started with, or the
    /// last one `setConfigOption` set.
    permission_mode: Mutex<Option<String>>,
    pub isolate: Value,
    /// Label of the window that started the session: with agent windows,
    /// the only caller that may drive it and receive its events.
    pub owner: String,
    /// The harness's working dir (attachments go below it).
    cwd: PathBuf,
    /// The settable config options the harness advertised (from
    /// `ConfigOptionUpdate`, see [`check_config_change`]).
    config_options: Mutex<AdvertisedOptions>,
    /// Permission requests awaiting an answer: request id → the option ids
    /// the harness offered. Filled by the pump, cleared by an answer or the
    /// end of the turn.
    pending_permissions: Mutex<HashMap<String, Vec<String>>>,
    /// The run's recording, written by the event pump; `setConfigOption`
    /// records a permission mode change through it.
    recording: Mutex<Option<Recording>>,
    /// Images reach the model inline (ACP bridge).
    inline_attachments: bool,
    /// A resumed run: until the first prompt, content events are the
    /// harness replaying history and are dropped (already stored).
    resumed: bool,
    prompted: AtomicBool,
    input: Arc<dyn agent_manager::io::AgentInputSink>,
    killer: Option<Arc<dyn agent_manager::io::AgentKill>>,
}

/// Serializable session info for the JS API. The id serializes as
/// `sessionId` to match the event envelope's key.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    #[serde(rename = "sessionId")]
    pub id: String,
    pub harness: String,
    pub name: String,
    pub model: Option<String>,
    /// The thinking level the run got (`null` = harness default).
    pub thinking: Option<String>,
    pub started_at: String,
    /// The permission mode the run got (`null` = harness default).
    pub permission_mode: Option<String>,
    /// `false` (not isolated), `true` (default/base profile), or the
    /// isol8 profile name the run is confined in.
    pub isolate: Value,
    /// Whether this run continues a stored session (`resume`).
    pub resumed: bool,
}

/// Starts and tracks harness sessions.
pub struct AgentSessionManager {
    config: AgentConfig,
    data_root: PathBuf,
    tools: Arc<JsToolRegistry>,
    /// What each run's in-process MCP serves: the JS tools plus the
    /// `[agent.security]`-gated built-ins (`with_builtin_tools`).
    mcp: Arc<HostedToolService>,
    harnesses: Mutex<HashMap<String, HarnessEntry>>,
    sessions: Arc<Mutex<HashMap<String, Arc<SessionHandle>>>>,
    /// Session ids with a run (and event pump) in progress.
    pumps: Arc<PumpRegistry>,
    /// Built-in chat window labels (see [`PrivilegedWindows`]).
    privileged: PrivilegedWindows,
    /// Model / thinking discovery results per harness id, for the process
    /// lifetime (successes only; a failure is retried on the next ask).
    discovery: DiscoveryCache,
}

/// `"models:<harness-id>"` / `"thinking:<harness-id>"` → JSON answer.
pub type DiscoveryCache = Arc<Mutex<HashMap<String, Value>>>;

/// What [`discover`] asks a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discovery {
    Models,
    Thinking,
}

/// Ask agent-manager for a harness's models or thinking levels. Blocking
/// (it spawns the harness CLI); run it off the main thread. Cached in
/// `cache` per resolved harness id.
///
/// The probe runs the harness binary from `PATH` with this process's
/// environment: agent-manager's discovery takes no launch override, so an
/// entry's `executable` / `env` are not applied here.
///
/// Answers:
/// - models: `[{ id, description, default }]`
/// - thinking: `{ models: { <model-id>: { levels: [{ value, label,
///   description }], defaultLevel } } }` (an empty map = no knob)
pub fn discover(
    cache: &DiscoveryCache,
    harness_id: &str,
    what: Discovery,
) -> Result<Value, String> {
    let key = match what {
        Discovery::Models => format!("models:{harness_id}"),
        Discovery::Thinking => format!("thinking:{harness_id}"),
    };
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return Ok(hit.clone());
    }
    let harness = agent_manager::harness::resolve(harness_id)
        .ok_or_else(|| format!("unknown harness '{harness_id}'"))?;
    let value = match what {
        Discovery::Models => {
            let models = harness.discover_models().map_err(|e| format!("{e:#}"))?;
            models_value(&models)
        }
        Discovery::Thinking => {
            let thinking = harness.discover_thinking().map_err(|e| format!("{e:#}"))?;
            thinking_value(&thinking)
        }
    };
    cache.lock().unwrap().insert(key, value.clone());
    Ok(value)
}

/// `[{ id, description, default }]`.
pub fn models_value(models: &[agent_manager::harness::ModelInfo]) -> Value {
    Value::Array(
        models
            .iter()
            .map(|m| json!({ "id": m.id, "description": m.description, "default": m.default }))
            .collect(),
    )
}

/// `{ models: { <id>: { levels: [{ value, label, description }], defaultLevel } } }`.
pub fn thinking_value(
    thinking: &std::collections::BTreeMap<String, agent_manager::harness::ModelThinking>,
) -> Value {
    let models: serde_json::Map<String, Value> = thinking
        .iter()
        .map(|(model, t)| {
            (
                model.clone(),
                json!({
                    "levels": t.levels.iter().map(|l| json!({
                        "value": l.value,
                        "label": l.label,
                        "description": l.description,
                    })).collect::<Vec<_>>(),
                    "defaultLevel": t.default_level,
                }),
            )
        })
        .collect();
    json!({ "models": models })
}

impl AgentSessionManager {
    pub fn new(
        config: AgentConfig,
        data_root: PathBuf,
        tools: Arc<JsToolRegistry>,
        privileged: PrivilegedWindows,
    ) -> Self {
        let mut harnesses = HashMap::new();
        for harness in config.harnesses.clone().unwrap_or_default() {
            harnesses.insert(
                harness.name.clone(),
                HarnessEntry {
                    name: harness.name.clone(),
                    executable: harness.executable.clone(),
                    env: harness.env.clone().unwrap_or_default(),
                    native_config: resolve_native_config(&harness.name, harness.native_config),
                    native_config_setting: harness.native_config,
                    source: HarnessSource::Config,
                    permission_modes: Vec::new(),
                    supports_isolation: false,
                    io: IoCapabilities::default(),
                },
            );
        }
        Self {
            config,
            data_root,
            mcp: Arc::new(HostedToolService::new(tools.clone(), None)),
            tools,
            harnesses: Mutex::new(harnesses),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            pumps: Arc::default(),
            privileged,
            discovery: DiscoveryCache::default(),
        }
    }

    /// Serve hosted harnesses the app-ly built-in tools `builtin` allows
    /// (built over `SecurityValidator::for_hosted_agent`), next to the JS
    /// tools. Without this, runs get the JS tools only.
    pub fn with_builtin_tools(mut self, builtin: AppLyMcpService) -> Self {
        self.mcp = Arc::new(HostedToolService::new(self.tools.clone(), Some(builtin)));
        self
    }

    /// The discovery cache, for a blocking task.
    pub fn discovery_cache(&self) -> DiscoveryCache {
        self.discovery.clone()
    }

    /// The resolved harness id `name` starts, when it may start at all
    /// (registry entry or built-in, and `allowedHarnesses`).
    pub fn startable_harness_id(&self, name: &str) -> Result<String, String> {
        let entry = self
            .entry_for(name)
            .ok_or_else(|| format!("unknown harness '{name}'"))?;
        if !self.harness_allowed(&entry.name) {
            return Err(format!("harness '{}' is not allowed", entry.name));
        }
        resolved_id(&entry.name).ok_or_else(|| format!("unknown harness '{name}'"))
    }

    /// Whether `caller` may drive a session `owner` started.
    fn may_control(&self, owner: &str, caller: &str) -> bool {
        may_control_session(owner, caller, &self.privileged.lock().unwrap())
    }

    /// Whether agent hosting is on. A present `[agent]` table means on
    /// unless it says `enabled = false`.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled.unwrap_or(true)
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// Register or replace a JS harness entry. Refused: an unknown or
    /// disallowed harness, a name (or harness id) a config entry already
    /// has, and `executable` / `env` without `[agent] allowJsHarnessConfig`
    /// — page JS never chooses the binary or the environment by default.
    pub fn setup_harness(&self, config: &HarnessConfig) -> Result<HarnessEntry, String> {
        let name = config.name.trim();
        if name.is_empty() {
            return Err("harness name is required".to_string());
        }
        let id = resolved_id(name).ok_or_else(|| {
            format!(
                "unknown harness '{name}'; built-in: {:?}",
                self.known_harness_ids()
            )
        })?;
        if !self.harness_allowed(name) {
            return Err(format!("harness '{name}' is not allowed"));
        }
        let env = config.env.clone().unwrap_or_default();
        let executable = config
            .executable
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(String::from);
        if (executable.is_some() || !env.is_empty())
            && !self.config.allow_js_harness_config.unwrap_or(false)
        {
            return Err(format!(
                "harness '{name}': executable and env can only be set in app.toml \
                 ([[agent.harnesses]], or [agent] allowJsHarnessConfig = true)"
            ));
        }
        let mut harnesses = self.harnesses.lock().unwrap();
        if let Some(configured) = harnesses.values().find(|entry| {
            entry.source == HarnessSource::Config
                && (entry.name == name || resolved_id(&entry.name).as_deref() == Some(id.as_str()))
        }) {
            return Err(format!(
                "harness '{name}' is configured in app.toml as '{}'; JS cannot replace or shadow it",
                configured.name
            ));
        }
        let entry = HarnessEntry {
            name: name.to_string(),
            executable,
            env,
            native_config: resolve_native_config(name, config.native_config),
            native_config_setting: config.native_config,
            source: HarnessSource::Js,
            permission_modes: Vec::new(),
            supports_isolation: false,
            io: IoCapabilities::default(),
        };
        harnesses.insert(entry.name.clone(), entry.clone());
        Ok(entry)
    }

    /// Remove a JS-registered harness. Config entries stay.
    pub fn remove_harness(&self, name: &str) -> bool {
        let mut harnesses = self.harnesses.lock().unwrap();
        match harnesses.get(name) {
            Some(entry) if entry.source == HarnessSource::Js => {
                harnesses.remove(name);
                true
            }
            _ => false,
        }
    }

    /// The harness registry: config entries plus JS-registered ones, each
    /// with the permission modes and isolation support of its harness.
    pub fn list_harnesses(&self) -> Vec<HarnessEntry> {
        let mut entries: Vec<HarnessEntry> =
            self.harnesses.lock().unwrap().values().cloned().collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let allowed = self.config.allowed_permission_modes.as_deref();
        for entry in &mut entries {
            let (modes, isolation, io) = entry_capabilities(&entry.name, allowed);
            entry.permission_modes = modes;
            entry.supports_isolation = isolation;
            entry.io = io;
        }
        entries
    }

    /// The built-in harnesses with their capabilities.
    pub fn builtin_harnesses(&self) -> Vec<BuiltinHarness> {
        agent_manager::harness::known_ids()
            .into_iter()
            .map(|id| {
                let (permission_modes, supports_isolation, io) =
                    entry_capabilities(&id, self.config.allowed_permission_modes.as_deref());
                BuiltinHarness {
                    id,
                    permission_modes,
                    supports_isolation,
                    io,
                }
            })
            .collect()
    }

    /// Whether `name` may start, per `[agent] allowed_harnesses`.
    /// An absent allowlist admits every entry.
    pub fn harness_allowed(&self, name: &str) -> bool {
        match &self.config.allowed_harnesses {
            Some(allowed) => allowed.iter().any(|allowed| allowed == name),
            None => true,
        }
    }

    /// The harness ids agent-manager knows about, for messages and pickers.
    pub fn known_harness_ids(&self) -> Vec<String> {
        agent_manager::harness::known_ids()
    }

    /// The registry entry `name` starts: a config or JS entry, else — for
    /// a built-in id or alias agent-manager knows (what the chat's harness
    /// picker offers) — an ad-hoc entry with default settings. `None`:
    /// neither.
    /// An alias of a config entry's harness (`claude-code` for a configured
    /// `claude`) starts that config entry, so its settings cannot be
    /// sidestepped by naming the harness differently.
    fn entry_for(&self, name: &str) -> Option<HarnessEntry> {
        let harnesses = self.harnesses.lock().unwrap();
        if let Some(entry) = harnesses.get(name).cloned() {
            return Some(entry);
        }
        let id = resolved_id(name)?;
        let mut configured: Vec<&HarnessEntry> = harnesses
            .values()
            .filter(|entry| {
                entry.source == HarnessSource::Config
                    && resolved_id(&entry.name).as_deref() == Some(id.as_str())
            })
            .collect();
        configured.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(entry) = configured.first() {
            return Some((*entry).clone());
        }
        drop(harnesses);
        Some(HarnessEntry {
            name: name.to_string(),
            executable: None,
            env: HashMap::new(),
            native_config: resolve_native_config(name, None),
            native_config_setting: None,
            source: HarnessSource::Config,
            permission_modes: Vec::new(),
            supports_isolation: false,
            io: IoCapabilities::default(),
        })
    }

    /// Start one harness session.
    /// `owner` is the label of the calling window.
    pub fn start_session(
        &self,
        app: &AppHandle,
        owner: &str,
        name: &str,
        options: StartOptions,
    ) -> Result<SessionInfo, String> {
        self.launch(app, owner, name, options, None)
    }

    /// Start a run: a new session, or (`resume`) a stored one continued
    /// under its own id with `spec.resume` = its harness session id.
    fn launch(
        &self,
        app: &AppHandle,
        owner: &str,
        name: &str,
        options: StartOptions,
        resume: Option<StoredSession>,
    ) -> Result<SessionInfo, String> {
        let StartOptions {
            model,
            instructions,
            isolate: isolate_request,
            permission_mode,
            thinking,
        } = options;
        let thinking = validate_thinking(thinking.as_deref())?;
        // The lookup is hoisted out of the `match`: listing the registry in
        // the `None` arm while a guard of this statement is alive would take
        // the same lock again, and std Mutex is not reentrant.
        let entry = self.entry_for(name);
        let entry = match entry {
            Some(entry) => entry,
            None => {
                let registered = self
                    .list_harnesses()
                    .into_iter()
                    .map(|h| h.name)
                    .collect::<Vec<_>>();
                return Err(format!(
                    "unknown harness '{name}'; registered: {registered:?}, built-in: {:?}",
                    self.known_harness_ids()
                ));
            }
        };
        if !self.harness_allowed(&entry.name) {
            return Err(format!("harness '{}' is not allowed", entry.name));
        }

        let harness = agent_manager::harness::resolve(&entry.name).ok_or_else(|| {
            format!(
                "harness '{name}' is not supported by agent-manager (known: {:?})",
                self.known_harness_ids()
            )
        })?;
        if let Some(stored) = &resume {
            if stored.harness != harness.id() {
                return Err(format!(
                    "cannot resume: session ran harness '{}', '{}' now starts '{}'",
                    stored.harness,
                    entry.name,
                    harness.id()
                ));
            }
        }

        // The permission mode is checked before anything touches disk.
        let permission_mode =
            self.checked_permission_mode(&*harness, &entry.name, permission_mode.as_deref())?;

        let (isolation, ignored) = resolve_isolation(
            self.config.isolate.as_deref(),
            isolate_request.as_ref(),
            self.config.allow_js_isolation_override.unwrap_or(false),
        );
        if ignored {
            let message = format!(
                "agent: isolate request {isolate_request:?} ignored; [agent] isolate is a floor \
                 (set allowJsIsolationOverride = true to allow it)"
            );
            log::warn!("{message}");
            eprintln!("{message}");
        }
        let isolated = matches!(isolation, Isolation::Sandboxed(_));
        // `nativeConfig` runs the harness against its real config home
        // (`~/.codex`, `~/.claude`) — the login the user already made answers,
        // where the ephemeral dir hides `auth.json` and every account-bound
        // harness 401s. Only an explicit `nativeConfig = true` takes it into
        // an isolated run (see `native_config_for_run`). The per-run scratch
        // dir is marked throwaway after provisioning so the event pump
        // cleans it up like an ephemeral dir.
        let native = native_config_for_run(
            &entry.name,
            native_setting_for_run(entry.native_config_setting, &entry.source, isolated),
            isolated,
        );
        if entry.native_config && !native {
            log::info!(
                "agent: harness '{}' runs isolated with nativeConfig unset; using a per-session config dir",
                entry.name
            );
        }
        if let Some(stored) = &resume {
            // A confined run could have planted hooks or MCP servers in its
            // config dir: never continue it unconfined.
            if stored.isolated() && !isolated {
                return Err(
                    "cannot resume an isolated session without isolation ([agent] isolate \
                     or the stored profile must still apply)"
                        .to_string(),
                );
            }
            // The conversation lives where the original run kept it.
            if stored.native_config != native {
                return Err(format!(
                    "cannot resume: the session ran with nativeConfig = {}, harness '{}' now \
                     resolves to nativeConfig = {native}",
                    stored.native_config, entry.name
                ));
            }
        }

        let session_id = match &resume {
            Some(stored) => stored.id.clone(),
            None => uuid::Uuid::new_v4().to_string(),
        };
        // One run per id at a time, and none while a stopped run's pump is
        // still finishing its recording (bounded wait).
        if self.sessions.lock().unwrap().contains_key(&session_id) {
            return Err(format!("agent session '{session_id}' is already running"));
        }
        let claim = self.pumps.claim(&session_id, PUMP_WAIT)?;
        if self.sessions.lock().unwrap().contains_key(&session_id) {
            return Err(format!("agent session '{session_id}' is already running"));
        }

        // A dedicated working dir, not `dataPath` itself: Pattern 2 file
        // tools write the top level of `dataPath`, and the harness loads
        // project files (CLAUDE.md, AGENTS.md, opencode.json) from its cwd.
        // Isolated runs get one of their own (see `run_work_dir`).
        let cwd = run_work_dir(&self.data_root, &harness.id(), &session_id, isolated)?;
        let cwd_record = relative_work_dir(&self.data_root, &cwd);
        if let Some(stored) = &resume {
            if let (Some(was), Some(now)) = (&stored.work_dir, &cwd_record) {
                if was != now {
                    return Err(format!(
                        "cannot resume: the session ran in '{was}', a resumed run would use \
                         '{now}' (its isolation changed)"
                    ));
                }
            }
        }
        // A new session that fails to start leaves no stored directory and
        // no isolated work dir behind.
        let mut cleanup = CleanupDir(Vec::new());
        if resume.is_none() {
            cleanup
                .0
                .push(history::session_dir(&self.data_root, &session_id)?);
            if isolated {
                cleanup.0.push(cwd.clone());
            }
        }
        // The isolated work dir is the sandbox's own: never create (or later
        // write attachments) through a link in its place.
        history::ensure_real_dir(&cwd).map_err(|e| format!("agent work dir: {e}"))?;
        std::fs::create_dir_all(&cwd).map_err(|e| format!("create agent work dir: {e}"))?;
        let mut spec = RunSpec::new(harness.id(), cwd);
        spec.model = model.or_else(|| self.config.default_model.clone());
        spec.thinking = thinking.clone();
        spec.io = IoModes::Structured;
        spec.isolation = isolation;

        // The native scratch dir is removed by the event pump at stream end;
        // until the pump owns it, this guard removes it on any failure.
        let mut scratch_cleanup = CleanupDir(Vec::new());
        // Entries `scrub_sandbox_dir` removed on resume, reported to the page.
        let mut scrubbed: Vec<String> = Vec::new();
        if native {
            let dir = self
                .data_root
                .join("agent")
                .join("runs")
                .join(uuid::Uuid::new_v4().to_string());
            scratch_cleanup.0.push(dir.clone());
            std::fs::create_dir_all(&dir).map_err(|e| format!("create native scratch dir: {e}"))?;
            spec.config = ConfigStrategy::Native { scratch: dir };
        } else {
            // A persistent per-session dir (never the real config home), kept
            // so `resume` finds the conversation the harness stored in it.
            // An isolated run gets it read-write like the ephemeral dir it
            // replaces (isol8 grants the provisioned dir); nothing else.
            let dir = history::session_config_dir(&self.data_root, &session_id)?;
            history::ensure_real_dir(&history::session_dir(&self.data_root, &session_id)?)
                .and_then(|_| history::ensure_real_dir(&dir))
                .map_err(|e| format!("session config dir: {e}"))?;
            std::fs::create_dir_all(&dir).map_err(|e| format!("create session config dir: {e}"))?;
            if resume.is_some() {
                // A previous run may have been confined with read-write access
                // to this dir, and provisioning below writes into it
                // unconfined with plain `fs::write`: drop every link it could
                // have planted (see `scrub_sandbox_dir`). No sandboxed process
                // can add one back meanwhile: this launch holds the id's pump
                // claim, so the previous run's process has ended and the new
                // one is spawned only after provisioning.
                for path in history::scrub_sandbox_dir(&dir)
                    .map_err(|e| format!("session config dir: {e}"))?
                {
                    let shown = path
                        .strip_prefix(&dir)
                        .unwrap_or(&path)
                        .display()
                        .to_string();
                    log::warn!(
                        "agent: session {session_id}: removed '{shown}' from its config dir \
                         (a link or special file a previous run left)"
                    );
                    scrubbed.push(shown);
                }
            }
            spec.config = ConfigStrategy::Fixed(dir);
        }
        if let Some(stored) = &resume {
            spec.resume = stored.harness_session_id.clone();
        }
        if let Some(mode) = &permission_mode {
            spec.policy = Some(Policy {
                permission_mode: Some(mode.clone()),
                ..Default::default()
            });
        }
        let isolate_info = match &spec.isolation {
            Isolation::None => Value::Bool(false),
            Isolation::Sandboxed(profile) if profile.is_empty() => Value::Bool(true),
            Isolation::Sandboxed(profile) => Value::String(profile.clone()),
        };
        if let Some(text) = instructions.clone() {
            spec.initial = Some(Instructions {
                instructions: Some(text),
                prompt: None,
            });
        }
        // The app's JS tool set plus the `[agent.security]` built-ins,
        // served in-process over MCP.
        spec.mcps.push(McpRef::InProcess(InProcessMcpHandle {
            name: "app-ly".to_string(),
            service: self.mcp.clone(),
        }));

        let templates = FsTemplateStore::new(self.data_root.join("agent").join("templates"));
        let mut provisioned = provision::provision(&*harness, &spec, &templates)
            .map_err(|e| format!("provision: {e}"))?;

        // The native scratch dir is this run's own throwaway: `provision`
        // marks only the `Ephemeral` strategy, so set the flag here (the
        // `Provisioned` doc's intended caller move) and the event pump's
        // cleanup removes it on stream end.
        if native {
            provisioned.ephemeral = true;
        }

        // Per-entry overrides: where the binary lives and what env it gets.
        if let Some(executable) = &entry.executable {
            provisioned.launch.program = executable.clone();
        }
        for (key, value) in &entry.env {
            provisioned
                .launch
                .env
                .retain(|(existing, _)| existing != key);
            provisioned.launch.env.push((key.clone(), value.clone()));
        }
        let program = provisioned.launch.program.clone();

        // Isolation is resolved after provisioning: the policy grants the
        // config dir the provisioner just populated.
        if matches!(spec.isolation, Isolation::Sandboxed(_)) {
            let mut options =
                isolate::IsolateOptions::new(self.data_root.join("agent").join("isol8"));
            // GUI apps inherit no login-shell environment, so this may
            // grant nothing here — a toolchain outside its default
            // location needs `[[agent.harnesses]] env` or an extra grant
            // in a later config revision.
            options.grant_toolchains_from_env();
            // Fixed: no real config home is granted (only `Native` grants
            // the harness's default homes); the per-session dir is the
            // provisioned dir, which `isolate::plan` grants by itself.
            options.grant_config_home(&*harness, &spec.config);
            let confined = isolate::plan(&provisioned.launch, &spec, &provisioned.dir, &options)
                .map_err(|e| format!("isolation: {e}"))?;
            if let Some(confined) = confined {
                provisioned.launch =
                    isolate::confined_launch(&confined).map_err(|e| format!("isolation: {e}"))?;
            }
        }

        let bridge = harness
            .structured_bridge(&provisioned, &spec.cwd)
            .map_err(|e| format!("structured bridge: {e}"))?;
        let input = bridge
            .input()
            .ok_or_else(|| "harness bridge takes no input".to_string())?;
        let killer = bridge.killer();
        let spawn_failure_killer = killer.clone();

        let started_at = chrono::Utc::now().to_rfc3339();
        let session_info = SessionInfo {
            id: session_id.clone(),
            harness: harness.id(),
            name: entry.name.clone(),
            model: spec.model.clone(),
            thinking: thinking.clone(),
            started_at: started_at.clone(),
            permission_mode: permission_mode.clone(),
            isolate: isolate_info.clone(),
            resumed: resume.is_some(),
        };

        // The stored record: a new one, or the resumed one with this run's
        // settings. Recording is best effort — a failure is logged and the
        // session runs unrecorded.
        let stored = {
            let mut stored = resume.clone().unwrap_or_default();
            stored.id = session_id.clone();
            stored.harness = harness.id();
            stored.name = entry.name.clone();
            stored.model = spec.model.clone();
            stored.thinking = thinking.clone();
            stored.isolate = isolate_info.clone();
            stored.permission_mode = permission_mode.clone();
            stored.instructions = instructions;
            stored.native_config = native;
            stored.work_dir = cwd_record;
            if resume.is_none() {
                stored.owner = owner.to_string();
            }
            stored
        };
        let config_dir = match &spec.config {
            ConfigStrategy::Fixed(dir) => dir.clone(),
            _ => provisioned.dir.clone(),
        };
        let recording =
            match Recording::open(&self.data_root, stored, &spec.cwd, &program, &config_dir) {
                Ok(recording) => Some(recording),
                Err(e) => {
                    log::warn!("agent: session {session_id} is not recorded: {e}");
                    None
                }
            };

        let handle = Arc::new(SessionHandle {
            id: session_id.clone(),
            harness_id: harness.id(),
            name: entry.name.clone(),
            model: Mutex::new(spec.model.clone()),
            thinking: Mutex::new(thinking),
            started_at,
            permission_mode: Mutex::new(permission_mode),
            isolate: isolate_info,
            owner: owner.to_string(),
            cwd: spec.cwd.clone(),
            config_options: Mutex::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            recording: Mutex::new(recording),
            inline_attachments: IoCapabilities::of(&*harness).inline_attachments,
            resumed: resume.is_some(),
            prompted: AtomicBool::new(false),
            input,
            killer,
        });
        {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions.contains_key(&session_id) {
                // A concurrent resume of the same id won the race.
                if let Some(killer) = spawn_failure_killer.as_ref() {
                    let _ = killer.kill();
                }
                return Err(format!("agent session '{session_id}' is already running"));
            }
            sessions.insert(session_id.clone(), handle.clone());
        }

        // `provisioned` must outlive the session: it owns the in-process
        // MCP server serving the JS tools (dropping it stops that server)
        // and, when ephemeral, the run dir the harness reads. It moves
        // into the pump thread, which owns the session's lifetime end to
        // end and cleans the dir up on stream end.
        let pump_app = app.clone();
        let pump_sessions = self.sessions.clone();
        let pump_handle = handle.clone();
        let pump_privileged = self.privileged.clone();
        let spawn_result = std::thread::Builder::new()
            .name(format!("agent-session-{session_id}"))
            .spawn(move || {
                pump_events(
                    pump_app,
                    pump_sessions,
                    pump_handle,
                    pump_privileged,
                    bridge,
                    provisioned,
                    claim,
                );
            });
        if let Err(e) = spawn_result {
            // The session has no pump: undo the registration and kill the
            // harness rather than leaving a live, unreachable session.
            if let Some(killer) = spawn_failure_killer.as_ref() {
                let _ = killer.kill();
            }
            self.sessions.lock().unwrap().remove(&session_id);
            return Err(format!("spawn event pump: {e}"));
        }

        if !scrubbed.is_empty() {
            let message = format!(
                "removed {} link(s) or special file(s) a previous run left in the session's \
                 config dir: {}",
                scrubbed.len(),
                scrubbed.join(", ")
            );
            if let Some(event) = log_event("warn", &message) {
                emit_session_event(
                    app,
                    &self.privileged,
                    owner,
                    json!({ "sessionId": session_id, "event": event }),
                );
            }
        }

        // The pump owns the run now: its recording, its scratch dir, its claim.
        cleanup.0.clear();
        scratch_cleanup.0.clear();
        Ok(session_info)
    }

    /// The permission mode a run gets for `mode` (`start({ permissionMode })`,
    /// a stored one, or a resume override): `None` when unset or unsupported
    /// by the harness (logged, see [`accepted_permission_mode`]); refused
    /// when [`permission_mode_allowed`] does not admit it.
    fn checked_permission_mode(
        &self,
        harness: &dyn Harness,
        name: &str,
        mode: Option<&str>,
    ) -> Result<Option<String>, String> {
        let mode = accepted_permission_mode(harness, mode);
        if let Some(mode) = &mode {
            if !permission_mode_allowed(
                harness,
                mode,
                self.config.allowed_permission_modes.as_deref(),
            ) {
                return Err(format!(
                    "permission mode '{mode}' is not allowed for harness '{name}'; \
                     list it in [agent] allowedPermissionModes to enable it"
                ));
            }
        }
        Ok(mode)
    }

    /// The session, when `caller` may drive it (see [`may_control_session`]).
    /// A foreign session answers like a missing one.
    fn session(&self, session_id: &str, caller: &str) -> Result<Arc<SessionHandle>, String> {
        self.sessions
            .lock()
            .unwrap()
            .get(session_id)
            .filter(|handle| self.may_control(&handle.owner, caller))
            .cloned()
            .ok_or_else(|| format!("no agent session '{session_id}'"))
    }

    /// Send one prompt turn to a session, with optional attachments (see
    /// [`history::prompt_content`]: capped at
    /// [`history::MAX_ATTACHMENT_FILES`] files /
    /// [`history::MAX_ATTACHMENT_BYTES`] bytes).
    pub fn send_prompt(
        &self,
        caller: &str,
        session_id: &str,
        text: &str,
        files: &[Attachment],
    ) -> Result<(), String> {
        let handle = self.session(session_id, caller)?;
        let content: Vec<Content> = history::prompt_content(
            text,
            files,
            &handle.cwd,
            &handle.id,
            handle.inline_attachments,
        )?;
        handle.prompted.store(true, Ordering::SeqCst);
        handle
            .input
            .send(AgentInput::Prompt { content })
            .map_err(|e| format!("send prompt: {e}"))
    }

    /// Change a harness-advertised config option (`config_option_update`
    /// ids: model, mode, thinking, ...). A bridge that cannot change it
    /// mid-session (Claude Code's stream-json) rejects with its reason.
    ///
    /// A permission mode change (`mode`, `permissionMode`, or an option the
    /// harness advertised with category `mode`) passes the same rules as
    /// `start({ permissionMode })` (see [`check_config_change`]) and is
    /// recorded in the sidecar, so a resume re-applies the mode the run
    /// ended on.
    pub fn set_config_option(
        &self,
        caller: &str,
        session_id: &str,
        config_id: &str,
        value: &Value,
    ) -> Result<(), String> {
        validate_config_token("config option id", config_id, 64)?;
        let value = match value {
            Value::String(text) => {
                validate_config_token("config option value", text, 256)?;
                agent_manager::io::ConfigSetting::Text(text.clone())
            }
            Value::Bool(flag) => agent_manager::io::ConfigSetting::Flag(*flag),
            _ => return Err("config option value must be a string or a boolean".to_string()),
        };
        let handle = self.session(session_id, caller)?;
        let harness = agent_manager::harness::resolve(&handle.harness_id)
            .ok_or_else(|| format!("unknown harness '{}'", handle.harness_id))?;
        let advertised = handle.config_options.lock().unwrap().clone();
        let change = check_config_change(
            &*harness,
            config_id,
            &value,
            &advertised,
            self.config.allowed_permission_modes.as_deref(),
        )?;
        let value = match &change.permission_mode {
            // The harness's own spelling of the mode that was checked.
            Some(mode) => agent_manager::io::ConfigSetting::Text(mode.clone()),
            None => value,
        };
        let text = match &value {
            agent_manager::io::ConfigSetting::Text(text) => Some(text.trim().to_string()),
            agent_manager::io::ConfigSetting::Flag(_) => None,
        };
        handle
            .input
            .send(AgentInput::SetConfigOption {
                config_id: change.config_id,
                value,
            })
            .map_err(|e| format!("set config option: {e}"))?;
        // Recorded in the sidecar (and listSessions), so a resume starts
        // from what the run ended on — re-checked like `start` then.
        let mut recording = handle.recording.lock().unwrap();
        match (change.kind, change.permission_mode, text) {
            (OptionKind::Mode, Some(mode), _) => {
                *handle.permission_mode.lock().unwrap() = Some(mode.clone());
                if let Some(recording) = recording.as_mut() {
                    recording.set_permission_mode(Some(mode));
                }
            }
            (OptionKind::Model, _, Some(model)) => {
                *handle.model.lock().unwrap() = Some(model.clone());
                if let Some(recording) = recording.as_mut() {
                    recording.set_model(Some(model));
                }
            }
            // Only a value `start({ thinking })` would accept is recorded.
            (OptionKind::Thinking, _, Some(level)) => {
                if let Ok(level) = validate_thinking(Some(&level)) {
                    *handle.thinking.lock().unwrap() = level.clone();
                    if let Some(recording) = recording.as_mut() {
                        recording.set_thinking(level);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Cancel the turn in flight; the session survives.
    pub fn cancel_turn(&self, caller: &str, session_id: &str) -> Result<(), String> {
        let handle = self.session(session_id, caller)?;
        handle
            .input
            .send(AgentInput::Cancel)
            .map_err(|e| format!("cancel: {e}"))
    }

    /// Answer one pending permission request.
    pub fn answer_permission(
        &self,
        caller: &str,
        session_id: &str,
        request_id: &str,
        option_id: Option<String>,
        updated_input: Option<Value>,
    ) -> Result<(), String> {
        let handle = self.session(session_id, caller)?;
        let outcome = match option_id {
            Some(option_id) => {
                // Only an option the harness offered for this very request,
                // and never one that switches to a permission mode page JS
                // may not pick (an ACP adapter's plan-exit "bypass
                // permissions" answer, say).
                let offered = handle
                    .pending_permissions
                    .lock()
                    .unwrap()
                    .get(request_id)
                    .cloned()
                    .ok_or_else(|| format!("no pending permission request '{request_id}'"))?;
                if !offered.contains(&option_id) {
                    return Err(format!(
                        "option '{option_id}' was not offered for permission request \
                         '{request_id}'"
                    ));
                }
                let harness = agent_manager::harness::resolve(&handle.harness_id)
                    .ok_or_else(|| format!("unknown harness '{}'", handle.harness_id))?;
                refuse_disallowed_mode_name(
                    &*harness,
                    &option_id,
                    self.config.allowed_permission_modes.as_deref(),
                )?;
                agent_manager::io::PermissionOutcome::Selected { option_id }
            }
            None => agent_manager::io::PermissionOutcome::Cancelled,
        };
        handle
            .input
            .send(AgentInput::AnswerPermission {
                request_id: request_id.to_string(),
                outcome,
                updated_input,
            })
            .map_err(|e| format!("answer permission: {e}"))?;
        handle
            .pending_permissions
            .lock()
            .unwrap()
            .remove(request_id);
        Ok(())
    }

    /// End a session: graceful shutdown first, kill as the backstop.
    ///
    /// The session is dropped from the map immediately and `session_ended`
    /// is emitted here, so the pump's own end-of-stream notice stays silent
    /// for an explicitly stopped session. A harness that ignores `Shutdown`
    /// cannot be reached through the API again; the kill asks the process
    /// to die when the bridge owns one to kill.
    pub fn stop_session(
        &self,
        app: &AppHandle,
        caller: &str,
        session_id: &str,
    ) -> Result<(), String> {
        let handle = self.session(session_id, caller)?;
        let _ = handle.input.send(AgentInput::Shutdown);
        if let Some(killer) = handle.killer.as_ref() {
            let _ = killer.kill();
        }
        self.sessions.lock().unwrap().remove(session_id);
        emit_session_event(
            app,
            &self.privileged,
            &handle.owner,
            json!({
                "sessionId": session_id,
                "event": { "type": "session_ended", "reason": "stopped" },
            }),
        );
        Ok(())
    }

    /// The live sessions `caller` may drive.
    pub fn list_sessions(&self, caller: &str) -> Vec<SessionInfo> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|handle| self.may_control(&handle.owner, caller))
            .map(|handle| SessionInfo {
                id: handle.id.clone(),
                harness: handle.harness_id.clone(),
                name: handle.name.clone(),
                model: handle.model.lock().unwrap().clone(),
                thinking: handle.thinking.lock().unwrap().clone(),
                started_at: handle.started_at.clone(),
                permission_mode: handle.permission_mode.lock().unwrap().clone(),
                isolate: handle.isolate.clone(),
                resumed: handle.resumed,
            })
            .collect()
    }

    // ── Stored sessions ─────────────────────────────────────────────────
    //
    // Same rule as live sessions: a built-in chat window sees every stored
    // session, any other window only those whose recorded owner is its own
    // label (stable for `main`; a custom `openWindow` window gets a fresh
    // `agent-<uuid>` label each time, so after it closes only the built-in
    // chat reaches its history). A foreign session answers like a missing one.

    /// The stored session `id`, when `caller` may see it.
    fn stored(&self, caller: &str, id: &str) -> Result<StoredSession, String> {
        history::validate_session_id(id)?;
        history::read_sidecar(&self.data_root, id)
            .ok()
            .filter(|stored| self.may_control(&stored.owner, caller))
            .ok_or_else(|| format!("no stored agent session '{id}'"))
    }

    /// Stored sessions `caller` may see, most recent first, each with
    /// `live` (a run is going now).
    pub fn list_history(&self, caller: &str) -> Vec<Value> {
        let live: HashSet<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        history::list_stored(&self.data_root)
            .into_iter()
            .filter(|stored| self.may_control(&stored.owner, caller))
            .map(|stored| {
                let is_live = live.contains(&stored.id);
                stored.public_value(is_live)
            })
            .collect()
    }

    /// A stored transcript as the envelopes `onUpdate` delivers
    /// (`{ sessionId, event }`), in order.
    pub fn read_transcript(&self, caller: &str, id: &str) -> Result<Vec<Value>, String> {
        self.stored(caller, id)?;
        Ok(history::read_transcript(&self.data_root, id)?
            .iter()
            .flat_map(event_payloads)
            .map(|event| json!({ "sessionId": id, "event": event }))
            .collect())
    }

    /// Continue a stored session under its own id: a new run of the same
    /// harness with `spec.resume` = the harness session id, the stored
    /// model, thinking, instructions, isolation and permission mode (all
    /// re-checked against the current `[agent]` rules).
    ///
    /// `overrides` replace the stored model / thinking / permission mode for
    /// this run (and, once it starts, in the sidecar): the same checks as
    /// `start` apply, and isolation is never among them.
    pub fn resume_session(
        &self,
        app: &AppHandle,
        caller: &str,
        id: &str,
        overrides: ResumeOverrides,
    ) -> Result<SessionInfo, String> {
        let stored = self.stored(caller, id)?;
        if self.sessions.lock().unwrap().contains_key(id) {
            return Err(format!("agent session '{id}' is already running"));
        }
        if stored.harness_session_id.is_none() {
            return Err(format!(
                "cannot resume '{id}': the harness never reported a session id"
            ));
        }
        let options = self.resume_options(&stored, overrides)?;
        let owner = stored.owner.clone();
        let name = stored.name.clone();
        self.launch(app, &owner, &name, options, Some(stored))
    }

    /// The start options a resume of `stored` runs with: the stored ones,
    /// with `overrides` applied and checked up front (before the caller's
    /// run starts) by the functions `start` / [`Self::launch`] use —
    /// [`validate_thinking`] and [`Self::checked_permission_mode`].
    /// Isolation always comes from the stored record.
    pub fn resume_options(
        &self,
        stored: &StoredSession,
        overrides: ResumeOverrides,
    ) -> Result<StartOptions, String> {
        let ResumeOverrides {
            model,
            thinking,
            permission_mode,
        } = overrides;
        let pick = |over: Option<String>, stored: &Option<String>| match over {
            // Blank: back to the harness default.
            Some(value) => Some(value.trim().to_string()).filter(|v| !v.is_empty()),
            None => stored.clone(),
        };
        let model = pick(model, &stored.model);
        let thinking = validate_thinking(pick(thinking, &stored.thinking).as_deref())?;
        let permission_mode = pick(permission_mode, &stored.permission_mode);
        if let Some(harness) = agent_manager::harness::resolve(&stored.name) {
            self.checked_permission_mode(&*harness, &stored.name, permission_mode.as_deref())?;
        }
        Ok(StartOptions {
            model,
            instructions: stored.instructions.clone(),
            isolate: IsolateRequest::from_value(Some(&stored.isolate))?,
            permission_mode,
            thinking,
        })
    }

    /// Delete a stored session: stop it when live, wait for its event pump
    /// to finish (bounded, [`PUMP_WAIT`]), then remove its directory
    /// (transcript, sidecar, per-session config dir), its attachments and,
    /// for an isolated run, its per-session work dir. For a native-config
    /// Claude Code run, the harness's own transcript for that conversation
    /// under the real config home is removed too (only paths below
    /// `<home>/projects/` named after the harness session id). Other native
    /// homes (Codex `sessions/`) are left.
    pub fn delete_session(&self, app: &AppHandle, caller: &str, id: &str) -> Result<bool, String> {
        let stored = self.stored(caller, id);
        let live = self.sessions.lock().unwrap().contains_key(id);
        if live {
            self.stop_session(app, caller, id)?;
        }
        let stored = match stored {
            Ok(stored) => stored,
            Err(_) if live => return Ok(true),
            Err(e) => return Err(e),
        };
        // Held while deleting: no pump still writing, no resume starting.
        let _claim = self.pumps.claim(id, PUMP_WAIT)?;
        self.delete_stored_files(&stored)
    }

    /// The file side of [`Self::delete_session`], for a session with no run
    /// in progress.
    fn delete_stored_files(&self, stored: &StoredSession) -> Result<bool, String> {
        let id = stored.id.as_str();
        let shared = work_dir(&self.data_root, &stored.harness);
        let run_cwd = if stored.isolated() {
            let own = run_work_dir(&self.data_root, &stored.harness, id, true)?;
            if let Err(e) = history::remove_real_dir(&own) {
                log::warn!("agent: delete work dir of {id}: {e}");
            }
            // Recorded before isolated runs had their own dir: it ran (and
            // kept its attachments) in the shared one.
            if stored.work_dir.is_none() {
                shared.clone()
            } else {
                own
            }
        } else {
            shared.clone()
        };
        if let Err(e) = history::delete_attachments(&shared, id) {
            log::warn!("agent: delete attachments of {id}: {e}");
        }
        if stored.native_config {
            if let Some(harness_session) = stored.harness_session_id.as_deref() {
                delete_native_transcripts(&stored.harness, &run_cwd, harness_session);
            }
        }
        history::delete_stored(&self.data_root, id)
    }
}

/// Remove a native-config run's own transcript files, where agent-manager
/// can name them for one session (`Harness::session_transcripts`: Claude
/// Code only). Each path must sit below `<default home>/projects/` and be
/// named after the session id, so nothing else in the real home is touched.
fn delete_native_transcripts(harness_id: &str, cwd: &std::path::Path, session: &str) {
    let Some(harness) = agent_manager::harness::resolve(harness_id) else {
        return;
    };
    let Some(paths) = harness.session_transcripts(None, cwd, session) else {
        return;
    };
    let roots: Vec<PathBuf> = harness
        .default_homes()
        .into_iter()
        .map(|home| home.join("projects"))
        .collect();
    for path in paths {
        let named = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem == session);
        let inside = roots.iter().any(|root| path.starts_with(root))
            && !path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir));
        if !named || !inside {
            log::warn!(
                "agent: not deleting {} (outside the harness's projects dir)",
                path.display()
            );
            continue;
        }
        let result = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(&path),
            Ok(meta) if meta.file_type().is_file() => std::fs::remove_file(&path),
            _ => continue,
        };
        if let Err(e) = result {
            log::warn!("agent: delete {}: {e}", path.display());
        }
    }
}

/// Read events off one bridge until it ends: record each (when the session
/// is recorded) and emit it to the webview.
/// Owns the `Provisioned` for the session's lifetime — dropping it when the
/// stream ends stops the in-process MCP server and (when ephemeral) removes
/// the harness's run dir — and the session id's [`PumpClaim`], released
/// only once the recording is finished.
fn pump_events(
    app: AppHandle,
    sessions: Arc<Mutex<HashMap<String, Arc<SessionHandle>>>>,
    handle: Arc<SessionHandle>,
    privileged: PrivilegedWindows,
    mut bridge: Box<dyn IoBridge>,
    provisioned: provision::Provisioned,
    claim: PumpClaim,
) {
    let session_id = handle.id.clone();
    let owner = handle.owner.clone();
    loop {
        match bridge.next_event() {
            Ok(Some(event)) => {
                note_config_options(&handle, &event);
                note_permission_requests(&handle, &event);
                if handle.resumed
                    && !handle.prompted.load(Ordering::SeqCst)
                    && is_history_replay(&event)
                {
                    continue;
                }
                if let Some(recording) = handle.recording.lock().unwrap().as_mut() {
                    recording.record(&event);
                }
                emit_event(&app, &privileged, &owner, &session_id, &event)
            }
            Ok(None) => {
                end_session(
                    &app,
                    &privileged,
                    &sessions,
                    &session_id,
                    &owner,
                    "stream ended",
                );
                break;
            }
            Err(e) => {
                end_session(
                    &app,
                    &privileged,
                    &sessions,
                    &session_id,
                    &owner,
                    &format!("bridge error: {e}"),
                );
                break;
            }
        }
    }
    let recording = handle.recording.lock().unwrap().take();
    if let Some(recording) = recording {
        recording.finish();
    }
    if provisioned.ephemeral {
        let _ = std::fs::remove_dir_all(&provisioned.dir);
    }
    drop(provisioned);
    drop(claim);
}

/// Most permission requests tracked per session; beyond it the oldest
/// half is dropped (an unanswered request then answers "no pending").
const MAX_PENDING_PERMISSIONS: usize = 256;

/// Track the permission requests awaiting an answer (see
/// [`AgentSessionManager::answer_permission`]). A turn's end settles them.
fn note_permission_requests(handle: &SessionHandle, event: &AgentEvent) {
    match event {
        AgentEvent::PermissionRequest {
            request_id,
            options,
            ..
        } => {
            let mut pending = handle.pending_permissions.lock().unwrap();
            if pending.len() >= MAX_PENDING_PERMISSIONS {
                pending.clear();
            }
            pending.insert(
                request_id.clone(),
                options.iter().map(|o| o.option_id.clone()).collect(),
            );
        }
        AgentEvent::TurnEnded { .. } => handle.pending_permissions.lock().unwrap().clear(),
        _ => {}
    }
}

/// Remember the config options a harness advertises that page JS may set
/// (category model, thought level or mode). Ids are only added, never
/// forgotten, so a later partial set cannot unmark a mode option.
fn note_config_options(handle: &SessionHandle, event: &AgentEvent) {
    use agent_manager::io::ConfigCategory;
    if let AgentEvent::ConfigOptionUpdate { options } = event {
        let mut known = handle.config_options.lock().unwrap();
        for option in options {
            let kind = match option.category {
                Some(ConfigCategory::Model) => OptionKind::Model,
                Some(ConfigCategory::ThoughtLevel) => OptionKind::Thinking,
                Some(ConfigCategory::Mode) => OptionKind::Mode,
                _ => continue,
            };
            let key = option.id.to_ascii_lowercase();
            // Once a mode, always a mode.
            if known.get(&key).is_some_and(|(_, k)| *k == OptionKind::Mode) {
                continue;
            }
            known.insert(key, (option.id.clone(), kind));
        }
    }
}

/// Events a resumed harness sends before the first new prompt that only
/// replay the stored conversation (opencode's ACP `session/load` does):
/// already in the transcript, so neither re-recorded nor re-emitted.
fn is_history_replay(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::UserMessageChunk { .. }
            | AgentEvent::AgentMessageChunk { .. }
            | AgentEvent::AgentThoughtChunk { .. }
            | AgentEvent::ToolCall { .. }
            | AgentEvent::ToolCallUpdate { .. }
            | AgentEvent::Plan { .. }
    )
}

/// Emit the session-ended event and drop the session from the map.
fn end_session(
    app: &AppHandle,
    privileged: &PrivilegedWindows,
    sessions: &Arc<Mutex<HashMap<String, Arc<SessionHandle>>>>,
    session_id: &str,
    owner: &str,
    reason: &str,
) {
    // Only the session's owner emits `session_ended`: an explicit stop has
    // already removed it and said its piece, so this end-of-stream notice
    // stays silent for it.
    if sessions.lock().unwrap().remove(session_id).is_none() {
        return;
    }
    emit_session_event(
        app,
        privileged,
        owner,
        json!({
            "sessionId": session_id,
            "event": {
                "type": "session_ended",
                "reason": reason,
            },
        }),
    );
}

/// The page-facing payload for a harness diagnostic, or `None` for the
/// chatty levels. Only warnings and errors reach the page — retrying 401s,
/// fatal errors, requests the bridge cannot answer; `info`/`debug`/`trace`
/// stay in the process log. Levels are harness-defined strings, so the
/// common spellings are normalised to `warn` / `error`.
pub fn log_event(level: &str, message: &str) -> Option<Value> {
    let level = match level.trim().to_ascii_lowercase().as_str() {
        "warn" | "warning" => "warn",
        "error" | "err" | "fatal" | "critical" => "error",
        _ => {
            log::debug!("agent: harness {level}: {message}");
            return None;
        }
    };
    Some(json!({
        "type": "log",
        "level": level,
        "message": truncate_message(message, MAX_LOG_MESSAGE_BYTES),
    }))
}

/// Cap on a forwarded log message, in bytes (before the ellipsis).
const MAX_LOG_MESSAGE_BYTES: usize = 2048;

/// `message` cut to at most `max` bytes on a char boundary, with `…`
/// appended when anything was cut.
fn truncate_message(message: &str, max: usize) -> String {
    if message.len() <= max {
        return message.to_string();
    }
    let mut end = max;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &message[..end])
}

/// Emit one event: the ACP-shaped session updates, plus the three
/// protocol-level events ACP leaves to the endpoint and the harness's
/// warn/error diagnostics (`log`). Every payload shares
/// one envelope: `{ sessionId, event: { type, ... } }`.
fn emit_event(
    app: &AppHandle,
    privileged: &PrivilegedWindows,
    owner: &str,
    session_id: &str,
    event: &AgentEvent,
) {
    for payload in event_payloads(event) {
        emit_session_event(
            app,
            privileged,
            owner,
            json!({
                "sessionId": session_id,
                "event": payload,
            }),
        );
    }
}

/// Every `event` part the page gets for one agent event, in order: what
/// [`event_payload`] answers, plus — for a usage report — the legacy ACP
/// `session_update` / `usage_update` (`used`, `size`, `cost`) the current
/// built-in chat still reads.
pub fn event_payloads(event: &AgentEvent) -> Vec<Value> {
    let mut payloads: Vec<Value> = event_payload(event).into_iter().collect();
    if matches!(event, AgentEvent::UsageUpdate { .. }) {
        if let Some(update) = to_acp(event) {
            payloads.push(json!({ "type": "session_update", "update": update }));
        }
    }
    payloads
}

/// The page shape of a usage report: occupancy (`used`/`size`, a level),
/// this report's `spend` (a flow; `null` when the harness reported none)
/// and `cost` delta, and whether a subagent spent it.
pub fn usage_payload(event: &AgentEvent) -> Option<Value> {
    let AgentEvent::UsageUpdate {
        used,
        size,
        cost,
        model,
        spend,
        origin,
    } = event
    else {
        return None;
    };
    Some(json!({
        "type": "usage",
        "used": used,
        "size": size,
        "cost": cost.as_ref().map(|c| json!({ "amount": c.amount, "currency": c.currency })),
        "model": model,
        "spend": spend.as_ref().map(|s| json!({
            "input": s.input,
            "output": s.output,
            "thinking": s.thinking,
            "cacheRead": s.cache_read,
            "cacheWrite": s.cache_creation,
        })),
        "subagent": origin.is_subagent(),
    }))
}

/// The `event` part of the envelope for one agent event, or `None` when
/// the page gets nothing for it.
pub fn event_payload(event: &AgentEvent) -> Option<Value> {
    let payload = match event {
        AgentEvent::SessionStarted {
            session_id: harness_session_id,
            model,
            mode,
            tools,
            agents,
        } => json!({
            "type": "session_started",
            "harnessSessionId": harness_session_id,
            "model": model,
            "mode": mode,
            "tools": tools,
            "agents": agents,
        }),
        AgentEvent::PermissionRequest {
            request_id,
            tool_call,
            options,
        } => json!({
            "type": "permission_request",
            "requestId": request_id,
            // camelCase like every other event: the neutral model's own
            // ACP projection for the call, hand-mapped options.
            "toolCall": agent_manager::io::acp::tool_call_update_value(tool_call),
            "options": options.iter().map(|option| json!({
                "optionId": option.option_id,
                "name": option.name,
                "kind": option.kind,
            })).collect::<Vec<_>>(),
        }),
        AgentEvent::TurnEnded { stop_reason, error } => json!({
            "type": "turn_ended",
            "stopReason": agent_manager::io::acp::stop_reason(stop_reason),
            "error": error,
        }),
        AgentEvent::Log { level, message } => return log_event(level, message),
        AgentEvent::UsageUpdate { .. } => return usage_payload(event),
        AgentEvent::RateLimitUpdate {
            five_hour,
            seven_day,
            status,
            overage_status,
            overage_reason,
        } => {
            let window = |w: &Option<agent_manager::io::RateLimitWindow>| {
                w.as_ref().map(
                    |w| json!({ "utilizationPct": w.utilization_pct, "resetsAt": w.resets_at }),
                )
            };
            json!({
                "type": "rate_limit",
                "status": status,
                "fiveHour": window(five_hour),
                "sevenDay": window(seven_day),
                "overageStatus": overage_status,
                "overageReason": overage_reason,
            })
        }
        AgentEvent::Compacted => json!({ "type": "compacted" }),
        _ => json!({
            "type": "session_update",
            "update": to_acp(event)?,
        }),
    };
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn isolate_requests_parse_from_js_values() {
        assert_eq!(IsolateRequest::from_value(None).unwrap(), None);
        assert_eq!(
            IsolateRequest::from_value(Some(&Value::Null)).unwrap(),
            None
        );
        assert_eq!(
            IsolateRequest::from_value(Some(&json!(false))).unwrap(),
            Some(IsolateRequest::Off)
        );
        assert_eq!(
            IsolateRequest::from_value(Some(&json!(true))).unwrap(),
            Some(IsolateRequest::Default)
        );
        assert_eq!(
            IsolateRequest::from_value(Some(&json!("dev"))).unwrap(),
            Some(IsolateRequest::Profile("dev".into()))
        );
        assert!(IsolateRequest::from_value(Some(&json!(3))).is_err());
    }

    fn sandboxed(isolation: Isolation) -> Option<String> {
        match isolation {
            Isolation::None => None,
            Isolation::Sandboxed(profile) => Some(profile),
        }
    }

    /// With `allowJsIsolationOverride`, the request wins over the config.
    #[test]
    fn isolation_requests_override_the_config_when_allowed() {
        let resolve = |config, request| sandboxed(resolve_isolation(config, request, true).0);
        // Absent: config behaviour.
        assert_eq!(resolve(None, None), None);
        assert_eq!(resolve(Some("cfg"), None), Some("cfg".into()));
        // false: off even when configured.
        assert_eq!(resolve(Some("cfg"), Some(&IsolateRequest::Off)), None);
        // true: the configured profile, else the base set.
        assert_eq!(
            resolve(Some("cfg"), Some(&IsolateRequest::Default)),
            Some("cfg".into())
        );
        assert_eq!(
            resolve(None, Some(&IsolateRequest::Default)),
            Some(String::new())
        );
        // A name wins over the config.
        assert_eq!(
            resolve(Some("cfg"), Some(&IsolateRequest::Profile("other".into()))),
            Some("other".into())
        );
    }

    /// By default a configured `isolate` is a floor JS cannot lower.
    #[test]
    fn configured_isolation_is_a_floor() {
        let off = IsolateRequest::Off;
        let other = IsolateRequest::Profile("other".into());
        let same = IsolateRequest::Profile("cfg".into());
        for (request, ignored) in [
            (None, false),
            (Some(&IsolateRequest::Default), false),
            (Some(&same), false),
            (Some(&off), true),
            (Some(&other), true),
        ] {
            let (isolation, was_ignored) = resolve_isolation(Some("cfg"), request, false);
            assert_eq!(sandboxed(isolation), Some("cfg".into()), "{request:?}");
            assert_eq!(was_ignored, ignored, "{request:?}");
        }
        // Without a configured profile JS may still opt in (or stay out).
        assert_eq!(
            sandboxed(resolve_isolation(None, Some(&other), false).0),
            Some("other".into())
        );
        assert_eq!(
            sandboxed(resolve_isolation(None, Some(&off), false).0),
            None
        );
        assert_eq!(sandboxed(resolve_isolation(None, None, false).0), None);
    }

    #[test]
    fn permission_modes_come_from_the_harness() {
        let claude = agent_manager::harness::resolve("claude").unwrap();
        let ids: Vec<String> = permission_modes(&*claude)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(ids.contains(&"plan".to_string()));
        assert!(ids.contains(&"bypassPermissions".to_string()));

        let opencode = agent_manager::harness::resolve("opencode").unwrap();
        assert!(permission_modes(&*opencode).is_empty());
    }

    #[test]
    fn unsupported_permission_modes_are_dropped() {
        let claude = agent_manager::harness::resolve("claude").unwrap();
        assert_eq!(
            accepted_permission_mode(&*claude, Some("plan")).as_deref(),
            Some("plan")
        );
        // Case is normalised to the harness's own spelling.
        assert_eq!(
            accepted_permission_mode(&*claude, Some("PLAN")).as_deref(),
            Some("plan")
        );
        assert_eq!(
            accepted_permission_mode(&*claude, Some("no-such-mode")),
            None
        );
        assert_eq!(accepted_permission_mode(&*claude, None), None);
        assert_eq!(accepted_permission_mode(&*claude, Some("")), None);

        // A harness without modes takes none.
        let opencode = agent_manager::harness::resolve("opencode").unwrap();
        assert_eq!(accepted_permission_mode(&*opencode, Some("plan")), None);

        let codex = agent_manager::harness::resolve("codex").unwrap();
        assert_eq!(
            accepted_permission_mode(&*codex, Some("read-only")).as_deref(),
            Some("read-only")
        );
    }

    /// The harness names the example `app.toml` enables must resolve
    /// through agent-manager's id/alias/command lookup.
    #[test]
    fn example_harness_names_resolve() {
        for name in ["claude", "codex", "opencode"] {
            assert!(
                agent_manager::harness::resolve(name).is_some(),
                "harness '{name}' should resolve"
            );
        }
    }

    #[test]
    fn unknown_harness_names_do_not_resolve() {
        assert!(agent_manager::harness::resolve("no-such-harness").is_none());
    }

    fn manager(config: AgentConfig) -> AgentSessionManager {
        AgentSessionManager::new(
            config,
            PathBuf::from("/tmp"),
            Arc::new(JsToolRegistry::new_without_app(
                std::time::Duration::from_millis(50),
            )),
            PrivilegedWindows::default(),
        )
    }

    #[test]
    fn builtin_harnesses_start_without_a_registry_entry() {
        let manager = manager(AgentConfig::default());
        // A built-in id or alias the picker offers resolves ad hoc, with
        // default settings...
        for name in ["claude-code", "codex", "opencode", "claude"] {
            let entry = manager.entry_for(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(entry.name, name);
            assert!(entry.executable.is_none());
            assert!(entry.env.is_empty());
        }
        // ...an unknown name does not.
        assert!(manager.entry_for("no-such-harness").is_none());

        // A registry entry wins over the ad-hoc default.
        manager
            .setup_harness(&HarnessConfig {
                name: "codex".into(),
                executable: None,
                env: None,
                native_config: Some(false),
            })
            .unwrap();
        let entry = manager.entry_for("codex").unwrap();
        assert_eq!(entry.source, HarnessSource::Js);
        assert!(!entry.native_config);

        // allowedHarnesses still applies to ad-hoc entries.
        let manager = self::manager(AgentConfig {
            allowed_harnesses: Some(vec!["claude".into()]),
            ..Default::default()
        });
        assert!(manager.entry_for("opencode").is_some());
        assert!(!manager.harness_allowed("opencode"));
        assert!(manager.harness_allowed("claude"));
    }

    #[test]
    fn native_config_defaults_on_for_account_bound_harnesses() {
        // Unset: on for the claude and codex families, by any alias.
        for name in [
            "codex",
            "codex-acp",
            "claude",
            "claude-code",
            "claude-code-acp",
            "claude-acp",
        ] {
            assert!(
                resolve_native_config(name, None),
                "{name} should default on"
            );
        }
        // Unset: off for harnesses without an account login, and unknown names.
        for name in ["opencode", "copilot", "grok", "no-such-harness"] {
            assert!(
                !resolve_native_config(name, None),
                "{name} should default off"
            );
        }
        // An explicit value wins either way.
        assert!(!resolve_native_config("codex", Some(false)));
        assert!(!resolve_native_config("claude", Some(false)));
        assert!(resolve_native_config("opencode", Some(true)));
    }

    #[test]
    fn registry_entries_follow_the_native_config_default() {
        let manager = manager(AgentConfig {
            harnesses: Some(vec![
                HarnessConfig {
                    name: "codex".into(),
                    executable: None,
                    env: None,
                    native_config: None,
                },
                HarnessConfig {
                    name: "claude".into(),
                    executable: None,
                    env: None,
                    native_config: Some(false),
                },
                HarnessConfig {
                    name: "opencode".into(),
                    executable: None,
                    env: None,
                    native_config: None,
                },
            ]),
            ..Default::default()
        });
        // Config entries.
        assert!(manager.entry_for("codex").unwrap().native_config);
        assert!(!manager.entry_for("claude").unwrap().native_config);
        assert!(!manager.entry_for("opencode").unwrap().native_config);

        // Ad-hoc picker entries. `claude-code` is the configured `claude`'s
        // harness, so it starts that entry (explicit false).
        for (name, native) in [
            ("codex-acp", true),
            ("claude-code", false),
            ("claude-code-acp", true),
            ("copilot", false),
        ] {
            assert_eq!(
                manager.entry_for(name).unwrap().native_config,
                native,
                "{name}"
            );
        }

        // JS setupHarness entries (`nativeConfig: null` arrives as None),
        // under a name no config entry has.
        let manager = self::manager(AgentConfig::default());
        let entry = manager
            .setup_harness(&HarnessConfig {
                name: "codex".into(),
                executable: None,
                env: None,
                native_config: None,
            })
            .unwrap();
        assert!(entry.native_config);
        let entry = manager
            .setup_harness(&HarnessConfig {
                name: "codex".into(),
                executable: None,
                env: None,
                native_config: Some(false),
            })
            .unwrap();
        assert!(!entry.native_config);
        assert!(!manager.entry_for("codex").unwrap().native_config);
    }

    #[test]
    fn codex_permission_modes_are_listed() {
        let codex = agent_manager::harness::resolve("codex").unwrap();
        let ids: Vec<String> = permission_modes(&*codex)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(ids.contains(&"read-only".to_string()), "{ids:?}");
        assert_eq!(
            accepted_permission_mode(&*codex, Some("no-such-mode")),
            None
        );
    }

    #[test]
    fn isolated_runs_keep_native_config_only_when_explicit() {
        // Isolated + unset: ephemeral, even for account-bound harnesses.
        for name in ["codex", "claude", "claude-acp", "codex-acp"] {
            assert!(!native_config_for_run(name, None, true), "{name}");
        }
        // Isolated + explicit true: native (the user opted in).
        assert!(native_config_for_run("codex", Some(true), true));
        assert!(native_config_for_run("opencode", Some(true), true));
        // Unisolated + unset: the per-harness default.
        assert!(native_config_for_run("codex", None, false));
        assert!(native_config_for_run("claude", None, false));
        assert!(!native_config_for_run("opencode", None, false));
        // Explicit false wins everywhere.
        assert!(!native_config_for_run("codex", Some(false), false));

        // The registry keeps the explicit setting next to the resolved flag.
        let manager = manager(AgentConfig::default());
        let adhoc = manager.entry_for("codex").unwrap();
        assert!(adhoc.native_config);
        assert_eq!(adhoc.native_config_setting, None);
        assert!(!native_config_for_run(
            &adhoc.name,
            adhoc.native_config_setting,
            true
        ));
        let explicit = manager
            .setup_harness(&HarnessConfig {
                name: "codex".into(),
                executable: None,
                env: None,
                native_config: Some(true),
            })
            .unwrap();
        assert_eq!(explicit.native_config_setting, Some(true));
        // A JS entry's explicit true is not honoured on an isolated run...
        let setting =
            native_setting_for_run(explicit.native_config_setting, &explicit.source, true);
        assert!(!native_config_for_run(&explicit.name, setting, true));
        // ...but still is unisolated.
        let setting =
            native_setting_for_run(explicit.native_config_setting, &explicit.source, false);
        assert!(native_config_for_run(&explicit.name, setting, false));
        // A config entry's explicit true is honoured isolated.
        let setting = native_setting_for_run(Some(true), &HarnessSource::Config, true);
        assert!(native_config_for_run("codex", setting, true));
        // An explicit false always holds.
        assert_eq!(
            native_setting_for_run(Some(false), &HarnessSource::Js, true),
            Some(false)
        );
    }

    fn js_harness(name: &str, executable: Option<&str>, env: &[(&str, &str)]) -> HarnessConfig {
        HarnessConfig {
            name: name.into(),
            executable: executable.map(String::from),
            env: (!env.is_empty()).then(|| {
                env.iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            }),
            native_config: None,
        }
    }

    #[test]
    fn js_cannot_set_executable_or_env_without_opt_in() {
        let manager = manager(AgentConfig::default());
        let err = manager
            .setup_harness(&js_harness("codex", Some("/any/binary"), &[]))
            .unwrap_err();
        assert!(err.contains("allowJsHarnessConfig"), "{err}");
        assert!(manager
            .setup_harness(&js_harness("codex", None, &[("CODEX_HOME", "/tmp/x")]))
            .is_err());
        // Blank values count as absent (shell-agent.js sends nulls).
        assert!(manager
            .setup_harness(&js_harness("codex", Some("  "), &[]))
            .is_ok());
        assert!(manager.entry_for("codex").unwrap().executable.is_none());

        let manager = self::manager(AgentConfig {
            allow_js_harness_config: Some(true),
            ..Default::default()
        });
        let entry = manager
            .setup_harness(&js_harness("codex", Some("/opt/codex"), &[("K", "v")]))
            .unwrap();
        assert_eq!(entry.executable.as_deref(), Some("/opt/codex"));
        assert_eq!(entry.env["K"], "v");
    }

    #[test]
    fn js_cannot_replace_or_shadow_config_entries() {
        let manager = manager(AgentConfig {
            allow_js_harness_config: Some(true),
            harnesses: Some(vec![HarnessConfig {
                name: "claude".into(),
                executable: Some("/usr/local/bin/claude".into()),
                env: None,
                native_config: None,
            }]),
            ..Default::default()
        });
        // Same name.
        let err = manager
            .setup_harness(&js_harness("claude", Some("/any/binary"), &[]))
            .unwrap_err();
        assert!(err.contains("configured in app.toml"), "{err}");
        // Another alias of the same harness.
        assert!(manager
            .setup_harness(&js_harness("claude-code", None, &[]))
            .is_err());
        // The config entry is untouched, and an alias starts it.
        let entry = manager.entry_for("claude-code").unwrap();
        assert_eq!(entry.name, "claude");
        assert_eq!(entry.source, HarnessSource::Config);
        assert_eq!(entry.executable.as_deref(), Some("/usr/local/bin/claude"));
        // A different harness is fine.
        assert!(manager
            .setup_harness(&js_harness("codex", None, &[]))
            .is_ok());
        // Config entries cannot be removed from JS either.
        assert!(!manager.remove_harness("claude"));
    }

    #[test]
    fn js_entries_are_bounded_by_the_allowlist_and_known_harnesses() {
        let manager = manager(AgentConfig {
            allowed_harnesses: Some(vec!["claude".into()]),
            ..Default::default()
        });
        assert!(manager
            .setup_harness(&js_harness("codex", None, &[]))
            .is_err());
        assert!(manager
            .setup_harness(&js_harness("claude", None, &[]))
            .is_ok());
        let err = manager
            .setup_harness(&js_harness("no-such-harness", None, &[]))
            .unwrap_err();
        assert!(err.contains("unknown harness"), "{err}");
        assert!(manager.setup_harness(&js_harness(" ", None, &[])).is_err());
    }

    #[test]
    fn listed_harness_env_is_redacted() {
        let manager = manager(AgentConfig {
            harnesses: Some(vec![HarnessConfig {
                name: "claude".into(),
                executable: None,
                env: Some(HashMap::from([(
                    "ANTHROPIC_API_KEY".to_string(),
                    "sk-secret".to_string(),
                )])),
                native_config: None,
            }]),
            ..Default::default()
        });
        let listed = serde_json::to_value(manager.list_harnesses()).unwrap();
        assert_eq!(listed[0]["env"]["ANTHROPIC_API_KEY"], "***");
        assert!(!listed.to_string().contains("sk-secret"));
        // The launcher still has the real value.
        assert_eq!(
            manager.entry_for("claude").unwrap().env["ANTHROPIC_API_KEY"],
            "sk-secret"
        );
    }

    #[test]
    fn only_attended_permission_modes_are_allowed_by_default() {
        let claude = agent_manager::harness::resolve("claude").unwrap();
        let codex = agent_manager::harness::resolve("codex").unwrap();
        for mode in ["bypassPermissions", "dontAsk", "auto", "BYPASSPERMISSIONS"] {
            assert!(!permission_mode_allowed(&*claude, mode, None), "{mode}");
        }
        assert!(!permission_mode_allowed(
            &*codex,
            "danger-full-access",
            None
        ));
        for mode in ["plan", "acceptEdits", "manual", "PLAN"] {
            assert!(permission_mode_allowed(&*claude, mode, None), "{mode}");
        }
        for mode in ["read-only", "workspace-write", "restricted"] {
            assert!(permission_mode_allowed(&*codex, mode, None), "{mode}");
        }
        // A mode nobody reviewed (a future agent-manager addition) is refused.
        assert!(!permission_mode_allowed(&*claude, "yolo", None));
        assert!(attended_modes("no-such-harness").is_empty());
        // agent-manager's own unattended id is never on the allowlist, and
        // every allowlisted id is a real mode (or a documented alias).
        for name in ["claude", "claude-code-acp", "codex", "codex-acp", "grok"] {
            let harness = agent_manager::harness::resolve(name).unwrap();
            if let Some(mode) = harness.unattended_mode() {
                assert!(!permission_mode_allowed(&*harness, mode, None), "{name}");
            }
            for mode in attended_modes(&harness.id()) {
                assert!(
                    harness.accepts_mode(mode) || *mode == "default",
                    "{name} {mode}"
                );
            }
        }

        // A configured list is exact.
        let allowed = vec!["plan".to_string(), "bypassPermissions".to_string()];
        assert!(permission_mode_allowed(
            &*claude,
            "bypassPermissions",
            Some(&allowed)
        ));
        assert!(permission_mode_allowed(&*claude, "plan", Some(&allowed)));
        assert!(!permission_mode_allowed(
            &*claude,
            "acceptEdits",
            Some(&allowed)
        ));

        // The registry lists only the modes JS may pick.
        let manager = manager(AgentConfig::default());
        let ids: Vec<String> = manager
            .builtin_harnesses()
            .into_iter()
            .find(|h| h.id == "claude-code")
            .unwrap()
            .permission_modes
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(ids.contains(&"plan".to_string()), "{ids:?}");
        assert!(!ids.contains(&"bypassPermissions".to_string()), "{ids:?}");
        assert!(!ids.contains(&"auto".to_string()), "{ids:?}");
    }

    #[test]
    fn only_the_owner_and_builtin_chat_windows_control_a_session() {
        let privileged: HashSet<String> = ["agent-chat1".to_string()].into();
        assert!(may_control_session("main", "main", &privileged));
        assert!(may_control_session("main", "agent-chat1", &privileged));
        assert!(may_control_session(
            "agent-custom",
            "agent-custom",
            &privileged
        ));
        // A custom agent window (openWindow) is an ordinary app window.
        assert!(!may_control_session("main", "agent-custom", &privileged));
        assert!(!may_control_session(
            "agent-chat1",
            "agent-custom",
            &privileged
        ));
        assert!(!may_control_session("agent-chat1", "main", &privileged));
        assert!(!may_control_session("main", "shell-window-1", &privileged));
        assert!(!may_control_session("main", "agent-x", &HashSet::new()));
    }

    #[test]
    fn session_events_go_to_the_owner_and_builtin_chat_windows_only() {
        let privileged: HashSet<String> = ["agent-a".to_string(), "agent-gone".to_string()].into();
        let labels = ["main", "agent-b", "shell-window-1", "agent-a", "other"].map(String::from);
        assert_eq!(
            session_event_targets("main", labels.clone(), &privileged),
            vec!["main", "agent-a"]
        );
        // A privileged owner is listed once.
        assert_eq!(
            session_event_targets("agent-a", labels.clone(), &privileged),
            vec!["agent-a"]
        );
        // A custom-window owner gets its own events, plus the chat.
        assert_eq!(
            session_event_targets("agent-b", labels, &privileged),
            vec!["agent-b", "agent-a"]
        );
    }

    #[test]
    fn harness_work_dir_is_below_data_path_agent() {
        let dir = work_dir(std::path::Path::new("/data"), "claude-code");
        assert_eq!(dir, PathBuf::from("/data/agent/work/claude-code"));
        // Never the data root itself (Pattern 2 file tools write there).
        assert_ne!(dir.parent().unwrap(), std::path::Path::new("/data"));
    }

    #[test]
    fn log_events_pass_through_event_payload() {
        let log = |level: &str, message: &str| AgentEvent::Log {
            level: level.into(),
            message: message.into(),
        };
        assert_eq!(
            event_payload(&log("warn", "retrying")),
            Some(json!({ "type": "log", "level": "warn", "message": "retrying" }))
        );
        assert_eq!(
            event_payload(&log("error", "boom")),
            Some(json!({ "type": "log", "level": "error", "message": "boom" }))
        );
        assert_eq!(event_payload(&log("info", "rerouted")), None);
        assert_eq!(event_payload(&log("debug", "x")), None);
    }

    #[test]
    fn long_log_messages_are_truncated_on_a_char_boundary() {
        let long = "é".repeat(3000); // 6000 bytes
        let payload = log_event("error", &long).unwrap();
        let message = payload["message"].as_str().unwrap();
        assert!(message.ends_with('…'));
        assert!(message.len() <= MAX_LOG_MESSAGE_BYTES + '…'.len_utf8());
        assert_eq!(truncate_message("short", 10), "short");
        assert_eq!(truncate_message("aé", 2), "a…");
    }

    #[test]
    fn warn_and_error_logs_reach_the_page() {
        assert_eq!(
            log_event("warn", "Reconnecting... 2/5"),
            Some(json!({ "type": "log", "level": "warn", "message": "Reconnecting... 2/5" }))
        );
        assert_eq!(
            log_event("error", "401 Unauthorized"),
            Some(json!({ "type": "log", "level": "error", "message": "401 Unauthorized" }))
        );
        // Common spellings normalise.
        assert_eq!(log_event("WARNING", "x").unwrap()["level"], "warn");
        assert_eq!(log_event("fatal", "x").unwrap()["level"], "error");
        // Chatty levels stay out of the UI.
        for level in ["info", "debug", "trace", ""] {
            assert_eq!(log_event(level, "x"), None, "{level}");
        }
    }
    #[test]
    fn usage_reports_get_an_explicit_payload_plus_the_legacy_update() {
        let event = AgentEvent::UsageUpdate {
            used: 1200,
            size: 200_000,
            cost: Some(agent_manager::io::Cost {
                amount: 0.25,
                currency: "USD".into(),
            }),
            model: Some("sonnet".into()),
            spend: Some(agent_manager::io::Spend {
                input: 10,
                output: 20,
                thinking: 3,
                cache_read: 400,
                cache_creation: 50,
            }),
            origin: agent_manager::io::Origin {
                parent_tool_use_id: Some("toolu_1".into()),
                ..Default::default()
            },
        };
        assert_eq!(
            event_payload(&event),
            Some(json!({
                "type": "usage",
                "used": 1200,
                "size": 200_000,
                "cost": { "amount": 0.25, "currency": "USD" },
                "model": "sonnet",
                "spend": { "input": 10, "output": 20, "thinking": 3, "cacheRead": 400, "cacheWrite": 50 },
                "subagent": true,
            }))
        );
        let payloads = event_payloads(&event);
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[1]["type"], "session_update");
        assert_eq!(payloads[1]["update"]["sessionUpdate"], "usage_update");

        let bare = AgentEvent::UsageUpdate {
            used: 1,
            size: 0,
            cost: None,
            model: None,
            spend: None,
            origin: Default::default(),
        };
        let payload = event_payload(&bare).unwrap();
        assert_eq!(payload["spend"], Value::Null);
        assert_eq!(payload["subagent"], false);
    }

    #[test]
    fn rate_limit_and_compaction_reach_the_page() {
        let event = AgentEvent::RateLimitUpdate {
            five_hour: Some(agent_manager::io::RateLimitWindow {
                utilization_pct: 42,
                resets_at: 1_700_000_000,
            }),
            seven_day: None,
            status: "allowed".into(),
            overage_status: None,
            overage_reason: None,
        };
        assert_eq!(
            event_payload(&event),
            Some(json!({
                "type": "rate_limit",
                "status": "allowed",
                "fiveHour": { "utilizationPct": 42, "resetsAt": 1_700_000_000 },
                "sevenDay": null,
                "overageStatus": null,
                "overageReason": null,
            }))
        );
        assert_eq!(
            event_payload(&AgentEvent::Compacted),
            Some(json!({ "type": "compacted" }))
        );
        assert_eq!(event_payloads(&AgentEvent::Compacted).len(), 1);
    }

    #[test]
    fn thinking_levels_are_short_tokens() {
        assert_eq!(validate_thinking(None).unwrap(), None);
        assert_eq!(validate_thinking(Some("  ")).unwrap(), None);
        assert_eq!(
            validate_thinking(Some("xhigh")).unwrap().as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            validate_thinking(Some(" low ")).unwrap().as_deref(),
            Some("low")
        );
        for bad in [
            "--dangerously-skip-permissions",
            "-x",
            "a b",
            "a;b",
            &"x".repeat(33),
            "é",
        ] {
            assert!(validate_thinking(Some(bad)).is_err(), "{bad}");
        }
        assert!(validate_config_token("id", "thinking", 64).is_ok());
        assert!(validate_config_token("id", "", 64).is_err());
        assert!(validate_config_token("id", "a\nb", 64).is_err());
        assert!(validate_config_token("id", &"a".repeat(65), 64).is_err());
    }

    #[test]
    fn io_capabilities_follow_agent_manager() {
        let manager = manager(AgentConfig::default());
        let builtin = manager.builtin_harnesses();
        let get = |id: &str| builtin.iter().find(|h| h.id == id).unwrap().io.clone();
        let claude = get("claude-code");
        assert!(claude.multi_turn && claude.supports_attachments && claude.supports_resume);
        assert!(
            !claude.inline_attachments,
            "native stream-json bridge forwards text only"
        );
        let codex = get("codex");
        assert!(codex.steer && codex.multi_turn);
        assert!(get("opencode").inline_attachments);
        let listed = serde_json::to_value(&builtin[0]).unwrap();
        for key in [
            "steer",
            "multiTurn",
            "supportsAttachments",
            "inlineAttachments",
            "supportsResume",
        ] {
            assert!(listed.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn discovery_answers_have_the_documented_shape() {
        let models = models_value(&[
            agent_manager::harness::ModelInfo::new("opus").as_default(),
            agent_manager::harness::ModelInfo::new("haiku").with_description("fast"),
        ]);
        assert_eq!(
            models,
            json!([
                { "id": "opus", "description": null, "default": true },
                { "id": "haiku", "description": "fast", "default": false },
            ])
        );
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            "gpt-5".to_string(),
            agent_manager::harness::ModelThinking {
                levels: vec![agent_manager::harness::ThinkingLevel {
                    value: "high".into(),
                    label: "High".into(),
                    description: None,
                }],
                default_level: Some("high".into()),
            },
        );
        assert_eq!(
            thinking_value(&map),
            json!({ "models": { "gpt-5": {
                "levels": [{ "value": "high", "label": "High", "description": null }],
                "defaultLevel": "high",
            } } })
        );
        // A cached answer is served without asking the harness again.
        let cache = DiscoveryCache::default();
        cache
            .lock()
            .unwrap()
            .insert("models:no-such-harness".into(), json!(["cached"]));
        assert_eq!(
            discover(&cache, "no-such-harness", Discovery::Models).unwrap(),
            json!(["cached"])
        );
        assert!(discover(&cache, "no-such-harness", Discovery::Thinking).is_err());
    }

    #[test]
    fn resumed_runs_drop_replayed_history_only() {
        assert!(is_history_replay(&AgentEvent::UserMessageChunk {
            content: Content::text("x"),
            message_id: None,
        }));
        assert!(!is_history_replay(&AgentEvent::TurnEnded {
            stop_reason: Default::default(),
            error: None,
        }));
        assert!(!is_history_replay(&AgentEvent::Compacted));
    }

    #[test]
    fn stored_sessions_follow_window_ownership() {
        let root = std::env::temp_dir().join(format!("app-ly-test-{}", uuid::Uuid::new_v4()));
        let privileged = PrivilegedWindows::default();
        privileged.lock().unwrap().insert("agent-chat".into());
        let manager = AgentSessionManager::new(
            AgentConfig::default(),
            root.clone(),
            Arc::new(JsToolRegistry::new_without_app(
                std::time::Duration::from_millis(50),
            )),
            privileged,
        );
        let id = uuid::Uuid::new_v4().to_string();
        let dir = history::session_dir(&root, &id).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        history::write_sidecar(
            &dir,
            &StoredSession {
                id: id.clone(),
                owner: "main".into(),
                isolate: Value::Bool(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(manager.list_history("main").len(), 1);
        assert_eq!(manager.list_history("agent-chat").len(), 1);
        assert!(manager.list_history("agent-custom").is_empty());
        assert!(manager.read_transcript("main", &id).unwrap().is_empty());
        let err = manager.read_transcript("agent-custom", &id).unwrap_err();
        assert!(err.contains("no stored agent session"), "{err}");
        assert!(manager.read_transcript("main", "../../etc").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    // ── review fixes: permission modes via setConfigOption (C1) ─────────

    fn text(value: &str) -> agent_manager::io::ConfigSetting {
        agent_manager::io::ConfigSetting::Text(value.into())
    }

    /// The permission mode a checked change sets (`None`: not a mode).
    fn mode_of(
        harness: &dyn Harness,
        id: &str,
        value: &str,
        advertised: &AdvertisedOptions,
        allowed: Option<&[String]>,
    ) -> Result<Option<String>, String> {
        check_config_change(harness, id, &text(value), advertised, allowed)
            .map(|change| change.permission_mode)
    }

    #[test]
    fn config_mode_changes_follow_the_permission_mode_rules() {
        let codex = agent_manager::harness::resolve("codex").unwrap();
        let none = AdvertisedOptions::new();
        // Codex `mode` = danger-full-access: refused by default.
        let err = mode_of(&*codex, "mode", "danger-full-access", &none, None).unwrap_err();
        assert!(err.contains("allowedPermissionModes"), "{err}");
        // Every spelling of the mode id is a mode change, sent as `mode`.
        for id in ["Mode", "permissionMode", "permission_mode"] {
            assert!(mode_of(&*codex, id, "danger-full-access", &none, None).is_err());
            let change = check_config_change(&*codex, id, &text("read-only"), &none, None);
            assert_eq!(change.unwrap().config_id, "mode", "{id}");
        }
        // An attended mode passes, in the harness's own spelling.
        assert_eq!(
            mode_of(&*codex, "mode", "Workspace-Write", &none, None),
            Ok(Some("workspace-write".into()))
        );
        // Listed in allowedPermissionModes: allowed, and then only those.
        let allowed = vec!["danger-full-access".to_string()];
        assert_eq!(
            mode_of(&*codex, "mode", "danger-full-access", &none, Some(&allowed)),
            Ok(Some("danger-full-access".into()))
        );
        assert!(mode_of(&*codex, "mode", "read-only", &none, Some(&allowed)).is_err());
        // Unknown values and switches are refused on a mode option.
        assert!(mode_of(&*codex, "mode", "yolo", &none, None).is_err());
        assert!(check_config_change(
            &*codex,
            "mode",
            &agent_manager::io::ConfigSetting::Flag(true),
            &none,
            None
        )
        .is_err());
        // model / thinking pass through untouched...
        assert_eq!(mode_of(&*codex, "model", "gpt-5", &none, None), Ok(None));
        assert_eq!(mode_of(&*codex, "Thinking", "high", &none, None), Ok(None));
        // ...unless the value names a mode that is not allowed.
        assert!(mode_of(&*codex, "thinking", "danger-full-access", &none, None).is_err());
    }

    #[test]
    fn only_known_or_advertised_options_are_settable() {
        let codex = agent_manager::harness::resolve("codex").unwrap();
        let mut advertised = AdvertisedOptions::new();
        let err = mode_of(&*codex, "sandbox_policy", "x", &advertised, None).unwrap_err();
        assert!(err.contains("not settable from page JS"), "{err}");
        assert!(mode_of(&*codex, "approval", "never", &advertised, None).is_err());
        // Advertised model / thought-level ids are settable, matched
        // case-insensitively and sent in the harness's spelling.
        advertised.insert(
            "reasoning_effort".into(),
            ("Reasoning_Effort".into(), OptionKind::Thinking),
        );
        let change =
            check_config_change(&*codex, "REASONING_EFFORT", &text("low"), &advertised, None)
                .unwrap();
        assert_eq!(change.config_id, "Reasoning_Effort");
        assert_eq!(change.permission_mode, None);
    }

    #[test]
    fn advertised_mode_options_are_permission_modes() {
        let acp = agent_manager::harness::resolve("claude-code-acp").unwrap();
        let mut advertised = AdvertisedOptions::new();
        advertised.insert(
            "session_mode".into(),
            ("session_mode".into(), OptionKind::Mode),
        );
        assert!(mode_of(
            &*acp,
            "Session_Mode",
            "bypassPermissions",
            &advertised,
            None
        )
        .is_err());
        assert_eq!(
            mode_of(&*acp, "session_mode", "plan", &advertised, None),
            Ok(Some("plan".into()))
        );
        // A harness without known modes (opencode): only what the config
        // lists explicitly.
        let opencode = agent_manager::harness::resolve("opencode").unwrap();
        assert!(mode_of(&*opencode, "mode", "build", &advertised, None).is_err());
        let allowed = vec!["build".to_string()];
        assert_eq!(
            mode_of(&*opencode, "mode", "build", &advertised, Some(&allowed)),
            Ok(Some("build".into()))
        );
    }

    /// Records what reaches the harness.
    #[derive(Default)]
    struct SinkSpy(Mutex<Vec<AgentInput>>);
    impl agent_manager::io::AgentInputSink for SinkSpy {
        fn send(&self, input: AgentInput) -> agent_manager::Result<()> {
            self.0.lock().unwrap().push(input);
            Ok(())
        }
    }

    fn fake_session(
        manager: &AgentSessionManager,
        id: &str,
        harness: &str,
        recording: Option<Recording>,
    ) -> Arc<SinkSpy> {
        let spy = Arc::new(SinkSpy::default());
        let handle = Arc::new(SessionHandle {
            id: id.into(),
            harness_id: harness.into(),
            name: harness.into(),
            model: Mutex::new(None),
            thinking: Mutex::new(None),
            started_at: String::new(),
            permission_mode: Mutex::new(Some("read-only".into())),
            isolate: Value::Bool(false),
            owner: "main".into(),
            cwd: PathBuf::from("/nonexistent"),
            config_options: Mutex::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            recording: Mutex::new(recording),
            inline_attachments: false,
            resumed: false,
            prompted: AtomicBool::new(false),
            input: spy.clone(),
            killer: None,
        });
        manager.sessions.lock().unwrap().insert(id.into(), handle);
        spy
    }

    #[test]
    fn set_config_option_enforces_and_records_permission_modes() {
        let root = std::env::temp_dir().join(format!("app-ly-test-{}", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::new_v4().to_string();
        let stored = StoredSession {
            id: id.clone(),
            harness: "codex".into(),
            name: "codex".into(),
            isolate: Value::Bool(false),
            permission_mode: Some("read-only".into()),
            owner: "main".into(),
            ..Default::default()
        };
        let config_dir = history::session_config_dir(&root, &id).unwrap();
        let recording =
            Recording::open(&root, stored, &root, "codex", &config_dir).expect("recording");

        let manager = AgentSessionManager::new(
            AgentConfig::default(),
            root.clone(),
            Arc::new(JsToolRegistry::new_without_app(Duration::from_millis(50))),
            PrivilegedWindows::default(),
        );
        let spy = fake_session(&manager, &id, "codex", Some(recording));

        // Refused: nothing reaches the harness, nothing changes.
        let err = manager
            .set_config_option("main", &id, "mode", &json!("danger-full-access"))
            .unwrap_err();
        assert!(err.contains("not allowed"), "{err}");
        assert!(spy.0.lock().unwrap().is_empty());
        // A foreign window cannot reach it at all.
        assert!(manager
            .set_config_option("agent-x", &id, "mode", &json!("workspace-write"))
            .is_err());

        // Allowed: sent, reflected in listSessions and the sidecar.
        manager
            .set_config_option("main", &id, "mode", &json!("workspace-write"))
            .unwrap();
        assert!(matches!(
            spy.0.lock().unwrap().as_slice(),
            [AgentInput::SetConfigOption { config_id, value: agent_manager::io::ConfigSetting::Text(v) }]
                if config_id == "mode" && v == "workspace-write"
        ));
        assert_eq!(
            manager.list_sessions("main")[0].permission_mode.as_deref(),
            Some("workspace-write")
        );
        assert_eq!(
            history::read_sidecar(&root, &id)
                .unwrap()
                .permission_mode
                .as_deref(),
            Some("workspace-write")
        );
        // Other options are untouched by the mode rules, and recorded too,
        // so a resume starts from what the run ended on.
        manager
            .set_config_option("main", &id, "model", &json!("gpt-5"))
            .unwrap();
        manager
            .set_config_option("main", &id, "thinking", &json!("high"))
            .unwrap();
        assert_eq!(spy.0.lock().unwrap().len(), 3);
        let listed = &manager.list_sessions("main")[0];
        assert_eq!(listed.model.as_deref(), Some("gpt-5"));
        assert_eq!(listed.thinking.as_deref(), Some("high"));
        let read = history::read_sidecar(&root, &id).unwrap();
        assert_eq!(read.model.as_deref(), Some("gpt-5"));
        assert_eq!(read.thinking.as_deref(), Some("high"));
        assert_eq!(read.permission_mode.as_deref(), Some("workspace-write"));
        // A level `start` would refuse is sent (the harness decides) but
        // never recorded.
        manager
            .set_config_option("main", &id, "thinking", &json!("not a level"))
            .unwrap();
        let read = history::read_sidecar(&root, &id).unwrap();
        assert_eq!(read.thinking.as_deref(), Some("high"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn live_config_follows_the_bridge() {
        let manager = manager(AgentConfig::default());
        let builtin = manager.builtin_harnesses();
        let live = |id: &str| builtin.iter().find(|h| h.id == id).unwrap().io.live_config;
        // Claude Code's stream-json bridge refuses SetConfigOption.
        assert!(!live("claude-code"));
        // Codex's native bridge and every ACP bridge take it.
        assert!(live("codex"));
        assert!(live("codex-acp"));
        assert!(live("claude-code-acp"));
        let listed = serde_json::to_value(&builtin[0]).unwrap();
        assert!(listed.get("liveConfig").is_some());
    }

    #[test]
    fn resume_overrides_parse_only_the_settings() {
        let parsed = ResumeOverrides::from_value(Some(&json!({
            "model": "gpt-5", "thinking": null, "permissionMode": ""
        })))
        .unwrap();
        assert_eq!(parsed.model.as_deref(), Some("gpt-5"));
        assert_eq!(parsed.thinking, None);
        assert_eq!(parsed.permission_mode.as_deref(), Some(""));
        assert!(ResumeOverrides::from_value(None).is_ok());
        assert!(ResumeOverrides::from_value(Some(&Value::Null)).is_ok());
        // Isolation is never an override; nor is anything else.
        for bad in [
            json!({ "isolate": false }),
            json!({ "instructions": "x" }),
            json!({ "model": 5 }),
            json!("gpt-5"),
        ] {
            assert!(ResumeOverrides::from_value(Some(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn resume_overrides_are_checked_like_start() {
        let stored = StoredSession {
            id: uuid::Uuid::new_v4().to_string(),
            harness: "codex".into(),
            name: "codex".into(),
            model: Some("gpt-5".into()),
            thinking: Some("low".into()),
            permission_mode: Some("read-only".into()),
            instructions: Some("be brief".into()),
            isolate: Value::String("prof".into()),
            owner: "main".into(),
            ..Default::default()
        };
        let manager = manager(AgentConfig::default());
        // No overrides: the stored settings, isolation included.
        let options = manager
            .resume_options(&stored, ResumeOverrides::default())
            .unwrap();
        assert_eq!(options.model.as_deref(), Some("gpt-5"));
        assert_eq!(options.thinking.as_deref(), Some("low"));
        assert_eq!(options.permission_mode.as_deref(), Some("read-only"));
        assert_eq!(options.instructions.as_deref(), Some("be brief"));
        assert_eq!(
            options.isolate,
            Some(IsolateRequest::Profile("prof".into()))
        );
        // Accepted overrides replace them; blank = harness default.
        let options = manager
            .resume_options(
                &stored,
                ResumeOverrides {
                    model: Some("gpt-5-codex".into()),
                    thinking: Some(" ".into()),
                    permission_mode: Some("workspace-write".into()),
                },
            )
            .unwrap();
        assert_eq!(options.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(options.thinking, None);
        assert_eq!(options.permission_mode.as_deref(), Some("workspace-write"));
        assert_eq!(
            options.isolate,
            Some(IsolateRequest::Profile("prof".into()))
        );
        // An unattended mode is refused, as by start().
        let err = manager
            .resume_options(
                &stored,
                ResumeOverrides {
                    permission_mode: Some("danger-full-access".into()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(err.contains("allowedPermissionModes"), "{err}");
        // A thinking value start() refuses is refused here too.
        assert!(manager
            .resume_options(
                &stored,
                ResumeOverrides {
                    thinking: Some("--dangerously".into()),
                    ..Default::default()
                },
            )
            .is_err());
        // Listed in allowedPermissionModes: allowed, and then only those.
        let manager = super::tests::manager(AgentConfig {
            allowed_permission_modes: Some(vec!["danger-full-access".into()]),
            ..Default::default()
        });
        let over = |mode: &str| ResumeOverrides {
            permission_mode: Some(mode.into()),
            ..Default::default()
        };
        assert_eq!(
            manager
                .resume_options(&stored, over("danger-full-access"))
                .unwrap()
                .permission_mode
                .as_deref(),
            Some("danger-full-access")
        );
        assert!(manager.resume_options(&stored, over("read-only")).is_err());
    }

    #[test]
    fn set_config_option_honours_allowed_permission_modes() {
        let manager = manager(AgentConfig {
            allowed_permission_modes: Some(vec!["danger-full-access".into()]),
            ..Default::default()
        });
        let id = uuid::Uuid::new_v4().to_string();
        let spy = fake_session(&manager, &id, "codex", None);
        manager
            .set_config_option("main", &id, "mode", &json!("danger-full-access"))
            .unwrap();
        assert_eq!(spy.0.lock().unwrap().len(), 1);
        assert!(manager
            .set_config_option("main", &id, "mode", &json!("read-only"))
            .is_err());
    }

    #[test]
    fn advertised_mode_options_are_tracked_from_events() {
        let manager = manager(AgentConfig::default());
        let id = uuid::Uuid::new_v4().to_string();
        fake_session(&manager, &id, "claude-code-acp", None);
        let handle = manager.session(&id, "main").unwrap();
        note_config_options(
            &handle,
            &AgentEvent::ConfigOptionUpdate {
                options: vec![agent_manager::io::ConfigOption {
                    id: "session_mode".into(),
                    name: "Mode".into(),
                    description: None,
                    category: Some(agent_manager::io::ConfigCategory::Mode),
                    value: agent_manager::io::ConfigValue::Select {
                        current_value: "default".into(),
                        options: vec![],
                    },
                }],
            },
        );
        assert!(manager
            .set_config_option("main", &id, "session_mode", &json!("bypassPermissions"))
            .is_err());
        manager
            .set_config_option("main", &id, "session_mode", &json!("plan"))
            .unwrap();
    }

    // ── isolated work dirs (C2) ─────────────────────────────────────────

    #[test]
    fn isolated_runs_get_their_own_work_dir() {
        let root = std::path::Path::new("/data");
        let id = "0b7e6f2a-1c3d-4e5f-8a9b-0c1d2e3f4a5b";
        let shared = run_work_dir(root, "claude-code", id, false).unwrap();
        let own = run_work_dir(root, "claude-code", id, true).unwrap();
        assert_eq!(shared, PathBuf::from("/data/agent/work/claude-code"));
        assert_eq!(
            own,
            PathBuf::from(format!("/data/agent/work-isolated/claude-code/{id}"))
        );
        // Neither contains the other: a confined run cannot reach the
        // unconfined dir, nor another session's.
        assert!(!own.starts_with(&shared) && !shared.starts_with(&own));
        let other =
            run_work_dir(root, "claude-code", &uuid::Uuid::new_v4().to_string(), true).unwrap();
        assert_ne!(own, other);
        // Both stay below `dataPath/agent` (reserved from file tools).
        assert!(own.starts_with("/data/agent/") && shared.starts_with("/data/agent/"));
        assert_eq!(
            relative_work_dir(root, &own).as_deref(),
            Some(format!("agent/work-isolated/claude-code/{id}").as_str())
        );
        assert!(run_work_dir(root, "claude-code", "../x", true).is_err());
        assert!(run_work_dir(root, "../x", id, false).is_err());
        assert!(run_work_dir(root, "", id, false).is_err());
    }

    #[test]
    fn deleting_an_isolated_session_removes_its_work_dir_only() {
        let root = std::env::temp_dir().join(format!("app-ly-test-{}", uuid::Uuid::new_v4()));
        let manager = AgentSessionManager::new(
            AgentConfig::default(),
            root.clone(),
            Arc::new(JsToolRegistry::new_without_app(Duration::from_millis(50))),
            PrivilegedWindows::default(),
        );
        let id = uuid::Uuid::new_v4().to_string();
        let own = run_work_dir(&root, "opencode", &id, true).unwrap();
        let shared = work_dir(&root, "opencode");
        std::fs::create_dir_all(own.join("attachments").join(&id)).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("keep.txt"), b"x").unwrap();
        let stored = StoredSession {
            id: id.clone(),
            harness: "opencode".into(),
            name: "opencode".into(),
            isolate: Value::Bool(true),
            owner: "main".into(),
            work_dir: relative_work_dir(&root, &own),
            ..Default::default()
        };
        let dir = history::session_dir(&root, &id).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        history::write_sidecar(&dir, &stored).unwrap();
        // The sidecar keeps the work dir, the listing does not show it.
        let read = history::read_sidecar(&root, &id).unwrap();
        assert_eq!(read.work_dir, stored.work_dir);
        assert!(manager.list_history("main")[0].get("workDir").is_none());

        assert!(manager.delete_stored_files(&read).unwrap());
        assert!(!own.exists());
        assert!(!dir.exists());
        assert!(shared.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    // ── pump tracking (I1) ──────────────────────────────────────────────

    #[test]
    fn a_session_id_waits_for_its_running_pump() {
        let pumps: Arc<PumpRegistry> = Arc::default();
        let claim = pumps.claim("s", PUMP_WAIT).unwrap();
        // Another id is independent.
        let other = pumps.claim("t", Duration::ZERO).unwrap();
        drop(other);
        // Still held: a bounded wait, then a clear refusal.
        let err = pumps
            .claim("s", Duration::from_millis(20))
            .err()
            .expect("refused while running");
        assert!(err.contains("still shutting down"), "{err}");
        // Released from the pump thread while a claimer waits.
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(claim);
        });
        let again = pumps.claim("s", PUMP_WAIT);
        releaser.join().unwrap();
        assert!(again.is_ok());
    }

    // ── permission answers (re-review item 4) ───────────────────────────

    fn permission_request(id: &str, options: &[&str]) -> AgentEvent {
        AgentEvent::PermissionRequest {
            request_id: id.into(),
            tool_call: Default::default(),
            options: options
                .iter()
                .map(|o| agent_manager::io::PermissionOption {
                    option_id: (*o).into(),
                    name: (*o).into(),
                    kind: agent_manager::io::PermissionKind::AllowOnce,
                })
                .collect(),
        }
    }

    #[test]
    fn permission_answers_must_pick_an_offered_allowed_option() {
        let manager = manager(AgentConfig::default());
        let id = uuid::Uuid::new_v4().to_string();
        let spy = fake_session(&manager, &id, "claude-code-acp", None);
        let handle = manager.session(&id, "main").unwrap();
        note_permission_requests(
            &handle,
            &permission_request("r1", &["bypassPermissions", "acceptEdits", "plan"]),
        );
        let answer = |request: &str, option: Option<&str>| {
            manager.answer_permission("main", &id, request, option.map(String::from), None)
        };
        // Not offered / unknown request.
        assert!(answer("r1", Some("allow_always"))
            .unwrap_err()
            .contains("not offered"));
        assert!(answer("r9", Some("plan"))
            .unwrap_err()
            .contains("no pending"));
        // Offered, but a mode page JS may not pick (plan-exit bypass).
        assert!(answer("r1", Some("bypassPermissions"))
            .unwrap_err()
            .contains("allowedPermissionModes"));
        assert!(spy.0.lock().unwrap().is_empty());
        // Offered and allowed: sent once, then settled.
        answer("r1", Some("acceptEdits")).unwrap();
        assert_eq!(spy.0.lock().unwrap().len(), 1);
        assert!(answer("r1", Some("acceptEdits")).is_err());
        // Cancelling is always possible.
        answer("r2", None).unwrap();
        // A turn's end settles what is still pending.
        note_permission_requests(&handle, &permission_request("r3", &["allow"]));
        note_permission_requests(
            &handle,
            &AgentEvent::TurnEnded {
                stop_reason: Default::default(),
                error: None,
            },
        );
        assert!(answer("r3", Some("allow")).is_err());

        // Listed in allowedPermissionModes: the bypass answer goes through.
        let manager = super::tests::manager(AgentConfig {
            allowed_permission_modes: Some(vec!["bypassPermissions".into()]),
            ..Default::default()
        });
        fake_session(&manager, &id, "claude-code-acp", None);
        let handle = manager.session(&id, "main").unwrap();
        note_permission_requests(&handle, &permission_request("r1", &["bypassPermissions"]));
        manager
            .answer_permission("main", &id, "r1", Some("bypassPermissions".into()), None)
            .unwrap();
    }
}
