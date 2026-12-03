use crate::config::PopupPolicy;
use chrono::Local;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::webview::{NewWindowFeatures, NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, State, Url, WebviewUrl,
    WebviewWindowBuilder,
};

#[derive(Clone)]
pub struct ShellState {
    pub data_root: PathBuf,
}

fn validate_filename(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return Err("invalid file name".into());
    }
    Ok(())
}

fn data_file_path(state: &ShellState, name: &str) -> Result<PathBuf, String> {
    validate_filename(name)?;
    let path = state.data_root.join(name);
    if !path.starts_with(&state.data_root) {
        return Err("path escape".into());
    }
    Ok(path)
}

pub fn save_file(state: &ShellState, name: &str, contents: &str) -> Result<(), String> {
    let path = data_file_path(state, name)?;
    std::fs::write(path, contents).map_err(|e| format!("write file: {e}"))
}

pub fn read_file(state: &ShellState, name: &str) -> Result<String, String> {
    let path = data_file_path(state, name)?;
    std::fs::read_to_string(path).map_err(|e| format!("read file: {e}"))
}

pub fn delete_file(state: &ShellState, name: &str) -> Result<(), String> {
    let path = data_file_path(state, name)?;
    std::fs::remove_file(path).map_err(|e| format!("delete file: {e}"))
}

#[tauri::command]
pub fn shell_save_file(
    state: State<'_, ShellState>,
    name: String,
    contents: String,
) -> Result<(), String> {
    save_file(&state, &name, &contents)
}

#[tauri::command]
pub fn shell_read_file(state: State<'_, ShellState>, name: String) -> Result<String, String> {
    read_file(&state, &name)
}

#[tauri::command]
pub fn shell_delete_file(state: State<'_, ShellState>, name: String) -> Result<(), String> {
    delete_file(&state, &name)
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_rename_file(
    state: State<'_, ShellState>,
    name: String,
    new_name: String,
) -> Result<(), String> {
    let from = data_file_path(&state, &name)?;
    let to = data_file_path(&state, &new_name)?;
    std::fs::rename(from, to).map_err(|e| format!("rename file: {e}"))
}

fn require_exists(path: &std::path::Path) -> Result<(), String> {
    if path.exists() {
        Ok(())
    } else {
        Err("file not found".into())
    }
}

/// "Open"/"reveal" have no cross-platform API in std — shell out to each
/// platform's own file-opener rather than pull in a plugin for two verbs.
#[cfg(target_os = "macos")]
fn open_path(path: &std::path::Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("open file: {e}"))
}

#[cfg(target_os = "macos")]
fn reveal_path(path: &std::path::Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("reveal file: {e}"))
}

/// `ShellExecuteW` with the "open" verb: the file goes to its registered
/// handler directly, never through `cmd.exe`, so no character in its name
/// is interpreted by a shell (`cmd /C start` would expand `%VAR%` and treat
/// `&`, `|`, `^` as operators in an unquoted path). Declared here rather
/// than through a bindings crate: shell32 ships with every Windows.
#[cfg(target_os = "windows")]
fn open_path(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;

    let wide = |text: &std::ffi::OsStr| -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    };
    let verb = wide(std::ffi::OsStr::new("open"));
    let file = wide(path.as_os_str());
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive
    // the call; the null pointers are the documented "none" values.
    let result = unsafe {
        ShellExecuteW(
            0,
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success; anything else is an error code.
    if result > 32 {
        Ok(())
    } else {
        Err(format!("open file: ShellExecuteW error {result}"))
    }
}

#[cfg(target_os = "windows")]
fn reveal_path(path: &std::path::Path) -> Result<(), String> {
    std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("reveal file: {e}"))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn open_path(path: &std::path::Path) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("open file: {e}"))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn reveal_path(path: &std::path::Path) -> Result<(), String> {
    // No universal "select in file manager" verb on Linux; open the enclosing folder instead.
    let dir = path.parent().unwrap_or(path);
    std::process::Command::new("xdg-open")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("reveal file: {e}"))
}

/// Extensions `openFile` hands to the OS: inert documents, images and media
/// whose default handlers display content rather than run it. Everything
/// else is refused — scripts and executables (`bat`, `cmd`, `ps1`, `vbs`,
/// `js`, `hta`, `exe`, `msi`, `lnk`, `url`, `sh`, `command`, `terminal`,
/// `app`, `jar`, `py`, ...) would turn a page-written file into code
/// execution as the user. Also refused, deliberately: `html`/`htm`/`xhtml`/
/// `svg`/`xml` (script-capable; they open in the default browser as a
/// `file://` page whose content the app page wrote, and some browsers or
/// handlers let such a page read sibling local files), legacy and macro
/// Office formats (`doc`, `xls`, `ppt`, `docm`, `xlsm`, ...) and `rtf`
/// (embedded objects). Open such content in `shell.openWindow` instead.
const OPENABLE_EXTENSIONS: &[&str] = &[
    // text and data
    "txt", "md", "markdown", "csv", "tsv", "json", "log",
    // documents (macro-free formats)
    "pdf", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", // images
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "avif",
    // audio and video
    "mp3", "wav", "m4a", "aac", "ogg", "oga", "flac", "mp4", "m4v", "mov", "webm", "ogv",
];

/// Characters refused in an `openFile` name: shell and `cmd.exe`
/// metacharacters (operators, `%VAR%` / `!VAR!` expansion, quoting,
/// command substitution), Windows alternate data streams (`:`) and
/// wildcards. No opener here goes through a shell any more; this is the
/// second layer in case one ever does. Spaces and parentheses stay legal.
const OPEN_FILE_FORBIDDEN_CHARS: &[char] = &[
    '&', '|', '<', '>', '^', '%', '!', ';', '`', '$', '"', '\'', ':', '*', '?', '{', '}',
];

/// Whether `openFile` may hand `name` to the OS opener: [`validate_filename`]
/// rules plus an inert extension (case-insensitive) and no shell
/// metacharacters, control characters, leading `-`/`.` or trailing dot/space
/// (Windows drops those, so `x.bat.` would run as `x.bat`).
pub fn validate_openable(name: &str) -> Result<(), String> {
    validate_filename(name)?;
    if name
        .chars()
        .any(|c| c.is_control() || OPEN_FILE_FORBIDDEN_CHARS.contains(&c))
        || name.starts_with('-')
        || name.starts_with('.')
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return Err("openFile: file name contains characters that are not allowed".into());
    }
    let extension = std::path::Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    match extension {
        Some(ext) if OPENABLE_EXTENSIONS.contains(&ext.as_str()) => Ok(()),
        _ => Err(format!(
            "openFile: only document, image and media files can be opened ({})",
            OPENABLE_EXTENSIONS.join(", ")
        )),
    }
}

#[tauri::command]
pub fn shell_open_file(state: State<'_, ShellState>, name: String) -> Result<(), String> {
    validate_openable(&name)?;
    let path = data_file_path(&state, &name)?;
    require_exists(&path)?;
    if !path.is_file() {
        return Err("openFile: not a file".into());
    }
    open_path(&path)
}

#[cfg(test)]
mod open_file_tests {
    use super::validate_openable;

    #[test]
    fn inert_documents_may_be_opened() {
        for name in [
            "note.txt",
            "Report 2026.PDF",
            "photo.jpeg",
            "data.csv",
            "slides.pptx",
            "clip.mp4",
            "my notes.md",
        ] {
            assert!(validate_openable(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn scripts_executables_and_active_content_are_refused() {
        for name in [
            "x.bat",
            "x.cmd",
            "x.com",
            "x.exe",
            "x.msi",
            "x.ps1",
            "x.vbs",
            "x.js",
            "x.jse",
            "x.wsf",
            "x.hta",
            "x.lnk",
            "x.scr",
            "x.app",
            "x.command",
            "x.terminal",
            "x.tool",
            "x.sh",
            "x.py",
            "x.rb",
            "x.pl",
            "x.jar",
            "x.url",
            "x.webloc",
            "x.html",
            "x.htm",
            "x.svg",
            "x.xml",
            "x.docm",
            "x.xls",
            "x.rtf",
            "x.desktop",
            "x.BAT",
            "x.Ps1",
        ] {
            assert!(validate_openable(name).is_err(), "{name}");
        }
    }

    #[test]
    fn names_without_an_extension_or_with_tricks_are_refused() {
        for name in [
            "README",
            "x.txt.bat",
            "x.bat.",
            "x.txt ",
            "a&calc.txt",
            "a|b.txt",
            "%COMSPEC%.txt",
            "x.txt:stream",
            "a^b.txt",
            "-flag.txt",
            ".hidden.txt",
            "a\nb.txt",
            "a/b.txt",
            "../x.txt",
            "",
        ] {
            assert!(validate_openable(name).is_err(), "{name:?}");
        }
        // Parentheses and spaces are ordinary in document names.
        assert!(validate_openable("report (1).pdf").is_ok());
    }
}

#[tauri::command]
pub fn shell_open_file_location(state: State<'_, ShellState>, name: String) -> Result<(), String> {
    let path = data_file_path(&state, &name)?;
    require_exists(&path)?;
    reveal_path(&path)
}

#[tauri::command]
pub fn shell_log(
    state: State<'_, ShellState>,
    message: String,
    level: Option<String>,
) -> Result<(), String> {
    use crate::agent::security::sanitize_log_line;
    let level = sanitize_log_line(level.as_deref().unwrap_or("info"));
    let log_path = state.data_root.join("logs/shell.log");
    let line = format!(
        "{} [{}] {}\n",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        level,
        sanitize_log_line(&message)
    );

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|e| format!("open log: {e}"))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("write log: {e}"))
}

#[tauri::command]
pub fn shell_notify(title: String, body: String) -> Result<(), String> {
    notify_rust::Notification::new()
        .summary(&title)
        .body(&body)
        .show()
        .map(|_| ())
        .map_err(|e| format!("notify: {e}"))
}

#[derive(Debug, Serialize, Default)]
pub struct WindowPosition {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Serialize, Default)]
pub struct WindowSize {
    pub width: u32,
    pub height: u32,
}

/// Origins (`scheme://host`, no port) the `shell://` protocol is served
/// from. WebKit (macOS, Linux) loads custom schemes as-is; WebView2
/// (Windows) maps them to `http://<scheme>.localhost` (`https://` with
/// Tauri's `use_https_scheme`, listed too).
pub const SHELL_ORIGINS: &[&str] = if cfg!(windows) {
    &["http://shell.localhost", "https://shell.localhost"]
} else {
    &["shell://localhost"]
};

/// Whether `url` is app content served by the `shell://` handler: scheme and
/// host match one of [`SHELL_ORIGINS`] exactly and there is no explicit
/// port (so `http://shell.localhost:8080`, a loopback listener, is not).
pub fn is_shell_origin(url: &Url) -> bool {
    if url.port().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let origin = format!("{}://{}", url.scheme(), host);
    SHELL_ORIGINS.contains(&origin.as_str())
}

#[cfg(test)]
mod shell_origin_tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn agent_windows_are_not_targetable() {
        assert!(ensure_targetable_window("agent-1234").is_err());
        assert!(ensure_targetable_window("agent-").is_err());
        assert!(ensure_targetable_window("main").is_ok());
        assert!(ensure_targetable_window("shell-window-1").is_ok());
    }

