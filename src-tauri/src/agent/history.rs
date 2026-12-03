//! Stored agent sessions: transcript, sidecar metadata, resume data and
//! prompt attachments.
//!
//! Layout, one directory per app-ly session id (a hyphenated v4 uuid, checked
//! by [`validate_session_id`] before any path join):
//!
//! ```text
//! dataPath/agent/sessions/<id>/
//!   meta.json         agent-manager's SessionMeta (FsSessionRecorder)
//!   transcript.jsonl  agent-manager's recorded AgentEvents, one per line
//!   app-ly.json       app-ly's sidecar (StoredSession): title, harness,
//!                     model, thinking, isolate, permission mode, harness
//!                     session id, owner, timestamps, cumulative usage
//!   config/           the run's persistent config dir (ConfigStrategy::Fixed)
//!                     for non-native runs, so a resume finds the conversation
//! ```
//!
//! `dataPath/agent` is a reserved data-root name: the Pattern 2 file tools
//! and `db_*` accept plain file names only and refuse `agent`, so nothing
//! here is reachable from them.

use agent_manager::io::{AgentEvent, Content};
use agent_manager::session::{FsSessionRecorder, SessionMeta};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The sidecar file app-ly keeps next to agent-manager's `meta.json`.
pub const SIDECAR_FILE: &str = "app-ly.json";

/// Longest stored title, in characters.
const MAX_TITLE_CHARS: usize = 80;

/// The canonical form of a session id: a hyphenated, lowercase uuid. Any
/// other spelling (braces, urn, upper case, simple form) is refused so one
/// session can only ever map to one directory.
pub fn validate_session_id(id: &str) -> Result<String, String> {
    match uuid::Uuid::parse_str(id) {
        Ok(parsed) if parsed.hyphenated().to_string() == id => Ok(id.to_string()),
        _ => Err(format!("invalid agent session id '{}'", id.escape_debug())),
    }
}

/// `dataPath/agent/sessions`.
pub fn sessions_root(data_root: &Path) -> PathBuf {
    data_root.join("agent").join("sessions")
}

/// `dataPath/agent/sessions/<id>`, after validating `id`.
pub fn session_dir(data_root: &Path, id: &str) -> Result<PathBuf, String> {
    let id = validate_session_id(id)?;
    Ok(sessions_root(data_root).join(id))
}

/// The run's persistent config dir: `dataPath/agent/sessions/<id>/config`.
pub fn session_config_dir(data_root: &Path, id: &str) -> Result<PathBuf, String> {
    Ok(session_dir(data_root, id)?.join("config"))
}

/// Where a session's prompt attachments are written:
/// `<work-dir>/attachments/<id>` (relative to the harness cwd:
/// `attachments/<id>`).
pub fn attachments_dir(cwd: &Path, id: &str) -> Result<PathBuf, String> {
    let id = validate_session_id(id)?;
    Ok(cwd.join("attachments").join(id))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Cumulative usage of a stored session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageTotals {
    /// Summed spend (a flow), subagents included.
    pub input: u64,
    pub output: u64,
    pub thinking: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Summed cost deltas, in `currency`.
    pub cost: f64,
    pub currency: Option<String>,
    /// Last context occupancy reported by the conversation itself (a level).
    pub used: u64,
    /// Context window size (`0` = the harness names none).
    pub size: u64,
}

impl UsageTotals {
    /// Fold one usage report in. Returns whether it was a usage event.
    pub fn apply(&mut self, event: &AgentEvent) -> bool {
        let AgentEvent::UsageUpdate {
            used,
            size,
            cost,
            spend,
            origin,
            ..
        } = event
        else {
            return false;
        };
        if let Some(spend) = spend {
            self.input = self.input.saturating_add(spend.input);
            self.output = self.output.saturating_add(spend.output);
            self.thinking = self.thinking.saturating_add(spend.thinking);
            self.cache_read = self.cache_read.saturating_add(spend.cache_read);
            self.cache_write = self.cache_write.saturating_add(spend.cache_creation);
        }
        if let Some(cost) = cost {
            self.cost += cost.amount;
            self.currency.get_or_insert_with(|| cost.currency.clone());
        }
        // A subagent's report never moves occupancy.
        if !origin.is_subagent() {
            self.used = *used;
            if *size > 0 {
                self.size = *size;
            }
        }
        true
    }
}

/// app-ly's record of one stored session (`app-ly.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StoredSession {
    #[serde(rename = "sessionId")]
    pub id: String,
    pub title: Option<String>,
    /// Resolved agent-manager harness id (`claude-code`).
    pub harness: String,
    /// Registry name the session was started under (`claude`).
    pub name: String,
    pub model: Option<String>,
    pub thinking: Option<String>,
    /// `false`, `true` (base/config profile) or a profile name.
    pub isolate: Value,
    pub permission_mode: Option<String>,
    /// Kept so a resume re-applies them; never shown in listings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Whether the run used the harness's native config home.
    pub native_config: bool,
    /// The harness's own conversation id (from `session_started`).
    pub harness_session_id: Option<String>,
    /// Label of the window that started it.
    pub owner: String,
    /// The run's working dir, relative to `dataPath` with `/` separators
    /// (`agent/work/<harness>` unconfined, `agent/work-isolated/<harness>/<id>`
    /// isolated). `None`: recorded before app-ly kept it. Never listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// Epoch milliseconds.
    pub created_at: u64,
    pub updated_at: u64,
    pub usage: UsageTotals,
}

