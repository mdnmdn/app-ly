# app-ly

A generic Tauri desktop shell that loads an app's identity and UI from `app.toml` and a
`contents/` folder — so a real desktop app can be built with plain HTML/JS/CSS, no Rust,
build step, or native toolchain required.

## What it does

One prebuilt shell binary + your `contents/` HTML *is* your app. The shell exposes
`window.shell` to that HTML for the things plain web pages can't do: persistent files,
SQLite databases, CORS-free HTTP, desktop notifications, window/screen control, child
windows for flows like OAuth, OS keychain secrets, local HTTP/WebSocket servers, file drop and
native clipboard, running local programs from an `app.toml` allowlist, and an
on-device LLM (text, structured output, tool calling, streaming — no API key, no network), and
agents: hosted coding agents (Claude Code, Codex, opencode) plus an MCP endpoint external agents
can drive.
Instead of hard-coding a UI into the Rust/Tauri project, each deployment just supplies its
own `app.toml` + `contents/` + icon.

## Quick start (authoring an app)

```
myapp/
├── app-ly.app        # (or platform executable) — the pre-built shell binary
├── app.toml
├── icon.png
└── contents/
    └── index.html
```

```toml
# myapp/app.toml
icon = "icon.png"
name = "My App"
contents = "contents"
dataPath = "data"
```

Launch `app-ly.app` (or the executable) sitting next to `app.toml` — it's auto-discovered,
no flags needed. The same binary also has a headless CLI (`ai`, `db`, `file`, `fetch`, `run`,
`info`, `agent`, plus `--mcp-server`) that does not open a window:

```bash
app-ly.app/Contents/MacOS/app-ly ai "say hi"
```

**Start here:** [`_docs/app-agent-guide.md`](_docs/app-agent-guide.md), the app developer guide
(config, every `window.shell` area, agents, windows, CLI). The exhaustive reference is
[`_docs/js-api.md`](_docs/js-api.md).

The shell can also expose a W3C WebDriver endpoint for controlling and debugging a running app
(Selenium, WebdriverIO, or plain `curl`) — off by default, turned on with `--webdriver` or a
`[webdriver]` table in `app.toml`. See [`_docs/webdriver.md`](_docs/webdriver.md).

## Working on the shell itself

```bash
npm install
npm run tauri dev                              # run with ./app.toml
npm run tauri dev -- --config ./path/app.toml   # run with a different app config
npm run tauri build                             # release bundle
```

Or via the [`justfile`](justfile): `just dev`, `just build`, `just check`, `just fmt`,
`just clean`.

## Documentation

- [`_docs/app-agent-guide.md`](_docs/app-agent-guide.md) — **app developer guide, the starting
  point for building an app**: `app.toml`, every `window.shell` area, agents and tools, external
  agents over MCP, controlling windows, CLI
- [`_docs/js-api.md`](_docs/js-api.md) — complete `window.shell` API and `app.toml` reference
- [`AGENTS.md`](AGENTS.md) — architecture overview and JS API summary, for working on the shell
- [`_docs/README.md`](_docs/README.md) — config overview, dev vs. release behavior
- [`_docs/ai.md`](_docs/ai.md) — on-device AI (`shell.ai`): platform requirements, availability,
  structured output, tool calling, streaming
- [`_docs/webdriver.md`](_docs/webdriver.md) — W3C WebDriver endpoint: enabling, auth, sessions,
  implemented commands
- [`_docs/agents.md`](_docs/agents.md) — agent integration internals (hosted harnesses via
  agent-manager, MCP endpoint, security model, harness status, open items), for maintainers
- [`_docs/project-structure.md`](_docs/project-structure.md) — repo layout and module
  responsibilities, for anyone modifying the shell itself

## Recommended IDE Setup

- [VS Code](https://code.visualstudio.com/) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)