    #[test]
    fn main_may_navigate_only_to_app_content_or_blank() {
        let shell = format!("{}/page.html", SHELL_ORIGINS[0]);
        assert!(main_navigation_allowed(&url(&shell)));
        assert!(main_navigation_allowed(&url("about:blank")));
        assert!(!main_navigation_allowed(&url("https://example.com/")));
        assert!(!main_navigation_allowed(&url(
            "http://shell.localhost:3000/"
        )));
        assert!(!main_navigation_allowed(&url("data:text/html,x")));
        assert!(!main_navigation_allowed(&url("file:///C:/x.html")));
    }

    #[test]
    fn only_the_platform_shell_origin_counts() {
        #[cfg(not(windows))]
        {
            assert!(is_shell_origin(&url("shell://localhost/")));
            assert!(is_shell_origin(&url("shell://localhost/sub/page.html?x#y")));
            assert!(!is_shell_origin(&url("http://shell.localhost/")));
        }
        #[cfg(windows)]
        {
            assert!(is_shell_origin(&url("http://shell.localhost/")));
            assert!(is_shell_origin(&url("https://shell.localhost/index.html")));
            assert!(!is_shell_origin(&url("shell://localhost/")));
        }
        for other in [
            "shell://localhost:8080/",
            "http://shell.localhost:8080/",
            "https://shell.localhost:1/",
            "shell://evil/",
            "http://localhost/",
            "https://example.com/",
            "http://shell.localhost.evil.com/",
            "about:blank",
            "data:text/html,hi",
            "file:///etc/passwd",
        ] {
            assert!(!is_shell_origin(&url(other)), "{other}");
        }
    }
}

fn main_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "main window not found".into())
}

#[tauri::command]
pub fn shell_get_window_position(app: AppHandle) -> Result<WindowPosition, String> {
    let window = main_window(&app)?;
    let position = window
        .outer_position()
        .map_err(|e| format!("get window position: {e}"))?;
    Ok(WindowPosition {
        x: position.x,
        y: position.y,
    })
}

#[tauri::command]
pub fn shell_set_window_position(app: AppHandle, x: i32, y: i32) -> Result<(), String> {
    let window = main_window(&app)?;
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|e| format!("set window position: {e}"))
}

#[tauri::command]
pub fn shell_get_window_size(app: AppHandle) -> Result<WindowSize, String> {
    let window = main_window(&app)?;
    let size = window
        .inner_size()
        .map_err(|e| format!("get window size: {e}"))?;
    Ok(WindowSize {
        width: size.width,
        height: size.height,
    })
}

#[tauri::command]
pub fn shell_set_window_size(app: AppHandle, width: u32, height: u32) -> Result<(), String> {
    let window = main_window(&app)?;
    window
        .set_size(PhysicalSize::new(width, height))
        .map_err(|e| format!("set window size: {e}"))
}

#[tauri::command]
pub fn shell_minimize_window(app: AppHandle) -> Result<(), String> {
    let window = main_window(&app)?;
    window
        .minimize()
        .map_err(|e| format!("minimize window: {e}"))
}

#[derive(Debug, Serialize)]
pub struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Serialize)]
pub struct ScreenSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Serialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Serialize)]
pub struct ShellScreen {
    pub name: Option<String>,
    pub size: ScreenSize,
    pub position: ScreenPoint,
    #[serde(rename = "workArea")]
    pub work_area: ScreenRect,
    #[serde(rename = "scaleFactor")]
    pub scale_factor: f64,
    #[serde(rename = "isPrimary")]
    pub is_primary: bool,
    #[serde(rename = "isCurrent")]
    pub is_current: bool,
}

#[derive(Debug, Serialize)]
pub struct ScreensInfo {
    pub screens: Vec<ShellScreen>,
    #[serde(rename = "primaryIndex")]
    pub primary_index: Option<usize>,
    #[serde(rename = "currentIndex")]
    pub current_index: Option<usize>,
}

fn monitors_equal(a: &Monitor, b: &Monitor) -> bool {
    a.name() == b.name()
        && a.size().width == b.size().width
        && a.size().height == b.size().height
        && a.position().x == b.position().x
        && a.position().y == b.position().y
        && a.scale_factor() == b.scale_factor()
}

fn monitor_to_screen(monitor: &Monitor, is_primary: bool, is_current: bool) -> ShellScreen {
    let size = monitor.size();
    let position = monitor.position();
    let work_area = monitor.work_area();

    ShellScreen {
        name: monitor.name().cloned(),
        size: ScreenSize {
            width: size.width,
            height: size.height,
        },
        position: ScreenPoint {
            x: position.x,
            y: position.y,
        },
        work_area: ScreenRect {
            x: work_area.position.x,
            y: work_area.position.y,
            width: work_area.size.width,
            height: work_area.size.height,
        },
        scale_factor: monitor.scale_factor(),
        is_primary,
        is_current,
    }
}

#[tauri::command]
pub fn shell_get_screens(app: AppHandle) -> Result<ScreensInfo, String> {
    let monitors = app
        .available_monitors()
        .map_err(|e| format!("list screens: {e}"))?;
    let primary = app
        .primary_monitor()
        .map_err(|e| format!("get primary screen: {e}"))?;
    let current = main_window(&app)?
        .current_monitor()
        .map_err(|e| format!("get current screen: {e}"))?;

    let screens = monitors
        .iter()
        .map(|monitor| {
            let is_primary = primary
                .as_ref()
                .is_some_and(|primary| monitors_equal(primary, monitor));
            let is_current = current
                .as_ref()
                .is_some_and(|current| monitors_equal(current, monitor));
            monitor_to_screen(monitor, is_primary, is_current)
        })
        .collect::<Vec<_>>();

    Ok(ScreensInfo {
        primary_index: screens.iter().position(|screen| screen.is_primary),
        current_index: screens.iter().position(|screen| screen.is_current),
        screens,
    })
}

#[tauri::command]
pub fn shell_get_screen_at(app: AppHandle, x: f64, y: f64) -> Result<ShellScreen, String> {
    let monitor = app
        .monitor_from_point(x, y)
        .map_err(|e| format!("get screen at point: {e}"))?
        .ok_or_else(|| format!("no screen at ({x}, {y})"))?;
    let primary = app
        .primary_monitor()
        .map_err(|e| format!("get primary screen: {e}"))?;
    let current = main_window(&app)?
        .current_monitor()
        .map_err(|e| format!("get current screen: {e}"))?;

    Ok(monitor_to_screen(
        &monitor,
        primary
            .as_ref()
            .is_some_and(|primary| monitors_equal(primary, &monitor)),
        current
            .as_ref()
            .is_some_and(|current| monitors_equal(current, &monitor)),
    ))
}

#[derive(Debug, Serialize)]
pub struct FetchResponse {
    pub ok: bool,
    pub status: u16,
    #[serde(rename = "statusText")]
    pub status_text: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// Optional bounds for [`fetch_with_limits`]. `shell.fetch` runs under
/// [`shell_fetch_limits`]; [`fetch`] (CLI) under none; callers acting for
/// less-trusted parties (e.g. an external agent fetching private hosts) pick
/// their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchLimits {
    /// Whole-request timeout (connect + headers + body).
    pub timeout: Option<std::time::Duration>,
    /// Largest response body accepted; a larger one fails the request.
    pub max_body_bytes: Option<usize>,
}