impl StoredSession {
    /// Whether the session ran confined.
    pub fn isolated(&self) -> bool {
        !matches!(self.isolate, Value::Bool(false) | Value::Null)
    }

    /// The listing shape: no instructions, no work dir.
    pub fn public_value(&self, live: bool) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(map) = &mut value {
            map.remove("instructions");
            map.remove("workDir");
            map.insert("live".into(), Value::Bool(live));
        }
        value
    }
}

/// Write `app-ly.json` atomically (temp file + rename). Never creates the
/// session dir: a deleted session stays deleted even if a late writer runs.
pub fn write_sidecar(dir: &Path, meta: &StoredSession) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("session dir {} is gone", dir.display()));
    }
    let json = serde_json::to_vec_pretty(meta).map_err(|e| format!("serialize session: {e}"))?;
    let tmp = dir.join(format!(".{SIDECAR_FILE}.tmp"));
    std::fs::write(&tmp, json).map_err(|e| format!("write session meta: {e}"))?;
    std::fs::rename(&tmp, dir.join(SIDECAR_FILE)).map_err(|e| format!("write session meta: {e}"))
}

/// Read one session's `app-ly.json`.
pub fn read_sidecar(data_root: &Path, id: &str) -> Result<StoredSession, String> {
    let dir = session_dir(data_root, id)?;
    let text = std::fs::read_to_string(dir.join(SIDECAR_FILE))
        .map_err(|_| format!("no stored agent session '{id}'"))?;
    let mut meta: StoredSession =
        serde_json::from_str(&text).map_err(|e| format!("stored session '{id}': {e}"))?;
    // The directory name is the identity, whatever the file says.
    meta.id = id.to_string();
    Ok(meta)
}

/// Every stored session, most recently updated first. Directories whose
/// name is not a canonical id, or without a readable sidecar, are skipped.
pub fn list_stored(data_root: &Path) -> Vec<StoredSession> {
    let Ok(entries) = std::fs::read_dir(sessions_root(data_root)) else {
        return Vec::new();
    };
    let mut sessions: Vec<StoredSession> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| validate_session_id(name).is_ok())
        .filter_map(|name| read_sidecar(data_root, &name).ok())
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    sessions
}

/// Remove a real directory, refusing a symlink (which `remove_dir_all` on
/// the link path would otherwise follow into its target on some platforms).
pub fn remove_real_dir(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(path)
            .map(|_| true)
            .map_err(|e| format!("remove {}: {e}", path.display())),
        Ok(_) => Err(format!("{} is not a directory", path.display())),
        Err(_) => Ok(false),
    }
}

/// Refuse `path` unless it is missing or a real directory (not a symlink,
/// not a file).
pub fn ensure_real_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(format!("{} is not a real directory", path.display())),
        Err(_) => Ok(()),
    }
}

/// Make a directory a sandboxed run could write safe for an unconfined
/// writer: walk it without following links and remove every symlink, every
/// entry that is neither a directory nor a regular file (fifo, socket,
/// device), and every regular file with more than one hard link. Removing
/// unlinks only the entry, never its target. Returns what was removed.
///
/// Why: an isolated run gets read-write access to its per-session config
/// dir; on resume agent-manager's (unconfined) provisioning writes
/// `CLAUDE.md`, `.claude.json`, `config.toml`, ... there with plain
/// `fs::write`, which follows a planted `CLAUDE.md -> ~/.zshrc` link (or
/// writes through a hard link) and would clobber a file outside the sandbox.
///
/// The directory itself must be a real directory (refused otherwise).
/// Callers must make sure the sandboxed process is not running (for a
/// session: the pump claim, one run per id), or it could plant a new link
/// right after the walk.
pub fn scrub_sandbox_dir(dir: &Path) -> Result<Vec<PathBuf>, String> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(format!("{} is not a real directory", dir.display())),
        Err(_) => return Ok(Vec::new()),
    }
    let mut removed = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let entries =
            std::fs::read_dir(&current).map_err(|e| format!("scan {}: {e}", current.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("scan {}: {e}", current.display()))?;
            let path = entry.path();
            // `symlink_metadata`: the entry itself, never a link's target.
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("scan {}: {e}", path.display()))?;
            let kind = meta.file_type();
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            #[cfg(unix)]
            let shared_inode = {
                use std::os::unix::fs::MetadataExt;
                kind.is_file() && meta.nlink() > 1
            };
            #[cfg(not(unix))]
            let shared_inode = false;
            if kind.is_file() && !shared_inode {
                continue;
            }
            // A symlink (to a dir too, on Windows a dir link needs
            // `remove_dir`), a hard-linked file, or a special file.
            let result = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
            result.map_err(|e| format!("remove {}: {e}", path.display()))?;
            removed.push(path);
        }
    }
    Ok(removed)
}

/// Delete one stored session's directory. `Ok(false)`: nothing stored.
pub fn delete_stored(data_root: &Path, id: &str) -> Result<bool, String> {
    remove_real_dir(&session_dir(data_root, id)?)
}

/// Delete one session's attachments below `cwd`, when `attachments` and
/// the session dir are real directories (the harness can write in `cwd`,
/// so a planted symlink is never followed).
pub fn delete_attachments(cwd: &Path, id: &str) -> Result<bool, String> {
    let parent = cwd.join("attachments");
    match std::fs::symlink_metadata(&parent) {
        Ok(meta) if meta.file_type().is_dir() => remove_real_dir(&attachments_dir(cwd, id)?),
        _ => Ok(false),
    }
}

