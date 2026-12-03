# app-ly documentation

Building an app? Start with the [app developer guide](app-agent-guide.md) and the
[`window.shell` / `app.toml` reference](js-api.md). This page is a short overview.

## Overview

`app-ly` is a generic Tauri shell. One binary loads different apps by configuration instead of hard-coding UI in the Rust project.

```mermaid
flowchart LR
  toml[app.toml] --> rust[Shell startup]
  rust --> window[Window title + icon]
  rust --> html[Load contents HTML]
  html --> api[window.shell API]
  api --> data[dataPath files/logs/sqlite]
  api --> http[HTTP via Rust proxy]
  api --> notify[Desktop notifications]
```

## Configuration

Create an `app.toml`:

```toml
icon = "icon.png"
name = "My App"
contents = "contents"
dataPath = "data"
```

All paths are relative to the directory containing `app.toml`. `contents` (UI) and `dataPath` (writable data) are independent of each other.

Optional `[[allowedCommands]]` entries declare which local programs the contents HTML may start
via `shell.run` / `shell.spawn` — nothing runs unless it is listed there, and `program`, `cwd`,
and `env` come from this file only. See [`js-api.md`](js-api.md) for the full schema and
argument-matching rules. `timeoutMs` here is a default — a spawned process's deadline can be changed at runtime with `proc.setTimeout(ms)`. Keep `extraArgs` patterns from starting with `-` (use `^[\w.][\w./-]*$`).

```toml
[[allowedCommands]]
name = "git"
program = "git"
args = ["^(status|log|diff)$"]
timeoutMs = 30000
```

An optional `[ai]` table configures the on-device AI available to contents HTML as `shell.ai`.
The whole table is optional — absent means "all defaults, feature on" — and unknown keys are
ignored. Per-request options passed to `shell.ai.*` override every one of these. See
[`ai.md`](ai.md) for the full reference, including platform requirements and the availability
reason codes.

```toml
[ai]
enabled = true                                      # optional, default true. false => reason "disabled-by-config"
instructions = "Answer briefly and in plain text."  # optional. Default system prompt for every request
temperature = 0.7                                   # optional. Default sampling temperature
maxTokens = 512                                     # optional. Default cap on response length
toolTimeoutMs = 30000                               # optional, default 30000. How long the shell waits for a
                                                    # JS tool handler before answering the model with an error
```

An optional `[webdriver]` table turns on an in-process W3C WebDriver endpoint for controlling and
debugging a running app (Selenium, WebdriverIO, plain `curl`). It's off by default, and loopback-only
by default when on; `--webdriver`, `--webdriver-port`, `--webdriver-host`, `--webdriver-token`, and
`--no-webdriver` CLI flags override this table. See [`webdriver.md`](webdriver.md) for the full
reference, including auth, sessions, and the implemented command set.

```toml
[webdriver]
enabled = true        # optional; a present [webdriver] table means on unless this is false
host = "127.0.0.1"    # optional; default "127.0.0.1"
port = 4444           # optional; default 4444
token = "s3cret"      # optional; when set, requests must carry it (or set APP_LY_WEBDRIVER_TOKEN)
```

A non-loopback `host` without a token refuses to start.