pub async fn fetch(
    url: String,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<FetchResponse, String> {
    fetch_with_limits(url, method, headers, body, FetchLimits::default()).await
}

/// [`fetch`] with optional [`FetchLimits`]. With no limits it behaves exactly
/// like `fetch`. With `max_body_bytes` the body is read in chunks and decoded
/// as UTF-8 (lossy) rather than by the response's declared charset.
pub async fn fetch_with_limits(
    url: String,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
    limits: FetchLimits,
) -> Result<FetchResponse, String> {
    match limits.timeout {
        Some(timeout) => tokio::time::timeout(
            timeout,
            fetch_inner(url, method, headers, body, limits.max_body_bytes),
        )
        .await
        .map_err(|_| format!("request timed out after {}ms", timeout.as_millis()))?,
        None => fetch_inner(url, method, headers, body, limits.max_body_bytes).await,
    }
}

async fn fetch_inner(
    url: String,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
    max_body_bytes: Option<usize>,
) -> Result<FetchResponse, String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("only http and https URLs are allowed".into());
    }

    let method = method.unwrap_or_else(|| "GET".to_string());
    let client = reqwest::Client::new();
    let mut request = match method.to_uppercase().as_str() {
        "GET" => client.get(&url),
        "POST" => client.post(&url),
        "PUT" => client.put(&url),
        "PATCH" => client.patch(&url),
        "DELETE" => client.delete(&url),
        other => return Err(format!("unsupported method: {other}")),
    };

    if let Some(headers) = headers {
        let mut header_map = HeaderMap::new();
        for (key, value) in headers {
            let name = HeaderName::from_str(&key).map_err(|e| format!("invalid header: {e}"))?;
            let value =
                HeaderValue::from_str(&value).map_err(|e| format!("invalid header value: {e}"))?;
            header_map.insert(name, value);
        }
        request = request.headers(header_map);
    }

    if let Some(body) = body {
        request = request.body(body);
    }

    let response = request
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    let response_headers = response
        .headers()
        .iter()
        .map(|(key, value)| {
            (
                key.to_string(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect::<HashMap<_, _>>();
    let body = match max_body_bytes {
        None => response
            .text()
            .await
            .map_err(|e| format!("read response: {e}"))?,
        Some(max) => {
            if response
                .content_length()
                .is_some_and(|len| len > max as u64)
            {
                return Err(body_too_large(max));
            }
            let mut response = response;
            let mut bytes: Vec<u8> = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| format!("read response: {e}"))?
            {
                append_capped(&mut bytes, &chunk, max)?;
            }
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };

    Ok(FetchResponse {
        ok: status.is_success(),
        status: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("Unknown").to_string(),
        headers: response_headers,
        body,
    })
}

fn body_too_large(max: usize) -> String {
    format!("response body exceeds {max} bytes")
}

/// Appends `chunk` unless that would take `buffer` past `max` bytes.
fn append_capped(buffer: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<(), String> {
    if buffer.len().saturating_add(chunk.len()) > max {
        return Err(body_too_large(max));
    }
    buffer.extend_from_slice(chunk);
    Ok(())
}

#[cfg(test)]
mod fetch_limit_tests {
    use super::*;

    #[test]
    fn body_cap_accepts_up_to_the_limit_and_refuses_beyond() {
        let mut buffer = Vec::new();
        assert!(append_capped(&mut buffer, b"abcd", 6).is_ok());
        assert!(append_capped(&mut buffer, b"ef", 6).is_ok());
        assert_eq!(
            append_capped(&mut buffer, b"g", 6),
            Err("response body exceeds 6 bytes".into())
        );
        assert_eq!(buffer, b"abcdef");
    }

    #[test]
    fn non_http_urls_are_refused_before_any_limit() {
        let limits = FetchLimits {
            timeout: Some(std::time::Duration::from_secs(1)),
            max_body_bytes: Some(1),
        };
        let result = tauri::async_runtime::block_on(fetch_with_limits(
            "file:///etc/passwd".into(),
            None,
            None,
            None,
            limits,
        ));
        assert!(result.is_err());
    }
}

pub fn fetch_blocking(
    url: String,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<FetchResponse, String> {
    tauri::async_runtime::block_on(fetch(url, method, headers, body))
}

/// Whole-request timeout for `shell.fetch` (connect + headers + body).
pub const SHELL_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Largest response body `shell.fetch` accepts (50 MiB).
pub const SHELL_FETCH_MAX_BODY_BYTES: usize = 50 * 1024 * 1024;

/// The bounds `shell.fetch` runs under. Private, loopback and link-local
/// hosts stay reachable on purpose — talking to local services is a use
/// case of the API — so these only stop a hung or huge response from
/// tying up the app.
pub fn shell_fetch_limits() -> FetchLimits {
    FetchLimits {
        timeout: Some(SHELL_FETCH_TIMEOUT),
        max_body_bytes: Some(SHELL_FETCH_MAX_BODY_BYTES),
    }
}

#[tauri::command]
pub async fn shell_fetch(
    url: String,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<FetchResponse, String> {
    fetch_with_limits(url, method, headers, body, shell_fetch_limits()).await
}

/// The resolved `showDevMenu`, set once at startup. Off until then, so the
/// inspector stays closed if anything asks before setup ran.
static DEV_MENU_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_dev_menu_enabled(enabled: bool) {
    DEV_MENU_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn dev_menu_enabled() -> bool {
    DEV_MENU_ENABLED.load(Ordering::Relaxed)
}

fn devtools_allowed() -> Result<(), String> {
    if dev_menu_enabled() {
        Ok(())
    } else {
        Err("devtools are disabled (showDevMenu = false in app.toml)".into())
    }
}

#[cfg(test)]
mod devtools_gate_tests {
    use super::*;

    #[test]
    fn devtools_follow_show_dev_menu_and_default_off() {
        // One test owns the global, so the order is deterministic.
        assert!(devtools_allowed().is_err(), "off until startup sets it");
        set_dev_menu_enabled(true);
        assert!(devtools_allowed().is_ok());
        set_dev_menu_enabled(false);
        assert!(devtools_allowed().is_err());
    }

    #[test]
    fn shell_fetch_is_bounded() {
        let limits = shell_fetch_limits();
        assert_eq!(limits.timeout, Some(std::time::Duration::from_secs(60)));
        assert_eq!(limits.max_body_bytes, Some(50 * 1024 * 1024));
    }
}

/// Opens/closes the inspector on `main`. Refused unless `showDevMenu` is on:
/// the `devtools` Cargo feature compiles the inspector into every build, so
/// the setting is the only switch — and it must hold for page JS calling the
/// command directly, not just for the menu item and shortcuts.
#[tauri::command]
pub fn shell_toggle_devtools(app: AppHandle) -> Result<(), String> {
    devtools_allowed()?;
    let window = main_window(&app)?;
    if window.is_devtools_open() {
        window.close_devtools();
    } else {
        window.open_devtools();
    }
    Ok(())
}

static CHILD_WINDOW_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Label prefix of every managed child window — `openWindow`, popups, and
/// WebDriver's `POST /window/new`. The `child-window` capability matches it.
pub const CHILD_WINDOW_PREFIX: &str = "shell-window-";

/// Default for `openWindow`'s `popups` option: popups from a child window open
/// as further managed child windows (OAuth-style flows keep working).
pub const DEFAULT_CHILD_POPUPS: PopupPolicy = PopupPolicy::Window;

/// Default for the main window when `app.toml` has no `popups` key: external
/// links from the app open in the system browser.
pub const DEFAULT_MAIN_POPUPS: PopupPolicy = PopupPolicy::Browser;

/// Whether a popup keeps its `window.opener` link (`NewWindowResponse::Create`).
/// Not on macOS: wry 0.55 builds the popup on a copy of the opener's
/// `WKWebViewConfiguration`, which shares its `WKUserContentController` —
/// the popup's IPC would be answered by the opener's handler (under the
/// opener's label), its init scripts would pile up in the opener, and when
/// the popup closes it unregisters the shared `ipc` handler, cutting the
/// opener's own IPC. So on macOS a popup is a fresh window at the requested
/// URL instead, with `window.opener === null`.
///
/// Popups opened by the main window never keep the link either (any
/// platform): a remote page holding `window.opener` on `main` could navigate
/// the app window itself to a page of its choosing (`opener.location = ...`).
pub const POPUPS_KEEP_OPENER: bool = cfg!(not(target_os = "macos"));

/// Popups (and their own popups) open at once from one opener; more are denied.
pub const MAX_POPUPS_PER_OPENER: usize = 10;
/// Default for `app.toml` `maxWindows`: managed child windows open at once
/// (openWindow, popups, WebDriver `POST /window/new`, menu New Window).
/// `main` and agent chat windows don't count. With the default the
/// per-opener cap above is effectively bounded by this one.
pub const DEFAULT_MAX_WINDOWS: usize = 6;

static MAX_WINDOWS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_WINDOWS);

/// The active `maxWindows`.
pub fn max_windows() -> usize {
    MAX_WINDOWS.load(Ordering::Relaxed)
}

/// Sets `maxWindows` (startup, from app.toml; values below 1 become 1).
pub fn set_max_windows(max: usize) {
    MAX_WINDOWS.store(max.max(1), Ordering::Relaxed);
}

/// Prefix of the error every window-opening path returns at the limit.
pub const WINDOW_LIMIT_ERROR: &str = "window limit reached";

/// `Err` once `open` managed windows reach `max` — the one check behind
/// openWindow, popups, WebDriver and the menu.
pub fn check_window_limit(open: usize, max: usize) -> Result<(), String> {
    if open >= max {
        Err(format!("{WINDOW_LIMIT_ERROR} (maxWindows = {max})"))
    } else {
        Ok(())
    }
}

/// Managed child windows currently open, including ones still being built.
pub fn managed_window_count(_app: &AppHandle) -> usize {
    MANAGED_WINDOWS
        .lock()
        .map(|m| m.len())
        .unwrap_or(usize::MAX)
}
/// Opener-chain depth: a popup of a popup of ... of a top-level window. A
/// window with no opener (or `main`) is depth 0; its popups are depth 1.
pub const MAX_POPUP_DEPTH: u32 = 4;
/// Minimum gap between two system-browser opens from the same opener.
pub const BROWSER_OPEN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Deserialize, Default)]
pub struct OpenWindowOptions {
    pub title: Option<String>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// `"window"` (default) or `"browser"`.
    pub target: Option<String>,
    /// `"window"` (default), `"browser"` or `"deny"`.
    pub popups: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OpenedWindow {
    /// The child window label; `null` when opened in the system browser.
    pub id: Option<String>,
    pub target: &'static str,
}

#[derive(Debug, Serialize, Clone)]
struct WindowNavigatedPayload {
    id: String,
    url: String,
}

#[derive(Debug, Serialize, Clone)]
struct WindowClosedPayload {
    id: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct WindowOpenedPayload {
    id: String,
    url: String,
    opener_id: Option<String>,
    popup: bool,
}

/// What the shell knows about a managed child window beyond Tauri's own state.
#[derive(Debug, Clone)]
struct ManagedWindow {
    opener_id: Option<String>,
    popup: bool,
    /// Opener-chain depth (0 = no opener, or opened by `main`).
    depth: u32,
    /// Main-frame URL from the page-load handler (the navigation handler
    /// also fires for subframes on macOS/Linux, so it can't be used). Read
    /// instead of `WebviewWindow::url()`, which panics inside wry (macOS)
    /// while a webview has no committed URL yet — e.g. a popup being created.
    url: String,
    /// Finished main-frame loads, so WebDriver can wait for a navigation
    /// without the page's script bridge (about:blank has none).
    loads: u64,
}

static MANAGED_WINDOWS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, ManagedWindow>>> =
    std::sync::LazyLock::new(Default::default);

/// Last system-browser open per opener, for [`BROWSER_OPEN_INTERVAL`].
static LAST_BROWSER_OPEN: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, std::time::Instant>>,
> = std::sync::LazyLock::new(Default::default);

/// One entry of `shell.listWindows()` / the MCP `list_windows` tool.
#[derive(Debug, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub id: String,
    pub url: String,
    pub title: String,
    pub opener_id: Option<String>,
    pub popup: bool,
}

/// `(opener_id, popup, url)` for a managed child window; `None` for any other.
pub fn managed_window_info(id: &str) -> Option<(Option<String>, bool, String)> {
    MANAGED_WINDOWS
        .lock()
        .ok()?
        .get(id)
        .map(|w| (w.opener_id.clone(), w.popup, w.url.clone()))
}

/// `(opener_id, popup, url)` for any window: the registry for managed ones,
/// Tauri's own URL (no opener, not a popup) for the rest.
pub fn window_identity(
    label: &str,
    window: &tauri::WebviewWindow,
) -> (Option<String>, bool, String) {
    managed_window_info(label).unwrap_or_else(|| {
        (
            None,
            false,
            window.url().map(|u| u.to_string()).unwrap_or_default(),
        )
    })
}

/// Finished main-frame loads of a managed window.
pub fn managed_load_count(id: &str) -> Option<u64> {
    MANAGED_WINDOWS.lock().ok()?.get(id).map(|w| w.loads)
}

/// Records a main-frame page load (`finished` = load done).
fn track_load(id: &str, url: &Url, finished: bool) {
    if let Ok(mut managed) = MANAGED_WINDOWS.lock() {
        if let Some(window) = managed.get_mut(id) {
            window.url = url.to_string();
            if finished {
                window.loads += 1;
            }
        }
    }
}

/// Drops a destroyed window's registry entry; `true` if it was managed.
/// Called from the app-wide window-event handler (registered before any
/// window exists, so no destroy can slip past it).
pub fn forget_window(id: &str) -> bool {
    if let Ok(mut last) = LAST_BROWSER_OPEN.lock() {
        last.remove(id);
    }
    if let Ok(mut confirms) = CONFIRMS.lock() {
        confirms.remove(id);
    }
    MANAGED_WINDOWS
        .lock()
        .map(|mut managed| managed.remove(id).is_some())
        .unwrap_or(false)
}

/// Emits `shell://window-closed` for a managed window that was destroyed.
pub fn window_destroyed(app: &AppHandle, id: &str) {
    if forget_window(id) {
        let _ = app.emit_to(
            "main",
            "shell://window-closed",
            WindowClosedPayload { id: id.to_string() },
        );
    }
}

// No pruning against `app.webview_windows()`: an entry is reserved before
// `build()` (off the main thread for JS/MCP/WebDriver opens), so a window
// missing from Tauri's list may just be under construction — pruning it would
// free its slot (maxWindows bypass) and orphan its load/close tracking. Entries
// leave only through `forget_window`: the app-wide Destroyed handler, which is
// registered before any window exists, or a failed build.

/// Counts `managed` against `max` and inserts `entry` under `label` in one
/// step — callers hold the registry lock, so concurrent opens can't overshoot.
fn try_reserve(
    managed: &mut HashMap<String, ManagedWindow>,
    label: &str,
    entry: ManagedWindow,
    max: usize,
) -> Result<(), String> {
    check_window_limit(managed.len(), max)?;
    managed.insert(label.to_string(), entry);
    Ok(())
}

/// The main window first, then every managed child window (openWindow,
/// popups, WebDriver new windows), oldest first. Agent chat windows are not
/// included — `shell.agent.listWindows()` covers those.
pub fn list_windows(app: &AppHandle) -> Vec<WindowInfo> {
    let mut windows: Vec<(u64, WindowInfo)> = app
        .webview_windows()
        .into_iter()
        .filter_map(|(label, window)| {
            let order = if label == "main" {
                0
            } else {
                label
                    .strip_prefix(CHILD_WINDOW_PREFIX)?
                    .parse::<u64>()
                    .ok()?
                    .saturating_add(1)
            };
            // A child window no longer in the registry is being destroyed:
            // skip it (and its URL, which wry can't always report then).
            let (opener_id, popup, url) = if label == "main" {
                window_identity(&label, &window)
            } else {
                managed_window_info(&label)?
            };
            Some((
                order,
                WindowInfo {
                    url,
                    title: window.title().unwrap_or_default(),
                    id: label,
                    opener_id,
                    popup,
                },
            ))
        })
        .collect();
    windows.sort_by_key(|(order, _)| *order);
    windows.into_iter().map(|(_, info)| info).collect()
}

fn is_web_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn is_blank(url: &Url) -> bool {
    url.scheme() == "about" && url.path() == "blank"
}

/// Whether a managed child window may load `url`. wry's navigation handler
/// fires for subframes too on macOS/Linux (it only gets a URL string), so
/// this can't be a strict allowlist without breaking `data:`/`blob:`/custom
/// iframes on remote pages. It refuses only the app's own content and local
/// files: the `shell`, `tauri`, `asset` and `file` schemes, and the
/// `http(s)://<scheme>.localhost` form those take on Windows.
pub fn child_navigation_allowed(url: &Url) -> bool {
    const APP_SCHEMES: &[&str] = &["shell", "tauri", "asset", "file"];
    if APP_SCHEMES.contains(&url.scheme()) {
        return false;
    }
    if is_web_url(url) {
        if let Some(host) = url.host_str() {
            if let Some(name) = host.strip_suffix(".localhost") {
                return !APP_SCHEMES.contains(&name);
            }
        }
    }
    true
}

/// Where WebDriver's `POST /url` may send a child window: a web page or
/// `about:` (a blank page needs no script bridge to load).
pub fn child_webdriver_url_allowed(url: &Url) -> bool {
    is_web_url(url) || url.scheme() == "about"
}

/// What to do with one new-window request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    OpenWindow,
    OpenBrowser,
    Deny,
}

/// Applies `policy` to a requested URL. Only http(s) URLs are honoured, plus
/// `about:blank` for scripted popups under the `window` policy (there's no
/// point handing a blank page to the system browser).
pub fn decide_popup(policy: PopupPolicy, url: &Url) -> PopupAction {
    match policy {
        PopupPolicy::Deny => PopupAction::Deny,
        PopupPolicy::Window if is_web_url(url) || is_blank(url) => PopupAction::OpenWindow,
        PopupPolicy::Browser if is_web_url(url) => PopupAction::OpenBrowser,
        _ => PopupAction::Deny,
    }
}

/// What the shell knows when a popup asks to open (see [`check_popup_budget`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupBudget {
    /// Managed windows currently open whose opener is this opener.
    pub open_from_opener: usize,
    /// Managed windows currently open in total.
    pub managed_total: usize,
    /// The active `maxWindows`.
    pub max_windows: usize,
    /// The opener's own depth (0 for `main` or a window with no opener).
    pub opener_depth: u32,
    /// Time since this opener last opened the system browser.
    pub since_last_browser_open: Option<std::time::Duration>,
}

/// The spam guard: a page looping `window.open` gets at most
/// [`MAX_POPUPS_PER_OPENER`] windows, `maxWindows` overall,
/// [`MAX_POPUP_DEPTH`] levels deep, and one browser open per
/// [`BROWSER_OPEN_INTERVAL`]. `Err` carries the reason for the log.
pub fn check_popup_budget(action: PopupAction, budget: &PopupBudget) -> Result<(), String> {
    match action {
        PopupAction::Deny => Ok(()),
        PopupAction::OpenWindow => {
            if budget.opener_depth >= MAX_POPUP_DEPTH {
                Err(format!("popup depth limit ({MAX_POPUP_DEPTH}) reached"))
            } else if budget.open_from_opener >= MAX_POPUPS_PER_OPENER {
                Err(format!(
                    "per-opener popup limit ({MAX_POPUPS_PER_OPENER}) reached"
                ))
            } else {
                check_window_limit(budget.managed_total, budget.max_windows)
            }
        }
        PopupAction::OpenBrowser => match budget.since_last_browser_open {
            Some(since) if since < BROWSER_OPEN_INTERVAL => Err(format!(
                "browser opens are limited to one per {}ms per window",
                BROWSER_OPEN_INTERVAL.as_millis()
            )),
            _ => Ok(()),
        },
    }
}

/// The live [`PopupBudget`] for `opener`.
fn popup_budget(_app: &AppHandle, opener: &str) -> PopupBudget {
    let (open_from_opener, managed_total, opener_depth) = MANAGED_WINDOWS
        .lock()
        .map(|managed| {
            (
                managed
                    .values()
                    .filter(|w| w.opener_id.as_deref() == Some(opener))
                    .count(),
                managed.len(),
                managed.get(opener).map(|w| w.depth).unwrap_or(0),
            )
        })
        .unwrap_or((usize::MAX, usize::MAX, u32::MAX));
    let since_last_browser_open = LAST_BROWSER_OPEN
        .lock()
        .ok()
        .and_then(|last| last.get(opener).map(|at| at.elapsed()));
    PopupBudget {
        open_from_opener,
        managed_total,
        max_windows: max_windows(),
        opener_depth,
        since_last_browser_open,
    }
}

/// Opens an http(s) URL in the system default browser.
pub fn open_in_browser(url: &Url) -> Result<(), String> {
    if !is_web_url(url) {
        return Err("only http and https URLs are allowed".into());
    }
    open::that(url.as_str()).map_err(|e| format!("open browser: {e}"))
}

/// Parses `openWindow`'s `target` option.
fn parse_target(target: Option<&str>) -> Result<&'static str, String> {
    match target.unwrap_or("window") {
        "window" => Ok("window"),
        "browser" => Ok("browser"),
        other => Err(format!(
            "invalid target \"{other}\"; expected \"window\" or \"browser\""
        )),
    }
}

/// The new-window handler for a webview labelled `opener`: applies `policy`,
/// and for `window` opens a managed child window that inherits `policy`.
/// Used for the main window (policy from `app.toml`) and every child window.
pub fn new_window_handler(
    app: AppHandle,
    opener: String,
    policy: PopupPolicy,
) -> impl Fn(Url, NewWindowFeatures) -> NewWindowResponse<tauri::Wry> + Send + 'static {
    move |url, features| {
        let action = decide_popup(policy, &url);
        let (pending, since_last_confirm) = confirm_state(&opener);
        let pending = pending || POPUP_PROMPT.is_open();
        match gate_popup(popups_allowed(), action, pending, since_last_confirm) {
            PopupGate::Drop => {
                log::debug!(
                    "popup from {opener} dropped: a popup prompt is pending or too recent ({url})"
                );
                return NewWindowResponse::Deny;
            }
            PopupGate::Confirm => {
                start_confirm(&app, &opener, policy, action, url);
                return NewWindowResponse::Deny;
            }
            PopupGate::Proceed => {}
        }
        if let Err(reason) = check_popup_budget(action, &popup_budget(&app, &opener)) {
            log::warn!(
                "popup from {opener} denied: {reason} ({url}); untick View → Allow Popups to be asked before each popup"
            );
            eprintln!("popup from {opener} denied: {reason}");
            return NewWindowResponse::Deny;
        }
        match action {
            PopupAction::Deny => NewWindowResponse::Deny,
            PopupAction::OpenBrowser => {
                browser_open_from(&opener, &url);
                NewWindowResponse::Deny
            }
            PopupAction::OpenWindow => match open_popup(&app, &opener, policy, url, features) {
                Ok(Some(window)) => NewWindowResponse::Create { window },
                Ok(None) => NewWindowResponse::Deny,
                Err(e) => {
                    eprintln!("popup from {opener}: {e}");
                    NewWindowResponse::Deny
                }
            },
        }
    }
}

/// Whether the main window may navigate (top level) to `url`: app content
/// on the exact shell origin, or `about:blank`. Used on Windows only — see
/// [`main_navigation_handler`].
#[cfg_attr(not(windows), allow(dead_code))]
pub fn main_navigation_allowed(url: &Url) -> bool {
    is_shell_origin(url) || is_blank(url)
}

/// Top-level navigation guard for `main` (Windows). WebView2 raises
/// `NavigationStarting` for the main frame only (subframes have their own
/// event, which wry does not route here), so a strict allowlist cannot break
/// remote iframes: `main` stays on app content, and a link or
/// `location = ...` to anywhere else goes through the `popups` policy
/// instead (system browser by default), with the same Allow Popups gate and
/// caps as `window.open`. Not on macOS/Linux: wry's handler there fires for
/// every frame with nothing but the URL, so the same guard would cancel
/// remote iframes; there the init script's origin check keeps settings and
/// the API off any page `main` is sent to.
#[cfg(windows)]
pub fn main_navigation_handler(
    app: AppHandle,
    policy: PopupPolicy,
) -> impl Fn(&Url) -> bool + Send + 'static {
    move |url| {
        if main_navigation_allowed(url) {
            return true;
        }
        let url = url.clone();
        let action = decide_popup(policy, &url);
        let (pending, since_last_confirm) = confirm_state("main");
        let pending = pending || POPUP_PROMPT.is_open();
        match gate_popup(popups_allowed(), action, pending, since_last_confirm) {
            PopupGate::Drop => {}
            PopupGate::Confirm => start_confirm(&app, "main", policy, action, url),
            PopupGate::Proceed => {
                if let Err(reason) = check_popup_budget(action, &popup_budget(&app, "main")) {
                    log::warn!("navigation of main to {url} refused: {reason}");
                    return false;
                }
                match action {
                    PopupAction::Deny => {
                        log::warn!("navigation of main to {url} refused by the popups policy");
                    }
                    PopupAction::OpenBrowser => browser_open_from("main", &url),
                    PopupAction::OpenWindow => {
                        // Off the WebView2 event callback: building a window
                        // synchronously inside it can deadlock.
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Err(e) =
                                open_detached_popup(&app, "main", policy, &url, None, None)
                            {
                                eprintln!("navigation of main: {e}");
                            }
                        });
                    }
                }
            }
        }
        false
    }
}

