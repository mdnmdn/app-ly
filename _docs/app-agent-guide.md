# app-ly app developer guide

The starting point for building an app on app-ly. It covers `app.toml`, the `window.shell` API
area by area, agents, and the CLI, all from the app author's side. It does not cover how the shell
works inside. For every signature, option and edge case, see [`js-api.md`](js-api.md). Deeper
references: [`ai.md`](ai.md) (on-device model) and [`webdriver.md`](webdriver.md) (driving the
app from tests).

## What `app-ly` is for

A prebuilt desktop shell. You supply an `app.toml`, a folder of static HTML/JS/CSS, and an icon. Launching the binary *is* the app.

`window.shell` is injected before page scripts run. It covers what a plain web page cannot do:
files, SQLite, CORS-free HTTP, notifications, windows, the OS keychain, local servers, allowlisted
programs, file drop and native clipboard, an on-device model, and agents (hosted coding agents
plus an endpoint external agents can drive). There is no npm, bundler, framework or compile step.

## Minimum viable app

```
myapp/
├── app-ly.app        # (or the platform executable)
├── app.toml
├── icon.png
└── contents/
    └── index.html
```

```toml
icon = "icon.png"
name = "My App"
contents = "contents"
dataPath = "data"
```

Launch `app-ly.app` sitting in `myapp/` — it finds `app.toml` next to it (unless the app bundles its own, see [Config discovery](README.md#config-discovery)). Keep that folder writable only by the user: an `app.toml` there is trusted like code.

```javascript
await shell.log("app started");
```

## Security defaults and breaking changes

These changed after the [security audit](wip/security-audit.md). If an app worked on an earlier
build and now fails, look here first. The complete table is in
[`js-api.md`](js-api.md#security-defaults-and-breaking-changes).

- **`openFile` is an allowlist.** Only documents, images and audio/video (`txt md csv json pdf docx xlsx png jpg mp3 mp4 ...`) open. Scripts, executables, `html`/`svg` and names with shell metacharacters reject. Show HTML with `openWindow`.
- **`window.shell` exists only on `shell://` pages.** Don't navigate `main` to a remote site.
- **`shell://` pages carry a Content-Security-Policy.** The default blocks remote scripts, styles, fonts, `<base>`, form posts and page-level calls to remote hosts. Call remote APIs through `shell.fetch`, or set `contentSecurityPolicy` in `app.toml` (`""` / `"off"` disables it). Dot-files, `app.toml` and the loaded config are never served, even next to your page.
- **Local servers.** `httpStop()`/`wsStop()` really stop; HTTP is a custom one-request-per-connection layer (`Connection: close`; 16 KiB headers/431, 8 MiB bodies/413, chunked uploads 411, 30 s deadline/408), unanswered requests get 504 after 60 s. WebSocket upgrades from browser pages on other origins (not loopback, not the app's own shell origin) are refused unless you pass `wsStart({ allowedOrigins })`.
- **`[agent]` is stricter.** JS cannot set a harness `executable`/`env`, lower `isolate`, or pick anything but an attended permission mode (`bypassPermissions` / `dontAsk` / `auto` / `danger-full-access` and unknown modes are refused) unless you set `allowJsHarnessConfig`, `allowJsIsolationOverride` or `allowedPermissionModes`. Sessions are controlled only by the window that started them and the built-in chat windows. Database names refuse reserved names, dot-names and symlinks leaving `dataPath`. `evalWindow`/`getWindowBody`/`closeWindow` refuse `agent-*` ids. Harnesses run in `dataPath/agent/work/<harness-id>`.
- **`[mcp]`.** `allowElementInteraction = true` needs a token. File tools refuse reserved names (`CLAUDE.md`, `AGENTS.md`, `opencode.json`, dot-files, `agent`, ...).
- **`[agent.security]`.** Hosted agents now get some app-ly built-in tools besides your `shell.tools` (files in `dataPath`, window geometry, `log`, notifications, settings). Everything else, databases included, is off until a key in `[agent.security]` turns it on. See [Register app tools](#register-app-tools).
- **WebDriver / MCP tokens** can come from `APP_LY_WEBDRIVER_TOKEN` / `APP_LY_MCP_TOKEN`; WebDriver on a non-loopback host without a token refuses to start.
- **`extraArgs` patterns must not start with `-`.** Use `^[\w.][\w./-]*$`.
- **Config discovery.** In release builds a bundled `app.toml` wins over one beside the app unless the bundled file sets `allowSiblingConfig = true`. See [Config discovery](README.md#config-discovery).

## `app.toml`

Paths are relative to this file's directory. Keep `icon`, `contents`, and `dataPath` inside the same folder. `contents` is the UI directory (or an HTML file; its parent is then the UI root). `dataPath` is the writable data dir — independent of `contents`, created at startup with a `logs/` subdirectory.

```toml
icon = "icon.png"
name = "My App"
contents = "contents"
dataPath = "data"
showDevMenu = true            # optional. true while building; omit / false to ship without DevTools
keychainPrefix = "my-app"     # optional. OS keychain prefix, default "app-ly" (an empty value fails config validation); pick your own so apps don't share items
# contentSecurityPolicy = "..."  # optional. CSP for shell:// pages; absent = built-in default, "" / "off" = none
popups = "browser"            # optional. main window's _blank / window.open: "window" | "browser" (default) | "deny"
maxWindows = 6                # optional. managed child windows open at once, default 6
allowPopups = true            # optional. initial state of View → Allow Popups, default true

[settings]                    # optional. string-only map, exposed as shell.settings
apiBaseUrl = "https://api.example.com"

[[allowedCommands]]           # optional. programs shell.run / shell.spawn may start
name = "git"
program = "git"
args = ["^(status|log)$"]
timeoutMs = 30000
```

- `[settings]` values are TOML strings. A `.env` next to `app.toml` is merged on top and wins on collisions — use it for local overrides and secrets, and gitignore it.
- No `[[allowedCommands]]` means process execution is off. `program`, `cwd`, and `env` live here, never in JS.
- Each optional table turns on one feature. The section that covers it has the details:

| Table | Turns on | Section |
|---|---|---|
| `[ai]` | defaults for `shell.ai` (feature on even when absent) | [AI](#ai--generate--generateobject--stream) |
| `[webdriver]` | W3C WebDriver endpoint for tests | [`webdriver.md`](webdriver.md) |
| `[agent]`, `[[agent.harnesses]]`, `[agent.security]` | hosted coding agents (`shell.agent`), `shell.tools`, built-in tools for hosted agents | [Agents and tools](#agents-and-tools) |
| `[mcp]`, `[mcp.security]` | MCP endpoint for external agents, `shell.tools` | [Letting external agents control your app](#letting-external-agents-control-your-app) |

The full commented schema is in [`js-api.md`](js-api.md#apptoml-reference) and
[`app.toml.example`](../app.toml.example).

## Path rules

`saveFile`, `readFile`, `deleteFile`, `renameFile`, `openFile`, `openFileLocation`, `dbQuery`, `dbExecute`, and `dbClose` take **simple filenames only** — no `/`, `\`, `..`, or empty names.

```javascript
await shell.saveFile("settings.json", "...");    // ok
await shell.saveFile("notes/today.json", "..."); // rejected
await shell.saveFile("../escape.json", "...");   // rejected
```

Need structure? Encode it in the filename, or use SQLite.

## CLI

The same binary can run shell features without opening a window — useful for probing AI, SQLite, files, or an allowlisted program. It loads the **same** `app.toml` as the GUI (`--config`, then the bundled copy in release or the folder containing the `.app` and `./app.toml` in debug; see [Config discovery](README.md#config-discovery)). `dataPath`, `[ai]`, and `[[allowedCommands]]` all apply.

Invoke the executable inside the bundle (Finder / `open` still launches the GUI, and stdout would have nowhere to go):

```bash
app-ly.app/Contents/MacOS/app-ly --help
app-ly.app/Contents/MacOS/app-ly ai "say hi"
app-ly.app/Contents/MacOS/app-ly run git status
app-ly.app/Contents/MacOS/app-ly --config ./app.toml db query notes.db "select * from notes"
```

- `run` is `shell.run`: only names in `[[allowedCommands]]`, with that entry's `args` / `cwd` / `env` / `timeoutMs`. No name lists the allowlist.
- `ai` uses `[ai]` defaults. There is no JS, so page tool handlers are not available — tools are opt-in: `ai --tool git --tool echo "prompt"` exposes just those `[[allowedCommands]]` entries (repeatable; none by default), at most 16 tool calls per run, and an entry with unrestricted arguments prints a warning when you name it. Same allowlist as `run`. Ctrl+C stops the CLI and `--mcp-server` and kills any children.
- HTTP/WebSocket servers, `spawn`, windows, and keychain still need the window.
- `agent` calls app-ly's MCP tools in-process (`list-tools`, `list-resources`, `call-tool <name> '<json>'`, `read-resource <uri>`). It starts from a deny-most default, and `[mcp.security]` can only narrow it. `--mcp-server [port] [--mcp-token <t>]` (port default 3000; prefer `APP_LY_MCP_TOKEN` so the token stays out of `ps`) serves the [MCP endpoint](#letting-external-agents-control-your-app) with no window.

```bash
app-ly agent list-tools
app-ly agent call-tool read_file '{"name": "notes.json"}'
app-ly --mcp-server 3000 --mcp-token s3cret
```

No command → desktop app, as before.

## `window.shell`

Available on `window` before your scripts run. Methods return a `Promise` that **rejects with a string**. `shell.settings` is the exception — a plain object, no `await`.

### `settings`

`[settings]` from `app.toml`, merged with `.env` (`.env` wins). Deployment config, not user data.

```javascript
const res = await shell.get(`${shell.settings.apiBaseUrl}/items`);
```

Values are always strings. Read-only, fixed at startup. Keep secrets in `.env`, not in a committed `app.toml`.

### `saveFile` / `readFile`

Text files in `dataPath`. Key-value storage by filename — use SQLite once you need queries.

```javascript
await shell.saveFile("settings.json", JSON.stringify({ theme: "dark" }));
const settings = JSON.parse(await shell.readFile("settings.json")); // rejects if missing
```

### `deleteFile` / `renameFile` / `openFile` / `openFileLocation`

```javascript
await shell.saveFile("report.csv", csv);
await shell.openFile("report.csv");           // OS default app; allowlisted extensions only
await shell.openFileLocation("report.csv");   // reveal in Finder / Explorer
await shell.renameFile("report.csv", "report-final.csv");
await shell.deleteFile("report-final.csv");
```

`openFile` only opens inert types (documents, images, audio/video; full list in [`js-api.md`](js-api.md#shellopenfilename)) and rejects scripts, executables, `html`/`svg`, names with shell metacharacters or a leading `-`/`.`, and directories. `openFileLocation` has no extension rule. `openFile` / `openFileLocation` resolve once the OS has been asked, not once the other app launches. On Linux, `openFileLocation` opens the folder rather than selecting the file. Both names stay inside `dataPath`.

### `onFileDrop` / `readClipboard` / `writeClipboard`

Native file drop and pasteboard. Paths stay in Rust; JS gets `{ name, mime, size, body, encoding }`. UTF-8 (no NUL) is `encoding: "text"`, anything else `"base64"`. Bodies over 8 MiB are `null` on read (name/mime/size remain) and reject the whole write. Directories are skipped.

```javascript
const unlisten = await shell.onFileDrop((event) => {
  if (event.type !== "drop") return;
  for (const file of event.files) {
    if (file.body == null) continue;
  }
});

const clip = await shell.readClipboard();
// { text, html, files } — empty clipboard is nulls/[], never rejects

await shell.writeClipboard({ text: "hello" });
await shell.writeClipboard({
  files: [{ name: "export.csv", body: "a,b\n1,2", encoding: "text" }],
});
```

- `onFileDrop` types: `"enter"` | `"over"` | `"drop"` | `"leave"`. Files (metadata only) on `enter`; bodies on `drop`. HTML5 `dataTransfer.files` from Finder is not available — the native handler owns the drop.
- `readClipboard` is for a Paste button (no user gesture). `⌘V` in text fields already works via the Edit menu. Finder-copied files come through `files`; `text`/`html` are then `null` so paths are not leaked.
- `writeClipboard` is for a Copy button. Replaces the pasteboard; empty input clears it. File names are simple filenames; bodies are staged in a per-run private temp dir that is deleted when the app exits.

### `dbQuery` / `dbExecute` / `dbClose`

A SQLite file in `dataPath`, created on first use.

```javascript
await shell.dbExecute(
  "app.db",
  "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, title TEXT, created_at TEXT)",
);

const write = await shell.dbExecute(
  "app.db",
  "INSERT INTO notes (title, created_at) VALUES (?, ?)",
  ["First note", new Date().toISOString()],
);
// { changes, lastInsertRowid }

const { columns, rows } = await shell.dbQuery(
  "app.db",
  "SELECT id, title FROM notes ORDER BY id DESC",
);
const idIdx = columns.indexOf("id");
const records = rows.map((r) => ({ id: r[idIdx] }));

await shell.dbClose("app.db"); // or dbClose() for every open db
```

- `CREATE TABLE IF NOT EXISTS` on every startup — there is no migrator.
- Rows are arrays aligned with `columns`, not objects.
- Params: `null`, boolean, number, string. No blobs (they come back as `null`). Use `?` placeholders.
- Close before deleting, renaming, or copying the file. Idle connections close after 30s.
- A connection cannot leave its file: `ATTACH` of another file (including `ATTACH ?1` or a computed name) and `VACUUM INTO` are refused.

### `log`

Appends to `dataPath/logs/shell.log` (one line per call; control characters become spaces, 8 KiB cap). For built apps without DevTools, not a `console.log` replacement.

```javascript
await shell.log("user clicked save");
await shell.log("save failed: " + err, "error");
```

### `notify`

Native OS notification. Use for things the user is not watching the window for.

```javascript
await shell.notify("Export finished", "report.csv saved");
```

### `fetch` / `get` / `post`

Proxied through the shell, so CORS does not apply. `http://` and `https://` only.

```javascript
const res = await shell.get("https://api.example.com/items");
if (res.ok) {
  const data = JSON.parse(res.body); // body is always a string
}

await shell.post(
  "https://api.example.com/items",
  JSON.stringify({ name: "x" }),
  { "Content-Type": "application/json" },
);

await shell.fetch(url, { method: "PATCH", headers: { ... }, body: "..." });
```

No streaming, binary bodies, multipart, or WebSockets on this path. 60 s timeout, 50 MiB response cap. `localhost` and LAN hosts are reachable on purpose, so don't pass user-supplied URLs straight through.

### Window and screen

Physical pixels. Most apps never need these.

```javascript
const { x, y } = await shell.getWindowPosition();
const { width, height } = await shell.getWindowSize();
await shell.setWindowPosition(x, y);
await shell.setWindowSize(width, height);
await shell.minimize();

const { screens, primaryIndex } = await shell.getScreens();
const screen = await shell.getScreenAt(x, y);
// divide by screen.scaleFactor for CSS pixels
```

### `openWindow` / `closeWindow` / `onWindowNavigated` / `onWindowLoaded` / `onWindowClosed` / `getWindowBody` / `evalWindow`

Child webviews for external flows (OAuth in a popup). `http(s)` only. Also `listWindows()` and `onWindowOpened(cb)` (`{ id, url, openerId, popup }`). If the provider refuses embedded webviews, use `authViaBrowser` instead.

```javascript
const { id } = await shell.openWindow("https://accounts.example.com/oauth/authorize?...", {
  title: "Sign in",
  width: 480,
  height: 640,
});

const unlisten = await shell.onWindowNavigated((windowId, url) => {
  if (windowId !== id) return;
  if (!url.startsWith("https://yourapp.example.com/callback")) return;
  const code = new URL(url).searchParams.get("code");
  shell.closeWindow(id);
  unlisten();
});

await shell.onWindowClosed((windowId) => {
  if (windowId === id) { /* user abandoned the flow */ }
});

const title = await shell.evalWindow(id, "return document.title;");
const text = await shell.getWindowBody(id);
```

- `openWindow` options: `{ title?, width?, height?, target?, popups? }` (default `480×640`). `target`: `"window"` (default) or `"browser"` (system browser). `popups`: `"window"` (default) | `"browser"` | `"deny"`, the policy for `_blank` / `window.open` inside it. Returns `{ id, target }`; `id` is `null` for the browser. You cannot close `"main"`.
- The main window's own popup policy is `popups` in `app.toml` (default `"browser"`). On macOS popups don't keep `window.opener` (`window.open` returns `null`).
- Filter events by `id`. `onWindowLoaded` fires when the DOM is settled — prefer it before `getWindowBody` / `evalWindow`.
- `evalWindow` runs `code` as an `async` function body; the result must be JSON-serializable. Don't open untrusted URLs.
- Popups, `maxWindows`, the Allow Popups switch, and driving windows from tests or agents are covered in [Controlling other windows](#controlling-other-windows).

### `authViaBrowser`

System-browser sign-in. Opens `authUrl`, waits for your backend to redirect to a local callback with `?authCode=` or `?error=`.

```javascript
const authCode = await shell.authViaBrowser(
  "https://idp.example.com/saml/login?service=myapp",
);

const res = await shell.post(
  "https://api.example.com/auth/exchange",
  JSON.stringify({ authCode }),
  { "Content-Type": "application/json" },
);
const { token } = JSON.parse(res.body);
```

- Default timeout is 2 minutes (`timeoutMs`). Pass `returnUrl` only if the provider requires a fixed redirect URI; it must be `http(s)` on loopback, and `authUrl` must be `http(s)`.
- The callback must be a `GET` on the exact path with this flow's random id; stray requests are ignored.
- One-shot: no `id`, no `evalWindow`. Exchange the code with `shell.post`.

### `secretSet` / `secretGet` / `secretDelete`

OS keychain (macOS Keychain, Linux Secret Service, Windows Credential Manager).

```javascript
await shell.secretSet("myapp", "api-key", "sk-abc123...");
const key = await shell.secretGet("myapp", "api-key"); // rejects if missing
await shell.secretDelete("myapp", "api-key");
```

`service` groups secrets; `account` names one. No `secretExists` — catch the error.

### `httpStart` / `httpRespond` / `httpStop` / `onHttpRequest`

Local HTTP server on `127.0.0.1`. One at a time. Text bodies only.

```javascript
const { port } = await shell.httpStart({ port: 0 });

await shell.onHttpRequest(async (req) => {
  await shell.httpRespond(req.id, 200, { "Content-Type": "text/plain" }, "Hello");
});

await shell.httpStop();
```

`port: 0` picks a free port. The server waits for `httpRespond` up to 60 s (then answers 504); bodies cap at 8 MiB (413, not read), headers at 16 KiB (431), chunked uploads get 411, a stalled connection 408 after 30 s, and 64 connections can be open (503). One request per connection, every reply `Connection: close`; `httpRespond` status must be 100-999, and headers with invalid names or CR/LF, `Content-Length`, `Connection` and `Transfer-Encoding` are dropped. `httpStop()` closes the listener and answers pending requests 503. Handle "already running".

### `wsStart` / `wsSend` / `wsClose` / `wsStop` / `onWsConnection` / `onWsMessage` / `onWsClose`

Local WebSocket server on `127.0.0.1`. Text frames only. Any web page in the user's browser can try to connect, so by default only loopback origins, the app's own shell origins and non-browser clients (no `Origin`) are accepted. Pass `allowedOrigins` (exact origins, or `"*"`) to admit others; the connection event carries `origin` and `path` so you can still refuse a client with `wsClose`. At most 64 connections, 4 MiB per message.

```javascript
const { port } = await shell.wsStart({ port: 0 });          // or { port, allowedOrigins: ["https://app.example.com"] }

await shell.onWsConnection(({ id, origin, path }) => shell.wsSend(id, "Welcome!"));
await shell.onWsMessage(({ id, data }) => { /* ... */ });
await shell.onWsClose(({ id }) => { /* ... */ });

await shell.wsClose(id);
await shell.wsStop();
```

### `run` / `spawn` / `listCommands`

Only programs listed in `[[allowedCommands]]`. JS supplies the `name` and arguments — never `program`, `cwd`, or `env`.

```toml
[[allowedCommands]]
name = "git"
program = "git"
args = ["^(status|log|diff)$", "^--oneline$"]
extraArgs = "^[\\w.][\\w./-]*$"   # first character may not be "-", so extras can't become options
maxArgs = 8
cwd = "repo"
timeoutMs = 30000
env = { GIT_PAGER = "cat" }
```

```javascript
const { stdout, stderr, code, timedOut } = await shell.run("git", ["status"], {
  timeoutMs: 5000,
});
if (code !== 0) { /* show stderr */ }

const proc = await shell.spawn("git", ["log", "--oneline"]);
proc.onStdout((data) => { /* ... */ });
const { code: exitCode } = await proc.exited;

for await (const { stream, data } of await shell.spawn("git", ["log"])) {
  // stream is "stdout" or "stderr"
}

await proc.write("y\n");
await proc.closeStdin();
await proc.setTimeout(10_000); // re-arm; null clears
await proc.exit();             // SIGTERM; await proc.exited to know it's gone
await proc.kill();             // force

const commands = await shell.listCommands();
// [{ name, program, argsRestricted, timeoutMs }]
```

- Omitting both `args` and `extraArgs` accepts any arguments. Patterns are fully anchored. Nothing runs through a shell (no pipes, globs, `&&`). Keep `extraArgs` from starting with `-`, or a caller can pass options such as `--no-index`. Use absolute `program` paths in production.
- Unknown `name` / bad args / missing binary **reject**. Non-zero exit and timeout **resolve** — check `code` and `timedOut`.
- Timeout: call `options.timeoutMs`, else the entry's `timeoutMs`, else none. `run` buffers up to 10 MB per stream (the rest is dropped with a marker); `spawn` for anything long, large or interactive. On Unix a timeout or `kill` ends the child's whole process group, and all children are killed when the app exits.

### AI — `generate` / `generateObject` / `stream`

On-device model — no API key, no network. Not always present (macOS 26+, Apple silicon, Apple Intelligence on). Treat as an enhancement.

```toml
[ai]
enabled = true
instructions = "Answer briefly and in plain text."
temperature = 0.7
maxTokens = 512
toolTimeoutMs = 30000
```

```javascript
const info = await shell.ai.info(); // never rejects
if (!info.available) return;

const { text } = await shell.ai.generate("Summarise this note in one line.", {
  instructions: "You are concise.",
  maxTokens: 200,
  toolTimeoutMs: 5000,
});

const { object } = await shell.ai.generateObject("Tag this note.", {
  type: "object",
  properties: {
    title: { type: "string" },
    tags: { type: "array", items: { type: "string" }, maxItems: 5 },
  },
  required: ["title", "tags"],
});

const stream = await shell.ai.stream("Write a short poem about the sea.");
for await (const delta of stream) { /* ... */ }
await stream.completed; // { text, model, toolCalls }
stream.cancel();        // stops delivery, not the model
```

- `info` / `available` / `models` never reject. Generate calls reject with `ai unavailable: <reason>`.
- Reasons: `unsupported-platform`, `unsupported-os`, `disabled-by-config`, `device-not-eligible`, `not-enabled`, `model-not-ready`, `unavailable`.
- No chat history. One model (`"default"`). Per-request `options` (`instructions`, `temperature`, `maxTokens`, `toolTimeoutMs`, `tools`) override `[ai]`.
- Tools: `tools: [{ name, description, parameters, handler }]`. Handler failures go to the model, not to your catch.
- Schema subset and tool bridge: [`ai.md`](ai.md).

### Built-in, no API

- DevTools / reload: `Cmd/Ctrl+Shift+M` or `I`, `Cmd/Ctrl+Shift+R`, View menu. DevTools need `showDevMenu = true`; the Rust side refuses otherwise.
- Edit menu: Cut / Copy / Paste / Select All with the platform shortcuts.
- Window menu: **New Window…** (open a URL as a child window) and a list of open windows.

## Controlling other windows

Child windows can be controlled through three channels: your page's JS, WebDriver (tests), and
MCP (external agents). All three see the same windows, by the same ids: `main` and
`shell-window-N`.

### From JS

```javascript
// OAuth in a child window: watch for the redirect, then close it.
const { id } = await shell.openWindow("https://idp.example.com/authorize?...", {
  title: "Sign in",
  popups: "deny",        // _blank / window.open inside it: "window" (default) | "browser" | "deny"
});
const stop = await shell.onWindowNavigated((windowId, url) => {
  if (windowId !== id || !url.startsWith("https://myapp.example.com/callback")) return;
  handleCode(new URL(url).searchParams.get("code"));
  shell.closeWindow(id);
  stop();
});

await shell.openWindow("https://example.com/docs", { target: "browser" }); // system browser, id null

await shell.onWindowOpened(({ id, url, openerId, popup }) => { /* popups too */ });
await shell.onWindowLoaded(async (windowId) => {
  const text = await shell.getWindowBody(windowId);
  const title = await shell.evalWindow(windowId, "return document.title;");
});
await shell.onWindowClosed((windowId) => { /* user closed it */ });
const windows = await shell.listWindows(); // [{ id, url, title, openerId, popup }], main first
```

- Child windows show remote `http(s)` pages and get no `window.shell`. The same holds for `main` if it ever leaves the shell origin: `window.shell` and `shell.settings` are only injected on `shell://` pages (on Windows `main` is also kept there by a navigation guard; off-app links go through the `popups` policy). They cannot load your
  contents or local files (`shell:`, `file:`, ... are cancelled). Read and drive them from your
  page with `getWindowBody` / `evalWindow`.
- **Popups.** A page's `target="_blank"` / `window.open` follows the window's policy: `popups` in
  `app.toml` for the main window (default `"browser"`), or the `popups` option of `openWindow`
  (default `"window"`). On macOS a popup never keeps `window.opener` (`window.open` returns
  `null`), so `postMessage`-to-opener OAuth flows need the `onWindowNavigated` pattern above.
- **Limit.** At most `maxWindows` child windows (default 6) are open at once. Popups and
  **Window → New Window…** count; the main and agent chat windows don't. At the limit
  `openWindow` rejects with `window limit reached (maxWindows = N)` and popups are denied.
- **Allow Popups switch.** **View → Allow Popups** blocks every popup app-wide and asks the user
  per request (on Windows/Linux the prompt appears in the main window, not in the page that asked; only one prompt is open app-wide, extra requests are dropped, an unanswered one counts as refused after 120 s, and an app CSP without `'unsafe-eval'` breaks it so the popup is refused). Its initial state is `allowPopups` (default `true`), and runtime changes are not
  persisted:

  ```javascript
  if (!(await shell.getPopupsAllowed())) await shell.setPopupsAllowed(true);
  ```

- **Window menu.** It lists every open window (choose one to bring it to the front) and has
  **New Window…**, which opens a URL as a child window, like `openWindow(url)`.

### From WebDriver (tests)

With `[webdriver]` on, window handles are the same ids. `POST /session/{id}/window {handle}`
switches the driven window. `POST /window/new` opens a blank child window: switch to it, then
`POST /url` before running scripts. `GET /app-ly/windows` lists every window with `openerId` and
`popup`. `GET`/`POST /app-ly/popups` reads or sets the Allow Popups switch. See
[`webdriver.md`](webdriver.md).

### From external agents (MCP)

With `[mcp.security] allowElementInteraction = true`, agents get `open_window`
(`{ url, title?, width?, height?, target?, popups? }`), `list_windows` and `close_window`. They
also get the page tools (`eval_window`, `query_elements`, `click_element`, `fill_element`,
`get_window_body`, `navigate`), which take an optional `window` id (default `main`). Agent chat
windows can't be targeted. See
[Letting external agents control your app](#letting-external-agents-control-your-app). Hosted
agents get the same tools with `[agent.security] allowElementInteraction = true` (see
[Register app tools](#register-app-tools)).

## Agents and tools

app-ly works with coding agents (Claude Code, Codex, opencode, ...) in two ways:

- **Hosted** (`[agent]`): your app starts an agent harness installed on the machine and chats with
  it, through the built-in chat window or your own UI (`shell.agent`).
- **External** (`[mcp]`): an agent running elsewhere (claude, codex, opencode on the same machine)
  connects to your running app over MCP. See
  [Letting external agents control your app](#letting-external-agents-control-your-app).

Both see the same **app tools**: JS functions you register with `shell.tools`.

### Turn on hosted agents

```toml
[agent]                           # a present table turns hosting on; enabled = false turns it off
# defaultModel = "sonnet"
# allowedHarnesses = ["claude"]   # absent = every harness may start
# isolate = "my-profile"          # confine every run (macOS); a floor JS cannot lower
# toolTimeoutMs = 30000           # how long a JS tool handler may take
# allowJsHarnessConfig = false    # let JS setupHarness set executable / env (default false)
# allowJsIsolationOverride = false # let JS start() turn off / change `isolate` (default false)
# allowedPermissionModes = ["plan", "acceptEdits"]  # absent = only attended modes per harness; others (bypassPermissions, dontAsk, auto, danger-full-access) need listing

[[agent.harnesses]]
name = "claude"                   # or codex, opencode, copilot, grok, claude-code-acp, codex-acp
# executable = "/opt/homebrew/bin/claude"   # binary and env come from here, not from page JS
# env = { ANTHROPIC_MODEL = "..." }
# nativeConfig = false

# [agent.security]                # app-ly built-in tools for hosted agents; absent table / unset key = off
# allowedCommands = ["git"]       # names from [[allowedCommands]]
# allowElementInteraction = false # page and window tools = full app privilege, see below
# allowFetch = false
# fetchAllowPrivate = false
# allowClipboard = false
# allowDatabase = false           # off here, unlike [mcp.security]
```

The harness binary must be installed (on `PATH`, or named in `executable`). app-ly does not ship
one. Without an `[agent]` table, `shell.agent.isEnabled()` answers `false` and other agent calls
reject with `agent hosting is not enabled`.

**Logins and `nativeConfig`.** By default claude and codex run against your real `~/.claude` /
`~/.codex`, so the login you already made works. Your own MCP servers and `AGENTS.md` load too.
Every other harness, and any isolated run, gets its own config dir per session instead
(`dataPath/agent/sessions/<session-id>/config`, kept so the session can be resumed). An explicit
`nativeConfig = true | false` always wins. With `nativeConfig = false`, claude appears logged out
and codex fails with 401 unless you supply credentials through `env` (e.g. `ANTHROPIC_API_KEY`).
opencode needs no login either way.

**Where the agent works.** The agent's working directory is `dataPath/agent/work/<harness-id>`
(an isolated run gets its own `dataPath/agent/work-isolated/<harness-id>/<session-id>`), a
subfolder of `dataPath` (not `dataPath` itself), so files your app or an MCP client writes at the
top of `dataPath` are never picked up as `CLAUDE.md`, `AGENTS.md` or `opencode.json`. Any file it
reads, writes or runs commands against is there, limited by the permission mode you pick and by
isolation. A run with `nativeConfig` keeps its scratch files in `dataPath/agent/runs/`; they are
deleted when the run ends. Every session's record (settings, transcript, usage) is kept in
`dataPath/agent/sessions/<session-id>`, and files sent with `send` in
`<work dir>/attachments/<session-id>`, until you delete the session.

**Permission modes.** `listHarnesses()` reports each harness's `permissionModes`. claude has
`acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk` and `plan`. codex has
`read-only`, `workspace-write` and `danger-full-access`. opencode has none. By default JS may
use only the attended ones: claude `default`, `acceptEdits`, `manual`, `plan`; codex `read-only`,
`workspace-write`, `restricted`; grok `default`, `acceptEdits`, `plan`. An unsupported mode is
ignored with a logged warning. Omitted means the harness default.

Every other mode (`bypassPermissions`, `dontAsk`, `auto`, `danger-full-access`, unknown future
modes) is refused from JS unless you list it in `[agent] allowedPermissionModes`; with that key
present, exactly the listed ids are allowed. `listHarnesses()` shows only the allowed ones.

**Isolation.** `isolate` confines the run with an isol8 sandbox profile. It works on macOS only,
and not when the app itself runs sandboxed; `supportsIsolation` tells you. Set it per run with
`start({ isolate })`: `true` uses the config profile (or the base one), `false` turns it off, a
string names a profile, and omitted uses `[agent] isolate`. When `[agent] isolate` is set, `false`
and other profiles are ignored (logged) unless `allowJsIsolationOverride = true`.

**What page JS may not do.** `setupHarness` with `executable` or `env` rejects unless
`allowJsHarnessConfig = true`; it never replaces or shadows a config entry; `nativeConfig = true`
reaches an isolated run only when set in `app.toml`. Sessions are bound to the window that started
them (plus the built-in chat windows; custom `openWindow({ url })` windows only their own): other windows can't `send`, `stop`, `cancel`, `answerPermission` or
list them, and don't receive their events. Env values in `listHarnesses()` show as `***`.

### Register app tools

```javascript
await shell.tools.register({
  name: "get_notes",                       // 1–64 chars: A-Z a-z 0-9 _ - .
  description: "Fetch the user's notes as JSON",
  inputSchema: {
    type: "object",
    properties: { limit: { type: "number", description: "Max notes" } },
    required: [],
  },
  handler: async ({ limit = 10 }) => ({ notes: allNotes().slice(0, limit) }),
});

// Read-only data, served through the agent's app_read_resource tool:
await shell.agent.registerResource({
  uri: "app://status",
  name: "status",
  mimeType: "application/json",
  handler: async () => ({ running: true }),
});
```

- The handler runs in your page and closes over app state. Its resolved value goes back to the
  agent as JSON. A thrown error, or a handler slower than `toolTimeoutMs` (default 30 s), becomes a
  tool error the agent sees.
- Registration needs an `[agent]` or an `[mcp]` table. Names of built-in app-ly tools are rejected.
- Hosted agents always see your tools. External MCP clients see them only with
  `[mcp.security] allowAppTools = true`.
- A tool belongs to the window that registered it, and calls go to that window only. Another
  window can't take the name over.
- **Register tools before you start (or resume) a session.** app-ly answers the harness's tool
  list live, but sends no "tools changed" notice, and harnesses usually read the list once when
  their process starts. A tool registered while a session runs may stay invisible to it until
  the next session or resume.
- **Hosted agents get few app-ly built-ins by default.** Besides your tools they see only the file
  tools (`read_file`, `write_file`, `delete_file`, `list_files`, confined to `dataPath`; writes and
  deletes refuse reserved names), window size/position/`minimize_window`/`refresh_window`, screens, `log`,
  `show_notification`, `get_settings` and `get_config`. Page and window tools (`query_elements`,
  `eval_window`, `click_element`, `open_window`, ...), commands, `http_fetch`, clipboard and
  databases are opt-in per key in `[agent.security]` (same keys as `[mcp.security]`, but every
  unset key is off, `allowDatabase` included; `requireAuth` and `allowAppTools` are ignored).
  The table is read at startup: restart the app after changing it.
- **`allowElementInteraction` is full app privilege.** `eval_window` runs any script in `main`
  with `window.shell` in scope, `shell.agent.*` included. It needs no token here, and isolation
  does not limit it: the built-in tools run in the app process, outside the sandbox (even the
  default file tools let an isolated run read and write `dataPath`). Prefer narrow tools of your
  own (e.g. `get_selection`, `add_note`, `refresh_view`) when they are enough.
- **The hosted tool server has no authentication yet.** Your tools and the built-ins reach the
  harness through a loopback MCP server that does not check a token
  ([audit H5](wip/security-audit.md)). While a session runs, any local process that finds its
  port can call them, with `allowElementInteraction` that means full app privilege. Turn on
  `[agent.security]` keys only on trusted single-user machines.
- **Tools are dropped when the page navigates, reloads or closes.** Calls in flight then fail.
  Register tools on every page load. When a tool must reload the page, return first and reload
  afterwards, so the answer reaches the agent:

```javascript
function registerTools() {
  shell.tools.register({
    name: "reload_app",
    description: "Reload the app after data files changed",
    handler: async () => {
      setTimeout(() => location.reload(), 100);   // after the answer is sent
      return { reloading: true };
    },
  });
  // ...the other tools
}
registerTools();                                   // runs again after the reload
```

`shell.agent.registerTool` / `unregisterTool` / `listTools` are aliases of `shell.tools.register`
/ `unregister` / `list` (`list()` resolves `{ tools }`).

Worked example: the **Agent tools** card in
[`example/contents/index.html`](../example/contents/index.html) registers `get_traffic_light`,
`set_traffic_light` and `cycle_traffic_light`, whose handlers drive a traffic light on the page.
Register them, start a new session in Agent Chat, and ask "turn the traffic light red".

### The built-in chat

**View → Agent Chat**, `Cmd/Ctrl+Shift+A`, or `await shell.agent.openChat()` opens a chat window
that ships inside app-ly and needs nothing from your contents. A sessions rail lists every
stored session (live and past, kept in `dataPath/agent/sessions/`); past ones can be resumed or
deleted. The new-session dialog picks the harness, model (discovered from the harness), thinking
effort, permission mode, isolation and instructions. Only the last harness and model are
remembered (`localStorage` key `app-ly.chat.settings`); permission mode, isolation and
instructions are not restored, so a stale or planted setting can't turn on an unattended run.
The chat page has its own fixed, strict Content-Security-Policy. It renders markdown, thoughts,
tool calls with diffs, plans, permission prompts, harness warnings and token usage, takes file
attachments (picker or drag-and-drop) and queues messages while the agent works. Clicking the
session's model line opens **Session settings**, where model, effort and permission mode can be
changed after the start: harnesses that support it (codex and the ACP harnesses) switch on the
running process; native Claude Code is stopped and resumed with the new settings (the
conversation continues). The selects are disabled while a turn runs, and a change to an offline
session applies when it is resumed. Links open in
the system browser. If the window is reopened while a session is running, it reattaches; closing
it stops only the sessions it started or resumed. Details: [`agent-chat-ui.md`](agent-chat-ui.md).

### Build your own chat

```javascript
await shell.agent.initialize();      // -> { harnesses, builtin, supportsIsolation }

const session = await shell.agent.start({
  harness: "claude",                 // a configured name, or a built-in id/alias
  instructions: "You can call get_notes to see the user's notes.",
  permissionMode: "acceptEdits",     // optional
  // model, thinking, isolate: optional
});
// -> { sessionId, harness, name, model, thinking, startedAt, permissionMode, isolate, resumed }

const off = shell.agent.onUpdate(({ sessionId, event }) => {
  if (sessionId !== session.sessionId) return;
  switch (event.type) {
    case "session_update":           // ACP session/update payload
      if (event.update.sessionUpdate === "agent_message_chunk")
        appendText(event.update.content.text);
      // also: agent_thought_chunk, tool_call, tool_call_update, plan, ...
      break;
    case "permission_request":       // { requestId, toolCall, options: [{ optionId, name, kind }] }
      askUser(event).then((optionId) =>
        // omit optionId to deny
        shell.agent.answerPermission(sessionId, event.requestId, optionId));
      break;
    case "turn_ended":               // { stopReason, error }
      setBusy(false);
      break;
    case "usage":                    // { used, size, cost, model, spend, subagent }
      showUsage(event);
      break;
    // also: session_started, rate_limit ({ status, fiveHour, sevenDay, ... }), compacted
    case "log":                      // { level: "warn" | "error", message }
      showWarning(event.message);
      break;
    case "session_ended":            // { reason }
      off();
      break;
  }
});

await shell.agent.send(session.sessionId, "Summarize my notes.");
await shell.agent.cancel(session.sessionId);   // stop the current turn, keep the session
await shell.agent.stop(session.sessionId);     // end the session
```

- Check `await shell.agent.isEnabled()` before showing agent UI.
- Harnesses can be added at runtime: `setupHarness({ name, executable?, env?, nativeConfig? })`
  (`executable` / `env` need `allowJsHarnessConfig`).
  `removeHarness(name)` removes only entries added from JS. `listHarnesses()` lists configured
  entries and the built-in ids, each with its capabilities: `permissionModes`,
  `supportsIsolation`, `steer` (a `send` during a turn joins it), `multiTurn`,
  `supportsAttachments`, `inlineAttachments`, `supportsResume` and `liveConfig`.
- `listSessions()` returns running sessions, so a reopened page can pick one up. `onUpdate` works
  without calling `start()` first.
- `listModels(name)` / `listThinking(name)` feed model and effort pickers (pass the level as
  `start({ thinking })`; both run the harness CLI once and cache the answer, and reject when
  discovery fails, so keep a free-text fallback). `send(id, { text, files: [{ name, mime, data }] })`
  attaches files (`data` base64, ≤ 10 files / 10 MB).
- Change model, thinking or mode on a running session with
  `setConfigOption(id, configId, value)` when the harness has `liveConfig`; otherwise `stop(id)`
  and `resume(id, { model, thinking, permissionMode })`. Both go through the same
  permission-mode allowlist as `start`.
- Every session is stored: `history()` lists them (with `live` and `usage`), `transcript(id)`
  returns its events in the `onUpdate` shape, `resume(id, overrides?)` continues it under the same
  id (isolation cannot be overridden), `deleteSession(id)` stops and deletes it. Your window sees
  only the sessions it started. See [`js-api.md`](js-api.md#shellagent).
- Open a chat in its own window with
  `shell.agent.openWindow({ title?, width?, height?, url? })`. Without `url` it opens the built-in
  chat; otherwise `url` is one of your pages, e.g. `"shell://localhost/chat.html"`. Any other URL
  (including other `__app-ly__/` pages) is rejected, and the window cannot navigate off the shell
  origin or to `__app-ly__/`. A window on one of your pages
  controls and hears only its own sessions. Close it with `closeWindow(id)` and list with
  `listWindows()`. Agent windows get the full `window.shell`. They don't count toward
  `maxWindows`, and `_blank` / `window.open` inside them does nothing.
- Full example: [`example/contents/agent-index.html`](../example/contents/agent-index.html).
  API exercise: [`example/contents/agent-test.html`](../example/contents/agent-test.html).

## Letting external agents control your app

With an `[mcp]` table, the running app serves an MCP endpoint at `http://127.0.0.1:3000/mcp`.
claude, codex, opencode or any MCP client can then use the app's data, windows and your app tools.

```toml
[mcp]                              # a present table turns the endpoint on
# host = "127.0.0.1"               # a non-loopback host requires a token
port = 3000
token = "s3cret"                   # clients must send Authorization: Bearer s3cret; or set APP_LY_MCP_TOKEN (beats this key)

[mcp.security]
# allowedCommands = ["git"]        # commands agents may run, from [[allowedCommands]]; absent or empty = none
# restrictFileAccess = true        # file tools stay inside dataPath (default true)
allowAppTools = true               # your shell.tools and resources (default false)
# allowElementInteraction = false  # page and window tools (default false; needs a token), see below
# allowFetch = false               # http_fetch, public http(s) only (default false)
# fetchAllowPrivate = false        # let http_fetch reach localhost / LAN (default false)
# allowClipboard = false           # read_clipboard / write_clipboard (default false)
# allowDatabase = true             # db_query / db_execute / db_close on dataPath (default true)
# requireAuth = false              # without a token, true refuses every request
```

| Tools | Available |
|---|---|
| `read_file`, `write_file`, `delete_file`, `list_files` (inside `dataPath`; writes and deletes refuse reserved names: `CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `opencode.json`, `opencode.jsonc`, `.mcp.json`, `agent-chat-settings.json`, `.claude`, `.codex`, `agent`, any dot-name) | always |
| `db_query`, `db_execute`, `db_close` | unless `allowDatabase = false` |
| `refresh_window`, window size/position, `minimize_window`, `get_screens`, `get_screen_at` | GUI |
| `show_notification`, `log`, `get_config`; resources `app://settings`, `app://files`, ... | always |
| `execute_command`, `list_commands` | `[[allowedCommands]]` entries that are also listed in `[mcp.security] allowedCommands` (absent or empty = none; to let an external agent run a command you must list it there) |
| `eval_window`, `query_elements`, `click_element`, `fill_element`, `get_window_body`, `navigate`, `open_window`, `list_windows`, `close_window`, `toggle_devtools` | `allowElementInteraction` (GUI; `toggle_devtools` also needs `showDevMenu`) |
| `http_fetch` | `allowFetch` |
| `read_clipboard`, `write_clipboard` | `allowClipboard` |
| your `shell.tools` and resources | `allowAppTools` (GUI) |

A tool whose switch is off is not listed, and calling it returns an error that names the setting.

`allowElementInteraction` gives the agent your app's full privilege. `eval_window` runs any script
in the main window with `window.shell` in scope. Turn it on only for agents you trust. The page
tools never target agent chat windows. The server **refuses to start** with this switch on and no
token (the GUI keeps running). `navigate` is restricted: app pages (`shell://localhost/...`, never
`__app-ly__/`), and `http(s)` only in child windows, never `main`.

Register app-ly with a client while the app is running:

```bash
claude mcp add --transport http app-ly http://127.0.0.1:3000/mcp \
  --header "Authorization: Bearer s3cret"

export APP_LY_MCP_TOKEN=s3cret       # must be in codex's own environment
codex mcp add app-ly --url http://127.0.0.1:3000/mcp --bearer-token-env-var APP_LY_MCP_TOKEN
```

codex can also be set up in `~/.codex/config.toml`:

```toml
[mcp_servers.app-ly]
url = "http://127.0.0.1:3000/mcp"
bearer_token_env_var = "APP_LY_MCP_TOKEN"
```

opencode (`opencode.json`, v2 schema):

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "app-ly": {
        "type": "remote",
        "url": "http://127.0.0.1:3000/mcp",
        "headers": { "Authorization": "Bearer s3cret" }
      }
    }
  }
}
```

claude and opencode have been verified against the endpoint. codex is expected to work the same
way but has not been run live yet.

Try it by hand:

```bash
curl -X POST http://127.0.0.1:3000/mcp \
  -H "Content-Type: application/json" -H "Authorization: Bearer s3cret" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

- The endpoint answers only local, non-browser clients. Requests from a web page (a non-loopback
  `Origin`, a foreign `Host`, a non-JSON body) are refused before auth, and the token guards it
  against other local programs. Authentication runs before the body is read; a batch holds at most
  32 messages; `show_notification` is limited to one per second; a `401` carries `id: null`.
- `get_settings`, `get_config` and `list_files` report paths relative to `app.toml`, never absolute.
- With no window, `app-ly --mcp-server 3000 --mcp-token s3cret` serves the same endpoint. Window,
  page and app tools are absent; files, `db_*` and `execute_command` work.

## Troubleshooting

| Symptom | Fix |
|---|---|
| `agent hosting is not enabled` | add an `[agent]` table (or remove `enabled = false`) |
| `tool registration needs an [agent] or [mcp] table in app.toml` | add one of the two tables |
| `register` rejects a tool name | invalid characters or length, or a built-in app-ly tool name |
| `unknown harness 'x'` | not configured and not a built-in id; `listHarnesses()` shows both |
| `provision: ...` error from `start()` | harness binary not found. Install it, or set `executable` |
| codex works in Terminal but not when the app is opened from Finder | codex is a node script under nvm, and Finder apps lack that `PATH`. Set `executable` to the native codex binary, or set `PATH` in the harness `env` |
| claude logged out / codex 401 | `nativeConfig = false` or an isolated run hides your login. Remove it, or pass credentials through `env` |
| a tool call fails after 30 s | the handler exceeded `toolTimeoutMs`; raise it or speed up the handler |
| tool calls fail right after a reload | tools were dropped on navigation; register them again on load |
| a running agent doesn't see a newly registered tool | harnesses read the tool list when they start; register before `start()`, then start a new session (or resume) |
| a hosted agent lacks `query_elements`, `execute_command`, `db_query`, ... | turn on the matching `[agent.security]` key and restart the app |
| muted warning rows in the chat | harness diagnostics (`log` events), e.g. codex retrying a 401 |
| MCP `401` | send `Authorization: Bearer <token>`. `/info` needs it too. With `requireAuth = true` and no token, every request fails; set `[mcp] token` |
| page tools, `http_fetch`, clipboard, `db_*` or window tools missing from `tools/list` | turn on the matching `[mcp.security]` switch; page and window tools also need the GUI, not `--mcp-server` |
| `http_fetch` refuses a localhost / LAN URL | set `fetchAllowPrivate = true` |
| your app tools missing for an external client | `allowAppTools` is off, or the server is headless |
| the app loads the wrong `app.toml` | `app-ly info` prints the config in use. In release a bundled `app.toml` beats one beside the app unless it sets `allowSiblingConfig = true`; see [Config discovery](README.md#config-discovery) |
| `openFile` rejects a file | its extension isn't on the allowlist, or the name has a shell metacharacter / leading `-` or `.` / trailing dot or space |
| `setupHarness` rejects `executable` / `env` | set `[agent] allowJsHarnessConfig = true`, or put them in `[[agent.harnesses]]` |
| `start()` rejects a permission mode | it is not an attended mode; list it in `[agent] allowedPermissionModes` |
| WebSocket client from a web page is refused (403) | pass `wsStart({ allowedOrigins: [...] })` |
| MCP server won't start | non-loopback host or `allowElementInteraction` without a token |

## Errors worth handling

- Missing file on `readFile` / `deleteFile` / `renameFile` / `openFile` / `openFileLocation`.
- `fetch` network failures.
- Non-zero `code` or `timedOut` from `run` / `spawn` (these resolve). A rejected `run` / `spawn` is a config/argument error.
- `shell.ai.*` generate calls when the model is unavailable — check `info()` first.
- Everything else (bad filename, bad SQL, bad URL scheme) is a programming error.

## Checklist

1. Paths in `app.toml` stay inside that file's folder.
2. File and database names are simple filenames, never paths.
3. SQLite tables use `CREATE TABLE IF NOT EXISTS` on every startup; SQL uses `?` placeholders.
4. `res.body` is a string — parse JSON yourself.
5. Secrets in `.env` / `secretSet`, not in committed `[settings]` or `saveFile`.
6. HTTP / WebSocket "already running" is handled.
7. `[[allowedCommands]]` is as narrow as it can be; `extraArgs` can't match a leading `-`; the UI checks `code` and `timedOut`.
8. App tools are registered on every page load, before a session starts. `[mcp]` has a `token`, and every `[mcp.security]` and `[agent.security]` switch is as narrow as it can be.