/// One stored session's recorded events, in order.
pub fn read_transcript(data_root: &Path, id: &str) -> Result<Vec<AgentEvent>, String> {
    validate_session_id(id)?;
    agent_manager::session::read_transcript(&sessions_root(data_root), id)
        .map_err(|e| format!("read transcript: {e}"))
}

/// A first line of user text as a title.
fn title_from(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut title: String = line.chars().take(MAX_TITLE_CHARS).collect();
    if line.chars().count() > MAX_TITLE_CHARS {
        title.push('…');
    }
    Some(title)
}

/// The live recording of one run: agent-manager's recorder for the events,
/// plus the sidecar app-ly keeps current. Owned by the session's pump thread.
pub struct Recording {
    dir: PathBuf,
    recorder: Option<FsSessionRecorder>,
    pub meta: StoredSession,
}

impl Recording {
    /// Start (or, on resume, continue) recording `meta.id`. The transcript
    /// is appended to; `meta.json` is rewritten with the original creation
    /// time.
    pub fn open(
        data_root: &Path,
        mut meta: StoredSession,
        cwd: &Path,
        program: &str,
        config_dir: &Path,
    ) -> Result<Self, String> {
        let root = sessions_root(data_root);
        let dir = session_dir(data_root, &meta.id)?;
        let created_at = agent_manager::session::load(&root, &meta.id)
            .map(|existing| existing.created_at)
            .unwrap_or_else(|_| now_millis());
        let mut am_meta = SessionMeta::new(
            meta.harness.clone(),
            cwd.to_path_buf(),
            // Only the program: argv can carry the instructions.
            vec![program.to_string()],
            None,
            "structured".to_string(),
            config_dir.to_path_buf(),
        );
        am_meta.id = meta.id.clone();
        am_meta.created_at = created_at;
        am_meta.harness_session_id = meta.harness_session_id.clone();
        let recorder = agent_manager::session::start(&root, am_meta)
            .map_err(|e| format!("start session recording: {e}"))?;
        if meta.created_at == 0 {
            meta.created_at = created_at;
        }
        meta.updated_at = now_millis();
        write_sidecar(&dir, &meta)?;
        Ok(Self {
            dir,
            recorder: Some(recorder),
            meta,
        })
    }

    /// Append one event and fold what it says into the sidecar.
    pub fn record(&mut self, event: &AgentEvent) {
        if let Some(recorder) = self.recorder.as_mut() {
            if let Err(e) = recorder.record_event(event) {
                log::warn!("agent: recording session {}: {e}", self.meta.id);
            }
        }
        let dirty = match event {
            AgentEvent::SessionStarted {
                session_id: Some(id),
                ..
            } if self.meta.harness_session_id.as_deref() != Some(id.as_str()) => {
                self.meta.harness_session_id = Some(id.clone());
                true
            }
            AgentEvent::UserMessageChunk { content, .. } => {
                if self.meta.title.is_none() {
                    self.meta.title = content.as_text().and_then(title_from);
                }
                self.meta.updated_at = now_millis();
                true
            }
            AgentEvent::SessionInfoUpdate {
                title: Some(title), ..
            } => {
                self.meta.title = title_from(title);
                true
            }
            AgentEvent::UsageUpdate { .. } => {
                self.meta.usage.apply(event);
                false
            }
            AgentEvent::TurnEnded { .. } => {
                self.meta.updated_at = now_millis();
                true
            }
            _ => false,
        };
        if dirty {
            self.flush();
        }
    }

    /// Record a permission mode changed mid-session (`setConfigOption`),
    /// so a resume re-applies (and re-checks) the mode the run ended on.
    pub fn set_permission_mode(&mut self, mode: Option<String>) {
        if self.meta.permission_mode != mode {
            self.meta.permission_mode = mode;
            self.flush();
        }
    }

    /// Record a model changed mid-session (`setConfigOption`).
    pub fn set_model(&mut self, model: Option<String>) {
        if self.meta.model != model {
            self.meta.model = model;
            self.flush();
        }
    }

    /// Record a thinking level changed mid-session (`setConfigOption`).
    pub fn set_thinking(&mut self, thinking: Option<String>) {
        if self.meta.thinking != thinking {
            self.meta.thinking = thinking;
            self.flush();
        }
    }

    fn flush(&self) {
        if let Err(e) = write_sidecar(&self.dir, &self.meta) {
            log::debug!("agent: session {} meta not written: {e}", self.meta.id);
        }
    }

    /// Finalize `meta.json` and the sidecar.
    pub fn finish(mut self) {
        self.flush();
        if let Some(recorder) = self.recorder.take() {
            if self.dir.is_dir() {
                let _ = recorder.finish(None);
            }
        }
    }
}

// ── attachments ─────────────────────────────────────────────────────────

/// One file sent with a prompt: `data` is base64.
#[derive(Debug, Clone, Deserialize)]
pub struct Attachment {
    pub name: String,
    #[serde(default)]
    pub mime: Option<String>,
    pub data: String,
}

/// Most files one prompt may carry.
pub const MAX_ATTACHMENT_FILES: usize = 10;
/// Most decoded bytes one prompt's files may carry in total.
pub const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