/// Opens `url` in the system browser on behalf of `opener` and records the
/// time for [`BROWSER_OPEN_INTERVAL`].
fn browser_open_from(opener: &str, url: &Url) {
    if let Ok(mut last) = LAST_BROWSER_OPEN.lock() {
        last.insert(opener.to_string(), std::time::Instant::now());
    }
    if let Err(e) = open_in_browser(url) {
        eprintln!("popup from {opener}: {e}");
    }
}

// ── View → Allow Popups ─────────────────────────────────────────────

/// App-wide popup switch behind the View → Allow Popups checkbox. Initial
/// value from `app.toml` `allowPopups` (default true); runtime changes are
/// not persisted.
static POPUPS_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn popups_allowed() -> bool {
    POPUPS_ALLOWED.load(Ordering::Relaxed)
}

/// Sets the switch only; [`set_popups_allowed`] also moves the checkbox.
pub fn set_popups_allowed_flag(allowed: bool) {
    POPUPS_ALLOWED.store(allowed, Ordering::Relaxed);
}

/// Sets the switch and keeps the menu checkbox in sync (JS, WebDriver).
pub fn set_popups_allowed(app: &AppHandle, allowed: bool) {
    set_popups_allowed_flag(allowed);
    crate::menu::sync_allow_popups(app, allowed);
}

