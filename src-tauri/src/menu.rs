use crate::agent::commands::AgentCommandState;
use crate::commands::{
    list_windows, managed_window_count, max_windows, open_window_from_menu, popups_allowed,
    set_popups_allowed_flag, shell_toggle_devtools,
};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::menu::{
    CheckMenuItem, MenuBuilder, MenuItem, PredefinedMenuItem, Submenu, SubmenuBuilder,
};
use tauri::{App, AppHandle, Manager, Url, Wry};

const MENU_RELOAD: &str = "shell-menu-reload";
const MENU_DEVTOOLS: &str = "shell-menu-devtools";
const MENU_AGENT_CHAT: &str = "shell-menu-agent-chat";
const MENU_ALLOW_POPUPS: &str = "shell-menu-allow-popups";
const MENU_NEW_WINDOW: &str = "shell-menu-new-window";
/// Window-list entries are `shell-menu-window:<label>`.
const MENU_WINDOW_PREFIX: &str = "shell-menu-window:";
/// Longest window-list label; longer ones end in an ellipsis.
pub const WINDOW_LABEL_MAX_CHARS: usize = 40;

/// The Window menu, rebuilt by [`refresh_window_menu`].
struct WindowMenu(Submenu<Wry>);

/// One rebuild queued at a time: bursts of events collapse into one.
static WINDOW_MENU_REFRESH_QUEUED: AtomicBool = AtomicBool::new(false);

/// The Window-menu text for a window: `Main`; a child window's page title,
/// else its URL's host, else the URL, else the label — popups prefixed
/// `↳ `; an agent chat window's title or "Agent Chat". Truncated to
/// [`WINDOW_LABEL_MAX_CHARS`].
pub fn window_menu_label(label: &str, title: &str, url: &str, popup: bool) -> String {
    let title = title.trim();
    let text = if label == "main" {
        "Main".to_string()
    } else if label.starts_with("agent-") {
        if title.is_empty() {
            "Agent Chat".to_string()
        } else {
            title.to_string()
        }
    } else if !title.is_empty() {
        title.to_string()
    } else if let Some(host) = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    {
        host
    } else if !url.is_empty() {
        url.to_string()
    } else {
        label.to_string()
    };
    let text = if popup { format!("↳ {text}") } else { text };
    if text.chars().count() > WINDOW_LABEL_MAX_CHARS {
        let cut: String = text.chars().take(WINDOW_LABEL_MAX_CHARS - 1).collect();
        format!("{cut}…")
    } else {
        text
    }
}

/// Queues a rebuild of the Window menu on the main thread (no-op without a
/// menu). Safe from any thread and cheap to call on every window event.
pub fn refresh_window_menu(app: &AppHandle) {
    if app.try_state::<WindowMenu>().is_none()
        || WINDOW_MENU_REFRESH_QUEUED.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let handle = app.clone();
    let queued = app.run_on_main_thread(move || {
        WINDOW_MENU_REFRESH_QUEUED.store(false, Ordering::Release);
        if let Err(e) = rebuild_window_menu(&handle) {
            log::debug!("window menu: {e}");
        }
    });
    if queued.is_err() {
        WINDOW_MENU_REFRESH_QUEUED.store(false, Ordering::Release);
    }
}