/// Image types sent inline to a harness that takes images.
const INLINE_IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Windows device names: a file named after one (with any extension) opens
/// the device instead.
const WINDOWS_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A safe single path segment for a file name from page JS: the last path
/// component, characters outside `[A-Za-z0-9._ -]` replaced by `_`, no
/// leading dot, no trailing dot or space (Windows drops them), at most 100
/// characters, a Windows device name (`CON`, `nul.txt`, `COM1.log`, ...)
/// prefixed with `_`; empty becomes `file`.
pub fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cleaned = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_string();
    if cleaned.chars().count() > 100 {
        // Keep the extension when shortening.
        let ext = Path::new(&cleaned)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.len() <= 10)
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        cleaned = cleaned.chars().take(100 - ext.len()).collect::<String>() + &ext;
        cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    }
    // Windows matches a device on the part before the first dot, trailing
    // spaces ignored (`CON .txt`, `nul.tar.gz`).
    let device = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if WINDOWS_DEVICE_NAMES.contains(&device.as_str()) {
        cleaned.insert(0, '_');
        if cleaned.chars().count() > 100 {
            cleaned = cleaned.chars().take(100).collect();
        }
    }
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

/// A `file://` URI for an absolute path, percent-encoded (RFC 3986 / 8089):
/// every byte outside the unreserved set, `/` and `:` is escaped, so spaces,
/// `#`, `?` and `%` in a path cannot change what the URI names. Windows
/// paths get `/` separators and a leading `/` (`file:///C:/...`).
pub fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    };
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/');
    }
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Most base64 characters one prompt's files may carry in total: the
/// encoding of [`MAX_ATTACHMENT_BYTES`] plus padding per file and some
/// whitespace slack. Checked before anything is decoded.
const MAX_ATTACHMENT_ENCODED: usize =
    MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 + 4 * MAX_ATTACHMENT_FILES + 1024;

/// Decode and size-check every attachment before anything touches disk.
pub fn decode_attachments(files: &[Attachment]) -> Result<Vec<(String, String, Vec<u8>)>, String> {
    use base64::Engine;
    if files.len() > MAX_ATTACHMENT_FILES {
        return Err(format!(
            "too many attachments ({}; at most {MAX_ATTACHMENT_FILES})",
            files.len()
        ));
    }
    // The whole prompt's encoded size first: no decode of a huge payload,
    // however it is split across files.
    let encoded: usize = files.iter().map(|file| file.data.len()).sum();
    if encoded > MAX_ATTACHMENT_ENCODED {
        return Err(format!(
            "attachments exceed {} MB",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }
    let mut total = 0usize;
    let mut decoded = Vec::with_capacity(files.len());
    for file in files {
        // Refuse on the encoded size first: no decode of a huge payload.
        if file.data.len() / 4 * 3 > MAX_ATTACHMENT_BYTES + 3 {
            return Err(format!(
                "attachments exceed {} MB",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(file.data.trim())
            .map_err(|e| format!("attachment '{}': invalid base64: {e}", file.name))?;
        total += bytes.len();
        if total > MAX_ATTACHMENT_BYTES {
            return Err(format!(
                "attachments exceed {} MB",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            ));
        }
        let mime = file
            .mime
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty() && m.len() <= 128 && !m.contains(['\n', '\r']))
            .unwrap_or("application/octet-stream")
            .to_ascii_lowercase();
        decoded.push((file.name.clone(), mime, bytes));
    }
    Ok(decoded)
}

/// The prompt content for `text` plus `files`.
///
/// Every file is written to `<cwd>/attachments/<id>/` (exclusive create, so
/// an existing file or a planted symlink is never followed) and the text
/// gets a note naming the relative paths: the native Claude Code and Codex
/// bridges forward text only, so this is how every harness reaches them.
/// With `inline` (an ACP bridge), images also go as `image` blocks and other
/// files as `resource_link`s to the written file.
pub fn prompt_content(
    text: &str,
    files: &[Attachment],
    cwd: &Path,
    session_id: &str,
    inline: bool,
) -> Result<Vec<Content>, String> {
    if files.is_empty() {
        return Ok(vec![Content::text(text)]);
    }
    use base64::Engine;
    let decoded = decode_attachments(files)?;
    let dir = attachments_dir(cwd, session_id)?;
    // The harness can write in cwd (while it runs, too): never create
    // through a planted symlink.
    let target = AttachmentDir::open(cwd, session_id)?;
    // The URI names the real path; cwd and its parents are app-ly's.
    let real_dir = cwd
        .canonicalize()
        .map_err(|e| format!("attachments: {e}"))?
        .join("attachments")
        .join(dir.file_name().unwrap_or_default());

    let mut notes = Vec::new();
    let mut extra = Vec::new();
    for (name, mime, bytes) in decoded {
        let clean = sanitize_file_name(&name);
        let (stem, ext) = match clean.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
            _ => (clean.clone(), String::new()),
        };
        let mut written = None;
        for n in 0..1000 {
            let candidate = if n == 0 {
                clean.clone()
            } else {
                format!("{stem}-{n}{ext}")
            };
            let path = real_dir.join(&candidate);
            match target.create(&candidate) {
                Ok(mut file) => {
                    use std::io::Write;
                    file.write_all(&bytes)
                        .map_err(|e| format!("write attachment: {e}"))?;
                    written = Some((candidate, path));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("write attachment: {e}")),
            }
        }
        let (file_name, path) = written.ok_or("attachment name collisions")?;
        let relative = format!("attachments/{session_id}/{file_name}");
        notes.push(format!("{relative} ({mime}, {} bytes)", bytes.len()));
        if inline {
            if INLINE_IMAGE_TYPES.contains(&mime.as_str()) {
                extra.push(Content::Image {
                    data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                    mime_type: mime,
                    uri: None,
                });
            } else {
                extra.push(Content::ResourceLink {
                    uri: file_uri(&path),
                    name: file_name,
                    mime_type: Some(mime),
                    title: None,
                    description: None,
                    size: Some(bytes.len() as u64),
                });
            }
        }
    }
    let note = format!(
        "[Attached files, saved relative to the working directory: {}]",
        notes.join(", ")
    );
    let text = if text.trim().is_empty() {
        note
    } else {
        format!("{text}\n\n{note}")
    };
    let mut content = vec![Content::text(text)];
    content.extend(extra);
    Ok(content)
}

/// `<cwd>/attachments/<id>`, opened so that no symlink is ever followed
/// below `cwd`, even one the harness plants while app-ly writes.
///
/// Unix: a chain of `openat(O_DIRECTORY | O_NOFOLLOW)` from `cwd`, then
/// `openat(O_CREAT | O_EXCL | O_NOFOLLOW)` for each file — each step is
/// atomic, so there is no check-then-use window. Elsewhere: every component
/// is checked with `symlink_metadata` and the canonical dir must stay below
/// `cwd`; files are created exclusively (an existing link fails), but a
/// parent swapped between the check and the open is a residual race.
struct AttachmentDir {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    #[cfg(not(unix))]
    dir: PathBuf,
}

#[cfg(unix)]
mod nofollow {
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    fn c_name(name: &std::ffi::OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: a fresh descriptor this process owns from now on.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    const DIR_FLAGS: libc::c_int =
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

    /// Open a directory, refusing a symlink as its last component.
    pub fn open_dir(path: &Path) -> io::Result<OwnedFd> {
        let path = c_name(path.as_os_str())?;
        // SAFETY: a valid NUL-terminated path.
        owned(unsafe { libc::open(path.as_ptr(), DIR_FLAGS) })
    }

    /// Open (creating it first when missing) the directory `name` in
    /// `parent`, never through a symlink.
    pub fn sub_dir(parent: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
        let name = c_name(name.as_ref())?;
        // SAFETY: valid fd and NUL-terminated name.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        // SAFETY: as above.
        owned(unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), DIR_FLAGS) })
    }

    /// Create `name` in `dir`: exclusive, never through a symlink.
    pub fn create_file(dir: &OwnedFd, name: &str) -> io::Result<std::fs::File> {
        let name = c_name(name.as_ref())?;
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: valid fd and NUL-terminated name; mode as a C variadic int.
        let fd =
            unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o644 as libc::c_uint) };
        owned(fd).map(std::fs::File::from)
    }
}