#[tauri::command]
pub fn shell_get_popups_allowed() -> bool {
    popups_allowed()
}

#[tauri::command]
pub fn shell_set_popups_allowed(app: AppHandle, allowed: bool) {
    set_popups_allowed(&app, allowed);
}

/// What happens to a new-window request before the policy runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupGate {
    /// Popups allowed (or the policy denies anyway): apply the policy.
    Proceed,
    /// Popups disabled: deny the request, ask in the source window.
    Confirm,
    /// Popups disabled and a prompt is pending or was shown less than
    /// [`BROWSER_OPEN_INTERVAL`] ago for this window: deny silently.
    Drop,
}

/// The popup switch as a pure function. A `deny` policy never prompts —
/// confirming couldn't open anything.
pub fn gate_popup(
    allowed: bool,
    action: PopupAction,
    confirm_pending: bool,
    since_last_confirm: Option<std::time::Duration>,
) -> PopupGate {
    if allowed || action == PopupAction::Deny {
        PopupGate::Proceed
    } else if confirm_pending || since_last_confirm.is_some_and(|d| d < BROWSER_OPEN_INTERVAL) {
        PopupGate::Drop
    } else {
        PopupGate::Confirm
    }
}

/// Longest URL quoted in the prompt; longer ones are cut with an ellipsis.
pub const CONFIRM_URL_MAX_CHARS: usize = 200;
/// How long a prompt may stay unanswered before its window may prompt again.
const CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// `text` cut to [`CONFIRM_URL_MAX_CHARS`] with an ellipsis.
fn shorten_for_prompt(text: &str) -> String {
    if text.chars().count() > CONFIRM_URL_MAX_CHARS {
        let cut: String = text.chars().take(CONFIRM_URL_MAX_CHARS).collect();
        format!("{cut}…")
    } else {
        text.to_string()
    }
}

/// The prompt text for a popup to `url` requested by window `source` (whose
/// page is at `source_url`), citing the menu switch. It names the requesting
/// window because the question is asked in `main` (or natively), not in the
/// requesting page.
pub fn confirm_message(source: &str, source_url: Option<&Url>, url: &Url) -> String {
    let shown = shorten_for_prompt(url.as_str());
    let from = match source_url {
        Some(page) => format!(
            "The page {} (window \"{source}\")",
            shorten_for_prompt(page.as_str())
        ),
        None => format!("Window \"{source}\""),
    };
    format!(
        "{from} wants to open a popup:\n{shown}\n\nPopups are disabled (View → Allow Popups). Open it anyway?"
    )
}

/// The eval body that asks in `main`: the message is JSON-encoded, so no URL
/// can break out of the string literal.
#[cfg_attr(target_os = "macos", allow(dead_code))] // macOS asks natively
pub fn confirm_script(source: &str, source_url: Option<&Url>, url: &Url) -> String {
    let literal = serde_json::to_string(&confirm_message(source, source_url, url))
        .unwrap_or_else(|_| "\"\"".into());
    format!("return window.confirm({literal}) === true;")
}

#[derive(Debug, Clone, Copy)]
struct ConfirmState {
    pending: bool,
    last: std::time::Instant,
}

static CONFIRMS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, ConfirmState>>> =
    std::sync::LazyLock::new(Default::default);

/// `(pending, since_last_prompt)` for a source window.
fn confirm_state(source: &str) -> (bool, Option<std::time::Duration>) {
    CONFIRMS
        .lock()
        .ok()
        .and_then(|c| c.get(source).map(|s| (s.pending, Some(s.last.elapsed()))))
        .unwrap_or((false, None))
}

fn set_confirm_pending(source: &str, pending: bool) {
    if let Ok(mut confirms) = CONFIRMS.lock() {
        let entry = confirms.entry(source.to_string()).or_insert(ConfirmState {
            pending,
            last: std::time::Instant::now(),
        });
        entry.pending = pending;
        if pending {
            entry.last = std::time::Instant::now();
        }
    }
}

/// One popup prompt at a time, app-wide: the prompt is shown in `main` (or
/// as a native dialog), and a `window.confirm` blocks `main`'s page while it
/// is up. Without a global slot, popup requests from several windows (or a
/// page that keeps asking) could stack prompts and keep the app window
/// frozen. Requests made while the slot is taken are dropped, not queued.
pub struct PromptSlot(std::sync::atomic::AtomicBool);

impl PromptSlot {
    pub const fn new() -> Self {
        Self(std::sync::atomic::AtomicBool::new(false))
    }

    pub fn is_open(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Takes the slot; `false` if a prompt is already up.
    pub fn try_acquire(&self) -> bool {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn release(&self) {
        self.0.store(false, Ordering::Release);
    }
}

static POPUP_PROMPT: PromptSlot = PromptSlot::new();

/// Releases [`POPUP_PROMPT`] when dropped — however the prompt ends.
struct PromptGuard;

impl Drop for PromptGuard {
    fn drop(&mut self) {
        POPUP_PROMPT.release();
    }
}

/// Upper bound on how long an in-page prompt keeps the slot after its own
/// [`CONFIRM_TIMEOUT`] passed without an answer. The dialog is still up then
/// (a `window.confirm` cannot be closed from outside), so the slot stays
/// taken until it is answered; this cap only frees it if the answer can
/// never arrive (main reloaded or navigated with the dialog up).
#[cfg_attr(target_os = "macos", allow(dead_code))]
const PROMPT_SLOT_MAX_HOLD: std::time::Duration = std::time::Duration::from_secs(600);

/// Asks the user about a blocked popup, then — if confirmed — opens it per
/// `policy`: a managed window without an opener link, or the system browser.
fn start_confirm(
    app: &AppHandle,
    source: &str,
    policy: PopupPolicy,
    action: PopupAction,
    url: Url,
) {
    if !POPUP_PROMPT.try_acquire() {
        log::debug!("popup from {source} dropped: another popup prompt is open ({url})");
        return;
    }
    let guard = PromptGuard;
    set_confirm_pending(source, true);
    let app = app.clone();
    let source = source.to_string();
    tauri::async_runtime::spawn(async move {
        let answer = ask_popup_permission(&app, &source, &url, guard).await;
        set_confirm_pending(&source, false);
        match answer {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                log::debug!("popup prompt in {source}: {e}");
                return;
            }
        }
        if let Err(reason) = check_popup_budget(action, &popup_budget(&app, &source)) {
            log::warn!("confirmed popup from {source} denied: {reason} ({url})");
            return;
        }
        match action {
            PopupAction::OpenBrowser => browser_open_from(&source, &url),
            PopupAction::OpenWindow if !is_blank(&url) => {
                if let Err(e) = open_detached_popup(&app, &source, policy, &url, None, None) {
                    eprintln!("popup from {source}: {e}");
                }
            }
            _ => {}
        }
    });
}

/// `window.confirm` in the **main** window, answered through the eval
/// bridge. Never in the source window: that page is the one asking, and it
/// could redefine `confirm` or forge the eval result to approve itself.
/// `main` shows the app's own content, which already holds the full shell
/// API (it could flip Allow Popups itself), so its answer is trusted; if
/// `main` is not on the app's origin (it navigated away) nobody trusted can
/// answer, and the popup is refused.
/// Not on macOS: wry 0.55's WebKit UI delegate has no JavaScript confirm
/// panel, so `confirm()` returns false without showing anything there — a
/// native dialog asks instead (the message goes in as an argv item, never
/// as script text).
///
/// `guard` holds the app-wide prompt slot. An unanswered prompt counts as
/// "no" after [`CONFIRM_TIMEOUT`], but the dialog stays up in `main`, so the
/// slot is only released when the eval actually returns (the user answered)
/// or after [`PROMPT_SLOT_MAX_HOLD`] — a page cannot get a fresh prompt over
/// a stale one.
#[cfg(not(target_os = "macos"))]
async fn ask_popup_permission(
    app: &AppHandle,
    source: &str,
    url: &Url,
    guard: PromptGuard,
) -> Result<bool, String> {
    let source_window = find_window(app, source)?;
    let source_url = source_window.url().ok();
    let window = main_window(app)?;
    if !window.url().is_ok_and(|current| is_shell_origin(&current)) {
        return Err("main window is not showing app content; popup refused".into());
    }
    let script = confirm_script(source, source_url.as_ref(), url);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let eval_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _guard = guard;
        let state = eval_app.state::<EvalState>();
        let result = tokio::time::timeout(
            PROMPT_SLOT_MAX_HOLD,
            eval_in_window(&state, &window, &script),
        )
        .await
        .unwrap_or_else(|_| Err("prompt never answered".into()));
        let _ = tx.send(result);
    });
    match tokio::time::timeout(CONFIRM_TIMEOUT, rx).await {
        Ok(Ok(result)) => result.map(|value| value == serde_json::Value::Bool(true)),
        Ok(Err(_)) => Err("prompt ended without an answer".into()),
        Err(_) => Err("prompt timed out".into()),
    }
}

