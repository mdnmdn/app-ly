# Project structure

This document describes the layout of the `app-ly` shell repository itself — i.e. for someone
modifying the shell binary, not for someone authoring an app on top of it (see
[`app-agent-guide.md`](app-agent-guide.md) for that).

```
app-ly/
├── app.toml                # dev config, loaded by `npm run tauri dev`
├── app.toml.example        # template for new app identities
├── bundle/
│   └── app.toml             # config baked into release builds (see tauri.conf.json resources)
├── example/
│   ├── contents/index.html  # sample HTML app demoing window.shell
│   ├── icon.png
│   └── data/                 # dataPath for the example app (created at runtime)
├── src/                      # unused Tauri template frontend — required by tauri.conf.json's
│                              # `frontendDist`, but never actually loaded (contents are served
│                              # from the `shell://` protocol instead, see lib.rs)
├── src-tauri/
│   ├── Cargo.toml / Cargo.lock
│   ├── build.rs
│   ├── tauri.conf.json       # bundle config: icons, resources, identifier
│   ├── capabilities/
│   │   ├── default.json      # permissions for the "main" and "agent-*" windows
│   │   └── child-window.json # remote child windows (shell-window-*): only shell-eval-result
│   ├── permissions/
│   │   └── shell.toml        # ACL allowlist of invokable `shell_*` commands — every new
│   │                          # command in commands.rs must be added here or the frontend
│   │                          # invoke() call is silently denied
│   ├── icons/                 # app icon set for bundling (all platforms)
│   ├── scripts/
│   │   ├── shell-api.js       # defines window.shell; injected via initialization_script
│   │   ├── shell-shortcuts.js # devtools/reload keyboard shortcuts; injected alongside it
│   │   ├── shell-agent.js     # window.shell.tools / window.shell.agent; injected alongside it
│   │   └── webdriver-harness.js # JS harness eval'd via the WebDriver command bridge
│   ├── src/
│   │   ├── main.rs            # binary entrypoint: CLI intercept then lib::run()
│   │   ├── cli.rs             # headless CLI (ai, db, file, fetch, run, info, agent, --mcp-server)
│   │   ├── lib.rs             # app setup: discovers app.toml, builds the main window,
│   │   │                        # registers the `shell://` protocol, assembles the init script,
│   │   │                        # registers the tauri invoke_handler and state managers
│   │   ├── config.rs          # app.toml + .env parsing/merging, config discovery order
│   │   ├── paths.rs           # Resolve icon, contents, data paths relative to config directory;
│   │   │                        # deploy-folder / bundled-resource locations
│   │   ├── commands.rs        # #[tauri::command] handlers backing window.shell (files,
│   │   │                        # notifications, fetch, window/screen control, child windows)
│   │   ├── db.rs              # SQLite dbQuery/dbExecute/dbClose handlers; idle-timeout cache
│   │   ├── auth.rs            # Shared-listener authViaBrowser with concurrent flow support
│   │   ├── keyring.rs         # OS keychain secure store (secretSet/Get/Delete)
│   │   ├── server.rs          # Embedded HTTP server + WebSocket server
│   │   ├── webdriver.rs       # In-process W3C WebDriver subset: HTTP endpoint, session/element
│   │   │                        # model, JS harness bridge
│   │   ├── transfer.rs        # Native file drop (shell://file-drop) and clipboard
│   │   │                        # read/write (shell.readClipboard / writeClipboard);
│   │   │                        # shared file payload, no paths
│   │   ├── process.rs         # Allowlisted subprocess execution (shell.run/spawn), argument
│   │   │                        # matching against the [[allowedCommands]] regex allowlist, and
│   │   │                        # live process control (stdin, exit/kill, re-armable timeout)
│   │   ├── ai.rs              # On-device AI (shell.ai): commands, wire types, the JS tool
│   │   │                        # bridge, the JSON Schema translator, and backend selection
│   │   ├── ai/
│   │   │   ├── backend_apple.rs  # macOS backend (FoundationModels via the foundation-models
│   │   │   │                      # crate); compiled for macOS + the `ai-apple` feature
│   │   │   └── backend_stub.rs   # fallback for every other build: reports shell.ai unavailable
│   │   ├── agent/             # agent integration: hosted harnesses (agent-manager), stored sessions, JS tool
│   │   │                        # registry, MCP endpoint for external agents — see agents.md
│   │   └── menu.rs            # Native app menu (View, Edit, Window)
│   ├── ui/                    # built-in agent chat, compiled in (embedded_asset in lib.rs) and
│   │   │                        # served under shell://localhost/__app-ly__/ — see agent-chat-ui.md
│   │   ├── agent-chat.html    # page shell, served at __app-ly__/agent-chat
│   │   └── agent-chat/
│   │       ├── style.css      # styles, themes, accents
│   │       ├── lib.js         # components + AC.mountChat controller (no backend code)
│   │       └── bridge.js      # wires AC.mountChat to window.shell.agent
│   └── gen/schemas/               # Tauri-generated ACL schemas, not hand-edited
├── _design/                  # agent chat design reference (storyboard.html, prototype); not shipped
├── _docs/                    # this documentation set
├── justfile                  # dev/build/check/fmt/clean task shortcuts
└── package.json               # npm scripts wrapping `tauri dev`/`tauri build`
```

`app1/` at the repo root is a working app folder built on top of this shell (its own `app.toml`,
copied `app-ly.app` binary, and design assets) — it is not part of the shell itself and is
untracked.

## How a request flows through the shell

1. `main.rs` → if argv is a recognised CLI command, `cli.rs` runs it headless and exits.
   Otherwise `lib.rs::run()` builds the Tauri app, registers the `shell://` protocol handler,
   and runs `setup()`.