impl AttachmentDir {
    #[cfg(unix)]
    fn open(cwd: &Path, session_id: &str) -> Result<Self, String> {
        let id = validate_session_id(session_id)?;
        let refuse = |what: &str, e: std::io::Error| {
            format!("attachments: {what} is not a real directory ({e})")
        };
        let root = nofollow::open_dir(cwd).map_err(|e| refuse("the working dir", e))?;
        let parent =
            nofollow::sub_dir(&root, "attachments").map_err(|e| refuse("attachments", e))?;
        let fd = nofollow::sub_dir(&parent, &id).map_err(|e| refuse("attachments/<id>", e))?;
        Ok(Self { fd })
    }

    #[cfg(unix)]
    fn create(&self, name: &str) -> std::io::Result<std::fs::File> {
        nofollow::create_file(&self.fd, name)
    }

    #[cfg(not(unix))]
    fn open(cwd: &Path, session_id: &str) -> Result<Self, String> {
        let dir = attachments_dir(cwd, session_id)?;
        for part in [cwd.join("attachments"), dir.clone()] {
            ensure_real_dir(&part).map_err(|e| format!("attachments: {e}"))?;
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("create attachments dir: {e}"))?;
        for part in [cwd.join("attachments"), dir.clone()] {
            ensure_real_dir(&part).map_err(|e| format!("attachments: {e}"))?;
        }
        let real_cwd = cwd
            .canonicalize()
            .map_err(|e| format!("attachments: {e}"))?;
        let real_dir = dir
            .canonicalize()
            .map_err(|e| format!("attachments: {e}"))?;
        if !real_dir.starts_with(&real_cwd) || real_dir == real_cwd {
            return Err("attachments dir escapes the working directory".to_string());
        }
        Ok(Self { dir: real_dir })
    }

    #[cfg(not(unix))]
    fn create(&self, name: &str) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.dir.join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_manager::io::{Origin, Spend};
    use base64::Engine;