/// `guard` holds the app-wide prompt slot until the native dialog is gone
/// (`run_dialog` kills it after [`CONFIRM_TIMEOUT`]).
#[cfg(target_os = "macos")]
async fn ask_popup_permission(
    app: &AppHandle,
    source: &str,
    url: &Url,
    guard: PromptGuard,
) -> Result<bool, String> {
    let _guard = guard;
    let source_url = find_window(app, source)?.url().ok();
    let script = "display dialog (item 1 of argv) with title \"Popup blocked\" buttons {\"Cancel\", \"Open\"} default button \"Cancel\" with icon caution";
    let (ok, stdout) =
        run_dialog(script, confirm_message(source, source_url.as_ref(), url)).await?;
    Ok(ok && stdout.contains("button returned:Open"))
}

/// Runs a one-line AppleScript dialog `script` with `argument` as `item 1 of
/// argv` (never spliced into script text). Returns `(exit success, stdout)`.
/// A dialog left unanswered for [`CONFIRM_TIMEOUT`] is killed, so no stale
/// dialog lingers whose late answer would be ignored.
#[cfg(target_os = "macos")]
async fn run_dialog(script: &'static str, argument: String) -> Result<(bool, String), String> {
    tauri::async_runtime::spawn_blocking(move || {
        use std::io::Read;
        let mut child = std::process::Command::new("osascript")
            .args(["-e", "on run argv", "-e", script, "-e", "end run", "--"])
            .arg(argument)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("prompt: {e}"))?;
        let deadline = std::time::Instant::now() + CONFIRM_TIMEOUT;
        let status = loop {
            match child.try_wait().map_err(|e| format!("prompt: {e}"))? {
                Some(status) => break status,
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("prompt timed out".to_string());
                }
                None => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        };
        let mut stdout = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = out.read_to_string(&mut stdout);
        }
        Ok((status.success(), stdout))
    })
    .await
    .map_err(|e| format!("prompt: {e}"))?
}

/// The question the menu's New Window… asks.
const NEW_WINDOW_PROMPT: &str = "Open a URL in a new window:";

/// View → Window → New Window…: asks for a URL, then opens it like
/// `shell.openWindow(url)`. Cancel, bad input or the window limit only log.
pub fn open_window_from_menu(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let answer = match prompt_new_window_url(&app).await {
            Ok(Some(answer)) => answer,
            Ok(None) => return,
            Err(e) => {
                log::warn!("new window prompt: {e}");
                return;
            }
        };
        let answer = answer.trim();
        if answer.is_empty() || answer == "https://" {
            return;
        }
        if let Err(e) = open_window(&app, answer, None) {
            log::warn!("new window from menu ({answer}): {e}");
            eprintln!("new window from menu: {e}");
        }
    });
}

/// `prompt()` in the main window via the eval bridge (null when cancelled).
#[cfg(not(target_os = "macos"))]
async fn prompt_new_window_url(app: &AppHandle) -> Result<Option<String>, String> {
    let window = find_window(app, "main")?;
    let state = app.state::<EvalState>();
    let code = format!(
        "const v = window.prompt({}, \"https://\"); return typeof v === \"string\" ? v : null;",
        serde_json::to_string(NEW_WINDOW_PROMPT).unwrap_or_default()
    );
    match tokio::time::timeout(CONFIRM_TIMEOUT, eval_in_window(&state, &window, &code)).await {
        Ok(result) => result.map(|v| v.as_str().map(str::to_string)),
        Err(_) => Err("prompt timed out".into()),
    }
}

/// A native dialog on macOS, where wry's WebKit view has no `prompt()` panel.
#[cfg(target_os = "macos")]
async fn prompt_new_window_url(_app: &AppHandle) -> Result<Option<String>, String> {
    let script = "text returned of (display dialog (item 1 of argv) with title \"New Window\" default answer \"https://\" buttons {\"Cancel\", \"Open\"} default button \"Open\")";
    let (ok, stdout) = run_dialog(script, NEW_WINDOW_PROMPT.to_string()).await?;
    // Cancel exits non-zero.
    Ok(ok.then(|| stdout.trim().to_string()))
}

/// Builds the popup window. With [`POPUPS_KEEP_OPENER`] (and an opener other
/// than `main`) the webview shares the opener's environment and is handed back
/// to the engine, which loads the request into it (keeping `window.opener`);
/// otherwise it opens detached at the URL and the request itself is denied
/// (`Ok(None)`).
fn open_popup(
    app: &AppHandle,
    opener: &str,
    policy: PopupPolicy,
    url: Url,
    features: NewWindowFeatures,
) -> Result<Option<tauri::WebviewWindow>, String> {
    if POPUPS_KEEP_OPENER && opener != "main" {
        let spec = popup_spec(opener, policy);
        let blank: Url = "about:blank".parse().expect("about:blank parses");
        let builder =
            child_builder(app, WebviewUrl::External(blank), &spec).window_features(features);
        let window = finish_child(app, builder, &spec, &url)?;
        Ok(Some(window))
    } else {
        if is_blank(&url) {
            // A scripted `window.open()` with no URL needs the opener link to
            // be any use; without it there is nothing to show.
            return Err("blank popups need window.opener, which this opener can't keep".into());
        }
        let size = features.size().map(|s| (s.width, s.height));
        let position = features.position().map(|p| (p.x, p.y));
        open_detached_popup(app, opener, policy, &url, size, position)?;
        Ok(None)
    }
}

fn popup_spec(opener: &str, policy: PopupPolicy) -> ChildSpec {
    let depth = MANAGED_WINDOWS
        .lock()
        .ok()
        .and_then(|managed| managed.get(opener).map(|w| w.depth))
        .unwrap_or(0)
        + 1;
    ChildSpec {
        label: next_child_label(),
        title: None,
        opener_id: Some(opener.to_string()),
        popup: true,
        depth,
        policy,
    }
}

/// A popup window at `url` with no `window.opener` link (still listed with
/// `openerId`).
fn open_detached_popup(
    app: &AppHandle,
    opener: &str,
    policy: PopupPolicy,
    url: &Url,
    size: Option<(f64, f64)>,
    position: Option<(f64, f64)>,
) -> Result<String, String> {
    let spec = popup_spec(opener, policy);
    let mut builder = child_builder(app, WebviewUrl::External(url.clone()), &spec);
    if let Some((width, height)) = size {
        builder = builder.inner_size(width, height);
    }
    if let Some((x, y)) = position {
        builder = builder.position(x, y);
    }
    finish_child(app, builder, &spec, url)?;
    Ok(spec.label)
}