2. `setup()` calls `plan_startup()`, which uses `config.rs`/`paths.rs` to discover and resolve
   `app.toml`, then builds the main window pointed at `shell://localhost/<entry_filename>` with
   `shell_init_script()` (from `lib.rs`, concatenating `shell-api.js`, `shell-agent.js` and
   `shell-shortcuts.js`) as its `initialization_script`. The whole script is wrapped in an origin
   guard: it runs only when `location.protocol + "//" + location.host` is one of
   `commands::SHELL_ORIGINS` (`shell://localhost`, or `http(s)://shell.localhost` on Windows, no
   port). A window that navigates to a remote page, or a remote iframe on Windows, therefore gets no
   `window.shell`, no `shell.settings` (which merge `.env`) and no dev/agent flags. Any new
   injected script or flag must go inside that guard. On Windows `main` also has a top-level
   navigation guard (`main_navigation_handler`).
3. The `shell://` protocol handler (`serve_shell_request` in `lib.rs`) serves files out of the
   resolved `contents_dir`, path-traversal-checked against that root. It never serves a dot-file or
   dot-directory, `app.toml`, or the loaded config file (also when `contents` is an HTML file and
   the web root is the folder holding them), and it answers every file with
   `X-Content-Type-Options: nosniff` and a `Content-Security-Policy` (`app.toml`
   `contentSecurityPolicy`, else `DEFAULT_CONTENT_SECURITY_POLICY`; pages embedded under
   `__app-ly__/` use `EMBEDDED_CONTENT_SECURITY_POLICY`).
4. Contents HTML calls `window.shell.*`, which is `window.__TAURI__.core.invoke("shell_*", ...)`
   under the hood (`shell-api.js`) — routed by the ACL in `permissions/shell.toml` and
   `capabilities/default.json` to the matching handler in `commands.rs` (or `db.rs`, `process.rs`, …).

## Adding a new `window.shell` method

Touch all four of these, in order, or the method will compile but silently fail (or not appear)
at runtime:

1. `src-tauri/src/commands.rs` (or `db.rs`, `auth.rs`, `keyring.rs`, `server.rs`, `process.rs`, `ai.rs`) — add the `#[tauri::command]` handler.
2. `src-tauri/src/lib.rs` — import it and add it to the `tauri::generate_handler![...]` list.
3. `src-tauri/permissions/shell.toml` — add the command name to `commands.allow`.
4. `src-tauri/scripts/shell-api.js` — expose it on `window.shell`.

Anything the method hands to a remote or untrusted page must stay behind the shell-origin guard
(`SHELL_ORIGINS`) and, if it takes a file name, URL or path, validate it in Rust: see the
"Security defaults" tables in [`js-api.md`](js-api.md#security-defaults-and-breaking-changes) and
the [audit](wip/security-audit.md).

Then document it in [`js-api.md`](js-api.md) (full reference) and
[`app-agent-guide.md`](app-agent-guide.md) (short example next to each API) for anyone
building an app against the shell. The on-device AI surface has its own deep reference in
[`ai.md`](ai.md), and the WebDriver endpoint (which adds no `window.shell` method — it drives the
page from outside via `webdriver.rs`) has its own in [`webdriver.md`](webdriver.md). Agent
integration internals (both patterns, security model, open items) are in [`agents.md`](agents.md),
and the built-in chat UI's design and integration contract in [`agent-chat-ui.md`](agent-chat-ui.md).