    /// A fresh temp dir, removed on drop.
    struct TempDir(PathBuf);
    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tempdir() -> TempDir {
        let dir = std::env::temp_dir().join(format!("app-ly-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    const ID: &str = "0b7e6f2a-1c3d-4e5f-8a9b-0c1d2e3f4a5b";

    #[test]
    fn session_ids_must_be_canonical_uuids() {
        assert!(validate_session_id(ID).is_ok());
        for bad in [
            "",
            "..",
            "../x",
            "0B7E6F2A-1C3D-4E5F-8A9B-0C1D2E3F4A5B",
            "{0b7e6f2a-1c3d-4e5f-8a9b-0c1d2e3f4a5b}",
            "0b7e6f2a1c3d4e5f8a9b0c1d2e3f4a5b",
            "urn:uuid:0b7e6f2a-1c3d-4e5f-8a9b-0c1d2e3f4a5b",
            "0b7e6f2a-1c3d-4e5f-8a9b-0c1d2e3f4a5b/..",
            "a/b",
        ] {
            assert!(validate_session_id(bad).is_err(), "{bad:?}");
            assert!(session_dir(Path::new("/data"), bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            session_dir(Path::new("/data"), ID).unwrap(),
            PathBuf::from(format!("/data/agent/sessions/{ID}"))
        );
        assert_eq!(
            session_config_dir(Path::new("/data"), ID).unwrap(),
            PathBuf::from(format!("/data/agent/sessions/{ID}/config"))
        );
        assert!(attachments_dir(Path::new("/w"), "../../etc").is_err());
    }

    fn usage(used: u64, input: u64, subagent: bool) -> AgentEvent {
        AgentEvent::UsageUpdate {
            used,
            size: 200_000,
            cost: Some(agent_manager::io::Cost {
                amount: 0.5,
                currency: "USD".into(),
            }),
            model: None,
            spend: Some(Spend {
                input,
                output: 2,
                thinking: 1,
                cache_read: 3,
                cache_creation: 4,
            }),
            origin: Origin {
                parent_tool_use_id: subagent.then(|| "tool-1".to_string()),
                ..Default::default()
            },
        }
    }

    #[test]
    fn usage_totals_sum_spend_and_keep_the_last_level() {
        let mut totals = UsageTotals::default();
        assert!(totals.apply(&usage(100, 10, false)));
        assert!(totals.apply(&usage(999, 5, true)));
        assert_eq!(totals.input, 15);
        assert_eq!(totals.cache_write, 8);
        assert_eq!(totals.used, 100, "a subagent never moves occupancy");
        assert_eq!(totals.size, 200_000);
        assert!((totals.cost - 1.0).abs() < 1e-9);
        assert_eq!(totals.currency.as_deref(), Some("USD"));
        assert!(!totals.apply(&AgentEvent::Compacted));
    }

    fn stored(id: &str, updated_at: u64) -> StoredSession {
        StoredSession {
            id: id.into(),
            harness: "opencode".into(),
            name: "opencode".into(),
            isolate: Value::Bool(false),
            instructions: Some("secret plan".into()),
            owner: "main".into(),
            created_at: 1,
            updated_at,
            ..Default::default()
        }
    }

    #[test]
    fn history_lists_and_deletes_on_a_temp_dir() {
        let tmp = tempdir();
        let root = tmp.path();
        let other = "1b7e6f2a-1c3d-4e5f-8a9b-0c1d2e3f4a5b";
        for (id, updated) in [(ID, 5), (other, 9)] {
            let dir = session_dir(root, id).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            write_sidecar(&dir, &stored(id, updated)).unwrap();
        }
        // Noise that must be skipped.
        std::fs::create_dir_all(sessions_root(root).join("not-an-id")).unwrap();
        std::fs::create_dir_all(sessions_root(root).join(ID.to_uppercase())).unwrap();

        let listed = list_stored(root);
        assert_eq!(
            listed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![other, ID]
        );
        let public = listed[0].public_value(true);
        assert_eq!(public["live"], true);
        assert_eq!(public["sessionId"], other);
        assert!(public.get("instructions").is_none());
        assert_eq!(
            read_sidecar(root, ID).unwrap().instructions.as_deref(),
            Some("secret plan")
        );

        assert!(delete_stored(root, ID).unwrap());
        assert!(!delete_stored(root, ID).unwrap());
        assert!(delete_stored(root, "../x").is_err());
        assert_eq!(list_stored(root).len(), 1);
        // A late writer does not resurrect a deleted session.
        assert!(write_sidecar(&session_dir(root, ID).unwrap(), &stored(ID, 1)).is_err());
        assert!(!session_dir(root, ID).unwrap().exists());
    }

    #[test]
    fn recording_round_trips_events_and_meta() {
        let tmp = tempdir();
        let root = tmp.path();
        let mut meta = stored(ID, 0);
        meta.created_at = 0;
        let config = session_config_dir(root, ID).unwrap();
        let mut rec = Recording::open(root, meta, Path::new("/w"), "opencode", &config).unwrap();
        rec.record(&AgentEvent::SessionStarted {
            session_id: Some("ses_1".into()),
            model: None,
            mode: None,
            tools: vec![],
            agents: vec![],
        });
        rec.record(&AgentEvent::UserMessageChunk {
            content: Content::text("\n  Fix the build please\nmore"),
            message_id: None,
        });
        rec.record(&usage(50, 7, false));
        rec.record(&AgentEvent::TurnEnded {
            stop_reason: Default::default(),
            error: None,
        });
        rec.finish();

        let meta = read_sidecar(root, ID).unwrap();
        assert_eq!(meta.harness_session_id.as_deref(), Some("ses_1"));
        assert_eq!(meta.title.as_deref(), Some("Fix the build please"));
        assert_eq!(meta.usage.input, 7);
        assert!(meta.created_at > 0);
        assert_eq!(read_transcript(root, ID).unwrap().len(), 4);

        // A resume appends to the same transcript.
        let rec = Recording::open(root, meta, Path::new("/w"), "opencode", &config).unwrap();
        rec.finish();
        assert_eq!(read_transcript(root, ID).unwrap().len(), 4);
        assert!(read_transcript(root, "nope").is_err());
    }

    fn attachment(name: &str, mime: &str, bytes: &[u8]) -> Attachment {
        Attachment {
            name: name.into(),
            mime: Some(mime.into()),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn attachment_caps_are_enforced() {
        let too_many: Vec<_> = (0..=MAX_ATTACHMENT_FILES)
            .map(|i| attachment(&format!("f{i}"), "text/plain", b"x"))
            .collect();
        assert!(decode_attachments(&too_many)
            .unwrap_err()
            .contains("too many"));

        let big = vec![0u8; MAX_ATTACHMENT_BYTES / 2 + 1];
        let two = [
            attachment("a.bin", "application/octet-stream", &big),
            attachment("b.bin", "application/octet-stream", &big),
        ];
        assert!(decode_attachments(&two).unwrap_err().contains("exceed"));
        assert!(decode_attachments(&two[..1]).is_ok());
        let huge = Attachment {
            name: "h".into(),
            mime: None,
            data: "A".repeat(MAX_ATTACHMENT_BYTES * 2),
        };
        assert!(decode_attachments(&[huge]).unwrap_err().contains("exceed"));
        let bad = Attachment {
            name: "x".into(),
            mime: None,
            data: "***".into(),
        };
        assert!(decode_attachments(&[bad]).unwrap_err().contains("base64"));
    }

    #[test]
    fn file_names_are_sanitized() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("C:\\x\\.env"), "env");
        assert_eq!(sanitize_file_name("..."), "file");
        assert_eq!(sanitize_file_name("a b?.png"), "a b_.png");
        let long = format!("{}.txt", "n".repeat(300));
        let cleaned = sanitize_file_name(&long);
        assert_eq!(cleaned.len(), 100);
        assert!(cleaned.ends_with(".txt"));
    }

    #[test]
    fn attachments_are_written_and_noted() {
        let tmp = tempdir();
        let cwd = tmp.path();
        let files = [
            attachment("shot.png", "image/png", b"\x89PNG"),
            attachment("../notes.txt", "text/plain", b"hi"),
            attachment("notes.txt", "text/plain", b"again"),
        ];
        let content = prompt_content("look", &files, cwd, ID, false).unwrap();
        assert_eq!(content.len(), 1);
        let text = content[0].as_text().unwrap();
        assert!(text.starts_with("look\n\n[Attached files"));
        assert!(text.contains(&format!("attachments/{ID}/shot.png (image/png, 4 bytes)")));
        assert!(text.contains(&format!("attachments/{ID}/notes-1.txt")));
        let dir = attachments_dir(cwd, ID).unwrap();
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"hi");

        let content = prompt_content("", &files[..2], cwd, ID, true).unwrap();
        assert_eq!(content.len(), 3);
        assert!(matches!(content[1], Content::Image { .. }));
        assert!(matches!(content[2], Content::ResourceLink { .. }));

        assert!(delete_attachments(cwd, ID).unwrap());
        assert!(!dir.exists());
        // No files: plain text, nothing written.
        assert_eq!(
            prompt_content("x", &[], cwd, ID, true).unwrap(),
            vec![Content::text("x")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn planted_attachment_symlinks_are_not_followed() {
        let tmp = tempdir();
        let outside = tempdir();
        let cwd = tmp.path();
        std::os::unix::fs::symlink(outside.path(), cwd.join("attachments")).unwrap();
        let files = [attachment("a.txt", "text/plain", b"x")];
        assert!(prompt_content("t", &files, cwd, ID, false).is_err());
        assert!(!delete_attachments(cwd, ID).unwrap());
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn windows_device_names_and_trailing_dots_are_renamed() {
        for (name, want) in [
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("COM1.log", "_COM1.log"),
            ("lpt9", "_lpt9"),
            ("aux .txt", "_aux .txt"),
            ("Prn", "_Prn"),
            ("report.", "report"),
            ("notes.txt. . ", "notes.txt"),
            ("CON.", "_CON"),
        ] {
            assert_eq!(sanitize_file_name(name), want, "{name:?}");
        }
        // Not device names.
        for name in ["console.txt", "COM10", "LPT0.txt", "nullable", "con_x"] {
            assert_eq!(sanitize_file_name(name), name, "{name:?}");
        }
        let long = format!("{}.", "n".repeat(300));
        let cleaned = sanitize_file_name(&long);
        assert!(cleaned.len() <= 100 && !cleaned.ends_with('.'));
    }

    #[test]
    fn resource_link_uris_are_percent_encoded() {
        #[cfg(unix)]
        {
            assert_eq!(
                file_uri(Path::new("/w/attachments/a b#1?%.txt")),
                "file:///w/attachments/a%20b%231%3F%25.txt"
            );
            assert_eq!(file_uri(Path::new("/w/é.txt")), "file:///w/%C3%A9.txt");
        }
        #[cfg(windows)]
        assert_eq!(
            file_uri(Path::new(r"C:\w\a b.txt")),
            "file:///C:/w/a%20b.txt"
        );
    }

    #[test]
    fn resource_links_use_the_encoded_uri() {
        let tmp = tempdir();
        let cwd = tmp.path().join("work dir");
        std::fs::create_dir_all(&cwd).unwrap();
        let files = [attachment("my notes.txt", "text/plain", b"x")];
        let content = prompt_content("", &files, &cwd, ID, true).unwrap();
        let Content::ResourceLink { uri, .. } = &content[1] else {
            panic!("expected a resource link");
        };
        assert!(uri.starts_with("file://"));
        assert!(!uri.contains(' '), "{uri}");
        assert!(uri.ends_with("/my%20notes.txt"), "{uri}");
    }

    #[test]
    fn the_total_encoded_size_is_capped_before_decoding() {
        // Each file under the per-file check, the sum over the cap: refused
        // even though the data is not valid base64 (never decoded).
        let part = "*".repeat(MAX_ATTACHMENT_ENCODED / 3 + 1);
        let files: Vec<Attachment> = (0..4)
            .map(|i| Attachment {
                name: format!("f{i}"),
                mime: None,
                data: part.clone(),
            })
            .collect();
        assert!(decode_attachments(&files).unwrap_err().contains("exceed"));
        // Exactly the decoded cap still fits.
        let max = vec![0u8; MAX_ATTACHMENT_BYTES];
        assert!(decode_attachments(&[attachment("m", "application/octet-stream", &max)]).is_ok());
    }

    #[test]
    fn work_dir_and_permission_mode_round_trip_in_the_sidecar() {
        let tmp = tempdir();
        let root = tmp.path();
        let mut meta = stored(ID, 0);
        meta.permission_mode = Some("read-only".into());
        meta.work_dir = Some(format!("agent/work-isolated/codex/{ID}"));
        let config = session_config_dir(root, ID).unwrap();
        let mut rec = Recording::open(root, meta, Path::new("/w"), "codex", &config).unwrap();
        rec.set_permission_mode(Some("workspace-write".into()));
        let read = read_sidecar(root, ID).unwrap();
        assert_eq!(read.permission_mode.as_deref(), Some("workspace-write"));
        assert_eq!(read.work_dir, rec.meta.work_dir);
        rec.finish();
        assert!(read.public_value(false).get("workDir").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn sandbox_dirs_are_scrubbed_of_links_before_unconfined_writes() {
        let tmp = tempdir();
        let outside = tempdir();
        let victim = outside.path().join("zshrc");
        std::fs::write(&victim, b"precious").unwrap();
        let config = tmp.path().join("config");
        std::fs::create_dir_all(config.join(".claude/projects")).unwrap();
        std::fs::write(config.join(".claude/projects/conv.jsonl"), b"{}").unwrap();
        std::fs::write(config.join("settings.json"), b"{}").unwrap();
        // What a confined run could plant.
        std::os::unix::fs::symlink(&victim, config.join("CLAUDE.md")).unwrap();
        std::os::unix::fs::symlink(outside.path(), config.join(".claude/hooks")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", config.join("dangling")).unwrap();
        std::fs::hard_link(&victim, config.join(".claude.json")).unwrap();

        let mut removed = scrub_sandbox_dir(&config).unwrap();
        removed.sort();
        assert_eq!(removed.len(), 4, "{removed:?}");
        for gone in ["CLAUDE.md", ".claude/hooks", "dangling", ".claude.json"] {
            assert!(
                std::fs::symlink_metadata(config.join(gone)).is_err(),
                "{gone}"
            );
        }
        // The real content stays; the targets are untouched.
        assert!(config.join(".claude/projects/conv.jsonl").is_file());
        assert!(config.join("settings.json").is_file());
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert!(outside.path().is_dir());
        // An unconfined write now lands in the dir, not the victim.
        std::fs::write(config.join("CLAUDE.md"), b"instructions").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");

        // A linked dir itself is refused; a missing one is fine.
        let link = tmp.path().join("linked");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        assert!(scrub_sandbox_dir(&link).is_err());
        assert!(ensure_real_dir(&link).is_err());
        assert!(scrub_sandbox_dir(&tmp.path().join("missing"))
            .unwrap()
            .is_empty());
        assert!(ensure_real_dir(&tmp.path().join("missing")).is_ok());
        assert!(ensure_real_dir(&config).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn attachments_never_write_through_links_inside_the_session_dir() {
        let tmp = tempdir();
        let outside = tempdir();
        let cwd = tmp.path();
        let files = [attachment("a.txt", "text/plain", b"new")];
        // A planted file link: the write goes beside it, not through it.
        let dir = attachments_dir(cwd, ID).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, b"precious").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("a.txt")).unwrap();
        let content = prompt_content("t", &files, cwd, ID, false).unwrap();
        assert!(content[0].as_text().unwrap().contains("a-1.txt"));
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert_eq!(std::fs::read(dir.join("a-1.txt")).unwrap(), b"new");
        // A planted dir link in place of attachments/<id>: refused.
        std::fs::remove_dir_all(cwd.join("attachments")).unwrap();
        std::fs::create_dir_all(cwd.join("attachments")).unwrap();
        std::os::unix::fs::symlink(outside.path(), &dir).unwrap();
        let err = prompt_content("t", &files, cwd, ID, false).unwrap_err();
        assert!(err.contains("not a real directory"), "{err}");
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    }
}