fn next_child_label() -> String {
    format!(
        "{CHILD_WINDOW_PREFIX}{}",
        CHILD_WINDOW_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

struct ChildSpec {
    label: String,
    title: Option<String>,
    opener_id: Option<String>,
    popup: bool,
    depth: u32,
    policy: PopupPolicy,
}

/// A child window builder with the shell's handlers attached: navigation
/// (event + scheme filter), load, title, and new-window (the window's popups
/// get the same treatment, recursively).
fn child_builder<'a>(
    app: &'a AppHandle,
    url: WebviewUrl,
    spec: &ChildSpec,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let nav_app = app.clone();
    let nav_label = spec.label.clone();
    let load_app = app.clone();
    let load_label = spec.label.clone();
    let mut builder = WebviewWindowBuilder::new(app, &spec.label, url)
        // Fires for subframe navigations too on macOS/Linux (wry passes only
        // the URL), so it neither tracks the URL nor filters strictly — see
        // `child_navigation_allowed`. Kept as the navigated event because it
        // is the only place a redirect to an OAuth callback that never loads
        // (`myapp://callback?code=...`) can be observed.
        .on_navigation(move |url| {
            let _ = nav_app.emit_to(
                "main",
                "shell://window-navigated",
                WindowNavigatedPayload {
                    id: nav_label.clone(),
                    url: url.to_string(),
                },
            );
            child_navigation_allowed(url)
        })
        // Main frame only: the source of the tracked URL and load count.
        .on_page_load(move |_window, payload| {
            let finished = payload.event() == PageLoadEvent::Finished;
            track_load(&load_label, payload.url(), finished);
            if finished {
                let _ = load_app.emit_to(
                    "main",
                    "shell://window-loaded",
                    WindowNavigatedPayload {
                        id: load_label.clone(),
                        url: payload.url().to_string(),
                    },
                );
            }
        })
        .on_new_window(new_window_handler(
            app.clone(),
            spec.label.clone(),
            spec.policy,
        ));
    match &spec.title {
        Some(title) => builder = builder.title(title),
        // No fixed title: follow the page's, like a browser tab.
        None => {
            let title_app = app.clone();
            builder = builder.on_document_title_changed(move |window, title| {
                let _ = window.set_title(&title);
                crate::menu::refresh_window_menu(&title_app);
            })
        }
    }
    builder
}

/// Reserves a slot (limit check + insert under one lock), builds the window,
/// and announces it; a failed build releases the slot. The entry goes in
/// before `build` so load events from the first page land on it; the closed
/// event and removal come from the app-wide window-event handler
/// ([`window_destroyed`], wired in `lib.rs`), which exists before any window
/// does — a window destroyed right after build can't leak its entry.
fn finish_child(
    app: &AppHandle,
    builder: WebviewWindowBuilder<'_, tauri::Wry, AppHandle>,
    spec: &ChildSpec,
    url: &Url,
) -> Result<tauri::WebviewWindow, String> {
    {
        let mut managed = MANAGED_WINDOWS
            .lock()
            .map_err(|_| "window registry unavailable".to_string())?;
        try_reserve(
            &mut managed,
            &spec.label,
            ManagedWindow {
                opener_id: spec.opener_id.clone(),
                popup: spec.popup,
                depth: spec.depth,
                url: url.to_string(),
                loads: 0,
            },
            max_windows(),
        )?;
    }
    let window = match builder.build() {
        Ok(window) => window,
        Err(e) => {
            forget_window(&spec.label);
            return Err(format!("open window: {e}"));
        }
    };

    let _ = app.emit_to(
        "main",
        "shell://window-opened",
        WindowOpenedPayload {
            id: spec.label.clone(),
            url: url.to_string(),
            opener_id: spec.opener_id.clone(),
            popup: spec.popup,
        },
    );
    crate::menu::refresh_window_menu(app);
    Ok(window)
}

/// Opens a managed, top-level child window (no opener) at `url` — http(s),
/// or `about:blank` for WebDriver's `POST /window/new`. Returns its label.
pub(crate) fn open_child_window(
    app: &AppHandle,
    url: Url,
    title: Option<String>,
    size: Option<(f64, f64)>,
    policy: PopupPolicy,
) -> Result<String, String> {
    if !is_web_url(&url) && !is_blank(&url) {
        return Err("only http and https URLs are allowed".into());
    }
    // The limit is enforced atomically when `finish_child` reserves the slot.
    let spec = ChildSpec {
        label: next_child_label(),
        title,
        opener_id: None,
        popup: false,
        depth: 0,
        policy,
    };
    let (width, height) = size.unwrap_or((480.0, 640.0));
    let builder =
        child_builder(app, WebviewUrl::External(url.clone()), &spec).inner_size(width, height);
    finish_child(app, builder, &spec, &url)?;
    Ok(spec.label)
}

/// `shell.openWindow` and the MCP `open_window` tool: validate, then open in a
/// managed child window (`target: "window"`, default) or the system browser.
pub fn open_window(
    app: &AppHandle,
    url: &str,
    options: Option<OpenWindowOptions>,
) -> Result<OpenedWindow, String> {
    let parsed = Url::parse(url).map_err(|e| format!("invalid url: {e}"))?;
    if !is_web_url(&parsed) {
        return Err("only http and https URLs are allowed".into());
    }
    let options = options.unwrap_or_default();
    let target = parse_target(options.target.as_deref())?;
    let policy = match options.popups.as_deref() {
        Some(value) => PopupPolicy::parse(value)?,
        None => DEFAULT_CHILD_POPUPS,
    };
    if target == "browser" {
        open_in_browser(&parsed)?;
        return Ok(OpenedWindow {
            id: None,
            target: "browser",
        });
    }
    let size = Some((
        options.width.unwrap_or(480.0),
        options.height.unwrap_or(640.0),
    ));
    let id = open_child_window(app, parsed, options.title, size, policy)?;
    Ok(OpenedWindow {
        id: Some(id),
        target: "window",
    })
}

/// Child windows host remote pages the app needs to watch and drive (OAuth or
/// login flows) without navigating the app's own window away from its
/// contents; `target: "browser"` hands the URL to the system browser instead.
#[tauri::command]
pub fn shell_open_window(
    app: AppHandle,
    url: String,
    options: Option<OpenWindowOptions>,
) -> Result<OpenedWindow, String> {
    open_window(&app, &url, options)
}

#[tauri::command]
pub fn shell_list_windows(app: AppHandle) -> Vec<WindowInfo> {
    list_windows(&app)
}

#[tauri::command]
pub fn shell_close_window(app: AppHandle, id: String) -> Result<(), String> {
    if id == "main" {
        return Err("cannot close the main window".into());
    }
    ensure_targetable_window(&id)?;
    let window = app
        .get_webview_window(&id)
        .ok_or_else(|| "window not found".to_string())?;
    window.close().map_err(|e| format!("close window: {e}"))
}

#[cfg(test)]
mod popup_tests {
    use super::*;

    fn url(text: &str) -> Url {
        text.parse().unwrap()
    }

    #[test]
    fn window_policy_opens_web_and_blank_urls_only() {
        let p = PopupPolicy::Window;
        assert_eq!(
            decide_popup(p, &url("https://example.org/a")),
            PopupAction::OpenWindow
        );
        assert_eq!(
            decide_popup(p, &url("http://example.org")),
            PopupAction::OpenWindow
        );
        assert_eq!(
            decide_popup(p, &url("about:blank")),
            PopupAction::OpenWindow
        );
        assert_eq!(
            decide_popup(p, &url("shell://localhost/index.html")),
            PopupAction::Deny
        );
        assert_eq!(
            decide_popup(p, &url("file:///etc/passwd")),
            PopupAction::Deny
        );
        assert_eq!(
            decide_popup(p, &url("javascript:alert(1)")),
            PopupAction::Deny
        );
    }

    #[test]
    fn browser_policy_hands_off_web_urls_and_denies_the_rest() {
        let p = PopupPolicy::Browser;
        assert_eq!(
            decide_popup(p, &url("https://example.org")),
            PopupAction::OpenBrowser
        );
        assert_eq!(decide_popup(p, &url("about:blank")), PopupAction::Deny);
        assert_eq!(decide_popup(p, &url("mailto:a@b.c")), PopupAction::Deny);
    }

    #[test]
    fn deny_policy_denies_everything() {
        for u in ["https://example.org", "about:blank"] {
            assert_eq!(decide_popup(PopupPolicy::Deny, &url(u)), PopupAction::Deny);
        }
    }

    #[test]
    fn child_navigation_refuses_only_app_content_and_local_files() {
        assert!(child_navigation_allowed(&url("https://example.org")));
        assert!(child_navigation_allowed(&url("about:blank")));
        assert!(child_navigation_allowed(&url("data:text/html,hi")));
        assert!(child_navigation_allowed(&url("myapp://callback?code=1")));
        assert!(child_navigation_allowed(&url("http://localhost:8080/")));
        assert!(!child_navigation_allowed(&url("shell://localhost/")));
        assert!(!child_navigation_allowed(&url("file:///tmp/x")));
        assert!(!child_navigation_allowed(&url("tauri://localhost/")));
        assert!(!child_navigation_allowed(&url(
            "http://shell.localhost/index.html"
        )));
        assert!(!child_navigation_allowed(&url("https://asset.localhost/x")));
    }

    #[test]
    fn webdriver_child_urls_are_web_or_about() {
        assert!(child_webdriver_url_allowed(&url("https://example.org")));
        assert!(child_webdriver_url_allowed(&url("about:blank")));
        assert!(!child_webdriver_url_allowed(&url("data:text/html,hi")));
        assert!(!child_webdriver_url_allowed(&url("shell://localhost/")));
    }

    #[test]
    fn blank_with_query_and_fragment_is_still_blank() {
        assert_eq!(
            decide_popup(PopupPolicy::Window, &url("about:blank?x#y")),
            PopupAction::OpenWindow
        );
        assert_eq!(
            decide_popup(PopupPolicy::Window, &url("about:config")),
            PopupAction::Deny
        );
    }

    fn budget() -> PopupBudget {
        PopupBudget {
            open_from_opener: 0,
            managed_total: 0,
            max_windows: DEFAULT_MAX_WINDOWS,
            opener_depth: 0,
            since_last_browser_open: None,
        }
    }

    #[test]
    fn popup_windows_are_capped_per_opener_in_total_and_by_depth() {
        let open = PopupAction::OpenWindow;
        assert!(check_popup_budget(open, &budget()).is_ok());
        let at = |b: PopupBudget| check_popup_budget(open, &b);
        assert!(at(PopupBudget {
            open_from_opener: MAX_POPUPS_PER_OPENER - 1,
            ..budget()
        })
        .is_ok());
        assert!(at(PopupBudget {
            open_from_opener: MAX_POPUPS_PER_OPENER,
            ..budget()
        })
        .is_err());
        assert!(at(PopupBudget {
            managed_total: DEFAULT_MAX_WINDOWS - 1,
            ..budget()
        })
        .is_ok());
        assert!(at(PopupBudget {
            managed_total: DEFAULT_MAX_WINDOWS,
            ..budget()
        })
        .is_err());
        assert!(at(PopupBudget {
            opener_depth: MAX_POPUP_DEPTH - 1,
            ..budget()
        })
        .is_ok());
        assert!(at(PopupBudget {
            opener_depth: MAX_POPUP_DEPTH,
            ..budget()
        })
        .is_err());
    }

    #[test]
    fn browser_opens_are_rate_limited_per_opener() {
        let open = PopupAction::OpenBrowser;
        let after = |ms: u64| PopupBudget {
            since_last_browser_open: Some(std::time::Duration::from_millis(ms)),
            ..budget()
        };
        assert!(check_popup_budget(open, &budget()).is_ok());
        assert!(check_popup_budget(open, &after(200)).is_err());
        assert!(check_popup_budget(open, &after(BROWSER_OPEN_INTERVAL.as_millis() as u64)).is_ok());
        // Window caps don't apply to browser opens, and denies always pass.
        let full = PopupBudget {
            open_from_opener: 99,
            managed_total: 99,
            opener_depth: 99,
            ..budget()
        };
        assert!(check_popup_budget(open, &full).is_ok());
        assert!(check_popup_budget(PopupAction::Deny, &full).is_ok());
    }

    #[test]
    fn popup_gate_prompts_only_when_disabled_and_dedupes() {
        use std::time::Duration;
        let open = PopupAction::OpenWindow;
        assert_eq!(gate_popup(true, open, false, None), PopupGate::Proceed);
        assert_eq!(gate_popup(true, open, true, None), PopupGate::Proceed);
        assert_eq!(gate_popup(false, open, false, None), PopupGate::Confirm);
        assert_eq!(
            gate_popup(false, PopupAction::OpenBrowser, false, None),
            PopupGate::Confirm
        );
        // One pending prompt per window; prompts are rate limited too.
        assert_eq!(gate_popup(false, open, true, None), PopupGate::Drop);
        assert_eq!(
            gate_popup(false, open, false, Some(Duration::from_millis(100))),
            PopupGate::Drop
        );
        assert_eq!(
            gate_popup(false, open, false, Some(BROWSER_OPEN_INTERVAL)),
            PopupGate::Confirm
        );
        // A deny policy never prompts.
        assert_eq!(
            gate_popup(false, PopupAction::Deny, false, None),
            PopupGate::Proceed
        );
    }

    #[test]
    fn only_one_popup_prompt_at_a_time() {
        let slot = PromptSlot::new();
        assert!(!slot.is_open());
        assert!(slot.try_acquire());
        assert!(slot.is_open());
        // A second source while the first prompt is up: dropped.
        assert!(!slot.try_acquire());
        let open = PopupAction::OpenWindow;
        assert_eq!(
            gate_popup(false, open, slot.is_open(), None),
            PopupGate::Drop
        );
        slot.release();
        assert!(!slot.is_open());
        assert_eq!(
            gate_popup(false, open, slot.is_open(), None),
            PopupGate::Confirm
        );
        assert!(slot.try_acquire());
    }

    #[test]
    fn confirm_script_escapes_and_truncates_the_url() {
        let nasty = url("https://evil.example/\");alert(1);//?q=\"x\"\n</script>");
        let source_url = url("https://opener.example/\"');x();//");
        let script = confirm_script("shell-window-1", Some(&source_url), &nasty);
        assert!(script.starts_with("return window.confirm(\""));
        assert!(script.ends_with(") === true;"));
        let literal = &script["return window.confirm(".len()..script.len() - ") === true;".len()];
        let decoded: String = serde_json::from_str(literal).unwrap();
        assert_eq!(
            decoded,
            confirm_message("shell-window-1", Some(&source_url), &nasty)
        );
        assert!(decoded.contains("View → Allow Popups"));

        let long = url(&format!("https://example.org/{}", "a".repeat(500)));
        let message = confirm_message("shell-window-1", Some(&long), &long);
        assert!(message.contains('…'));
        assert!(!message.contains(&"a".repeat(CONFIRM_URL_MAX_CHARS)));
    }

    #[test]
    fn confirm_message_names_the_requesting_window_and_page() {
        let target = url("https://popup.example/");
        let opener = url("https://opener.example/page");
        let message = confirm_message("shell-window-3", Some(&opener), &target);
        assert!(message.contains("https://opener.example/page"), "{message}");
        assert!(message.contains("shell-window-3"), "{message}");
        assert!(message.contains("https://popup.example/"), "{message}");
        let message = confirm_message("shell-window-3", None, &target);
        assert!(
            message.starts_with("Window \"shell-window-3\""),
            "{message}"
        );
    }

    #[test]
    fn window_limit_counts_against_max_windows() {
        assert!(check_window_limit(0, 1).is_ok());
        assert!(check_window_limit(5, 6).is_ok());
        let err = check_window_limit(6, 6).unwrap_err();
        assert_eq!(err, "window limit reached (maxWindows = 6)");
        assert!(err.starts_with(WINDOW_LIMIT_ERROR));
        assert!(check_window_limit(7, 6).is_err());
        // Popups hit the same cap.
        let full = PopupBudget {
            managed_total: 2,
            max_windows: 2,
            ..budget()
        };
        assert_eq!(
            check_popup_budget(PopupAction::OpenWindow, &full),
            Err("window limit reached (maxWindows = 2)".into())
        );
    }

    fn entry() -> ManagedWindow {
        ManagedWindow {
            opener_id: None,
            popup: false,
            depth: 0,
            url: "about:blank".into(),
            loads: 0,
        }
    }

    #[test]
    fn reservation_checks_and_inserts_in_one_step() {
        let mut managed = HashMap::new();
        assert!(try_reserve(&mut managed, "shell-window-0", entry(), 2).is_ok());
        assert!(try_reserve(&mut managed, "shell-window-1", entry(), 2).is_ok());
        // A reserved entry counts even before its window exists.
        assert_eq!(
            try_reserve(&mut managed, "shell-window-2", entry(), 2),
            Err("window limit reached (maxWindows = 2)".into())
        );
        assert_eq!(managed.len(), 2);
        assert!(!managed.contains_key("shell-window-2"));
        // Releasing a slot (failed build / destroyed) frees it again.
        managed.remove("shell-window-0");
        assert!(try_reserve(&mut managed, "shell-window-2", entry(), 2).is_ok());
    }

    #[test]
    fn forgetting_an_unmanaged_window_reports_false() {
        assert!(!forget_window("main"));
    }

    #[test]
    fn target_option_parses() {
        assert_eq!(parse_target(None), Ok("window"));
        assert_eq!(parse_target(Some("browser")), Ok("browser"));
        assert!(parse_target(Some("tab")).is_err());
    }

    #[test]
    fn browser_target_rejects_non_web_urls() {
        assert!(open_in_browser(&url("file:///etc/passwd")).is_err());
    }
}

// `WebviewWindow::eval_with_callback` only serializes a completion value that
// WebKit/WebView2 already resolved from a Promise, and on macOS an unresolved
// Promise bridges to a null object (empty result) rather than being awaited.
// So instead of trusting eval's own completion value, the evaluated script
// calls back into `shell_eval_result` via `invoke` once it's actually done,
// keyed by a request id, and this state holds the sender waiting on it.
#[derive(Default)]
pub struct EvalState {
    pending: std::sync::Mutex<HashMap<String, tauri::async_runtime::Sender<String>>>,
}

// Child windows can load arbitrary remote content, and the capability that
// lets them call back into `shell_eval_result` (necessarily) grants that to
// any origin — so request ids need to be unguessable, not just unique, or a
// page in one child window could spoof another window's pending eval result.
fn random_request_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(EVAL_REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", hasher.finish())
}

static EVAL_REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Label prefix of the agent chat windows (built-in chat and
/// `shell.agent.openWindow`).
pub const AGENT_WINDOW_PREFIX: &str = "agent-";

/// Refuses window ids that page-facing window commands must not target:
/// agent chat windows. Their page holds the agent API for a live harness
/// session (send, answer permissions, stop), so letting another window eval
/// into, read, or close them would hand it that session. Agent windows are
/// managed through `shell.agent.*` instead.
pub fn ensure_targetable_window(id: &str) -> Result<(), String> {
    if id.starts_with(AGENT_WINDOW_PREFIX) {
        Err(format!(
            "agent windows cannot be targeted by window commands ({id}); use shell.agent.closeWindow"
        ))
    } else {
        Ok(())
    }
}

/// [`find_window`] for page-facing commands: never an agent window.
fn find_content_window(app: &AppHandle, id: &str) -> Result<tauri::WebviewWindow, String> {
    ensure_targetable_window(id)?;
    find_window(app, id)
}

fn find_window(app: &AppHandle, id: &str) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window(id)
        .ok_or_else(|| "window not found".to_string())
}

/// Removes a pending eval entry when the waiting future ends — answered,
/// failed, or dropped by a caller's timeout — so an eval that never answers
/// cannot leak its entry.
struct PendingEval<'a> {
    state: &'a EvalState,
    request_id: String,
}

