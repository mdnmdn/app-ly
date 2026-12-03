# AGENTS.md

Generic Tauri desktop shell that loads app identity and UI from `app.toml`.

**Building an app on app-ly?** Start with [`_docs/app-agent-guide.md`](_docs/app-agent-guide.md) (developer guide) and [`_docs/js-api.md`](_docs/js-api.md) (complete `window.shell` and `app.toml` reference). The rest of this file is for working on the shell itself.

## What this project is

`app-ly` is a reusable container binary. Each deployment provides:

- `app.toml` — icon, title, HTML entrypoint, data directory
- `contents/` — static HTML/JS/CSS loaded into the window
- optional icon asset

The shell exposes `window.shell` to contents HTML for persistence, logging, notifications, CORS-free HTTP, and SQLite databases stored in `dataPath`, OS keychain secrets, HTTP/WebSocket servers, allowlisted subprocess execution, file drop and native clipboard, and an on-device LLM.

## Config

TOML schema:

```toml
icon = "icon.png"
name = "My App"
contents = "contents"   # UI directory (or an HTML file); relative to this app.toml
dataPath = "data"       # writable data dir; relative to this app.toml, independent of contents
showDevMenu = true      # optional; default true in debug, false in release (Rust also refuses devtools when off)
keychainPrefix = "app"  # optional; prefix for OS keychain keys, default "app-ly"; an empty/blank value fails config validation
contentSecurityPolicy = "default-src 'self' shell:"  # optional; CSP header for shell:// pages; absent = built-in default, ""/"off" = none
allowSiblingConfig = false                     # optional; only read from the bundled app.toml: true lets a sibling app.toml replace it (see Config discovery)
popups = "browser"      # optional; main window's policy for target="_blank" / window.open: "window" (managed child window), "browser" (system browser, default), "deny"
maxWindows = 6          # optional; default 6, at least 1. Max managed child windows open at once (openWindow, popups, WebDriver window/new, Window → New Window…); main and agent chat windows don't count. At the limit openWindow rejects "window limit reached (maxWindows = N)"
allowPopups = true      # optional; default true. Initial state of View → Allow Popups; false = popups blocked, the user is asked per request. Runtime toggles are not persisted

[[allowedCommands]]                            # optional, repeatable; absent = no process execution
name = "git"                                   # required; alias JS passes to shell.run/spawn
program = "git"                                # required; bare name (PATH) or absolute path
args = ["^(status|log|diff)$", "^--oneline$"]  # optional; positional regex allowlist, implicitly anchored
extraArgs = "^[\\w.][\\w./-]*$"                # optional; pattern for every arg beyond `args`; must not allow a leading "-"
maxArgs = 8                                    # optional; hard cap on argument count
cwd = "repo"                                   # optional; relative to the app.toml directory
timeoutMs = 30000                              # optional; default timeout, absent = no timeout
env = { GIT_PAGER = "cat" }                    # optional; merged over the inherited environment

[ai]                                           # optional; absent = all defaults, feature on
enabled = true                                 # optional; default true. false => reason "disabled-by-config"
instructions = "Answer briefly."               # optional; default system prompt for every request
temperature = 0.7                              # optional; default sampling temperature
maxTokens = 512                                # optional; default cap on response length
toolTimeoutMs = 30000                          # optional; default 30000. Wait for a JS tool handler

[webdriver]                                    # optional; absent = endpoint off
enabled = true                                 # optional; a present [webdriver] table means on unless this is false
host = "127.0.0.1"                             # optional; default "127.0.0.1"
port = 4444                                    # optional; default 4444
token = "s3cret"                               # optional; when set, requests must carry it. APP_LY_WEBDRIVER_TOKEN > config, --webdriver-token > both. Non-loopback host without a token refuses to start

[agent]                                        # optional; absent = agent hosting off
enabled = true                                 # optional; a present [agent] table means on unless this is false
defaultModel = "sonnet"                        # optional; default model for sessions
allowedHarnesses = ["claude", "codex"]         # optional; absent = every entry is allowed
isolate = "my-profile"                         # optional; isol8 profile to confine every run in
toolTimeoutMs = 30000                          # optional; default 30000. Wait for a JS tool handler
allowJsHarnessConfig = false                   # optional; default false. Let JS setupHarness set executable/env
allowJsIsolationOverride = false               # optional; default false. Let JS start() lower/change `isolate` (it is a floor)
allowedPermissionModes = ["plan"]              # optional; absent = only the harness's attended modes (claude: default, acceptEdits, manual, plan; codex: read-only, workspace-write, restricted; grok: default, acceptEdits, plan); bypassPermissions, dontAsk, auto, danger-full-access and unknown modes need listing here

[[agent.harnesses]]                            # optional, repeatable; harnesses JS may start
name = "claude"                                # required; agent-manager harness — id (`claude-code`, `claude-code-acp`, `codex`, `codex-acp`, `copilot`, `grok`, `opencode`) or alias (`claude`, `codex`, ...)
executable = "/usr/local/bin/claude"           # optional; override the binary path
env = { ANTHROPIC_MODEL = "..." }              # optional; env merged over the inherited environment
nativeConfig = true                           # optional; run against the real config home (~/.claude, ~/.codex). Explicit value always wins. Unset = true only for claude/codex (any alias) and only when the run is not isolated; isolated runs and other harnesses get a persistent per-session config dir (`dataPath/agent/sessions/<id>/config`)

[agent.security]                               # optional; app-ly built-in tools for hosted harnesses (next to shell.tools). Same keys as [mcp.security] but deny-most: absent table / unset key = off. Config only; page JS cannot change it
allowElementInteraction = false               # optional; default false. Page + window tools (eval_window, query_elements, click_element, fill_element, get_window_body, navigate, open_window, list_windows, close_window, toggle_devtools w/ showDevMenu). FULL APP PRIVILEGE (eval runs with window.shell, shell.agent.* included), even for an isol8-isolated run. No token needed (in-process); agent-* windows never targetable; GUI only
allowedCommands = []                           # optional; default none. Names from [[allowedCommands]]
allowFetch = false                             # optional; default false
fetchAllowPrivate = false                      # optional; default false
allowClipboard = false                         # optional; default false
allowDatabase = false                          # optional; default false (unlike [mcp.security])
# ignored in [agent.security]: requireAuth (in-process), allowAppTools (JS tools always served), restrictFileAccess (always true). Always on: file tools confined to dataPath, window size/position/screens, log, show_notification, get_settings/get_config

[mcp]                                          # optional; absent = external-agent endpoint off
enabled = true                                 # optional; a present [mcp] table means on unless this is false
host = "127.0.0.1"                             # optional; default "127.0.0.1". A non-loopback host requires `token` (the server refuses to start without one; the GUI keeps running)
port = 3000                                    # optional; default 3000
token = "s3cret"                               # optional; when set, /mcp and /info requests must carry `Authorization: Bearer <token>` (scheme case-insensitive). APP_LY_MCP_TOKEN > config, --mcp-token > both; /health stays open (status only)

[mcp.security]                                 # optional
allowedCommands = ["git"]                      # optional; commands external agents may run — names from `[[allowedCommands]]`. Absent or empty = none
restrictFileAccess = true                      # optional; default true
allowElementInteraction = false               # optional; default false. Needs a token (server refuses to start without one). Page tools (eval_window, query_elements, click_element, fill_element, get_window_body, navigate); GUI only. Equals full app privilege (eval runs with window.shell) on `main` and app-opened windows; agent chat windows (`agent-*`) are never targetable. Also gates `open_window`, `list_windows`, `close_window`, and `toggle_devtools` (which also needs `showDevMenu`)
allowAppTools = false                          # optional; default false. Serve `shell.tools` (and JS resources) to external agents
allowFetch = false                             # optional; default false. Serve `http_fetch`; http(s) only, 10s connect / 60s total, 10 MB body cap
fetchAllowPrivate = false                      # optional; default false. Let `http_fetch` reach loopback/private/link-local addresses (checked on the URL, every redirect, and DNS answers)
allowClipboard = false                         # optional; default false. Serve `read_clipboard` / `write_clipboard`
allowDatabase = true                           # optional; default true. Serve `db_query` / `db_execute` / `db_close` (confined to dataPath)
requireAuth = true                             # optional; default false. A configured `token` already enforces auth; requireAuth without a token denies every request (fail-closed)
```

