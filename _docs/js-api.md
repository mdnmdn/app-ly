# JavaScript API

Contents HTML receives a global `window.shell` object injected by the Tauri shell before page scripts run.

No npm packages or build step are required in contents HTML.

This is the exhaustive reference. For a task-oriented walkthrough, start with the
[app developer guide](app-agent-guide.md). Every `app.toml` key is listed in
[`app.toml` reference](#apptoml-reference).

The shell also injects [`src-tauri/scripts/shell-shortcuts.js`](../src-tauri/scripts/shell-shortcuts.js) automatically.

## Security defaults and breaking changes

These tightened after the [security audit](wip/security-audit.md). Apps written against earlier
builds may need a change:

| Area | Now | If you relied on the old behavior |
|---|---|---|
| `openFile(name)` | Only inert document, image and audio/video extensions; no shell metacharacters, leading `-`/`.`, trailing dot/space, no extension, no directories. See [`openFile`](#shellopenfilename) | Scripts, executables and `.html`/`.svg`/`.xml` no longer open. Show HTML in `shell.openWindow` instead |
| `window.shell`, `shell.settings` | Injected only on the shell origin (`shell://localhost`, or `http(s)://shell.localhost` on Windows). A page that navigates away loses them | Do not navigate `main` to a remote URL; use `openWindow` |
| Content-Security-Policy | `shell://` pages carry a default CSP header (plus `X-Content-Type-Options: nosniff`). See [`contentSecurityPolicy`](#content-security-policy) | Remote scripts, styles, fonts, `<base>`, form posts and page-level calls to remote hosts are blocked. Use `shell.fetch`, or set `contentSecurityPolicy` |
| `shell://` file serving | Never serves dot-files, `app.toml` or the loaded config, even beside the page | Do not keep assets in dot-files |
| `shell.fetch` | 60 s timeout, 50 MiB body cap (private/loopback hosts stay reachable by design) | Stream or paginate very large downloads |
| `httpStop()` / `wsStop()` | Really close the listener and every pending request or connection | Pending requests answer 503 after stop |
| HTTP / WebSocket servers | Custom HTTP/1.1 layer: one request per connection, `Connection: close` on every reply, headers 16 KiB (431), body 8 MiB (413, not read), chunked uploads 411, 30 s deadline reset per read (408), `Expect: 100-continue` supported; unanswered request 504 after 60 s, 64 connections (503). WebSocket 64 connections, 4 MiB messages, 10 s handshake. WebSocket upgrades from `Origin`s other than loopback, the app's own shell origins and no-`Origin` clients are refused unless listed in `wsStart({ allowedOrigins })` | Browser pages on other origins must be allow-listed |
| `authViaBrowser` | `authUrl` must be `http(s)`; `returnUrl` loopback `http(s)`; callback must be a `GET` on the exact path with the exact 32-hex `sid` | Fixed redirect URLs must use the same path as the registered one |
| `run()` | Output capped at 10 MB per stream; children are killed with their process group on timeout and when the app exits | Redirect large output to a file the program writes itself |
| `[agent]` | `setupHarness` cannot set `executable`/`env`, `isolate` is a floor, only attended permission modes are allowed by default, sessions are controlled by their window and the built-in chat windows only. See [`shell.agent.*`](#shellagent) | Opt in per key: `allowJsHarnessConfig`, `allowJsIsolationOverride`, `allowedPermissionModes` |
| `[agent.security]` | Hosted harnesses get app-ly built-in tools besides `shell.tools`, deny-most: only file tools (inside `dataPath`), main-window size/position/refresh/minimize and screens, `log`, `show_notification`, `get_settings`/`get_config`/`list_commands` by default. Page/window tools, commands, fetch, clipboard and databases are off until a key turns them on. `allowElementInteraction` equals full app privilege, even for an isolated run. Known gap: the in-process server has no auth yet ([audit H5](wip/security-audit.md)), so whatever this table turns on is also reachable by a local process that finds its port while a session runs | Opt in per key in `[agent.security]` |
| `[mcp]` | `allowElementInteraction = true` needs a token; `navigate` is restricted; `/mcp` authenticates before reading the body; tokens can come from `APP_LY_MCP_TOKEN` | Set a token |
| WebDriver | Origin/Host checks, JSON `Content-Type` required, non-loopback host needs a token, token from `APP_LY_WEBDRIVER_TOKEN`. See [webdriver.md](webdriver.md#security) | Send `Content-Type: application/json` on bodies |
| Databases | `ATTACH` of any file is refused; only `""` (used by `VACUUM`) and `:memory:`. Reserved names (same list as the MCP file tools) and dot-names are refused, as is a database path through a symlink that leaves `dataPath` (or dangles) | Open each database by name through `dbQuery`/`dbExecute` |
| Config discovery | A bundled `app.toml` wins over one beside the `.app`/executable unless the bundled file sets `allowSiblingConfig = true`; `./app.toml` is debug-only. See [Config discovery](README.md#config-discovery) | Add `allowSiblingConfig = true` to the bundled file |
| Allowlist example | The documented `extraArgs` example is now `^[\w.][\w./-]*$` so extra arguments cannot start with `-` | Update your own patterns the same way |
| `keychainPrefix` | An empty or blank value fails config validation (`keychainPrefix must not be empty (omit it for the default)`); the keyring layer's fallback to `app-ly` is only a defensive backstop | Omit the key or choose a non-empty prefix |
| DevTools toggle | The shortcuts and the MCP `toggle_devtools` tool are refused (and the menu item hidden) unless `showDevMenu` is enabled | Set `showDevMenu = true` |

## Keyboard shortcuts

Injected into every contents page:

| Shortcut | Action |
|----------|--------|
| `Cmd + Shift + M` or `Cmd + Shift + I` (macOS) / `Ctrl + Shift + M` or `Ctrl + Shift + I` (others) | Toggle the native [Web Inspector](https://v2.tauri.app/develop/debug/) |
| `Cmd + Shift + R` (macOS) / `Ctrl + Shift + R` (others) | Reload the contents page |
| `Cmd + Shift + A` (macOS) / `Ctrl + Shift + A` (others) | Open the built-in [Agent Chat](#shellagent) window (when an `[agent]` table is enabled) |
| Right-click → **Inspect Element** | Open the Web Inspector |
| `Cmd/Ctrl + X` / `+ C` / `+ V` / `+ A` | Cut / Copy / Paste / Select All, via a native **Edit** menu |

The Web Inspector is available when `showDevMenu` is enabled in `app.toml` (default `true` in debug builds, `false` in release). Set `showDevMenu = true` in the external `app.toml` beside your `.app` bundle to enable the menu item and shortcuts in release.

Release builds include the inspector. On macOS it relies on a private API, so the app is not App Store–compatible. The Rust side checks `showDevMenu` too, so the shortcuts (and the MCP `toggle_devtools` tool) are refused when it is off. There is no `shell.toggleDevtools()`.

The same actions are in the native app menu under **View** → **Reload** / **Open DevTools** (DevTools follows `showDevMenu`).

The **Edit** menu (Cut/Copy/Paste/Select All) is always present, unconditionally — it's what gives standard text inputs and `contenteditable` regions working clipboard shortcuts. Nothing to configure. For a Paste *button* that must read files or run without a keyboard gesture, use [`shell.readClipboard()`](#shellreadclipboard). For a Copy *button*, use [`shell.writeClipboard()`](#shellwriteclipboard-text-html-files-).

## `shell.settings`

A plain object (not a function — no `await` needed), available synchronously as soon as `window.shell` exists. Populated at startup from the `[settings]` table in `app.toml`, merged with a `.env` file in the same directory as `app.toml` (`.env` wins on key collisions).

- Only present on the shell origin. A window that navigates to a remote page (including an `agent-*` window) gets neither `window.shell` nor `shell.settings`, so `.env` values cannot be read by remote content.
- All values are strings, same as OS environment variables — parse yourself if you need numbers/booleans.
- Read-only; there is no setter. It reflects `app.toml`/`.env` at process start, not live state.

```toml
# app.toml
[settings]
apiBaseUrl = "https://api.example.com"
```

```
# .env, next to app.toml
apiBaseUrl = "https://staging.api.example.com"
```

```javascript
console.log(shell.settings.apiBaseUrl); // "https://staging.api.example.com"
```

`.env` parsing supports `KEY=VALUE` lines, blank lines, `#` comments, an optional `export ` prefix, and matching `'single'` or `"double"` quotes around the value. No multi-line values, no `\n` escape sequences, no variable interpolation.

## `shell.saveFile(name, contents)`

Writes a text file into the configured `dataPath`.

- `name` — simple filename only (e.g. `"settings.json"`)
- `contents` — string to write
- Returns: `Promise<void>`

```javascript
await shell.saveFile("settings.json", JSON.stringify({ theme: "dark" }));
```

## `shell.readFile(name)`

Reads a text file from `dataPath`.

- `name` — simple filename only
- Returns: `Promise<string>`

```javascript
const raw = await shell.readFile("settings.json");
const settings = JSON.parse(raw);
```

## `shell.deleteFile(name)`

Deletes a file from `dataPath`.

- `name` — simple filename only
- Returns: `Promise<void>` — rejects if the file doesn't exist

```javascript
await shell.deleteFile("old-export.csv");
```

## `shell.renameFile(name, newName)`

Renames/moves a file within `dataPath` (both names are simple filenames, so this cannot move a file outside `dataPath`).

- `name` — current simple filename
- `newName` — new simple filename
- Returns: `Promise<void>` — rejects if `name` doesn't exist or `newName` is invalid

```javascript
await shell.renameFile("draft.csv", "report-2024-01-01.csv");
```

## `shell.openFile(name)`

Opens a file in `dataPath` with the OS's default application for its type (e.g. a `.csv` opens in the default spreadsheet app). Use this to back a "view file" link in your UI.

- `name` — simple filename only, with an allowed extension (case-insensitive): `txt md markdown csv tsv json log pdf docx xlsx pptx odt ods odp epub png jpg jpeg gif webp bmp tif tiff heic avif mp3 wav m4a aac ogg oga flac mp4 m4v mov webm ogv`
- Returns: `Promise<void>` — rejects if the file doesn't exist; resolves once the OS has been asked to open it (doesn't wait for the other app to launch)
- Rejects without opening when the name has no extension or one outside the list, contains shell metacharacters (`& | < > ^ % ! ; \` $ " ' : * ? { }`) or control characters, starts with `-` or `.`, ends with a dot or space, or names a directory

The allowlist exists because a page-written file would otherwise run as code (`.bat`, `.app`, `.terminal`, ...). `html`, `svg`, `xml`, macro Office formats and `rtf` are refused on purpose; render HTML with [`shell.openWindow`](#shellopenwindowurl-options). On Windows the file goes to `ShellExecuteW` (no `cmd /C start`).

```javascript
await shell.openFile("report.csv");
```

## `shell.openFileLocation(name)`

Reveals a file in the OS's file manager (Finder/Explorer), selecting it. On Linux, where there's no universal "select in file manager" action, this opens the enclosing folder instead. Use this to back an "open containing folder" link in your UI.

- `name` — simple filename only
- Returns: `Promise<void>` — rejects if the file doesn't exist

```javascript
await shell.openFileLocation("report.csv");
```

## `shell.onFileDrop(callback)`

Subscribes to native file-drop events on the main window (Finder / Explorer / file manager). Tauri's drag-drop handler stays enabled, so HTML5 `dataTransfer.files` from outside the app does not fire; use this instead. Intra-app HTML5 drag is similarly intercepted — pointer-event drag inside the page is unaffected.

Rust reads each dropped file. The payload never includes filesystem paths.

- `callback` — function receiving `{ type, files }`
  - `type` — `"enter"` | `"over"` | `"drop"` | `"leave"`
  - `files` — array of `{ name, mime, size, body, encoding }`. Populated on `enter` (metadata only: `body` is `null`) and `drop` (body read). `over` and `leave` have an empty `files` array. Directories are skipped.
  - `encoding` — `"text"` if the bytes are UTF-8 with no NUL, `"base64"` otherwise. `null` when `body` is `null`.
  - `body` — file contents, or `null` when the file is larger than 8 MiB (name/mime/size are still present) or on `enter`
- Returns: `Promise<UnlistenFn>` — call the resolved function to stop listening

```javascript
const unlisten = await shell.onFileDrop((event) => {
  if (event.type !== "drop") return;
  for (const file of event.files) {
    if (file.body == null) continue; // oversize
    // file.name, file.mime, file.size, file.encoding
  }
});
```

## `shell.readClipboard()`

Reads the OS pasteboard. No user gesture required — use this to back a Paste button, not instead of `⌘V` / `Ctrl+V` in text fields (those already work via the Edit menu).

- Returns: `Promise<{ text, html, files }>`
  - `text` — plain text, or `null`
  - `html` — HTML flavor, or `null`
  - `files` — same shape as `onFileDrop` (`name`, `mime`, `size`, `body`, `encoding`). Finder/Explorer-copied files are read in Rust from pasteboard file URLs; paths are not included. Bodies follow the same 8 MiB cap.
- Empty clipboard resolves with `{ text: null, html: null, files: [] }`. It does not reject.
- When the clipboard holds files, `text` and `html` are `null` so a file-manager copy cannot leak paths through the string flavors.

```javascript
const clip = await shell.readClipboard();
if (clip.files.length) {
  // import clip.files
} else if (clip.text) {
  // paste clip.text
}
```

## `shell.writeClipboard({ text?, html?, files? })`

Replaces the OS pasteboard. No user gesture required — use this to back a Copy button, not instead of `⌘C` / `Ctrl+C` in text fields (those already work via the Edit menu).

- `text` — plain text to put on the pasteboard, or omit/`null`
- `html` — HTML flavor, or omit/`null`
- `files` — same shape as `onFileDrop` / `readClipboard` (`name`, `mime`, `size`, `body`, `encoding`). `name` is a simple filename (no `/`, `\`, `..`). `body` is required. `encoding` is `"text"` (default) or `"base64"`. Rust writes the bytes to a per-run staging directory (random name, mode `0700` on Unix, deleted when the app exits) and puts that on the pasteboard as a file URL; JS never supplies or receives paths. Same 8 MiB cap as read — oversize files reject the whole write.
- Returns: `Promise<void>`
- Empty `{ text, html, files }` (or `writeClipboard()`) clears the clipboard.
- Empty strings are treated as absent, same as read.

```javascript
await shell.writeClipboard({ text: "hello" });
await shell.writeClipboard({
  text: "Name,Amount\nAda,12",
  html: "<table><tr><td>Ada</td><td>12</td></tr></table>",
});
await shell.writeClipboard({
  files: [{ name: "export.csv", mime: "text/csv", body: "a,b\n1,2", encoding: "text" }],
});
```

`readClipboard` still hides `text`/`html` when the pasteboard holds files (Finder-copy protection). A write that sets both files and strings will copy both for other apps, but a later `readClipboard` in this shell will only return the files.

## `shell.log(message, level?)`

Appends a line to `dataPath/logs/shell.log`. Control characters (newlines included) and bidi overrides in `message` and `level` become spaces so a message cannot forge extra records, and each line is capped at 8 KiB.

- `message` — log text
- `level` — optional level string, default `"info"`
- Returns: `Promise<void>`

```javascript
await shell.log("user clicked save", "info");
```

## `shell.notify(title, body)`

Shows a native desktop notification.

- `title` — notification title
- `body` — notification body
- Returns: `Promise<void>`

```javascript
await shell.notify("Done", "Export finished");
```

## `shell.fetch(url, options?)`

HTTP/HTTPS client proxied through Rust. Bypasses browser CORS limits of the `shell://` webview origin. Requests time out after 60 s and response bodies are capped at 50 MiB (the call rejects past either). There is deliberately no private-address filter: `localhost` and LAN hosts are reachable, so treat page script that can call `fetch` as able to reach them.

- `url` — `http://` or `https://` URL
- `options` — optional object:
  - `method` — `GET`, `POST`, `PUT`, `PATCH`, `DELETE` (default `GET`)
  - `headers` — object of header name → value
  - `body` — request body string
- Returns: `Promise<{ ok, status, statusText, headers, body }>`

```javascript
const response = await shell.fetch("https://api.example.com/items", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ q: "test" }),
});

if (response.ok) {
  const data = JSON.parse(response.body);
}
```

## `shell.get(url, headers?)`

Convenience wrapper for `shell.fetch` with `GET`.

```javascript
const response = await shell.get("https://httpbin.org/get");
```

## `shell.post(url, body, headers?)`

Convenience wrapper for `shell.fetch` with `POST`.

```javascript
const response = await shell.post(
  "https://httpbin.org/post",
  JSON.stringify({ hello: "world" }),
  { "Content-Type": "application/json" },
);
```

## `shell.getWindowPosition()`

Returns the main window position in physical screen pixels (top-left of the outer frame, including title bar).

- Returns: `Promise<{ x: number, y: number }>`

```javascript
const { x, y } = await shell.getWindowPosition();
```

## `shell.setWindowPosition(x, y)`

Moves the main window. Coordinates are physical screen pixels, matching `getWindowPosition`.

- `x` — horizontal position
- `y` — vertical position
- Returns: `Promise<void>`

```javascript
await shell.setWindowPosition(120, 80);
```

## `shell.getWindowSize()`

Returns the main window client area size in physical pixels (content region, excluding title bar and borders). Matches the size used by `setWindowSize`.

- Returns: `Promise<{ width: number, height: number }>`

```javascript
const { width, height } = await shell.getWindowSize();
```

## `shell.setWindowSize(width, height)`

Resizes the main window client area in physical pixels.

- `width` — content width
- `height` — content height
- Returns: `Promise<void>`

```javascript
await shell.setWindowSize(1024, 768);
```

## `shell.minimize()`

Minimizes the main window to the dock/taskbar.

- Returns: `Promise<void>`

```javascript
await shell.minimize();
```

## `shell.getScreens()`

Lists all connected displays and marks which one is primary and which one contains the main window.

All sizes and positions are in physical screen pixels. Use `scaleFactor` on each entry to convert to logical pixels (`logical = physical / scaleFactor`).

- Returns: `Promise<{ screens, primaryIndex, currentIndex }>`

Each `screens` entry:

| Field | Type | Description |
|-------|------|-------------|
| `name` | `string \| null` | Display name when available |
| `size` | `{ width, height }` | Full monitor resolution |
| `position` | `{ x, y }` | Monitor top-left in the virtual desktop |
| `workArea` | `{ x, y, width, height }` | Usable area (excludes menu bar, dock, etc.) |
| `scaleFactor` | `number` | Device pixel ratio |
| `isPrimary` | `boolean` | OS primary display |
| `isCurrent` | `boolean` | Display containing the main window |

```javascript
const { screens, primaryIndex, currentIndex } = await shell.getScreens();

for (const screen of screens) {
  console.log(screen.name, screen.workArea.width, screen.workArea.height);
}

const primary = screens[primaryIndex];
```

## `shell.getScreenAt(x, y)`

Returns the display that contains a point in physical screen coordinates.

- `x` — horizontal position
- `y` — vertical position
- Returns: `Promise<screen>` — same shape as one `screens` entry from `getScreens()`

```javascript
const screen = await shell.getScreenAt(1200, 400);
```

## `shell.openWindow(url, options?)`

Opens a new child webview window — for flows the main window can't run itself, e.g. an external OAuth/login page you need to observe and drive.

- `url` — `http://` or `https://` URL only, same rule as `fetch`
- `options` — optional object:
  - `title` — window title (default: platform default, untitled)
  - `width` — logical pixel width (default `480`)
  - `height` — logical pixel height (default `640`)
  - `target` — `"window"` (default) opens a managed child window; `"browser"` opens the URL in the system default browser
  - `popups` — policy for `target="_blank"` links and `window.open` inside this window: `"window"` (default; open a managed window), `"browser"` (system browser), or `"deny"`. Popups inherit the opener's policy and can open further popups. Only `http(s)` is honoured (plus `about:blank` under `"window"`)
- Returns: `Promise<{ id, target }>` — `{ id: string, target: "window" }`, or `{ id: null, target: "browser" }` when opened in the system browser. `id` is an internal window label, not a DOM handle
- Rejects with `window limit reached (maxWindows = N)` when `maxWindows` managed child windows are already open (see [Window limit](#window-limit-maxwindows))

The main window's own policy for `target="_blank"` / `window.open` is the top-level `popups` key in `app.toml` (`"window"` | `"browser"` | `"deny"`, default `"browser"`; an unknown value fails config parse). `_blank` links in the main window open in the system browser by default.

Popups keep `window.opener` only on Windows/Linux and only when the opener is a child window, so OAuth `postMessage` flows inside child windows work there. Otherwise the popup opens as a fresh managed window at the requested URL, the page's `window.open` returns `null`, and scripted `about:blank` popups are refused:

- on macOS always — wry shares the WebKit script/IPC controller between opener and popup, which would route the popup's IPC through the opener and cut the opener's IPC when the popup closes
- for popups of the main window on every platform — a remote page holding `opener` on `main` could navigate the app window itself (`opener.location = ...`)

```javascript
const { id } = await shell.openWindow("https://accounts.example.com/oauth/authorize?...", {
  title: "Sign in",
  width: 480,
  height: 640,
});
```

### Navigation of `main` and agent windows

`main` is meant to stay on app content. On **Windows** a top-level navigation of `main` to anything but the shell origin (link or `location = ...`) is cancelled and routed through the `popups` policy instead (system browser by default), with the same Allow Popups prompt and caps as `window.open`. On macOS/Linux the engine's hook cannot tell frames apart, so there is no such guard; instead `window.shell` and `shell.settings` are only injected on the shell origin, so a remote page `main` is sent to gets neither. Agent windows (`agent-*`) additionally accept only `shell://localhost` URLs in `shell.agent.openWindow` and block navigation off the shell origin (remote iframes are blocked on macOS/Linux).

**Popup prompt.** When popups are unticked, one prompt is shown at a time app-wide; further requests are dropped while it is open. On Windows/Linux the prompt is an in-page dialog in `main`; unanswered, it counts as refused after 120 s but stays open until answered (its slot is released after 10 minutes if `main` navigated). It evaluates a script, so an app CSP without `'unsafe-eval'` breaks it and the popup is refused.

### Window limit (`maxWindows`)

At most `maxWindows` managed child windows can be open at once — top-level `app.toml` key, default **6**, must be at least 1 (`0` fails config parsing). It counts every `openWindow` window, popup, WebDriver `POST /window/new` window and **Window → New Window…** window; the main window and agent chat windows don't count. At the limit `openWindow` rejects with `window limit reached (maxWindows = N)`, popups are denied (logged as a warning), WebDriver `POST /window/new` answers `unsupported operation` with that message, and the MCP `open_window` tool returns it as its error. With the default, the per-opener popup cap of 10 below can't be reached.

### Popup limits and the Allow Popups switch

A page can't flood the desktop with `window.open` loops:

- at most **10** open popups per opener window and an opener chain at most **4** popups deep
- at most `maxWindows` managed child windows open at once (see below)
- at most one system-browser open per opener window per **1 s**
- excess requests are denied and logged as a warning

**View → Allow Popups** (native menu checkbox, always present) is the app-wide switch. Its initial state comes from the top-level `allowPopups` key in `app.toml` (default `true`), independent of `popups`; toggling it at runtime is not persisted. Unticked, every `target="_blank"` / `window.open` request from the main window and from child windows is blocked and the user is asked first: *"This page wants to open a popup: <url> … Popups are disabled (View → Allow Popups). Open it anyway?"* (URLs longer than 200 characters are cut). On macOS this is a native dialog; on Windows/Linux the prompt is shown in the **main** window, never in the page that asked, so the requesting page cannot answer it. Confirming opens the URL per that window's policy: `"window"` → a managed window **without** `window.opener` (scripted `about:blank` popups can't be confirmed), `"browser"` → the system browser. A `"deny"` policy never prompts. At most one prompt per source window is pending; further requests meanwhile, or within 1 s of the last prompt, are dropped. An unanswered prompt expires after 120 s.

## `shell.getPopupsAllowed()` / `shell.setPopupsAllowed(allowed)`

Read or set the View → Allow Popups switch; the menu checkbox follows. Not persisted.

- Returns: `Promise<boolean>` / `Promise<void>`

```javascript
if (!(await shell.getPopupsAllowed())) await shell.setPopupsAllowed(true);
```


## `shell.listWindows()`

Lists open managed windows: the main window first, then child windows and popups. Agent chat windows (`agent-*`) are excluded.

- Returns: `Promise<Array<{ id, url, title, openerId, popup }>>` — `openerId` is the opening window's id (or `null`), `popup` is `true` for windows opened by a page's `_blank` / `window.open`

```javascript
const windows = await shell.listWindows();
```

## `shell.onWindowOpened((info) => void)`

Subscribes to child windows and popups opening (event `shell://window-opened`), including popups opened by a page rather than by `openWindow`.

- `info` — `{ id, url, openerId, popup }`
- Returns: `Promise<UnlistenFn>` — call the resolved function to stop listening

```javascript
const unlisten = await shell.onWindowOpened(({ id, url, openerId, popup }) => {
  console.log("window opened", id, url, popup ? `popup of ${openerId}` : "");
});
```

## `shell.closeWindow(id)`

Closes a window previously opened with `openWindow`. `agent-*` ids are refused.

- `id` — the id returned by `openWindow`; `"main"` is rejected
- Returns: `Promise<void>`

```javascript
await shell.closeWindow(id);
```

## `shell.onWindowNavigated((id, url) => void)`

Subscribes to navigation events from every child window opened via `openWindow` and every popup (including redirects). Fires for all child windows — filter by `id` yourself.

Child windows may not load the app's own content or local files: `shell:`, `tauri:`, `asset:`, `file:` and their Windows `http(s)://<scheme>.localhost` form are cancelled. Everything else is allowed — the navigation hook also fires for iframes on macOS/Linux (wry passes only a URL), so a stricter filter would break `data:`/`blob:` iframes on remote pages. The event fires before that check, so a custom-scheme OAuth callback (`myapp://...`) stays observable; for the same reason, on macOS/Linux it can also report iframe navigations. The window's tracked URL (`listWindows`, WebDriver) comes from main-frame page loads only.

- Returns: `Promise<UnlistenFn>` — call the resolved function to stop listening

```javascript
const unlisten = await shell.onWindowNavigated((windowId, url) => {
  if (windowId !== id) return;
  if (url.startsWith("https://yourapp.example.com/callback")) {
    const code = new URL(url).searchParams.get("code");
    shell.closeWindow(id);
    unlisten();
  }
});
```

## `shell.onWindowLoaded((id, url) => void)`

Subscribes to page-load-finished events from every child window opened via `openWindow`. Unlike `onWindowNavigated` (which fires as navigation starts/redirects), this fires once the page has actually finished loading — useful when you need the DOM settled before calling `getWindowBody`/`evalWindow`.

- Returns: `Promise<UnlistenFn>` — call the resolved function to stop listening

```javascript
const unlisten = await shell.onWindowLoaded((windowId, url) => {
  if (windowId !== id) return;
  console.log("child window finished loading", url);
});
```

## `shell.getWindowBody(id)`

Returns the `innerText` of `document.body` in a child window opened via `openWindow`. Useful for reading what an external page (e.g. a login flow) is currently showing.

- `id` — the id returned by `openWindow`
- Returns: `Promise<string>` — empty string if the window has no body yet

```javascript
const text = await shell.getWindowBody(id);
```

## `shell.evalWindow(id, code)`

Runs `code` as a function body inside a child window and returns its result. `code` may use `return` and `await` — it always runs as if inside an `async` function, so a returned Promise is resolved before the result comes back to your JS.

- `id` — the id returned by `openWindow`, or `"main"` for the shell's own window; `agent-*` ids are refused (as for `getWindowBody` and `closeWindow`)
- `code` — JS source, executed as the body of an `async` function in the target window
- Returns: `Promise<any>` — rejects with the thrown error's message if `code` throws

```javascript
const title = await shell.evalWindow(id, "return document.title;");

const status = await shell.evalWindow(
  id,
  "const res = await fetch('/api/status'); return res.status;",
);
```

## `shell.onWindowClosed((id) => void)`

Subscribes to child windows closing, whether via `closeWindow` or the user closing the window manually. Useful for cleaning up if the user abandons a flow (e.g. closes an OAuth popup without completing it).

- Returns: `Promise<UnlistenFn>` — call the resolved function to stop listening

```javascript
const unlisten = await shell.onWindowClosed((windowId) => {
  if (windowId === id) unlisten();
});
```

## `shell.authViaBrowser(authUrl, options?)`

Runs a browser-based sign-in flow (e.g. SAML/SSO) in the user's **system** default browser instead of a child webview, then waits for the backend to redirect back to a one-time local HTTP callback and returns the resulting auth code. Use this instead of `openWindow` + `onWindowNavigated` when the identity provider blocks embedded webviews (common for SSO/SAML providers).

- `authUrl` — the `http(s)://` URL that starts the sign-in flow. Any other scheme (`file:`, custom schemes) rejects before the browser is opened. It gets `returnUrl=<encoded callback>` appended as a query parameter (joined with `&` if `authUrl` already has a `?`) — your backend must redirect the browser back to that exact URL, with an `authCode=<value>` query parameter, once sign-in completes.
- `options` — optional. Either a plain number (treated as `timeoutMs`), or an object:
  - `timeoutMs` — how long to wait for the callback before giving up. Default `120000` (2 minutes).
  - `returnUrl` — override the callback URL instead of the auto-generated one. Must be `http(s)://` on `localhost`/`127.0.0.1`/`::1`, with an explicit port; other hosts reject. Use this only if your identity provider requires a fixed, pre-registered redirect URL — leave it unset otherwise, which lets the shell pick any free local port.
- Returns: `Promise<string>` — the `authCode` value read off the callback request's query string. Exchange it for a real token yourself (e.g. via `shell.post` to your backend) — this call does not do the token exchange.

```javascript
const authCode = await shell.authViaBrowser(
  "https://idp.example.com/saml/login?service=myapp",
);

const res = await shell.post(
  "https://api.example.com/auth/exchange",
  JSON.stringify({ authCode }),
  { "Content-Type": "application/json" },
);
```

With a fixed, pre-registered redirect URL and a longer timeout:

```javascript
const authCode = await shell.authViaBrowser("https://idp.example.com/saml/login", {
  timeoutMs: 300_000,
  returnUrl: "http://127.0.0.1:41417/callback",
});
```

Behavior notes:

- Opens the URL with the OS's default browser opener (same mechanism as `openFile`), not a Tauri window — there is no `id` to track, close, or `evalWindow` into.
- A single shared background TCP listener handles all auth callbacks, so multiple `authViaBrowser` calls can run concurrently without port conflicts. Each flow is identified by a random 32-hex `sid` embedded in the return URL; the callback is matched exactly (empty, short or wrong `sid` values never match another flow's callback).
- The callback must be a `GET` on the exact callback path (`/callback`, or the path of your `returnUrl`) carrying that flow's `sid`; other methods or paths are ignored. Requests are capped at 8 KiB, 5 s to arrive, 16 connections at once.
- The callback listener accepts exactly one real request per flow (it ignores stray/empty requests without an `error` or `authCode` param, such as browser favicon fetches) and shows the caller a static "you can close this tab" HTML page — it does not redirect anywhere.
- If the backend redirects with `?error=...` instead of `?authCode=...`, the promise rejects with `"authentication error: <value>"`.
- If nothing hits the callback before `timeoutMs` elapses, the promise rejects with `"authentication timed out waiting for browser callback"`.
- `returnUrl`, when provided, should be loopback-only (`localhost`/`127.0.0.1`/`::1`). A unique `sid` is automatically appended so multiple concurrent flows with the same `returnUrl` are safely disambiguated.

## `shell.secretSet(service, account, password)`

Stores a secret in the OS system keychain (macOS Keychain, Linux Secret Service, Windows Credential Manager) via keyring-rs.

- `service` — logical service name, e.g. `"myapp"`
- `account` — account/user identifier, e.g. `"api-key"` or `"user@example.com"`
- `password` — the secret value to store
- Returns: `Promise<void>`

```javascript
await shell.secretSet("myapp", "api-key", "sk-abc123...");
```

## `shell.secretGet(service, account)`

Retrieves a secret from the OS system keychain.

- `service` — logical service name
- `account` — account/user identifier
- Returns: `Promise<string>` — the stored password; rejects if the entry does not exist

```javascript
const key = await shell.secretGet("myapp", "api-key");
```

## `shell.secretDelete(service, account)`

Deletes a secret from the OS system keychain.

- `service` — logical service name
- `account` — account/user identifier
- Returns: `Promise<void>` — rejects if the entry does not exist

```javascript
await shell.secretDelete("myapp", "api-key");
```

## `shell.httpStart(options?)`

Starts a local HTTP server on `127.0.0.1`. Incoming requests are forwarded to your JS code via the `shell://http-request` event.

- `options` — optional object:
  - `port` — port to bind (default `0` = any available port)
- Returns: `Promise<{ port: number }>` — the actual bound port

Limits: the server speaks a minimal HTTP/1.1 itself. Each connection carries one request and every reply sends `Connection: close`. Request line plus headers are capped at 16 KiB (`431`), bodies at 8 MiB (`413`, the body is not read), chunked uploads get `411`, and `Expect: 100-continue` is answered. The 30 s deadline is reset by each read (`408` when it passes). At most 64 connections are open (extra get `503`), and a request you have not answered within 60 s gets `504`.

You must listen for `shell://http-request` events before or shortly after starting the server, and respond via `shell.httpRespond()` for each request. The server thread blocks until a response is received.

```javascript
const { port } = await shell.httpStart({ port: 0 });
console.log("HTTP server on port", port);

await shell.onHttpRequest(async (req) => {
  console.log(req.method, req.url, req.headers);
  await shell.httpRespond(req.id, 200, { "Content-Type": "text/plain" }, "Hello");
});
```

## `shell.httpRespond(id, status, headers?, body?)`

Sends an HTTP response for a previously received request.

- `id` — the request id from the `shell://http-request` event payload
- `status` — HTTP status code, 100–999 (e.g. `200`, `404`); anything else rejects
- `headers` — optional object of response header names to values; headers with invalid names or CR/LF in the value, and `Content-Length`, `Connection` and `Transfer-Encoding`, are dropped
- `body` — optional response body string
- Returns: `Promise<void>` — rejects if the request id is unknown or already responded

```javascript
await shell.httpRespond(req.id, 200, { "Content-Type": "application/json" }, JSON.stringify({ ok: true }));
```

## `shell.httpStop()`

Stops the HTTP server: the listener closes (the port is released), pending requests are answered `503`, and later `httpRespond` calls for them reject.

- Returns: `Promise<void>`

```javascript
await shell.httpStop();
```

## `shell.onHttpRequest(callback)`

Subscribes to incoming HTTP requests.

- `callback` — function receiving `{ id, method, url, headers, body }`
- Returns: `Promise<UnlistenFn>` — call the resolved function to stop listening

```javascript
const unlisten = await shell.onHttpRequest((req) => {
  shell.httpRespond(req.id, 200, {}, "OK");
  unlisten(); // handle only one request
});
```

## `shell.wsStart(options?)`

Starts a local WebSocket server on `127.0.0.1`. New connections, incoming messages, and disconnections are forwarded to your JS code via events.

- `options` — optional object:
  - `port` — port to bind (default `0` = any available port)
  - `allowedOrigins` — array of extra `Origin` values allowed to connect, compared exactly and case-insensitively (trailing `/` ignored); `"*"` allows any. Default: loopback origins, the app's own shell origins (`shell://localhost`, `http(s)://shell.localhost` on Windows) and clients that send no `Origin` (non-browser clients) only. Browsers do not apply same-origin policy to WebSockets, so any web page can try to connect; list only origins you trust. Refused upgrades answer `403`.
- Returns: `Promise<{ port: number }>` — the actual bound port

Limits: 64 connections (extra upgrades get `503`), 4 MiB per message or frame, 10 s for the upgrade request.

```javascript
const { port } = await shell.wsStart({ port: 0 });
const { port: open } = await shell.wsStart({ allowedOrigins: ["https://app.example.com"] });
console.log("WS server on port", port);
```

## `shell.wsSend(id, data)`

Sends a text message to a connected WebSocket client.

- `id` — the connection id from the `shell://ws-connection` event
- `data` — text string to send
- Returns: `Promise<void>` — rejects if the connection is not found or closed

```javascript
await shell.wsSend(connId, "Reply");
```

## `shell.wsClose(id)`

Closes a WebSocket connection gracefully.

- `id` — the connection id from the `shell://ws-connection` event
- Returns: `Promise<void>`

```javascript
await shell.wsClose(connId);
```

## `shell.wsStop()`

Stops the WebSocket server: the listener closes (the port is released) and all active connections are closed.

- Returns: `Promise<void>`

```javascript
await shell.wsStop();
```

## `shell.onWsConnection(callback)`

Subscribes to new WebSocket client connections.

- `callback` — function receiving `{ id, origin, path }` each time a client connects. `origin` is the upgrade request's `Origin` header (`null` when absent); `path` is the request path. Use them to refuse clients: call `wsClose(id)`.
- Returns: `Promise<UnlistenFn>`

```javascript
const unlisten = await shell.onWsConnection(({ id, origin, path }) => {
  console.log("client connected:", id, origin, path);
});
```

## `shell.onWsMessage(callback)`

Subscribes to WebSocket text messages from any connected client.

- `callback` — function receiving `{ id, data }` where `id` is the connection id and `data` is the text payload
- Returns: `Promise<UnlistenFn>`

```javascript
await shell.onWsMessage(({ id, data }) => {
  console.log(`message from ${id}:`, data);
});
```

## `shell.onWsClose(callback)`

Subscribes to WebSocket client disconnections.

- `callback` — function receiving `{ id }`
- Returns: `Promise<UnlistenFn>`

```javascript
await shell.onWsClose(({ id }) => {
  console.log("client disconnected:", id);
});
```

## Running programs (`[[allowedCommands]]`)

`shell.run` and `shell.spawn` execute local programs. There is no general "run this command line" API — a program can only be started if the app author listed it in `app.toml` under `[[allowedCommands]]`, and JS refers to it by the `name` given there.

```toml
[[allowedCommands]]
name = "git"                                  # required. Alias JS passes to shell.run/spawn. Unique.
program = "git"                               # required. Executable: bare name (resolved via PATH) or absolute path.
args = ["^(status|log|diff)$", "^--oneline$"] # optional. Positional regex allowlist, one pattern per arg index.
extraArgs = "^[\\w.][\\w./-]*$"               # optional. Pattern for every arg beyond the ones in `args`. Must not allow a leading "-" (option injection).
maxArgs = 8                                   # optional. Hard cap on argument count.
cwd = "repo"                                  # optional. Working directory, relative to the app.toml directory (absolute paths allowed). Default: the app.toml directory.
timeoutMs = 30000                             # optional. Default timeout when the JS caller does not pass one. Absent = no timeout.
env = { GIT_PAGER = "cat" }                   # optional. Extra env vars, merged over the inherited environment.
```

Repeat the `[[allowedCommands]]` block once per program. Omitting the table entirely means no process execution is possible at all — every `run`/`spawn` call rejects.

### Security model

- **The allowlist is the entire policy.** Only a listed `program` can run, and only under its own `name`. Nothing else on the machine is reachable through this API.
- **Nothing goes through a shell.** `app-ly` always spawns the executable directly (`Command::new(program).args(...)`), never `sh -c` / `cmd /c`. There is no shell-injection surface, and equally no globbing, pipes, redirection, `&&`, or quoting rules — every argument reaches the program verbatim. Chain steps in JS instead of in a command line.
- **`program`, `cwd`, and `env` come from `app.toml` only.** JS can never supply them. This is a deliberate limitation: a page can pick a listed command and pass arguments, and that is all. Per call, JS supplies exactly the entry `name`, an argument array, and `timeoutMs` / `stdin`.
- **Patterns are implicitly fully anchored.** Each configured pattern `P` is compiled as `^(?:P)$` ([Rust `regex` syntax](https://docs.rs/regex/latest/regex/#syntax)). So `"status"` matches only `status` — it does **not** match `xstatusy`. Writing `"^status$"` yourself is fine too; the anchors nest harmlessly.
- **Omitting both `args` and `extraArgs` leaves arguments unrestricted** for that program — the allowlist then constrains only *which* executable runs, not what it is asked to do. This is the loosest possible setting: an unrestricted `git` entry permits `git push --force`. Regex limiting is opt-in, so add at least `extraArgs` (and ideally `maxArgs`) to anything that isn't trivially harmless.
- **Do not let `extraArgs` start with `-`.** A pattern such as `^[\w./-]+$` accepts `--no-index`-style options, which many programs treat as flags. Use `^[\w.][\w./-]*$` (first character a word character or dot) or list exact patterns in `args`.
- **Bare `program` names resolve through `PATH` at every spawn.** Use absolute paths in production configs.
- **Process groups.** On Unix each child runs in its own process group; a timeout or `kill` ends the whole group, and every tracked child is killed when the app exits.
- `env` values are never exposed to JS — `shell.listCommands()` reports only `name`, `program`, `argsRestricted`, and `timeoutMs`.

### Argument matching rules

- Neither `args` nor `extraArgs` present → any arguments are accepted (still subject to `maxArgs`).
- `args` present → the argument at index `i` must match `args[i]`.
- Arguments at index ≥ `args.length` are **rejected**, unless `extraArgs` is set — then each of them must match `extraArgs`.
- `extraArgs` present without `args` → every argument must match `extraArgs`.
- Passing **fewer** arguments than there are patterns is allowed; trailing positional patterns are optional.
- More arguments than `maxArgs` → rejected.
- An invalid regex in the config does not crash startup: `run`/`spawn` for that one entry reject with an error naming the entry and the bad pattern.

Rejection messages are actionable, e.g. `command "git": argument 1 ("push") does not match allowed pattern ^(status|log|diff)$`.

### What rejects vs. what resolves

The promise rejects only on **policy or spawn** failures. A program that runs and fails is a normal result, not an error.

| Situation | Outcome |
|-----------|---------|
| No `[[allowedCommands]]` entry with that `name` | **Rejects** — `no allowed command named "curl" — this app.toml has no [[allowedCommands]]` (or lists the names that are allowed) |
| An argument fails its pattern, or `maxArgs` is exceeded | **Rejects** |
| Invalid regex in that entry's config | **Rejects** |
| Executable not found / cannot be spawned | **Rejects** |
| Program ran and exited non-zero | **Resolves** — check `code` yourself |
| Timeout elapsed and the child was killed | **Resolves** with `timedOut: true` and the output collected so far |
| `write` / `closeStdin` / `exit` / `kill` / `setTimeout` on a process that already exited | **Rejects** — `process proc-3 not found or already exited`. Guard with `exited` if the process may have finished |

### Timeouts

`timeoutMs` in config is a default, not a ceiling: JS may pass a longer one or clear it on a spawned process. (A `maxTimeoutMs` cap is not available in this build.)

The effective timeout is the per-call `options.timeoutMs` if given, otherwise the entry's `timeoutMs`, otherwise none (the child may run forever). On timeout the child is killed and the call **resolves** with `timedOut: true` — it never rejects — carrying whatever output had been collected. `code` is `null` whenever the process was killed or signalled rather than exiting on its own. `signal` is Unix-only and is always `null` on Windows.

For a spawned process the timeout is not fixed at spawn time — `proc.setTimeout(ms)` re-arms it from the moment you call it, and `proc.setTimeout(null)` removes it. See [`shell.spawn`](#shellspawnname-args-options).

## `shell.run(name, args?, options?)`

Runs an allowlisted program to completion and returns everything it produced. The wait happens off the UI thread, so the webview stays responsive.

- `name` — the `name` of an `[[allowedCommands]]` entry
- `args` — optional array of string arguments (default `[]`), validated against that entry
- `options` — optional object:
  - `timeoutMs` — kill the child after this many milliseconds; overrides the entry's `timeoutMs`
  - `stdin` — string written to the child's stdin, which is then closed
- Returns: `Promise<{ stdout, stderr, code, signal, timedOut }>`
- Output is capped at 10 MB per stream; the rest is read and dropped (so the child never blocks) and a `[app-ly: output truncated, N more bytes dropped]` marker is appended. Use `spawn` to stream larger output.

| Field | Type | Description |
|-------|------|-------------|
| `stdout` | `string` | Everything written to stdout |
| `stderr` | `string` | Everything written to stderr |
| `code` | `number \| null` | Exit status; `null` if the process was killed or signalled |
| `signal` | `number \| null` | Terminating signal (Unix only; always `null` on Windows) |
| `timedOut` | `boolean` | `true` if the child was killed because the timeout elapsed |

When the second argument is a non-array object it is treated as `options`, so `shell.run("echo", { timeoutMs: 1000 })` runs the command with no arguments.

```javascript
const { stdout, stderr, code, timedOut } = await shell.run("git", ["status"], {
  timeoutMs: 5000,
});

if (timedOut) {
  console.warn("git status took too long");
} else if (code !== 0) {
  console.error("git failed:", code, stderr);
} else {
  console.log(stdout);
}
```

Feeding the child stdin:

```javascript
const { stdout } = await shell.run("wc", ["-l"], { stdin: "a\nb\nc\n" });
```

## `shell.spawn(name, args?, options?)`

Starts an allowlisted program and streams its output as it arrives, instead of waiting for it to finish. Use it for long-running or chatty commands, or when you need to write to stdin while the process runs.

- `name` — the `name` of an `[[allowedCommands]]` entry
- `args` — optional array of string arguments (default `[]`), validated exactly as in `shell.run`
- `options` — optional object:
  - `timeoutMs` — kill the child after this many milliseconds; overrides the entry's `timeoutMs`
- Returns: `Promise<ChildProcess>` — resolves once the process has been spawned

The same 2-argument overload applies: `shell.spawn("ping", { timeoutMs: 10000 })`.

The resolved `ChildProcess` object:

| Member | Type | Description |
|--------|------|-------------|
| `id` | `string` | Shell-assigned process id (e.g. `"proc-0"`), used by the underlying events |
| `pid` | `number \| null` | OS process id, when the platform reports one |
| `onStdout(cb)` | `(data: string) => void` → `unsubscribe` | Called with each stdout chunk as it arrives |
| `onStderr(cb)` | `(data: string) => void` → `unsubscribe` | Called with each stderr chunk as it arrives |
| `onExit(cb)` | `({ code, signal, timedOut }) => void` → `unsubscribe` | Called once, when the process ends |
| `write(data)` | `(string) => Promise<void>` | Writes to the child's stdin |
| `closeStdin()` | `() => Promise<void>` | Closes stdin, so the child sees EOF |
| `kill()` | `() => Promise<void>` | Forcefully kills the child (`SIGKILL` on Unix) — it cannot clean up |
| `exit()` | `() => Promise<{ graceful }>` | Asks the child to exit (`SIGTERM` on Unix) so it can run its own shutdown |
| `setTimeout(ms)` | `(number \| null) => Promise<void>` | Sets the timeout **while the process runs**, counted from now; `null` clears it |
| `exited` | `Promise<{ code, signal, timedOut }>` | Resolves once the process ends; never rejects |
| `[Symbol.asyncIterator]` | yields `{ stream, data }` | `for await` over all output; `stream` is `"stdout"` or `"stderr"` |

Behavior worth relying on:

- Each `onStdout` / `onStderr` / `onExit` returns an **unsubscribe function** — call it to stop receiving that stream.
- **No output is lost.** Chunks that arrive before you attach a handler are queued and flushed to the first handler registered for that stream, and an `onExit` handler attached after the process already ended still fires.
- `exited` resolves the same way whether you await it before or after the process ends, and resolves (never rejects) even on kill or timeout — `code` is then `null` and `timedOut` tells you which it was.
- Async iteration yields chunks in arrival order and ends when the process exits; chunks produced while you are awaiting the next value are queued, and starting iteration after some output has arrived still replays it.
- `exit()` is the polite stop and `kill()` is the forceful one. `exit()` sends `SIGTERM`, which the child may trap, delay, or ignore entirely — so it resolves when the *signal was sent*, not when the process is gone. Await `exited` to know it actually stopped. It resolves `{ graceful: true }` on Unix; on Windows there is no `SIGTERM`, so it falls back to a forceful kill and reports `{ graceful: false }`.
- `setTimeout(ms)` re-arms the deadline from the moment you call it, so it both extends and shortens: it works on a process spawned with no timeout at all, and calling it repeatedly (say, on each chunk of output) gives you an **inactivity timeout**. `setTimeout(null)` removes the deadline. A timeout that fires kills the process the same way a spawn-time timeout does — `exited` resolves with `timedOut: true`.
- `shell.spawn` subscribes to its own events, so there is no `onProcess*` API to call yourself.

Streaming output into the DOM:

```javascript
const proc = await shell.spawn("git", ["log", "--oneline"], { timeoutMs: 10000 });
const out = document.getElementById("out");

const stopOut = proc.onStdout((data) => {
  out.textContent += data;
});
proc.onStderr((data) => console.warn("stderr:", data));

const { code, signal, timedOut } = await proc.exited;
stopOut();
out.textContent += `\n[exit code=${code} signal=${signal} timedOut=${timedOut}]`;
```

The same thing as an async iteration, with a cancel button:

```javascript
const proc = await shell.spawn("ping", ["-c", "5", "127.0.0.1"]);

cancelButton.onclick = () => proc.kill();

for await (const { stream, data } of proc) {
  out.textContent += stream === "stderr" ? `! ${data}` : data;
}

const { code, timedOut } = await proc.exited;
```

Driving a process through stdin:

```javascript
const proc = await shell.spawn("sort");

proc.onStdout((data) => (out.textContent += data));

await proc.write("banana\n");
await proc.write("apple\n");
await proc.closeStdin(); // sort only produces output once its input ends

await proc.exited;
```

Stopping a process politely, with a deadline as the fallback:

```javascript
const proc = await shell.spawn("server", ["--watch"]);

stopButton.onclick = async () => {
  await proc.exit();          // ask it to shut down cleanly
  await proc.setTimeout(5000); // but don't wait forever
};

const { code, timedOut } = await proc.exited;
if (timedOut) console.warn("it ignored SIGTERM and was killed");
```

An inactivity timeout — re-arm the deadline on every chunk, so the process is
killed only after it has been quiet for 10 seconds:

```javascript
const proc = await shell.spawn("tailer", ["app.log"]);
await proc.setTimeout(10000);
proc.onStdout(async (data) => {
  out.textContent += data;
  await proc.setTimeout(10000); // reset the clock
});
```

## `shell.listCommands()`

Lists the `[[allowedCommands]]` entries the running app was configured with — for building a UI (a picker, a diagnostics panel) or for checking whether a command is available before offering it.

- Returns: `Promise<Array<{ name, program, argsRestricted, timeoutMs }>>`

| Field | Type | Description |
|-------|------|-------------|
| `name` | `string` | The alias to pass to `run` / `spawn` |
| `program` | `string` | The configured executable |
| `argsRestricted` | `boolean` | `true` if the entry sets any of `args`, `extraArgs`, or `maxArgs` |
| `timeoutMs` | `number \| null` | The entry's default timeout, if it has one |

`cwd` and `env` are never reported.

```javascript
const commands = await shell.listCommands();
// [{ name: "git", program: "git", argsRestricted: true, timeoutMs: 30000 }]

if (!commands.some((c) => c.name === "git")) {
  show("This app was configured without git access.");
}
```

## On-device AI (`[ai]`)

`shell.ai` runs a language model **on the device** — no API key, no network request, no endpoint. Prompts and completions never leave the machine through this API.

It is not always available: it needs macOS 26 or newer on Apple silicon with Apple Intelligence turned on, and a shell built with its AI backend. Everywhere else the API still answers, reporting itself unavailable. Full reference, including the complete JSON Schema subset and the architecture: [`ai.md`](ai.md).

An optional `[ai]` table in `app.toml` sets defaults for every request:

```toml
[ai]
enabled = true                                      # optional. false => reason "disabled-by-config"
instructions = "Answer briefly and in plain text."  # optional. Default system prompt
temperature = 0.7                                   # optional. Default sampling temperature
maxTokens = 512                                     # optional. Default response length cap
toolTimeoutMs = 30000                               # optional, default 30000. How long the shell waits
                                                    # for a JS tool handler before answering the model
                                                    # with an error.
```

Per-request `options` override these field by field.

### Availability

`shell.ai.info()`, `available()` and `models()` **never reject**. `generate()`, `generateObject()` and `stream()` **do** reject when the model is unusable, with `ai unavailable: <reason> — <detail>` (the detail half is omitted when there is none). Check first:

```javascript
const info = await shell.ai.info();
if (!info.available) {
  status.textContent = `AI unavailable: ${info.reason}`;
} else {
  const { text } = await shell.ai.generate("Say hello in five words.");
  show(text);
}
```

`reason` is one of a closed set:

| Code | Meaning |
|------|---------|
| `unsupported-platform` | Not macOS, or a build without the AI backend |
| `unsupported-os` | The OS is too old to have an on-device model API |
| `disabled-by-config` | `[ai] enabled = false` in `app.toml` |
| `device-not-eligible` | The hardware/region does not support on-device AI |
| `not-enabled` | The user has not turned the OS AI feature on |
| `model-not-ready` | The model is still downloading or preparing |
| `unavailable` | Any other state the OS reports |

### Request options

Accepted by `generate`, `generateObject`, and `stream` alike. All optional; each overrides the matching `[ai]` default.

| Option | Type | Description |
|--------|------|-------------|
| `model` | `string` | Must be `"default"` (or omitted) — this shell exposes one model |
| `instructions` | `string` | System prompt for this request |
| `temperature` | `number` | Sampling temperature |
| `maxTokens` | `number` | Response length cap |
| `toolTimeoutMs` | `number` | How long to wait for a JS tool handler, in milliseconds |
| `tools` | `array` | `{ name, description, parameters, handler }` entries — see [`shell.ai.generate`](#shellaigenerateprompt-options) |

## `shell.ai.info()`

Reports whether the model can be used right now, and what it supports. Never rejects.

- Returns: `Promise<{ available, reason, detail, models, features }>`

| Field | Type | Description |
|-------|------|-------------|
| `available` | `boolean` | `true` when generation may proceed |
| `reason` | `string \| null` | `null` when available; otherwise a code from the table above |
| `detail` | `string \| null` | Human-readable explanation; may be `null` |
| `models` | `array` | `[]` when unavailable; otherwise `[{ id, name, default }]` |
| `features` | `object` | `{ text, structured, tools, streaming }` — all `false` when unavailable |

## `shell.ai.available()`

Shorthand for `info().available`. Never rejects.

- Returns: `Promise<boolean>`

## `shell.ai.models()`

The models this shell exposes — exactly one, `{ id: "default", name: "On-device model", default: true }`, or `[]` when unavailable. Never rejects.

- Returns: `Promise<Array<{ id, name, default }>>`

## `shell.ai.generate(prompt, options?)`

One-shot text generation. Runs off the UI thread, so the webview stays responsive.

- `prompt` — the text to answer
- `options` — optional, see [Request options](#request-options)
- Returns: `Promise<{ text, model, toolCalls }>`

| Field | Type | Description |
|-------|------|-------------|
| `text` | `string` | The generated text |
| `model` | `string` | The model id actually used (always `"default"`) |
| `toolCalls` | `array` | Every tool call attempted: `{ name, arguments, result, error }`. `[]` if none |

```javascript
const { text, model } = await shell.ai.generate("Write a haiku about desktop apps.", {
  instructions: "You are concise.",
  maxTokens: 200,
});
show(`${text}\n\n-- model: ${model}`);
```

Tools let the model call back into your JavaScript mid-generation. The `handler` never leaves the page — only `{ name, description, parameters }` is sent:

```javascript
const result = await shell.ai.generate("What time is it in Tokyo?", {
  tools: [
    {
      name: "get_time",
      description: "Return the current time in an IANA time zone.",
      parameters: {
        type: "object",
        properties: { zone: { type: "string", description: "e.g. Asia/Tokyo" } },
        required: ["zone"],
      },
      handler: ({ zone }) =>
        new Date().toLocaleTimeString("en-GB", { timeZone: zone }),
    },
  ],
});
```

Every attempted call lands in `toolCalls` with exactly one of `result` / `error` set. A handler that throws, a tool name the request never registered, and a handler that never returns (after `toolTimeoutMs`) are all reported *to the model* as errors — none of them aborts generation.

## `shell.ai.generateObject(prompt, schema, options?)`

Structured output. The model is grammatically constrained to the schema as it decodes, so the result parses — this is real constrained decoding, not "please reply in JSON" prompting.

- `prompt` — what to produce
- `schema` — a JSON Schema object
- `options` — optional, see [Request options](#request-options)
- Returns: `Promise<{ object, model, toolCalls }>` — `object` is already-parsed JSON

```javascript
const { object } = await shell.ai.generateObject("Describe the app-ly desktop shell.", {
  type: "object",
  properties: {
    title: { type: "string", description: "Short title" },
    tags: { type: "array", items: { type: "string" }, maxItems: 5 },
    rating: { type: "integer", minimum: 1, maximum: 5 },
  },
  required: ["title", "tags", "rating"],
});
```

Only a subset of JSON Schema is supported: `type`, `description`, `properties`, `required`, `items`, `minItems`/`maxItems`, string `enum`, `anyOf`/`oneOf`, `pattern`, string `const`, and `minimum`/`maximum`. There is no `$ref` support, and **an absent `required` means every property is required** — the opposite of standard JSON Schema. Unsupported keywords are ignored; malformed ones reject before generation starts. The full table of what is supported, ignored, and rejected is in [`ai.md`](ai.md#structured-output).

## `shell.ai.stream(prompt, options?)`

Streaming text generation. Resolves once the listeners are live and the backend has accepted the request, so no delta can be missed by subscribing late.

- `prompt`, `options` — as `generate`
- Returns: `Promise<AiStream>`

| Member | Type | Description |
|--------|------|-------------|
| `id` | `string` | Request id, echoed on every event for this request |
| `onText(cb)` | `(text: string) => void` → `unsubscribe` | Each text delta; the first handler drains anything buffered before it |
| `completed` | `Promise<{ text, model, toolCalls }>` | Resolves when generation finishes; rejects on error or cancellation |
| `cancel()` | `() => Promise<void>` | Best-effort stop; resolves even if already finished |
| `[Symbol.asyncIterator]` | yields `string` | `for await` over the deltas |

```javascript
const stream = await shell.ai.stream("Write a short poem about the sea.");

let text = "";
const stop = stream.onText((delta) => {
  text += delta;
  out.textContent = text;
});

try {
  await stream.completed;
} catch (error) {
  console.warn("stream failed:", error.message); // "cancelled" if you cancelled it
} finally {
  stop();
}
```

Behavior worth relying on:

- **No delta is lost.** Deltas arriving before a consumer exists are buffered and replayed to the first `onText` handler or the first iterator. The backlog goes to whoever claims it first — not to every consumer.
- Every chunk for a request is delivered before its completion, so `completed` never resolves ahead of text you have not seen.
- **`cancel()` is best-effort and does not stop the model.** The inference runs to completion in the background and its output is discarded; the shell stops forwarding deltas and `completed` rejects with `cancelled`.
- `cancel()` exists on the stream handle only — `generate` and `generateObject` cannot be cancelled.
- On error or cancellation the completion carries no text. If you need partial output, accumulate it from `onText` yourself.
- `shell.ai` subscribes to its own events, so there is no `onAi*` API to call.

## `shell.tools.*`

One registry of app functions that agents can call. Both agent patterns use it: hosted harnesses (`[agent]`) and external MCP clients (`[mcp]`). It works when either table is enabled. Otherwise every call rejects with `tool registration needs an [agent] or [mcp] table in app.toml`.

```js
await shell.tools.register({
  name: "get_notes",                                // 1–64 chars from A-Z a-z 0-9 _ - .
  description: "Fetch the app's notes",
  inputSchema: { type: "object", properties: {}, required: [] },
  handler: async (args) => ({ notes: [...] }),      // stays in JS
});
await shell.tools.unregister("get_notes");
const { tools } = await shell.tools.list();         // [{ name, description, inputSchema, window, registeredAt }]
```

- A name that collides with a built-in app-ly tool is rejected: every tool of the app-ly MCP server (page tools included), plus `shell_run`, `shell_spawn`, `save_file`, `open_file`, `app_list_resources` and `app_read_resource`. A resource uri may not be one of the built-in `app://settings`, `app://screens`, `app://window`, `app://commands`, `app://files`, `app://config`.
- A name belongs to the window that registered it. That window may re-register it (replacing the definition and handler); another open window that registers the same name gets an error rather than taking it over, and `unregister` from another window is a no-op (`success: false`).
- A window's tools and resources are dropped when it navigates, reloads or closes; the name is then free for any window.
- Hosted harnesses always see the registered tools. Known gap: the in-process MCP server that carries them to the harness has no per-run token yet ([audit H5](wip/security-audit.md)), so another local process that finds its loopback port can call them while a session is live.
- External MCP clients see them, and the resources from `shell.agent.registerResource`, only when `[mcp.security] allowAppTools = true` (default `false`). With the gate off an app tool answers exactly like an unknown tool (`-32602`).
- Hosted harnesses also get the app-ly built-in tools `[agent.security]` turns on, in the same `app-ly` MCP server (see the [`app.toml` reference](#apptoml-reference)). A JS tool cannot take a built-in name, so the two never collide. The H5 gap above covers these built-ins too.
- A call is emitted to the registering window only, and only that window can answer it; a window that receives a call for a name it did not register ignores it. The handler must answer within `toolTimeoutMs` (default 30s); a timeout or a thrown error comes back as an in-band tool error. A call to a tool whose window has closed or navigated away fails immediately, including a call already waiting on it.
- The headless CLI (`--mcp-server`, `app-ly agent`) has no webview, so it has no app tools.

`shell.agent.registerTool` / `unregisterTool` / `listTools` are aliases of the same registry.

## `shell.agent.*`

`shell.agent` hosts real agent harnesses (Claude Code, Codex, ...) inside the app, driven through the [agent-manager](https://github.com/mdnmdn/ubiq) crate. The API is always present. Without an `[agent]` table in `app.toml` (or with `enabled = false`), `isEnabled()` answers `false` and `initialize`, `setupHarness`, `removeHarness`, `listModels`, `listThinking`, `start`, `history`, `transcript`, `resume`, `deleteSession`, `openChat` and `openWindow` reject with `agent hosting is not enabled`; calls that take a session id reject as an unknown session, `listSessions()` / `listWindows()` answer empty, and `listHarnesses()` / `config()` still answer. The tool and resource calls also work with only an `[mcp]` table. For a walkthrough (custom chat, tool patterns, harness logins), see [Agents and tools](app-agent-guide.md#agents-and-tools) in the developer guide.

```js
await shell.agent.isEnabled();                      // -> boolean, never rejects
await shell.agent.config();                         // -> the effective [agent] table (env values redacted)
await shell.agent.initialize();                     // -> { success, harnesses, builtin, supportsIsolation }

// Harness registry: config entries plus ones registered at runtime.
await shell.agent.setupHarness({ name, executable?, env?, nativeConfig? });  // executable/env need [agent] allowJsHarnessConfig; explicit nativeConfig wins; unset: real ~/.claude / ~/.codex for claude/codex runs that are not isolated, a per-session config dir otherwise
await shell.agent.removeHarness(name);              // JS-registered entries only
const { harnesses, builtin } = await shell.agent.listHarnesses();
await shell.agent.listModels(name);                 // -> [{ id, description, default }]
await shell.agent.listThinking(name);               // -> { models: { <modelId>: { levels: [{ value, label, description }], defaultLevel } } }

// Tools: aliases of shell.tools.register / unregister / list.
await shell.agent.registerTool({ name, description?, inputSchema?, handler });
await shell.agent.unregisterTool(name);
await shell.agent.listTools();

// Resources, served to the agent through its app_read_resource tool.
await shell.agent.registerResource({ uri, name?, description?, mimeType?, handler });
await shell.agent.unregisterResource(uri);
await shell.agent.listResources();

// Sessions.
const session = await shell.agent.start({ harness, model?, instructions?, isolate?, permissionMode?, thinking? });
// -> { sessionId, harness, name, model, thinking, startedAt, permissionMode, isolate, resumed }
await shell.agent.send(session.sessionId, "hello");
await shell.agent.send(session.sessionId, { text, files: [{ name, mime, data }] });  // data: base64; ≤ 10 files / 10 MB
await shell.agent.setConfigOption(session.sessionId, configId, value);             // value: string or boolean
await shell.agent.cancel(session.sessionId);        // stop the turn, keep the session
await shell.agent.answerPermission(sessionId, requestId, optionId?, updatedInput?);  // omit optionId to deny
await shell.agent.stop(session.sessionId);
await shell.agent.listSessions();                   // running sessions, same shape as start()

// Stored sessions (dataPath/agent/sessions/<sessionId>).
await shell.agent.history();                        // -> [{ sessionId, title, ..., live, usage }], newest first
await shell.agent.transcript(sessionId);            // -> [{ sessionId, event }], the onUpdate envelopes
await shell.agent.resume(sessionId, overrides?);     // same id, new process; -> as start(), resumed: true
                                                    // overrides: { model?, thinking?, permissionMode? }
await shell.agent.deleteSession(sessionId);         // stop if live, delete stored data; -> boolean

// Event stream: { sessionId, event: { type, ... } }.
const off = shell.agent.onUpdate(({ sessionId, event }) => { ... });

// A separate chat window over the shell:// protocol (default 800x600, "Agent Chat";
// no url = the built-in chat). center? / resizable? default true.
const windowId = await shell.agent.openWindow({ title?, width?, height?, url?, center?, resizable? });
await shell.agent.closeWindow(windowId);            // only windows openWindow/openChat opened
await shell.agent.listWindows();                    // -> ids of the open agent windows

// The built-in agent chat (embedded UI with a settings/harness panel).
// Same window the menu item and Cmd/Ctrl+Shift+A open.
const windowId = await shell.agent.openChat();
```

### Security defaults

Page script is not trusted with the same powers as `app.toml`. Changes from earlier builds:

- **`setupHarness` cannot choose the binary or environment.** Passing `executable` or a non-empty `env` rejects unless `[agent] allowJsHarnessConfig = true` (default `false`). Put them in `[[agent.harnesses]]` instead. `setupHarness` also rejects an unknown harness name, a name not in `allowedHarnesses`, and any name or alias that a config entry already uses: JS adds entries, it never replaces or shadows config ones.
- **`isolate` is a floor.** With `[agent] isolate` set, `start({ isolate: false })` and `start({ isolate: "other" })` are ignored (logged), and the run gets the configured profile. `allowJsIsolationOverride = true` lifts that. Without a configured profile JS may still opt into isolation. `nativeConfig = true` takes an isolated run to the real `~/.claude` / `~/.codex` only when it comes from a config entry; a JS `nativeConfig` is not honoured on isolated runs.
- **Only attended permission modes are allowed by default.** With `allowedPermissionModes` absent, `start({ permissionMode })` accepts only the harness's attended modes (claude-code/-acp: `default`, `acceptEdits`, `manual`, `plan`; codex/-acp: `read-only`, `workspace-write`, `restricted`; grok: `default`, `acceptEdits`, `plan`) and rejects everything else (`bypassPermissions`, `dontAsk`, `auto`, `danger-full-access`, unknown future modes; error naming the key to change). `permissionModes` in `listHarnesses()` omits the refused ones. Set `allowedPermissionModes = [...]` to list exactly the ids JS may pick, any mode included. A mode the harness does not know is still ignored with a logged warning.
- **Sessions belong to a window.** `stop`, `send`, `setConfigOption`, `cancel`, `answerPermission` and `listSessions` only see sessions started by the calling window, plus (for built-in chat windows) every session. The same rule covers stored sessions (`history`, `transcript`, `resume`, `deleteSession`), matched on the owner label recorded at `start`: `main` keeps its label across runs, but a custom `openWindow({ url })` window gets a new label each time it opens, so after it closes only the built-in chat reaches its stored sessions. Built-in chat windows are those created by `openChat()`, the menu, the shortcut or `openWindow()` without a `url`, tracked by label at creation; the `agent-*` label prefix grants nothing. A custom `openWindow({ url })` window controls and hears only its own sessions. `onUpdate` events go to the starting window and the built-in chat windows only. Other windows get an "unknown session" style error.
- **Mode changes and permission answers follow the same allowlist.** `setConfigOption` sets only model, thinking and permission-mode options, and a mode passes the `start()` rules; `answerPermission` accepts only an option the pending request offered, and never one naming a refused mode.
- **Env values are redacted.** `listHarnesses()`, `initialize()` and `app-ly info` show env values as `"***"`.
- **Working directory.** Harnesses run in `dataPath/agent/work/<harness-id>` (isolated runs in their own `dataPath/agent/work-isolated/<harness-id>/<sessionId>`, so a sandboxed agent cannot plant hooks or project files for a later unconfined run), not `dataPath`, so files written by the MCP / `[agent.security]` file tools or `saveFile` are never read as `CLAUDE.md`, `AGENTS.md` or `opencode.json` (and `dataPath/agent` is reserved, so those tools cannot reach the work dirs). The built-in chat keeps only UI preferences (`app-ly.chat.*`: theme, accent, selected session, and `settings` = the last harness and model) in the shell origin's `localStorage`; it never restores permission mode, isolation or instructions, and transcripts stay in `dataPath/agent/sessions/`.
- **Resume re-checks policy.** `resume` goes through the same checks as `start` (`allowedHarnesses`, permission-mode allowlist, `isolate` floor; `resume(id, overrides)` model / thinking / permission-mode overrides included, and isolation is never overridable) and refuses a session that is live, whose harness never reported a session id, whose name now resolves to another harness, whose `nativeConfig` would now differ, or that ran isolated and would now run unconfined.
- **Behavior change: non-native runs keep their config dir.** A run that does not use the real config home now gets a persistent per-session dir, `dataPath/agent/sessions/<sessionId>/config/`, instead of a throwaway one, so `resume` finds the harness's own conversation. It is removed by `deleteSession`. An isolated run gets read-write access to that dir only.
- **Agent windows only load `shell://localhost` pages.** `openWindow({ url })` rejects other URLs, including other `__app-ly__/` pages, and a navigation guard keeps the window there; a custom window cannot navigate to `__app-ly__/` and the built-in chat window cannot navigate away from the chat page. The guard blocks remote iframes on macOS/Linux; on Windows, remote iframes do not get `window.shell` (origin-gated init script).

### `listHarnesses()` / `initialize()`

`listHarnesses()` and `initialize()` answer:

```js
{
  harnesses: [{ name, executable, env, nativeConfig, source,     // source: "config" | "js"
                permissionModes: [{ id, label }], supportsIsolation,
                steer, multiTurn, supportsAttachments, inlineAttachments, supportsResume,
                liveConfig }],
  builtin:   [{ id, permissionModes: [{ id, label }], supportsIsolation,
                steer, multiTurn, supportsAttachments, inlineAttachments, supportsResume,
                liveConfig }],
  supportsIsolation,                                              // can this platform confine runs at all
}
```

The capability flags come from agent-manager and are known before anything is spawned:

| Flag | Meaning |
|---|---|
| `steer` | A `send()` during a running turn joins that turn (Codex `turn/steer`); otherwise it queues behind it. Today only native `codex` |
| `multiTurn` | The process takes further prompts after its first answer. `false`: one turn per process (`resume` continues it) |
| `supportsAttachments` | `send(id, { text, files })` works |
| `inlineAttachments` | Images also reach the model inline (ACP bridges, e.g. `opencode`); otherwise the harness gets file paths only (native Claude Code and Codex forward text only) |
| `supportsResume` | `resume(id)` can continue a stored session of this harness |
| `liveConfig` | `setConfigOption` changes model / thinking / mode on the running process (native `codex` and every ACP bridge). `false` (native Claude Code): stop the session and `resume(id, { model, thinking, permissionMode })` instead |

`nativeConfig` in an entry is the resolved value for an unisolated run. An explicit `nativeConfig` always wins. Unset, a run uses the real config home (`~/.claude`, `~/.codex`) only for claude/codex-family harnesses (any alias) and only when the run is not isolated; isolated runs and every other harness get a per-session config dir, `dataPath/agent/sessions/<sessionId>/config/`, kept for `resume` (under isolation, native config would grant the sandbox write access to the real config homes).

### `listModels(name)` / `listThinking(name)`

Ask a harness what it offers, for a model picker and an effort picker. `name` is anything `start({ harness })` accepts; `allowedHarnesses` applies.

```js
await shell.agent.listModels("claude");
// -> [{ id: "opus", description: null, default: true }, { id: "sonnet", ... }]
await shell.agent.listThinking("codex");
// -> { models: { "gpt-5": { levels: [{ value: "low", label: "Low", description }, ...], defaultLevel: "medium" } } }
```

- Discovery runs the harness CLI on a background thread on the first call, then the answer is cached per harness for the app's lifetime. A failure (binary missing, not logged in) rejects and is not cached, so the next call retries; fall back to a free-text model field.
- The probe runs the harness binary found on `PATH` with the app's own environment. An entry's `executable` and `env` are **not** applied, so a Finder-launched app may fail discovery for an nvm-installed harness even when `executable` is configured.
- Claude Code: models come from a headless `claude -p` run answering a `/model` request (no tokens billed, but a working login is needed); levels from `claude --help` (`--effort`), the same for every model, with `defaultLevel: null`.
- Levels are in the harness's own vocabulary (`low`, `medium`, `high`, `xhigh`, ...), not a fixed scale. An empty `models` map or empty `levels` means the harness has no thinking knob. Pass a `value` to `start({ thinking })`.

### `start(options)`

`start({ harness })` takes a registry name (config `[[agent.harnesses]]` or `setupHarness`) or any built-in id/alias from `builtin` (e.g. `claude-code`, `codex`, `opencode`): a built-in without a registry entry starts with default settings (no executable override, no env; `nativeConfig` on for claude/codex, off otherwise). `[agent] allowedHarnesses` applies either way.

`start()` options:

| Option | Meaning |
|---|---|
| `isolate` | Confine the run with isol8. `true` uses the `[agent] isolate` profile, or the base profile when none is configured. `false` turns isolation off, and a string names a profile, but both are ignored when `[agent] isolate` is set unless `allowJsIsolationOverride = true`. Omitted means the config default. |
| `thinking` | A reasoning-effort level from `listThinking()` (`levels[].value`), in the harness's own vocabulary. Must be a short token (`[A-Za-z0-9][A-Za-z0-9._-]{0,31}`), else `start` rejects; blank means none. Omitted means the harness default |
| `permissionMode` | One of the harness's mode ids (the full set the harness knows, e.g. claude `acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk`, `plan`; codex `read-only`, `workspace-write`, `danger-full-access`; `listHarnesses()` `permissionModes` lists only the ones this app accepts). Only attended modes are accepted by default (claude `default`, `acceptEdits`, `manual`, `plan`; codex `read-only`, `workspace-write`, `restricted`; grok `default`, `acceptEdits`, `plan`); any other (`bypassPermissions`, `dontAsk`, `auto`, `danger-full-access`, unknown) rejects unless listed in `[agent] allowedPermissionModes`. A mode the harness does not support is ignored with a logged warning. Omitted means the harness default. |

The agent runs with `dataPath/agent/work/<harness-id>` as its working directory, or `dataPath/agent/work-isolated/<harness-id>/<sessionId>` when isolated; scratch files of native-config runs go to `dataPath/agent/runs/` and are removed when the session ends.

The returned `permissionMode` and `thinking` are what the run got (`null` = harness default). The returned `isolate` is `false`, `true` (base profile), or the profile name. `resumed` is `true` for a `resume()`. `supportsIsolation` is true on macOS only, and only when the app is not already sandboxed.

### `send(sessionId, message)`

`message` is a string or `{ text, files }`, each file `{ name, mime, data }` with `data` base64 (no `data:` prefix). At most 10 files and 10 MB decoded per prompt. The total base64 size is checked before anything is decoded. Every file is written to `<work dir>/attachments/<sessionId>/<name>` (name sanitized: last path component, `[A-Za-z0-9._ -]` only, no leading dot, trailing dots/spaces stripped, Windows device names like `CON` or `nul.txt` prefixed with `_`; never overwriting; `-1`, `-2`, ... on collisions) and the prompt text gets a note naming the relative paths, mime types and sizes. Harnesses with `inlineAttachments` also get images (`png`, `jpeg`, `gif`, `webp`) inline and other files as resource links. A `send` while a turn runs steers it on `steer` harnesses and queues otherwise.

### `setConfigOption(sessionId, configId, value)`

Changes an option the harness advertises on a live session (ids from a `session_update` `config_option_update`: `model`, `mode`, `thinking`, ...). `configId` is 1–64 characters, `value` a string (1–256 characters, no control characters) or a boolean. Rejects where the harness cannot change it mid-session (Claude Code's native bridge).

**Only model, thinking and permission-mode options are settable.** `configId` must be `model`, `thinking`, one of the mode ids `mode` / `permissionMode` / `permission_mode` / `permission-mode` (any case), or an id the harness advertised in a `config_option_update` with category model, thought level or mode (case-insensitive). Anything else rejects with `config option '<id>' is not settable from page JS`; before the harness's first `config_option_update` only the fixed ids work.

**Permission modes go through the same rules as `start()`.** A mode option's value must be a mode the harness accepts that `start({ permissionMode })` would allow, or one `[agent] allowedPermissionModes` lists. Otherwise the call rejects with `permission mode '<mode>' is not allowed for harness '<id>'; list it in [agent] allowedPermissionModes to enable it`. A boolean for a mode option rejects (`config option '<id>' is the permission mode; it takes a mode id`), and a `model` / thinking value naming a non-allowed mode is refused too. An accepted mode shows in `listSessions()` and is stored, so `resume()` re-checks it. A model or thinking change is stored too (a thinking value `start()` would refuse is passed on but not stored), so `resume()` starts from the values the run ended on. Behavior change: opencode advertises no permission modes app-ly knows, so its mode switches are refused unless `allowedPermissionModes` lists the value.

### Stored sessions: `history()`, `transcript(id)`, `resume(id, overrides?)`, `deleteSession(id)`

Every session is recorded under `dataPath/agent/sessions/<sessionId>/` (`meta.json`, `transcript.jsonl`, the app-ly sidecar `app-ly.json`, and `config/` for non-native runs). `dataPath/agent` is a reserved name, so the MCP file tools and `db_*` cannot reach it.

```js
await shell.agent.history();
// -> [{ sessionId, title, harness, name, model, thinking, isolate, permissionMode,
//       nativeConfig, harnessSessionId, owner, createdAt, updatedAt,   // epoch ms
//       live,                                                            // a run is going now
//       usage: { input, output, thinking, cacheRead, cacheWrite, cost, currency, used, size } }]
```

- `history()` lists stored sessions the calling window may see, most recently updated first. `title` is the first line of the first user message (or a harness `session_info_update`), at most 80 characters. Instructions are stored (a resume re-applies them) but never listed. `usage` sums every report's spend and cost (subagents included) and keeps the last `used`/`size` of the conversation itself.
- `transcript(id)` returns the stored events as `[{ sessionId, event }]`, the same envelopes `onUpdate` delivers, so a UI renders live and stored sessions through one code path.
- `resume(id)` continues a stored session under the **same** `sessionId`: a new process of the same harness resumed on its own conversation id, with the stored model, thinking, instructions, isolation and permission mode, all re-checked against the current `[agent]` rules. It resolves like `start()` with `resumed: true`. It rejects when the session is live or a stopped run of it is still shutting down (it waits up to 5 s, then `agent session '<id>' is still shutting down; try again in a moment`), when the harness never reported a session id, when its working directory would change because its isolation changed, when the registry name now resolves to another harness, when `nativeConfig` would now differ, or when an isolated session would now run unconfined. The session keeps its original owner. Events a harness replays while loading the old conversation are dropped until the first new prompt (they are already in the transcript), and the transcript is appended to. Before an unconfined re-provisioning, the stored config dir (writable by an isolated run) is cleaned of symlinks, special files and hard-linked files (their targets are never touched); what was removed is reported as a `log` warn event. A session isolated before isolated runs had their own work dir resumes in the new per-session dir, which can lose Claude Code history keyed by the working directory.
- `resume(id, { model?, thinking?, permissionMode? })` replaces the stored values for this run: a string sets one (`""` = the harness default), `null` or absent keeps the stored one. They pass the same checks as `start()` (the permission mode against the attended modes / `[agent] allowedPermissionModes`, `thinking` as a short level token) before anything starts, and are stored once the run starts, so a later plain `resume(id)` keeps them. Isolation cannot be overridden: any other key (`isolate` included) rejects. This is how a harness without `liveConfig` changes model, effort or mode mid-conversation: `stop(id)`, then `resume(id, overrides)`.
- `deleteSession(id)` stops the session if live (waiting up to 5 s for it to finish shutting down), then removes its directory, its attachments and, for an isolated run, its own work dir. For a native-config Claude Code run it also removes Claude Code's own transcript for that conversation under `~/.claude/projects/` (only files named after the harness session id). Native Codex records under `~/.codex` are left. Resolves `true` if something existed.

### Events

Event types:

| `event.type` | Fields |
|---|---|
| `session_started` | `harnessSessionId`, `model`, `mode`, `tools`, `agents` |
| `session_update` | `update`: an ACP `session/update` payload (`sessionUpdate`: `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, `tool_call_update`, `plan`, `current_mode_update`, `usage_update`, ...) |
| `permission_request` | `requestId`, `toolCall`, `options: [{ optionId, name, kind }]`. Answer with `answerPermission(sessionId, requestId, optionId)`; no `optionId` cancels (denies) and is always forwarded. An `optionId` must belong to a request still pending (else `no pending permission request '<requestId>'`) and be one of its offered options (else `option '<optionId>' was not offered for permission request '<requestId>'`); an option whose id names a permission mode `start()` would refuse (e.g. claude-code-acp's plan-exit `bypassPermissions`) rejects like `setConfigOption`. Pending requests end when answered or when the turn ends. `updatedInput` optionally replaces the tool input |
| `turn_ended` | `stopReason`, `error` |
| `session_ended` | `reason` (`"stopped"` after `stop()`) |
| `log` | `level`, `message` (below) |
| `usage` | `used`, `size`, `cost: { amount, currency } \| null`, `model`, `spend: { input, output, thinking, cacheRead, cacheWrite } \| null`, `subagent` |
| `rate_limit` | `status`, `fiveHour`, `sevenDay` (each `{ utilizationPct, resetsAt } \| null`), `overageStatus`, `overageReason` |
| `compacted` | none: the harness compacted its context |

`usage`: `used` / `size` are levels (current context occupancy / window size, `size: 0` = unknown); `spend` and `cost` are this report only (a flow): sum them for a session total. A report with `subagent: true` was spent by a subagent and does not describe the conversation's own context. Each usage report is also still delivered, right after the `usage` event, as the legacy `session_update` with an ACP `usage_update` (`used`, `size`, `cost`); that stays part of the contract for existing pages, but new code should read `usage` (the built-in chat ignores the legacy one).

`log` events carry harness diagnostics (`{ level: "warn"|"error", message }`, message capped at 2 KB and truncated with `…`), such as codex 401 retry warnings, fatal errors, or requests app-ly cannot answer; only warn/error are forwarded, info/debug go to the process log; the built-in chat renders them as muted rows. When the harness calls a JS tool, the registered `handler` runs in the window that registered it — the tool-call event is emitted to that window only, only that window's answer is accepted, and a window without the handler stays silent, so an open agent chat window cannot race a spurious answer against it. `onUpdate` installs the event listener itself, so a page that only listens (a reattached chat window) receives events without calling `start()` or `initialize()` first. The handler must answer within `[agent] toolTimeoutMs` (default 30s) or the call fails as a tool error.

### Built-in chat window

The built-in chat window is embedded in the executable and served at `shell://localhost/__app-ly__/agent-chat` (the `__app-ly__/` prefix is reserved for shell-embedded resources and cannot be shadowed by app contents). It is a client of this same API: a sessions rail over `history()` (live and stored sessions, resume, delete), a new-session dialog driven by `listHarnesses()` / `listModels()` / `listThinking()` (harness, model, thinking effort, permission mode, isolation, instructions), a composer with attachments and a message queue, markdown rendering, permission cards, plans, and token-usage rings fed from `usage` events. The header's **session settings** popover changes model, effort and permission mode: on a live idle session through `setConfigOption` (`liveConfig` harnesses) or by restarting the process with `stop` + `resume(id, overrides)` (the conversation continues); on a stored session the change is applied by the next Resume. It is disabled while a turn runs and for harnesses that can neither change settings live nor resume; modes the app does not allow are shown disabled. It keeps only UI preferences in `localStorage` (`app-ly.chat.*`); transcripts stay server-side. It reattaches to sessions that are already live, opens markdown links in the system browser, and stops only the sessions it started or resumed when it closes. Configured `-acp` harnesses are now listed (built-in `-acp` ids without an entry stay hidden). Design and integration details: [`agent-chat-ui.md`](agent-chat-ui.md). Apps that want a custom chat UI can pass their own contents page to `openWindow({ url })` instead.

## `shell.dbQuery(dbName, query, params?)`

Runs a read query against a SQLite database stored in `dataPath`. The database file is created on first use if it does not exist.

- `dbName` — simple database filename only (e.g. `"app.db"`)
- `query` — SQL string with `?` placeholders
- `params` — optional array of parameter values (`null`, boolean, number, string)
- Returns: `Promise<{ columns: string[], rows: any[][] }>`

`rows` is an array of arrays aligned with `columns`. This shape is compact and maps directly from SQLite.

```javascript
const result = await shell.dbQuery(
  "app.db",
  "SELECT id, title FROM notes WHERE id = ?",
  [1],
);

const [idIndex, titleIndex] = [
  result.columns.indexOf("id"),
  result.columns.indexOf("title"),
];

for (const row of result.rows) {
  console.log(row[idIndex], row[titleIndex]);
}
```

## `shell.dbExecute(dbName, query, params?)`

Runs a write/query that returns a single result — `INSERT`, `UPDATE`, `DELETE`, `CREATE TABLE`, counts, etc.

- `dbName` — simple database filename only
- `query` — SQL string with `?` placeholders
- `params` — optional array of parameter values
- Returns: `Promise<{ changes: number, lastInsertRowid: number }>`

```javascript
await shell.dbExecute(
  "app.db",
  "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, title TEXT)",
);

await shell.dbExecute("app.db", "INSERT INTO notes (title) VALUES (?)", ["First note"]);

const write = await shell.dbExecute("app.db", "UPDATE notes SET title = ? WHERE id = ?", [
  "Updated",
  1,
]);

console.log(write.changes, write.lastInsertRowid);
```

Each connection is confined to its one file in `dataPath`: `ATTACH` of a file and `VACUUM INTO 'path'` are refused (`not authorized`), for the webview, the CLI and MCP clients alike. `ATTACH` is allowed only with the literal `''` (what plain `VACUUM` uses internally) or `':memory:'`; a bound parameter or expression as the filename (`ATTACH ?1 AS x`, `ATTACH ('a'||'b')`) is refused because the target cannot be checked. At most one database is attached per connection (`SQLITE_LIMIT_ATTACHED = 1`). Database names are validated for every caller: reserved names (the list the MCP file tools use) and dot-names are refused, and a path that goes through a symlink leaving `dataPath` (or dangling) is refused. Symlinks that stay inside `dataPath` are followed. SQLite side files (`-wal`, `-journal`) are not covered.

Connections stay open after a query so the next call on the same `dbName` can reuse them. Call `dbClose` when you need the file released (copy, delete, rename, or hand it to another process). Idle connections are closed automatically after 30 seconds without a query or execute.

## `shell.dbClose(dbName?)`

Closes a cached SQLite connection and releases the database file (including WAL sidecar files).

- `dbName` — optional. Simple database filename to close. Omit (or pass `null`/`undefined`) to close every open database.
- Returns: `Promise<void>`
- Closing a name that is not currently open is a no-op.

```javascript
await shell.dbClose("app.db");
await shell.deleteFile("app.db");

await shell.dbClose(); // close every open database
```

## Errors

All methods return promises that reject with a string error message on failure.

Common cases:

- Invalid filename (contains `/`, `\\`, or `..`); for `openFile` also a disallowed extension or characters (see [`openFile`](#shellopenfilename))
- Missing file on `readFile`, `deleteFile`, `renameFile`, `openFile`, `openFileLocation`
- Unsupported URL scheme in `fetch` or `openWindow` (only `http`/`https` allowed)
- Network failure in `fetch`
- Invalid database name or SQL error in `dbQuery` / `dbExecute` / `dbClose`
- Window not available yet when calling window APIs during very early page load
- Unknown window `id`, or `id: "main"`, passed to `closeWindow`
- The platform opener binary is missing (e.g. `xdg-open` not installed) in `openFile`/`openFileLocation` or `authViaBrowser`
- Invalid/non-loopback `returnUrl`, backend redirect with `?error=...`, or timeout in `authViaBrowser`
- Unknown command name, an argument rejected by an `[[allowedCommands]]` pattern, an invalid regex in that entry, or a missing executable in `run`/`spawn` — note that a non-zero exit status is *not* an error, it resolves with `code` set
- Unknown or already-exited process id passed to a `ChildProcess`'s `write`/`closeStdin`/`kill`
- `ai unavailable: <reason> — <detail>` from `shell.ai.generate`/`generateObject`/`stream` when the on-device model cannot be used — check `shell.ai.info()` first (it never rejects)
- An unsupported or malformed schema passed to `shell.ai.generateObject`, or `options.model` set to anything other than `"default"`
- `cancelled` as the rejection of a cancelled stream's `completed` — note that a failing tool handler is *not* an error, it is reported to the model and recorded in `toolCalls`

## Full example

```html
<!doctype html>
<html>
  <body>
    <button id="save">Save</button>
    <button id="fetch">Fetch</button>
    <pre id="out"></pre>
    <script>
      const out = document.getElementById("out");

      document.getElementById("save").onclick = async () => {
        await shell.saveFile("note.txt", "hello");
        await shell.log("saved note");
        await shell.notify("Saved", "note.txt updated");
        out.textContent = "saved";
      };

      document.getElementById("fetch").onclick = async () => {
        const res = await shell.get("https://jsonplaceholder.typicode.com/todos/1");
        out.textContent = JSON.stringify(res, null, 2);
      };
    </script>
  </body>
</html>
```

## Limitations (v1)

- File and database APIs accept simple filenames only, not nested paths
- SQLite connections stay cached until `dbClose` or 30 seconds of idle time
- `fetch` returns text bodies only (no streaming or binary)
- SQLite parameter values support `null`, boolean, number, and string only
- SQLite blob columns are returned as `null` in `dbQuery`
- `shell.settings` values are strings only; no nested objects, numbers, or booleans
- `.env` parsing has no multi-line values, `\n` escapes, or variable interpolation
- Child windows (`openWindow`, popups) are plain webviews with no `window.shell` injected into them (remote pages only get the `shell-eval-result` channel `evalWindow` needs) — they're for external content only, not a place to run more of your app's JS. Use `getWindowBody`/`evalWindow` from the main window to read or drive them instead
- Agent chat windows (`agent-*`) have no popup handler: `_blank` / `window.open` inside them does nothing
- `evalWindow` result values must be JSON-serializable (like `dbQuery`/`fetch` payloads) — functions, DOM nodes, etc. come back as `null`
- `openFile`/`openFileLocation` resolve once the OS has been asked to open the item, not once it's actually open — a missing default app or file manager failure won't surface as a rejected promise
- `openFileLocation` "selects" the file on macOS/Windows; on Linux it can only open the enclosing folder, not select the file within it
- `authViaBrowser` runs the flow in the system browser, not a `shell`-controlled webview — there's no `evalWindow`/`getWindowBody` equivalent for it; the calling backend must redirect to the local callback with `authCode`/`error` in the query string itself
- `secretGet` rejects if the keyring entry doesn't exist — there's no `secretExists` helper; catch the error or try `secretGet` directly
- The HTTP server reads the full request body into a string before emitting the event (no streaming support)
- The WebSocket server only supports text messages — binary frames are silently ignored
- Only one HTTP server and one WebSocket server can run at a time; calling `httpStart`/`wsStart` while one is already running returns an error
- `run`/`spawn` can only start programs listed in `[[allowedCommands]]`; `program`, `cwd`, and `env` come from `app.toml` only and can never be supplied from JS
- No shell interpreter is involved in `run`/`spawn` — no pipes, globs, redirection, or `&&`; compose steps in JS instead
- Child process output is decoded as UTF-8 (lossily) into strings — binary stdout/stderr is not supported
- `proc.exit()` sends `SIGTERM` on Unix, which a child may trap, delay, or ignore — it reports that the signal was sent, not that the process stopped. Windows has no `SIGTERM`, so it falls back to a forceful kill and resolves `{ graceful: false }`
- Timeouts are checked on a short poll rather than a precise timer, so a deadline can fire up to ~20ms late
- `signal` on a process result is Unix-only and always `null` on Windows
- `shell.ai` needs macOS 26 or newer on Apple silicon with Apple Intelligence enabled, and a shell built with its AI backend; every other build reports `unsupported-platform` and rejects generation
- `shell.ai` has no chat history — each call is a fresh session, so multi-turn behavior means putting earlier turns in the prompt yourself
- One model only (`"default"`); no images, embeddings, token counts, or finish reasons
- `generateObject` supports a subset of JSON Schema with no `$ref`, and treats an absent `required` as "every property is required"
- `generateObject` does not stream, and `stream` takes no schema — structured output and streaming are mutually exclusive
- Cancelling a stream stops delivery but not the inference itself, and `cancel()` exists on the stream handle only — `generate`/`generateObject` cannot be cancelled
- `toolTimeoutMs` is per tool call (from `[ai]` or per-request `options.toolTimeoutMs`); there is no per-tool override, and no overall deadline on a generation
- `shell.agent` requires an `[agent]` table and the named harness binary on the machine; `start()` rejects when provisioning fails
- Without an `[agent]` table, `shell.agent.isEnabled()` returns `false` and the harness, session-start, stored-session and window calls reject with `agent hosting is not enabled` (see [`shell.agent.*`](#shellagent)) — there is no opaque missing-state error
- `shell.tools` handlers run in the webview that registered them — when that window closes, navigates or reloads, its tools and resources are unregistered and agents' calls to them fail immediately (re-register after a reload)
- `session_update` events follow agent-manager's ACP projection; anything ACP does not model arrives as one of the dedicated `session_started` / `permission_request` / `turn_ended` / `session_ended` / `log` / `usage` / `rate_limit` / `compacted` types instead

## `app.toml` reference

Every key, with its default. Paths are relative to the directory containing `app.toml`. Unknown
keys are ignored. A commented template ships as [`app.toml.example`](../app.toml.example).

```toml
icon = "icon.png"         # window/app icon
name = "My App"           # window title
contents = "contents"     # UI directory, or an HTML entry file (default entry: index.html)
dataPath = "data"         # writable data dir (files, SQLite, logs/), independent of contents
showDevMenu = true        # optional; default true in debug builds, false in release
keychainPrefix = "app"    # optional; OS keychain key prefix, default "app-ly"; empty or blank fails config validation
contentSecurityPolicy = "default-src 'self' shell:" # optional; CSP header for shell:// pages. Absent = built-in default; "" or "off" = none
allowSiblingConfig = false # optional, only read from the bundled app.toml: true lets an app.toml beside the app replace it (see "Config discovery" in _docs/README.md)
popups = "browser"        # optional; main window's _blank / window.open: "window" | "browser" (default) | "deny"
maxWindows = 6            # optional; managed child windows open at once, default 6, at least 1
allowPopups = true        # optional; initial state of View → Allow Popups, default true (not persisted)

[settings]                # optional; string values, exposed as shell.settings; .env beside app.toml wins
apiBaseUrl = "https://api.example.com"

[[allowedCommands]]       # optional, repeatable; absent = no process execution
name = "git"              # required; the name JS passes to run/spawn
program = "git"           # required; bare name (PATH) or absolute path
args = ["^(status|log)$"] # optional; positional regex allowlist, implicitly anchored
extraArgs = "^[\\w.][\\w./-]*$" # optional; pattern for every argument beyond `args`; must not allow a leading "-"
maxArgs = 8               # optional; hard cap on argument count
cwd = "repo"              # optional; relative to app.toml
timeoutMs = 30000         # optional; default timeout, absent = none
env = { GIT_PAGER = "cat" } # optional; merged over the inherited environment

[ai]                      # optional; absent = all defaults, feature on
enabled = true            # false => reason "disabled-by-config"
instructions = "..."      # default system prompt
temperature = 0.7
maxTokens = 512
toolTimeoutMs = 30000     # wait for a JS tool handler

[webdriver]               # optional; absent = endpoint off (CLI flags override)
enabled = true            # a present table means on unless false
host = "127.0.0.1"
port = 4444
token = "s3cret"          # optional; required on every request when set. APP_LY_WEBDRIVER_TOKEN beats it; --webdriver-token beats both. A non-loopback host without a token refuses to start

[agent]                   # optional; absent = hosted agents off
enabled = true            # a present table means on unless false
defaultModel = "sonnet"   # optional
allowedHarnesses = ["claude"] # optional; absent = every harness may start
isolate = "my-profile"    # optional; isol8 profile for every run (macOS)
toolTimeoutMs = 30000     # optional; wait for a JS tool handler
allowJsHarnessConfig = false      # default false; let JS setupHarness set executable / env
allowJsIsolationOverride = false  # default false; let JS start() turn off or change `isolate`
allowedPermissionModes = ["plan"] # optional; absent = only each harness's attended modes (claude: default, acceptEdits, manual, plan; codex: read-only, workspace-write, restricted; grok: default, acceptEdits, plan). Present = exactly these ids

[[agent.harnesses]]       # optional, repeatable
name = "claude"           # harness id (claude-code, claude-code-acp, codex, codex-acp, copilot, grok, opencode) or alias (claude, ...)
executable = "/usr/local/bin/claude" # optional; binary override
env = { KEY = "value" }   # optional; merged over the inherited environment
nativeConfig = true       # optional; explicit wins. Unset = real ~/.claude / ~/.codex for claude/codex runs that are not isolated, a per-session config dir otherwise

[agent.security]          # optional; app-ly built-ins served to hosted harnesses (next to shell.tools). Same keys as [mcp.security], deny-most: absent table / unset key = off. Config only (page JS cannot widen it), read once at startup: restart the app after editing
# Known gap (audit H5): the in-process MCP server carrying these tools has no auth yet; while a session runs, a local process that finds its loopback port can call every tool enabled here
allowElementInteraction = false # default false; page tools (eval_window, query_elements, click_element, fill_element, get_window_body, navigate) on main and app windows, plus open_window / list_windows / close_window / toggle_devtools (also needs showDevMenu). FULL APP PRIVILEGE (eval runs with window.shell, shell.agent.* included), even for isolated runs; agent-* windows never targetable; no token needed
allowedCommands = []      # default none; names from [[allowedCommands]] (execute_command refuses any other)
allowFetch = false        # default false; http_fetch, public http(s) only
fetchAllowPrivate = false # default false
allowClipboard = false    # default false
allowDatabase = false     # default false (unlike [mcp.security]); db_* inside dataPath
# ignored here: requireAuth, allowAppTools (JS tools are always served), restrictFileAccess (always true).
# Always on: file tools (read/write/delete/list) confined to dataPath, main-window size/position/refresh/minimize and screens (GUI), log, show_notification, get_settings, get_config, list_commands (only the commands allowed here)

[mcp]                     # optional; absent = external-agent endpoint off
enabled = true            # a present table means on unless false
host = "127.0.0.1"        # a non-loopback host requires token (else the endpoint does not start)
port = 3000
token = "s3cret"          # optional; /mcp and /info require Authorization: Bearer <token>. APP_LY_MCP_TOKEN beats it; --mcp-token beats both. allowElementInteraction = true needs a token

[mcp.security]            # optional
allowedCommands = ["git"] # optional; commands external agents may run — names from `[[allowedCommands]]`. Absent or empty = none
restrictFileAccess = true # default true; file tools stay inside dataPath
allowElementInteraction = false # default false; page + window tools (full app privilege), GUI only
allowAppTools = false     # default false; serve shell.tools and JS resources
allowFetch = false        # default false; http_fetch, public http(s) only
fetchAllowPrivate = false # default false; let http_fetch reach loopback/private/link-local
allowClipboard = false    # default false; read_clipboard / write_clipboard
allowDatabase = true      # default true; db_query / db_execute / db_close
requireAuth = false       # default false; true without a token denies every request
```

### Content-Security-Policy

Every `shell://` page is served with a `Content-Security-Policy` header and `X-Content-Type-Options: nosniff`. The default favors compatibility (inline `<script>`/`<style>` and the eval bridge keep working), so it does **not** stop inline-script XSS. It does stop loading script, styles, fonts, workers or plugin content from remote hosts, `<base>` hijacking, remote form posts and page-level network calls to remote hosts (use `shell.fetch`):

```
default-src 'self' shell:; script-src 'self' 'unsafe-inline' 'unsafe-eval' shell:;
style-src 'self' 'unsafe-inline' shell:; img-src 'self' shell: data: blob: https: http:;
media-src 'self' shell: data: blob: https: http:; font-src 'self' shell: data:;
connect-src 'self' shell: ipc: http://ipc.localhost https://ipc.localhost
  http://127.0.0.1:* http://localhost:* ws://127.0.0.1:* ws://localhost:*;
frame-src 'self' shell: https: http:; worker-src 'self' shell: blob:;
object-src 'none'; base-uri 'self'; form-action 'self'
```

`contentSecurityPolicy` in `app.toml` replaces it. `""` or `"off"` (any case) sends no header. A value that is not a valid header (control characters) falls back to the default with a warning. Apps without inline scripts should set a stricter policy without `'unsafe-inline'`. Keep `ipc:`, `http://ipc.localhost` and `https://ipc.localhost` in `connect-src`, or `window.shell` cannot call into Rust. The built-in agent chat page under `__app-ly__/` always uses its own fixed, stricter policy (`default-src 'none'`, no network except IPC, no frames or forms) regardless of this key.

What each agent table enables, from the app's side:
[Agents and tools](app-agent-guide.md#agents-and-tools) and
[Letting external agents control your app](app-agent-guide.md#letting-external-agents-control-your-app).