Optional `[agent]` / `[agent.security]` (hosted coding agents, `shell.agent`, and the app-ly
built-in tools they get) and `[mcp]` / `[mcp.security]` (an MCP endpoint external agents can
connect to) tables are covered in the developer guide's
[Agents and tools](app-agent-guide.md#agents-and-tools) and
[Letting external agents control your app](app-agent-guide.md#letting-external-agents-control-your-app).
Every key is listed in the [`app.toml` reference](js-api.md#apptoml-reference).

### Config discovery

The first `app.toml` found wins, in this order:

1. `--config <path>`
2. **Release:** the bundled `$RESOURCE/app.toml`, if there is one. An `app.toml` in the folder containing the `.app` (macOS) or the executable (Windows/Linux), the "sibling" config, replaces it only when the bundled file sets `allowSiblingConfig = true`. With no bundled file, the sibling is used.
3. **Debug:** the sibling, then `./app.toml` in the working directory, then the project-root `app.toml` (the bundled file is skipped).

A release build does not read `./app.toml` from the working directory. A bare dev executable such as `target/debug/app-ly` is not a deployment, so a stray file beside it is ignored. A sibling that loses to the bundled config is ignored with a message on stderr. Because a config file is trusted like code (it sets `allowedCommands`, `[mcp]`, `[agent]`, `[webdriver]`), do not install an app in a folder other users or downloads can write to. The chosen path is shown in `app-ly info`.

**Breaking change.** Earlier builds let a sibling `app.toml` override the bundled one, and the docs claimed the opposite. If you ship a bundled config *and* configure the app with a file next to the `.app`, add `allowSiblingConfig = true` to the bundled file, or drop the bundled one.

macOS App Translocation protects quarantined bundles from a planted sibling file, but not locally built ones or portable Windows/Linux executables.

### Security defaults

Shipped defaults worth knowing before you deploy (details in [`js-api.md`](js-api.md#security-defaults-and-breaking-changes)):

- `shell://` pages get a Content-Security-Policy header (`contentSecurityPolicy` overrides it) and never serve dot-files, `app.toml` or the loaded config.
- `window.shell` and `shell.settings` exist only on the shell origin.
- WebDriver and MCP refuse to start on a non-loopback host without a token; both accept the token from `APP_LY_WEBDRIVER_TOKEN` / `APP_LY_MCP_TOKEN` so it stays out of `ps`.
- `[agent]`: JS cannot set the harness binary or env, lower `isolate`, or pick any permission mode but the harness's attended ones (`default`/`acceptEdits`/`plan`-style) unless config opts in; sessions are controlled only by their window and the built-in chat windows.
- `[agent.security]`: hosted agents get only file, window-geometry, log, notification and settings tools by default; everything else (page tools, commands, fetch, clipboard, databases) is opt-in. `allowElementInteraction` there is full app privilege, even for isolated runs, and the in-process tool server hosted agents use has no authentication yet, so any local process that finds its port during a session can call those tools.
- The audit and what is still open: [`wip/security-audit.md`](wip/security-audit.md).

### Dev vs release

| Setting | Dev (`tauri dev`) | Release (`tauri build`) |
|---------|-------------------|-------------------------|
| Config source | `--config`, sibling `app.toml`, then `./app.toml` / project root | `--config`, then bundled `$RESOURCE/app.toml` (a sibling only if it opts in via `allowSiblingConfig`, or nothing is bundled) |
| Contents/icon | Resolved from config dir | Resolved from the loaded config's directory |
| Data writes | `<config-dir>/<dataPath>` | `<config-dir>/<dataPath>` |

## Creating a new app identity

1. Add your HTML app under a folder, e.g. `myapp/contents/`
2. Add an icon, e.g. `myapp/icon.png`
3. Create `myapp/app.toml` or edit root `app.toml` for dev
4. For release, update [`bundle/app.toml`](../bundle/app.toml) and [`src-tauri/tauri.conf.json`](../src-tauri/tauri.conf.json) resources
5. Use `window.shell` in your HTML — see [`js-api.md`](js-api.md)

## Example

The included example is configured in [`app.toml`](../app.toml):

- Contents: [`example/contents/index.html`](../example/contents/index.html)
- Data: `example/data/` (created at runtime)
- Demo actions: files, drop & clipboard, network, keychain, HTTP and WebSocket servers, running a command, on-device AI, child windows, and agent tools (a traffic light the agent drives through `shell.tools`)
- Agent examples: [`agent-index.html`](../example/contents/agent-index.html) (custom chat) and [`agent-test.html`](../example/contents/agent-test.html) (API exercise)

Run:

```bash
npm run tauri dev
```

The built binary also accepts headless commands (`ai`, `db`, `file`, `fetch`, `run`, `info`, `agent`)
so you can exercise those APIs without opening a window. See
[`app-agent-guide.md`](app-agent-guide.md#cli).

## Project layout

```
app-ly/
├── app.toml              # dev config
├── bundle/app.toml       # bundled release config
├── example/contents/     # sample HTML app
├── src-tauri/            # Rust shell
└── _docs/                # documentation
```

For the full repo layout, per-file module responsibilities, and the checklist for adding a new
`window.shell` method, see [`project-structure.md`](project-structure.md). For on-device AI
(`shell.ai`), see [`ai.md`](ai.md). For the WebDriver endpoint, see [`webdriver.md`](webdriver.md).
For the agent integration internals, see [`agents.md`](agents.md); for the built-in Agent Chat
UI (design, data model, integration contract), see [`agent-chat-ui.md`](agent-chat-ui.md).