Security defaults (full list: [`_docs/js-api.md`](_docs/js-api.md#security-defaults-and-breaking-changes); audit and open items: [`_docs/wip/security-audit.md`](_docs/wip/security-audit.md)): `window.shell` and settings exist only on the shell origin; `shell://` pages carry a CSP header and never serve dot-files, `app.toml` or the loaded config; `openFile` only opens an allowlist of inert extensions; WebDriver and `/mcp` run Origin/Host/Content-Type checks and refuse a non-loopback bind without a token; page JS cannot set harness `executable`/`env`, lower `isolate`, or choose unattended permission modes unless `[agent]` opts in; agent sessions are controlled only by their starting window and the built-in chat windows (custom `openWindow({ url })` windows reach only their own); `evalWindow`/`getWindowBody`/`closeWindow` refuse `agent-*` ids; `db_*` names refuse reserved and dot-names and symlinks leaving `dataPath`; the popup prompt is one at a time app-wide (an unanswered Windows/Linux prompt counts as refused after 120 s and needs `unsafe-eval` in the app CSP); WebDriver and `httpStart` use a custom HTTP/1.1 layer (one request per connection, `Connection: close`, 16 KiB headers/431, 8 MiB bodies/413, no chunked uploads/411, 30 s deadline/408, 32 WebDriver / 64 HTTP connections then 503), and WebDriver hides `agent-*` windows unless a token is set; harnesses run in `dataPath/agent/work/<harness-id>` (isolated runs in a per-session `dataPath/agent/work-isolated/<harness-id>/<session-id>`); `setConfigOption` sets only model/thinking/mode options and `answerPermission` only an option the pending request offered, both under the same permission-mode allowlist as `start`; hosted harnesses get app-ly built-ins only as `[agent.security]` allows (deny-most: file tools in `dataPath`, window geometry, `log`/`notify`/settings by default; page/window tools, commands, fetch, clipboard, db are opt-in, and `allowElementInteraction` equals full app privilege even for an isolated run, served over the still-unauthenticated in-process MCP server, audit H5); stored sessions (`dataPath/agent/sessions`, a reserved name) follow the same window ownership, and `resume` re-checks `[agent]` policy, never continues an isolated session unconfined, and scrubs links from the sandbox-writable config dir first.

`--webdriver`, `--webdriver-port`, `--webdriver-host`, `--webdriver-token`, and `--no-webdriver` CLI flags override the `[webdriver]` table.

`POST /mcp` refuses browser-borne requests before auth: an `Origin` header that is not a loopback `http(s)` origin gets `403`; while bound to loopback, a `Host` header that does not name a loopback host gets `403` (DNS rebinding); a body without `Content-Type: application/json` gets `415`. MCP clients (claude, opencode, codex) pass all three. On loopback these checks stop web pages from reaching the endpoint; a token still guards it against other local processes. SQLite connections refuse `ATTACH` of a file (only the literal `""` and `:memory:` pass; bound or computed filenames are refused) and `VACUUM INTO`, so `db_*` cannot leave `dataPath`. `GET /info` gets the same `Origin`/`Host` checks. A tool whose `[mcp.security]` gate is off is left out of `tools/list` and a call answers an in-band error. `list_commands`, `get_config` and `app://commands`/`app://config` show only the commands external agents may run (`[mcp.security] allowedCommands` ∩ `[[allowedCommands]]`), never `env`. The `app-ly agent` CLI gateway uses a deny-most default (no commands, page/window, fetch, clipboard or app tools) that `[mcp.security]` can only narrow further.

Omitting both `args` and `extraArgs` leaves arguments unrestricted for that program. Commands never run through a shell, and `program`/`cwd`/`env` can only come from config, never from JS.

Config discovery at startup (first found wins):

1. `--config <path>` CLI flag
2. Release: the bundled `$RESOURCE/app.toml` when one exists. An `app.toml` in the folder containing the `.app` / executable (the "sibling" config) replaces it only if the bundled file sets `allowSiblingConfig = true`; with no bundled file the sibling is used. Debug: the sibling, then `./app.toml` in the working directory, then the project-root `app.toml`

A release build never reads `./app.toml` from the working directory. A bare dev executable (`target/debug/app-ly`) is not a deployment, so no sibling is looked up for it. A sibling `app.toml` is trusted like code (`allowedCommands`, `[mcp]`, `[agent]`, `[webdriver]`); an ignored sibling is reported on stderr. **Breaking:** a bundled config now wins over a sibling unless it opts in.

Path resolution — all relative to the directory containing the loaded `app.toml`:

- `icon` — icon file
- `contents` — UI directory, or an HTML entry file (if a file, its parent is the UI root; default entry is `index.html`)
- `dataPath` — writable data directory, independent of `contents` (dev and release)

Files:

- Dev config: [`app.toml`](app.toml)
- Bundled config: [`bundle/app.toml`](bundle/app.toml)
- Example contents: [`example/contents/index.html`](example/contents/index.html)

## Rust modules

| File | Responsibility |
|------|----------------|
| [`src-tauri/src/config.rs`](src-tauri/src/config.rs) | Load and parse `app.toml` |
| [`src-tauri/src/paths.rs`](src-tauri/src/paths.rs) | Resolve icon, contents, data paths |
| [`src-tauri/src/commands.rs`](src-tauri/src/commands.rs) | Invoke handlers for JS API (files, fetch, windows, screens) |
| [`src-tauri/src/db.rs`](src-tauri/src/db.rs) | SQLite query, execute, and close handlers; connection cache with idle timeout |
| [`src-tauri/src/auth.rs`](src-tauri/src/auth.rs) | Shared-listener authViaBrowser with concurrent flow dispatch |
| [`src-tauri/src/keyring.rs`](src-tauri/src/keyring.rs) | OS keychain secret set/get/delete |
| [`src-tauri/src/server.rs`](src-tauri/src/server.rs) | Embedded HTTP server and WebSocket server |
| [`src-tauri/src/webdriver.rs`](src-tauri/src/webdriver.rs) | In-process W3C WebDriver subset (HTTP endpoint, session/element model, JS harness bridge) |
| [`src-tauri/src/process.rs`](src-tauri/src/process.rs) | Allowlisted subprocess execution (`shell_run`, `shell_spawn`, stdin, exit/kill, runtime timeout, allowlist introspection) |
| [`src-tauri/src/transfer.rs`](src-tauri/src/transfer.rs) | Native file drop (`shell://file-drop`) and pasteboard read/write (`shell_read_clipboard`, `shell_write_clipboard`); file bodies without paths |
| [`src-tauri/src/ai.rs`](src-tauri/src/ai.rs) | On-device AI (`shell.ai`): commands, tool bridge, JSON Schema translation, backend selection; backends in [`src-tauri/src/ai/`](src-tauri/src/ai/) (`backend_apple.rs` for macOS + the `ai-apple` feature, `backend_stub.rs` everywhere else) |
| [`src-tauri/src/agent/`](src-tauri/src/agent/) | Agent integration: Pattern 1 hosts real harnesses (Claude Code, Codex, ...) via the **agent-manager** crate (`session.rs`, `tools.rs` — JS tools served to the harness over in-process MCP, `hosted_tools.rs` — composes them with the `[agent.security]`-gated built-ins of `mcp_service.rs`, `history.rs` — stored sessions, transcripts, resume data and attachments under `dataPath/agent/sessions`, `agent_window.rs` — windows including the embedded chat UI in [`src-tauri/ui/agent-chat.html`](src-tauri/ui/agent-chat.html) + [`src-tauri/ui/agent-chat/`](src-tauri/ui/agent-chat/), served under `shell://localhost/__app-ly__/`); Pattern 2 exposes app-ly to external agents over MCP Streamable HTTP (`mcp_server.rs`, `mcp_service.rs`; page tools and `shell.tools` behind `[mcp.security]` gates) and the `app-ly agent` CLI gateway; `security.rs` validates Pattern 2 calls |
| [`src-tauri/src/menu.rs`](src-tauri/src/menu.rs) | Native app menu (View: Reload, Allow Popups, Agent Chat, Open DevTools; Window: New Window…, open-window list) |
| [`src-tauri/src/cli.rs`](src-tauri/src/cli.rs) | Headless CLI (`app-ly ai`, `db`, `file`, `fetch`, `run`, `info`, `agent`) and the headless MCP endpoint (`--mcp-server <port>`, `--mcp-token`) — no window. Headless ignores `[mcp]` `host`/`port`/`enabled` (always 127.0.0.1 on the CLI port); it reads `token` and `[mcp.security]` |
| [`src-tauri/src/lib.rs`](src-tauri/src/lib.rs) | App setup, `shell://` protocol, window creation, init script, state managers |

See [`_docs/project-structure.md`](_docs/project-structure.md) for the full repo layout,
[`_docs/ai.md`](_docs/ai.md) for the on-device AI reference (platform requirements, reason codes,
supported JSON Schema subset, tool bridge), [`_docs/webdriver.md`](_docs/webdriver.md) for the
WebDriver reference, and [`_docs/agents.md`](_docs/agents.md) for the agent integration internals
(Pattern 1/2 architecture, security model, harness status, open items).

## JS API

Injected as `window.shell` before page scripts run. Keyboard shortcuts are injected from [`src-tauri/scripts/shell-shortcuts.js`](src-tauri/scripts/shell-shortcuts.js). Full reference: [`_docs/js-api.md`](_docs/js-api.md).

- `saveFile(name, contents)`
- `readFile(name)`
- `log(message, level?)`
- `notify(title, body)`
- `fetch(url, opts?)`, `get(url, headers?)`, `post(url, body, headers?)`
- `getWindowPosition()`, `setWindowPosition(x, y)`, `getWindowSize()`, `setWindowSize(w, h)`, `minimize()`
- `getScreens()`, `getScreenAt(x, y)` — display sizes and multi-monitor info
- `openWindow(url, { title?, width?, height?, target?, popups? })` — http(s) child window (`target: "window"`, default) or system browser (`"browser"`); returns `{ id, target }` (`id` is `null` for the browser); `popups` (`"window"` default | `"browser"` | `"deny"`) is the child's own popup policy
- `getPopupsAllowed()`, `setPopupsAllowed(bool)` — the View → Allow Popups switch (menu checkbox follows; not persisted). Unticked, every popup request asks the user first; popups are always capped (10 per opener, `maxWindows` windows, depth 4, one browser open per second per window)
- `listWindows()` — `[{ id, url, title, openerId, popup }]`, main first, agent windows excluded; `onWindowOpened(cb)` — `{ id, url, openerId, popup }` for every child window and popup (`onWindowNavigated`/`onWindowLoaded`/`onWindowClosed` cover popups too)
- `dbQuery(dbName, query, params?)` — tabular SELECT results
- `dbExecute(dbName, query, params?)` — DML / scalar writes, returns changes + row id
- `dbClose(dbName?)` — close a cached SQLite connection and release the file (all open dbs if omitted); idle connections also close after 30s
- `secretSet(service, account, password)` — OS keychain store
- `secretGet(service, account)` — OS keychain retrieve
- `secretDelete(service, account)` — OS keychain delete
- `httpStart(options?)`, `httpRespond(id, status 100-999, headers?, body?)`, `httpStop()` — local HTTP server
- `onFileDrop(callback)` — native file drop (`enter`/`over`/`drop`/`leave`); files as `{ name, mime, size, body, encoding }`, no paths
- `readClipboard()` — native pasteboard `{ text, html, files }`; empty clipboard resolves empty, does not reject
- `writeClipboard({ text?, html?, files? })` — replace the pasteboard; empty input clears; file bodies staged without paths
- `onHttpRequest(callback)` — incoming HTTP request events
- `wsStart({ port?, allowedOrigins? })` (loopback, no-`Origin` and the app's own shell origins are allowed by default), `wsSend(id, data)`, `wsClose(id)`, `wsStop()` — local WebSocket server
- `onWsConnection(callback)` (`{ id, origin, path }`), `onWsMessage(callback)`, `onWsClose(callback)` — WebSocket events
- `run(name, args?, options?)` — run an allowlisted program to completion, returns stdout/stderr/exit
- `spawn(name, args?, options?)` — streaming child process (`onStdout`/`onStderr`/`onExit`, `write`, `exit`/`kill`, `setTimeout`, `exited`, async iteration)
- `listCommands()` — the `[[allowedCommands]]` entries this app was configured with
- `ai.info()`, `ai.available()`, `ai.models()` — on-device model availability (never reject)
- `ai.generate(prompt, options?)` — one-shot text, returns `{ text, model, toolCalls }`
- `ai.generateObject(prompt, schema, options?)` — schema-constrained structured output
- `ai.stream(prompt, options?)` — streaming handle (`onText`, `completed`, `cancel`, async iteration)
- `tools.register({ name, description?, inputSchema?, handler })`, `tools.unregister(name)`, `tools.list()` — one JS tool registry for both agent patterns (requires `[agent]` or `[mcp]`); names 1–64 chars `[A-Za-z0-9_.-]`, built-in names rejected. Hosted harnesses always see them; external MCP clients only with `[mcp.security] allowAppTools`. A name belongs to the registering window (another window's register is an error, its unregister a no-op); calls go to that window only, bounded by `toolTimeoutMs`, and fail immediately once it closes or navigates (its entries are dropped); absent headless
- `agent.*` — hosted agent harnesses (Pattern 1, requires an `[agent]` table in `app.toml`): `initialize()`, `setupHarness({ name, executable?, env?, nativeConfig? })` / `removeHarness(name)` / `listHarnesses()` (entries carry `permissionModes`, `supportsIsolation`, `steer`, `multiTurn`, `supportsAttachments`, `inlineAttachments`, `supportsResume`, `liveConfig` = `setConfigOption` works on the running process), `listModels(name)` / `listThinking(name)` (harness discovery from `PATH`, cached per process), `registerTool` / `unregisterTool` / `listTools` (aliases of `shell.tools.*`), `registerResource({ uri, ..., handler })` / `unregisterResource(uri)` / `listResources()`, `start({ harness, model?, instructions?, isolate?, permissionMode?, thinking? })` / `stop(sessionId)` / `listSessions()`, `send(sessionId, text | { text, files })` (≤ 10 files / 10 MB, saved under the work dir) / `setConfigOption(sessionId, configId, value)` / `cancel(sessionId)`, stored sessions in `dataPath/agent/sessions/<id>` via `history()` / `transcript(id)` / `resume(id, { model?, thinking?, permissionMode? }?)` (same id; overrides checked like `start` and stored, isolation not overridable; re-checks `[agent]` policy, never un-isolates) / `deleteSession(id)`, `answerPermission(sessionId, requestId, optionId?)`, `onUpdate(cb)` for the ACP-shaped event stream (plus `usage`, `rate_limit`, `compacted`), `openChat()` for the built-in agent chat window (embedded UI: sessions rail with history/resume/delete, new-session dialog, queue, attachments, session settings popover on the header meta line; see [`_docs/agent-chat-ui.md`](_docs/agent-chat-ui.md)), `openWindow(config?)` / `closeWindow(id)` / `listWindows()` for custom chat windows (`url` must be a `shell://localhost` app page, never `__app-ly__/`; a custom window controls and hears only its own sessions, the built-in chat windows see every session). Permission modes: only each harness's attended modes unless `[agent] allowedPermissionModes` lists others. An explicit `nativeConfig` always wins; unset, it is on only for claude/codex and only for non-isolated runs (native runs read and write the real `~/.claude` / `~/.codex`, so their own MCP servers and AGENTS.md also load; isolated runs and other harnesses get a persistent per-session config dir, since native config would give the sandbox write access to the real config homes). `listHarnesses()` reports the unisolated value. `onUpdate` also delivers `{ type: "log", level: "warn"|"error", message }` harness diagnostics, message capped at 2 KB (shown as muted rows in the built-in chat)

Dev shortcuts (when `showDevMenu` is enabled):

- `Cmd/Ctrl + Shift + M` or `Cmd/Ctrl + Shift + I` — toggle the native Web Inspector ([Tauri debug docs](https://v2.tauri.app/develop/debug/))
- `Cmd/Ctrl + Shift + R` — reload contents page
- `Cmd/Ctrl + Shift + A` — open the built-in agent chat window (when an `[agent]` table is enabled)
- Right-click → **Inspect Element** — open the Web Inspector (platform shortcut: `Cmd + Option + I` on macOS, `Ctrl + Shift + I` elsewhere)

App menu **View**:

- **Reload** — reload contents (`Cmd/Ctrl + Shift + R`)
- **Allow Popups** — checkbox, always present; initial state from `allowPopups` (default on). Unticked, `target="_blank"` / `window.open` from any window is blocked and the user is asked in the source window whether to open it
- **Agent Chat** — open the built-in agent chat window, when agent hosting is enabled (`Cmd/Ctrl + Shift + A`); the embedded chat UI ships in the executable under the reserved `shell://localhost/__app-ly__/` prefix
- **Open DevTools** — when `showDevMenu` is enabled (`Cmd/Ctrl + Shift + M`)

App menu **Window** (always present):

- **New Window…** — asks for a URL (native dialog on macOS, `prompt()` in the main window elsewhere) and opens it as a managed child window, like `shell.openWindow(url)`; http(s) only, anything else is ignored and logged. Disabled at the `maxWindows` limit
- one entry per open window — **Main**, each child window (page title, else URL host; popups prefixed `↳ `; labels cut at 40 characters), and agent chat windows. The focused one is checked; choosing one brings it to the front (unminimize, show, focus). The list follows window opens, closes, focus, loads and title changes

The shell uses Tauri’s built-in Web Inspector (`WebviewWindow::open_devtools`). Release builds enable it via the `devtools` Cargo feature on `tauri`; set `showDevMenu = true` in `app.toml` to expose the menu item and keyboard shortcuts. On macOS this uses a private API (not App Store–compatible).

## Commands

```bash
npm install
npm run tauri dev
npm run tauri build
npm run tauri dev -- --config ./path/to/app.toml
```

Headless CLI (same `app.toml` as the GUI: `--config`, folder containing the `.app`, then
bundled / cwd fallbacks). `[[allowedCommands]]` gates `run` and is what `ai` may call as
tools. Invoke the binary, not `open`:

```bash
app-ly.app/Contents/MacOS/app-ly --help
app-ly.app/Contents/MacOS/app-ly ai "say hi"
app-ly ai --tool git "summarise the repo"   # tools are opt-in per [[allowedCommands]] name
app-ly --config ./app.toml db query notes.db "select * from notes"
app-ly run git status
app-ly agent list-tools
app-ly agent call-tool get_settings
app-ly --mcp-server 3000 --mcp-token s3cret   # headless MCP endpoint (no window)
```

## Conventions

- Keep the shell generic; app-specific logic belongs in contents HTML
- Do not give the webview direct filesystem or network access
- File names passed to `saveFile`/`readFile` must be simple filenames (no subpaths)
- Prefer small, focused changes; avoid extra frameworks or abstractions