/// New Window… (disabled at `maxWindows`), a separator, then `main`, the
/// managed child windows (oldest first), and agent chat windows; the
/// focused one is checked.
fn rebuild_window_menu(app: &AppHandle) -> Result<(), String> {
    let Some(menu) = app.try_state::<WindowMenu>() else {
        return Ok(());
    };
    let submenu = &menu.0;
    for item in submenu.items().map_err(|e| e.to_string())? {
        submenu.remove(&item).map_err(|e| e.to_string())?;
    }

    let new_window = MenuItem::with_id(
        app,
        MENU_NEW_WINDOW,
        "New Window…",
        managed_window_count(app) < max_windows(),
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    submenu.append(&new_window).map_err(|e| e.to_string())?;
    submenu
        .append(&PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;

    let mut entries: Vec<(String, String)> = list_windows(app)
        .into_iter()
        .map(|w| {
            let text = window_menu_label(&w.id, &w.title, &w.url, w.popup);
            (w.id, text)
        })
        .collect();
    let mut agents: Vec<(String, String)> = app
        .webview_windows()
        .into_iter()
        .filter(|(label, _)| label.starts_with("agent-"))
        .map(|(label, window)| {
            let title = window.title().unwrap_or_default();
            let text = window_menu_label(&label, &title, "", false);
            (label, text)
        })
        .collect();
    agents.sort();
    entries.extend(agents);

    for (label, text) in entries {
        let focused = app
            .get_webview_window(&label)
            .and_then(|w| w.is_focused().ok())
            .unwrap_or(false);
        let item = CheckMenuItem::with_id(
            app,
            format!("{MENU_WINDOW_PREFIX}{label}"),
            text,
            true,
            focused,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&item).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Brings a window to the front: unminimize, show, focus.
fn bring_to_front(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
    // The click toggled the check mark; rebuild to show the real focus.
    refresh_window_menu(app);
}

/// The View → Allow Popups checkbox, kept so JS/WebDriver changes to the
/// popup switch can move it too.
struct AllowPopupsItem(CheckMenuItem<Wry>);

/// Moves the View → Allow Popups checkbox to `allowed` (no-op without a menu).
pub fn sync_allow_popups(app: &AppHandle, allowed: bool) {
    if let Some(item) = app.try_state::<AllowPopupsItem>() {
        let _ = item.0.set_checked(allowed);
    }
}

pub fn setup_app_menu(
    app: &App,
    app_menu_title: &str,
    show_dev_menu: bool,
    agent_enabled: bool,
) -> Result<(), String> {
    let reload = MenuItem::with_id(app, MENU_RELOAD, "Reload", true, Some("CmdOrCtrl+Shift+R"))
        .map_err(|e| format!("create reload menu item: {e}"))?;

    let edit_submenu = SubmenuBuilder::new(app, "Edit")
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()
        .map_err(|e| format!("build edit menu: {e}"))?;

    // Always present: the app-wide popup switch (initial state from
    // `allowPopups`). Unticked, popups are blocked and the user is asked.
    let allow_popups = CheckMenuItem::with_id(
        app,
        MENU_ALLOW_POPUPS,
        "Allow Popups",
        true,
        popups_allowed(),
        None::<&str>,
    )
    .map_err(|e| format!("create allow popups menu item: {e}"))?;
    app.manage(AllowPopupsItem(allow_popups.clone()));

    let view_submenu = {
        let mut builder = SubmenuBuilder::new(app, "View")
            .item(&reload)
            .item(&allow_popups);

        if agent_enabled {
            let agent_chat = MenuItem::with_id(
                app,
                MENU_AGENT_CHAT,
                "Agent Chat",
                true,
                Some("CmdOrCtrl+Shift+A"),
            )
            .map_err(|e| format!("create agent chat menu item: {e}"))?;
            builder = builder.item(&agent_chat);
        }

        if show_dev_menu {
            let devtools = MenuItem::with_id(
                app,
                MENU_DEVTOOLS,
                "Open DevTools",
                true,
                Some("CmdOrCtrl+Shift+M"),
            )
            .map_err(|e| format!("create devtools menu item: {e}"))?;
            builder = builder.item(&devtools);
        }

        builder
            .build()
            .map_err(|e| format!("build view menu: {e}"))?
    };

    // A plain top-level menu (not AppKit's windowsMenu, which would add its
    // own entries for every NSWindow next to these).
    let window_submenu = SubmenuBuilder::new(app, "Window")
        .build()
        .map_err(|e| format!("build window menu: {e}"))?;
    app.manage(WindowMenu(window_submenu.clone()));

    let app_submenu = SubmenuBuilder::new(app, app_menu_title)
        .quit()
        .build()
        .map_err(|e| format!("build app menu: {e}"))?;

    let menu = MenuBuilder::new(app)
        .item(&app_submenu)
        .item(&edit_submenu)
        .item(&view_submenu)
        .item(&window_submenu)
        .build()
        .map_err(|e| format!("build app menu bar: {e}"))?;

    app.set_menu(menu)
        .map_err(|e| format!("set app menu: {e}"))?;

    refresh_window_menu(app.handle());

    app.on_menu_event(|app, event| match event.id().as_ref() {
        MENU_NEW_WINDOW => open_window_from_menu(app),
        id if id.starts_with(MENU_WINDOW_PREFIX) => {
            bring_to_front(app, &id[MENU_WINDOW_PREFIX.len()..]);
        }
        MENU_RELOAD => {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.reload();
            }
        }
        MENU_DEVTOOLS => {
            if let Err(error) = shell_toggle_devtools(app.clone()) {
                eprintln!("devtools menu: {error}");
            }
        }
        MENU_ALLOW_POPUPS => {
            // Flip from the shell's own state and set the checkbox to match,
            // whether or not the platform already toggled it on click.
            let allowed = !popups_allowed();
            set_popups_allowed_flag(allowed);
            sync_allow_popups(app, allowed);
        }
        MENU_AGENT_CHAT => {
            let state = app.state::<AgentCommandState>();
            if let Err(error) = state.open_chat(app) {
                eprintln!("agent chat menu: {error}");
            }
        }
        _ => {}
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_labels_prefer_title_then_host() {
        assert_eq!(
            window_menu_label("main", "My App", "shell://localhost/", false),
            "Main"
        );
        assert_eq!(
            window_menu_label(
                "shell-window-0",
                "Sign in",
                "https://id.example.com/x",
                false
            ),
            "Sign in"
        );
        assert_eq!(
            window_menu_label("shell-window-1", "  ", "https://id.example.com/x?y", false),
            "id.example.com"
        );
        assert_eq!(
            window_menu_label("shell-window-2", "", "about:blank", false),
            "about:blank"
        );
        assert_eq!(
            window_menu_label("shell-window-3", "", "", false),
            "shell-window-3"
        );
        assert_eq!(window_menu_label("agent-1", "", "", false), "Agent Chat");
    }

    #[test]
    fn window_labels_mark_popups_and_truncate() {
        assert_eq!(
            window_menu_label("shell-window-4", "", "https://pay.example.org/", true),
            "↳ pay.example.org"
        );
        let long = window_menu_label("shell-window-5", &"x".repeat(100), "", true);
        assert_eq!(long.chars().count(), WINDOW_LABEL_MAX_CHARS);
        assert!(long.starts_with("↳ x"));
        assert!(long.ends_with('…'));
        let exact = "y".repeat(WINDOW_LABEL_MAX_CHARS);
        assert_eq!(
            window_menu_label("shell-window-6", &exact, "", false),
            exact
        );
    }
}