impl Drop for PendingEval<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.state.pending.lock() {
            pending.remove(&self.request_id);
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct EvalOutcome {
    ok: bool,
    value: Option<serde_json::Value>,
    error: Option<String>,
}

// Runs `code` as the body of an async function in `window` and awaits the
// result reported back through `shell_eval_result`. Building the function via
// `AsyncFunction(code)` (rather than splicing `code` into the script text)
// means a syntax error in `code` throws where it's caught below, instead of
// breaking the surrounding script.
pub(crate) async fn eval_in_window(
    state: &EvalState,
    window: &tauri::WebviewWindow,
    code: &str,
) -> Result<serde_json::Value, String> {
    let request_id = random_request_id();
    let (tx, mut rx) = tauri::async_runtime::channel::<String>(1);
    state.pending.lock().unwrap().insert(request_id.clone(), tx);
    let _pending = PendingEval {
        state,
        request_id: request_id.clone(),
    };

    let code_literal = serde_json::to_string(code).map_err(|e| format!("encode eval code: {e}"))?;
    let request_id_literal = serde_json::to_string(&request_id).unwrap();
    let script = format!(
        "(function() {{ (async () => {{ \
           let payload; \
           try {{ \
             const AsyncFunction = Object.getPrototypeOf(async function(){{}}).constructor; \
             const fn = new AsyncFunction({code_literal}); \
             payload = {{ ok: true, value: await fn() }}; \
           }} catch (err) {{ \
             payload = {{ ok: false, error: String(err && err.message ? err.message : err) }}; \
           }} \
           window.__TAURI__.core.invoke('shell_eval_result', {{ requestId: {request_id_literal}, payload: JSON.stringify(payload) }}); \
         }})(); }})()"
    );

    window.eval(script).map_err(|e| format!("eval: {e}"))?;

    let raw = rx
        .recv()
        .await
        .ok_or_else(|| "eval: window closed before returning a result".to_string())?;
    let outcome: EvalOutcome =
        serde_json::from_str(&raw).map_err(|e| format!("parse eval result: {e}"))?;
    if outcome.ok {
        Ok(outcome.value.unwrap_or(serde_json::Value::Null))
    } else {
        Err(outcome.error.unwrap_or_else(|| "eval failed".into()))
    }
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_eval_result(state: State<'_, EvalState>, request_id: String, payload: String) {
    if let Some(tx) = state.pending.lock().unwrap().remove(&request_id) {
        let _ = tx.try_send(payload);
    }
}

#[cfg(test)]
mod eval_tests {
    use super::*;

    #[test]
    fn a_dropped_eval_wait_leaves_no_pending_entry() {
        let state = EvalState::default();
        let (tx, _rx) = tauri::async_runtime::channel::<String>(1);
        state.pending.lock().unwrap().insert("req".into(), tx);
        {
            let _guard = PendingEval {
                state: &state,
                request_id: "req".into(),
            };
            assert_eq!(state.pending.lock().unwrap().len(), 1);
        }
        assert!(state.pending.lock().unwrap().is_empty());
    }
}

// document.body.innerText is always a plain synchronous string, never a
// Promise, so the WKWebView "unresolved-Promise-bridges-to-null" issue that
// forced evalWindow onto the invoke round-trip doesn't apply here — this can
// use eval_with_callback directly and skip the ACL-gated bridge entirely.
#[tauri::command]
pub async fn shell_get_window_body(app: AppHandle, id: String) -> Result<String, String> {
    let window = find_content_window(&app, &id)?;
    let (tx, mut rx) = tauri::async_runtime::channel::<String>(1);
    window
        .eval_with_callback(
            "document.body ? document.body.innerText : ''",
            move |result| {
                let _ = tx.try_send(result);
            },
        )
        .map_err(|e| format!("eval: {e}"))?;
    let raw = rx
        .recv()
        .await
        .ok_or_else(|| "eval: window closed before returning a result".to_string())?;
    Ok(serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default())
}

#[tauri::command]
pub async fn shell_eval_window(
    app: AppHandle,
    state: State<'_, EvalState>,
    id: String,
    code: String,
) -> Result<serde_json::Value, String> {
    let window = find_content_window(&app, &id)?;
    eval_in_window(&state, &window, &code).await
}
