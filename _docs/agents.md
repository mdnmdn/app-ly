# Agent integration — internals

Maintainer reference for `src-tauri/src/agent/`. It covers how the two agent patterns are built, the
security model, and what is still open. To *use* agents from an app, read
[`app-agent-guide.md`](app-agent-guide.md#agents-and-tools). For exact JS signatures, see
[`js-api.md`](js-api.md#shelltools).

## Overview

| Pattern | Direction | Protocol | Code |
|---|---|---|---|
| 1. Hosted | app-ly runs an agent harness (Claude Code, Codex, opencode, ...) | agent-manager structured I/O, ACP-shaped events to JS | `session.rs`, `history.rs`, `tools.rs`, `commands.rs`, `agent_window.rs`, `scripts/shell-agent.js`, `ui/agent-chat.html` + `ui/agent-chat/` |
| 2. External | external agents connect to app-ly | MCP Streamable HTTP (JSON responses, no SSE) | `mcp_server.rs`, `mcp_service.rs`, `mcp.rs`, `security.rs`; CLI gateway in `cli.rs` |

Both patterns share one JS tool registry (`JsToolRegistry`, `tools.rs`).

## Key decisions

- **agent-manager is the Pattern 1 engine.** The [agent-manager](https://github.com/mdnmdn/ubiq)
  crate runs in lib mode (`default-features = false`, feature `inproc-mcp`; no `cli`/`tui`/`pty`).
  It provides `spec::RunSpec` (the harness-agnostic run plan), `provision::provision` (config dir
  plus launch argv/env per harness), `harness::structured_bridge` (the per-harness I/O bridge),
  `io::to_acp` (projects the neutral event model onto ACP `session/update`), and
  `mcp::McpService` with `inproc-mcp` (a loopback MCP server, in the agent-manager crate, injected into the
  harness as an ordinary remote MCP entry). app-ly has no hand-written ACP protocol and no AG-UI
  bridge. The JS events are `io::to_acp` output. The dependency is pinned by `rev` in
  `src-tauri/Cargo.toml`.
- **One tool registry for both patterns.** Definitions live in Rust and handlers stay in JS.
  Pattern 1: the registry implements `McpService`, so the harness sees ordinary MCP tools, plus
  `app_list_resources` / `app_read_resource` for the resource registry (MCP's tool vocabulary has
  no resources). Pattern 2: `AppLyMcpService::with_app_tools` lists the same tools in `tools/list`
  and the JS resources in `resources/list`, behind `[mcp.security] allowAppTools`.
- **A session is a real provisioned run**: one `RunSpec`, then provision, then optional isol8
  confinement, then a structured bridge, then an event pump thread.

## Module map (`src-tauri/src/agent/`)

| File | Responsibility |
|---|---|
| `mod.rs` | Module wiring. The `[agent]` / `[agent.security]` / `[mcp]` / `[mcp.security]` types (`AgentConfig`, `McpConfig`, `McpSecurityConfig`) live in `config.rs` |
| `session.rs` | `AgentSessionManager`: harness registry (config + JS entries), `start_session` / `resume_session` (both through `launch`), event pump, prompt / set-config-option / cancel / answer-permission / stop / delete, model and thinking discovery (`discover`, `DiscoveryCache`), event payloads (`event_payloads`), capability helpers (`permission_modes`, `accepted_permission_mode`, `isolation_supported`, `native_config_for_run`, `IoCapabilities`) |
| `history.rs` | Stored sessions under `dataPath/agent/sessions/<id>/`: id validation (canonical uuid), the `app-ly.json` sidecar (`StoredSession`, `UsageTotals`), `Recording` (agent-manager's `FsSessionRecorder` + sidecar updates), listing, transcript reading, deletion, and prompt attachments (`prompt_content`: decode, caps, sanitized names, exclusive create, symlink checks) |
| `tools.rs` | `JsToolRegistry`: tools and resources for both patterns, name validation (`validate_tool_name`), window ownership, pending-call map, `McpService` impl |
| `hosted_tools.rs` | `HostedToolService`: the per-run in-process MCP service, JS registry + the `[agent.security]`-gated `AppLyMcpService` built-ins |
| `commands.rs` | Tauri commands behind `window.shell.agent` / `shell.tools`; `AgentCommandState` |
| `agent_window.rs` | Agent windows: the built-in chat (embedded `src-tauri/ui/agent-chat.html` plus `ui/agent-chat/{style.css,lib.js,bridge.js}`, served at `shell://localhost/__app-ly__/agent-chat`) and custom `openWindow({ url })` windows. Both get the same init script as `main`. `openWindow` accepts only `shell://localhost` app URLs (`agent_window_url_allowed`; other `__app-ly__/` URLs are refused), a navigation guard keeps the window there (custom windows cannot reach `__app-ly__/`, the built-in chat cannot leave the chat page; remote iframes are blocked on macOS/Linux), and `closeWindow` only closes tracked `agent-*` windows. Built-in chat windows are tracked by label at creation |
| `security.rs` | Pattern 2 validation: command double allowlist, file containment, reserved data-root names, bearer auth, feature gates, `navigate` URL check, log-line sanitising, the deny-most CLI gateway default, the deny-most hosted-agent validator (`for_hosted_agent`) |
| `mcp.rs` | MCP JSON-RPC types, protocol version negotiation, tool results (`structuredContent`, `isError`) |
| `mcp_server.rs` | Warp server: `POST /mcp`, `GET`/`DELETE /mcp` → 405, `/health`, `/info` |
| `mcp_service.rs` | `AppLyMcpService`: app-ly features as MCP tools/resources, page tools through the WebDriver in-page harness, app tools from the shared registry |

## Pattern 1 — hosted harnesses

### Session lifecycle (`start_session`)

1. Look up the entry in the registry (config `[[agent.harnesses]]` or `setupHarness`). A built-in
   id or alias without an entry starts as an ad-hoc entry with default settings.
   `setup_harness` (JS) rejects an unknown harness, a name outside `allowedHarnesses`, any name or
   alias a config entry already uses, and `executable` / non-empty `env` unless
   `allowJsHarnessConfig`.
2. Check `[agent] allowedHarnesses`, which applies to ad-hoc entries too.
3. `agent_manager::harness::resolve(name)`. An unknown name fails with
   `unknown harness '<name>'; registered: [...], built-in: [...]`.
4. Check the permission mode (below), claim the session id in the pump registry (below), then
   build the `RunSpec`, with `cwd = run_work_dir(...)`: `dataPath/agent/work/<harness-id>` for an
   unconfined run (`work_dir`, created on demand, shared per harness), and a per-session
   `dataPath/agent/work-isolated/<harness-id>/<session-id>` for an isolated one. isol8 grants the
   cwd read-write, so a confined agent sharing the unconfined dir could plant
   `.claude/settings.json` hooks, `CLAUDE.md` or `.mcp.json` for a later unconfined run, and reach
   other sessions' attachments. The sidecar records the dir as `workDir` (relative to `dataPath`,
   never listed). `dataPath/agent` is reserved, so the Pattern 2 file tools reach neither tree. A
   new session that fails to start removes its session dir and isolated work dir:
   - `io = Structured`.
   - `isolation = resolve_isolation([agent] isolate, request, allowJsIsolationOverride)`. A
     configured `isolate` is a floor: unless the override key is set, request `false` or another
     profile is ignored (logged) and the config profile is used. With no configured profile:
     `false` → none; `true` → the base profile `""`; a string → that profile.
   - `config`: `native_config_for_run(name, entry.nativeConfig, isolated)`. An explicit value
     wins. Unset, it is `true` only for the account-bound ids (`claude-code`, `claude-code-acp`,
     `codex`, `codex-acp`, resolved from any alias) and only when the run is not isolated.
     Native → `ConfigStrategy::Native { scratch: dataPath/agent/runs/<uuid> }`, a throwaway dir
     removed at session end. Otherwise → `ConfigStrategy::Fixed(dataPath/agent/sessions/<id>/config)`,
     a persistent per-session dir kept so `resume` finds the harness's own conversation
     (**behavior change**: this used to be `Ephemeral`, removed at session end). On an isolated
     run only an explicit `nativeConfig = true` from a **config** entry reaches native
     (`native_setting_for_run`); a `Fixed` dir grants no real config home, isol8 grants only the
     provisioned dir itself.
   - `policy.permission_mode = accepted_permission_mode(...)`. An unsupported mode becomes `None`
     and logs a warning. `permission_mode_allowed` then rejects the start (error naming
     `allowedPermissionModes`) unless the mode is on the harness's allowlist (`attended_modes`: claude-code/-acp `default`,
     `acceptEdits`, `manual`, `plan`; codex/-acp `read-only`, `workspace-write`, `restricted`; grok
     `default`, `acceptEdits`, `plan`; any other harness none), or, with `allowedPermissionModes`
     present, unless it is in that list. Everything else (`bypassPermissions`, `dontAsk`, `auto`,
     `danger-full-access`, unknown future modes) is refused. `permission_modes()` in
     the harness report is filtered the same way.
   - `model` = the request, else `[agent] defaultModel`. `thinking` = the request, checked by
     `validate_thinking` (`[A-Za-z0-9][A-Za-z0-9._-]{0,31}`, blank = none). `initial.instructions`
     = the request.
   - `mcps += InProcess { name: "app-ly", service: JsToolRegistry }`.
5. `provision::provision` with templates in `dataPath/agent/templates`, then the entry overrides:
   `executable` replaces the program and `env` is merged.
6. If isolated: `isolate::plan` + confined launch. `IsolateOptions` is rooted at
   `dataPath/agent/isol8`, with toolchains granted from env and the config home granted.
7. `harness.structured_bridge(&provisioned, &cwd)`.
8. `Recording::open` writes the session dir (best effort: a failure logs and the run goes
   unrecorded). A new session that fails to start leaves no directory behind.
9. A pump thread loops on `bridge.next_event()`, records each event (`transcript.jsonl` plus
   sidecar updates: harness session id, title, usage totals, `updatedAt`) and emits
   `shell://agent-event` `{ sessionId, event }` to the session's owner window and to every live
   built-in chat window (`session_event_targets`), not to all webviews.

An isolated run with native config would get read-write access to the real config home. A
confined agent could plant hooks or MCP servers there that later run unconfined. That is why
`nativeConfig` defaults off under isolation.

Ownership: `SessionHandle.owner` is the label of the window that called `start`. `send`, `setConfigOption`, `cancel`,
`answerPermission`, `stop` and `listSessions` filter with `may_control_session(owner, caller)`:
the owner itself or a built-in chat window (`PrivilegedWindows`, labels recorded by the window manager at creation by `openChat`, the menu, the shortcut and `openWindow()` without a URL). The `agent-*` prefix grants nothing; a custom `openWindow({ url })` window controls only its own sessions.

Input: `AgentInput::Prompt` / `SetConfigOption` / `Cancel` / `AnswerPermission { outcome,
updated_input }` / `Shutdown`. `Prompt` content comes from `history::prompt_content`: the text,
plus, with files, a note naming `attachments/<id>/<name>` below the run's work dir (at most 10
files / 10 MB decoded, and the whole prompt's base64 size is capped before anything is decoded;
names sanitized: last path component, `[A-Za-z0-9._ -]` only, no leading dot, trailing dots and
spaces stripped, Windows device names such as `CON`, `nul.txt`, `COM1.log` prefixed with `_`, at
most 100 characters; on Unix the directory chain is opened with `openat(O_DIRECTORY |
O_NOFOLLOW)` from the work dir and each file with `openat(O_CREAT | O_EXCL | O_NOFOLLOW)`, so a
link the harness plants is never followed; elsewhere every component is checked with
`symlink_metadata`, the canonical dir must stay below the work dir and files are created
exclusively, with a residual race if a parent is swapped between check and open); ACP bridges (`inlineAttachments`) also get `image` blocks and
`resource_link`s with percent-encoded `file://` URIs.

`setConfigOption` (`check_config_change`) is an **allowlist**. Settable are: `model`,
`thinking`, the fixed mode ids `mode` / `permissionMode` / `permission_mode` / `permission-mode`
(any case; sent as `mode`), and the ids the harness advertised in a `config_option_update` with
category model, thought level or mode (`note_config_options` records them; matched
case-insensitively, sent in the harness's own spelling). Anything else fails with `config option
'<id>' is not settable from page JS`; before the harness's first `ConfigOptionUpdate` only the
fixed ids work. A mode option is a **permission-mode change**, validated like `start`: the value
must be a mode the harness accepts that `permission_mode_allowed` admits, or a value `[agent]
allowedPermissionModes` lists explicitly; otherwise `permission mode '<mode>' is not allowed for
harness '<id>'; list it in [agent] allowedPermissionModes to enable it`. A boolean on a mode
option is refused (`config option '<id>' is the permission mode; it takes a mode id`). A `model`
or thinking value naming a disallowed permission mode is refused the same way, so a mode cannot be
smuggled through another option. An accepted mode is sent in the harness's own spelling and
recorded on the handle (`listSessions`) and in the sidecar, so `resume` re-checks it. A model or
thinking change is recorded the same way (`Recording::set_model` / `set_thinking`; a thinking value
`validate_thinking` refuses is sent but not recorded), so a resume starts from what the run ended
on.

`resume(id, overrides)` (`ResumeOverrides`: `model`, `thinking`, `permissionMode`; any other key,
`isolate` included, is refused) replaces the stored values for that run. `resume_options` applies
them and checks them with the functions `start` uses (`validate_thinking`,
`checked_permission_mode` = `accepted_permission_mode` + `permission_mode_allowed`) before
anything launches; isolation always comes from the stored record, so an override cannot
un-isolate. A blank value goes back to the harness default. `launch` records the run's settings in
the sidecar, so the overrides persist.
**Behavior change**: opencode reports no permission modes, so its mode switches are refused
unless `allowedPermissionModes` lists the value.

`answerPermission` with an `optionId` must name a **pending** request (`no pending permission
request '<rid>'`) and one of the options that request offered (`option '<oid>' was not offered for
permission request '<rid>'`). An option whose id names a permission mode page JS may not pick is
refused too (`refuse_disallowed_mode_name`), e.g. claude-code-acp's ExitPlanMode answer
`bypassPermissions`. Cancelling (no `optionId`) is always forwarded. Pending requests
(`note_permission_requests`) are dropped on answer and at `TurnEnded`; at 256 tracked requests the
map is cleared before the next one is added. `answerPermission` without an `optionId` sends `PermissionOutcome::Cancelled`. `stop`
sends Shutdown, then kills the process as a backstop. It drops the session and emits
`session_ended` (`reason: "stopped"`) at once.

### Stored sessions and resume (`history.rs`)

Layout, one directory per app-ly session id (a canonical lowercase hyphenated uuid, checked by
`validate_session_id` before any path join):

```text
dataPath/agent/sessions/<id>/
  meta.json         agent-manager's SessionMeta (FsSessionRecorder); argv recorded as the program only
  transcript.jsonl  the recorded AgentEvents, one per line
  app-ly.json       StoredSession: title, harness, name, model, thinking, isolate, permissionMode,
                    instructions (never listed), nativeConfig, harnessSessionId, owner,
                    createdAt / updatedAt, usage totals
  config/           the run's ConfigStrategy::Fixed dir (non-native runs)
```

`app-ly.json` is written atomically (temp + rename) and never creates the directory, so a late
writer cannot resurrect a deleted session. `dataPath/agent` is a reserved name for the Pattern 2
file tools and `db_*`.

- **Access**: `list_history`, `read_transcript`, `resume_session` and `delete_session` use the
  same `may_control_session(owner, caller)` rule as live sessions, against the recorded owner.
  `main` is stable; a custom `openWindow({ url })` window gets a fresh `agent-<uuid>` label per
  open, so after it closes only the built-in chat reaches its history. A foreign session
  answers like a missing one.
- **Transcript**: `read_transcript` maps every stored event through `event_payloads`, so the page
  gets the same envelopes as live.
- **Resume** (`resume_session` → `launch` with the stored record): same session id,
  `spec.resume` = the stored harness session id, stored model / thinking / instructions /
  isolate / permission mode re-checked against the current `[agent]` rules. Refused when the
  session is live, a stopped run of it is still finishing (below), has no harness session id, its
  work dir would change (`cannot resume: the session ran in '<was>', a resumed run would use
  '<now>' (its isolation changed)`), the registry name now resolves to another harness
  id, the resolved `nativeConfig` differs from the stored one, or a stored isolated session would
  run unconfined (a confined run could have planted hooks or MCP servers in its `config/`). The
  resumed run keeps the stored owner. Until the first new prompt, content events
  (`is_history_replay`: message/thought chunks, tool calls, plans) are dropped: they are the
  harness replaying a conversation that is already in the transcript. A legacy isolated session
  recorded without `workDir` (it ran in the shared dir) moves to its per-session dir on resume,
  which can lose Claude Code history keyed by cwd.
- **Config scrub on resume** (`scrub_sandbox_dir`): before provisioning a resumed non-native
  run, which agent-manager does unconfined with plain `fs::write`, its `sessions/<id>/config/` is
  walked without following links and every symlink, special file (fifo, socket, device) and
  regular file with more than one hard link (Unix) is removed; only the entry is unlinked, never
  its target. A previous confined run had read-write access there and could have planted
  `CLAUDE.md -> ~/.zshrc`. `sessions/<id>` and `config/` must be real directories
  (`ensure_real_dir`). The removed entries are logged and sent to the page as one `log` warn
  event. This relies on one run per id (next bullet): the previous process has ended and the new
  one starts only after provisioning.
- **One run per session id** (`PumpRegistry`): `launch` claims the id before touching its files,
  and the event pump holds the claim until the recording is finished; `stop` drops a session from
  the live map at once while its pump may still be writing. `resume` and `delete` wait up to 5 s
  (`PUMP_WAIT`) for that pump, else fail with `agent session '<id>' is still shutting down; try
  again in a moment`. A stale `finish` can therefore never overwrite a newer run's sidecar.
- **Delete** (`delete_session`): stop if live, claim the id (waits for the pump as above), remove
  `attachments/<id>` under the shared work dir and, for an isolated run, its whole
  `work-isolated/<harness>/<id>` dir (only real directories), remove the session dir (refusing a
  symlink). For a native-config run,
  `delete_native_transcripts` removes the harness's own transcript where agent-manager can name it
  (`Harness::session_transcripts`, Claude Code only), only below `<default home>/projects/` and
  only files named after the harness session id. Native Codex records are left.
- **Usage totals** (`UsageTotals::apply`): spend and cost are summed (subagents included);
  `used` / `size` keep the last report of the conversation itself (a subagent never moves them).

### Event mapping (`emit_event`)

| `AgentEvent` | `event.type` | Payload |
|---|---|---|
| `SessionStarted` | `session_started` | `harnessSessionId`, `model`, `mode`, `tools`, `agents` |
| `PermissionRequest` | `permission_request` | `requestId`, `toolCall` (ACP tool-call update), `options: [{ optionId, name, kind }]` |
| `TurnEnded` | `turn_ended` | `stopReason` (`io::acp::stop_reason`), `error` |
| `Log` | `log` | `level: "warn"\|"error"`, `message` (≤ 2048 bytes, cut on a char boundary with `…`); info/debug/trace stay in the process log |
| `UsageUpdate` | `usage` | `used`, `size`, `cost: { amount, currency }\|null`, `model`, `spend: { input, output, thinking, cacheRead, cacheWrite }\|null`, `subagent` (`usage_payload`) |
| `RateLimitUpdate` | `rate_limit` | `status`, `fiveHour` / `sevenDay` (`{ utilizationPct, resetsAt }\|null`), `overageStatus`, `overageReason` |
| `Compacted` | `compacted` | none |
| everything else | `session_update` | `update` = `io::to_acp(event)` |
| stream end / error / stop | `session_ended` | `reason` |

`event_payloads` also emits, for each `UsageUpdate`, the legacy ACP `session_update` /
`usage_update` (`used`, `size`, `cost`) after the `usage` payload. It is kept as public contract
(asserted by `usage_reports_get_an_explicit_payload_plus_the_legacy_update`); the built-in chat
ignores it.

### Tool bridge (`tools.rs`)

`McpService::call` runs on the in-process MCP server's request thread:

1. `app_list_resources` / `app_read_resource` answer from the resource registry.
2. For JS tools, it emits `shell://agent-tool-call` `{ requestId, kind: "tool"|"resource", name | uri, arguments }`
   with `emit_to(EventTarget::webview_window(label))` to the registering window only. Then it
   blocks on a channel for up to `[agent] toolTimeoutMs` (default 30 s).
3. The JS answer comes back through `shell_agent_tool_result`. That command resolves a call only
   when the answer comes from the window the call was delivered to.
4. A timeout, a missing webview or a thrown handler becomes an in-band MCP tool error.

Pattern 2 runs `call_js_tool` on a blocking task (`call_app_tool`).

A plain `emit` broadcasts in Tauri 2, and a JS listener with the default `Any` target receives
every targeted emit too. So `shell-agent.js` listens with its own `WebviewWindow` target, and a
window ignores calls for names it did not register. It sends no answer, so it cannot race the
owner.

Ownership: a name belongs to its window. Re-registering from that window replaces it. A
register from another live window is an error, and a foreign `unregister` is a no-op. `lib.rs`
calls `drop_window(label)` on `PageLoadEvent::Started` and `WindowEvent::Destroyed`, which also
fails in-flight calls. Name rules: 1–64 chars `[A-Za-z0-9_.-]`. Built-in names are rejected: the
Pattern 2 tools, `shell_run`, `shell_spawn`, `save_file`, `open_file`, and the two resource meta
tools. Built-in `app://` resource uris are rejected too. Registration (`ensure_tools_enabled`)
needs `[agent]` or `[mcp]`.

### Built-in tools for hosted harnesses (`hosted_tools.rs`, `[agent.security]`)

Each run's in-process MCP server (`app-ly`) serves one `HostedToolService`: the JS registry as
above (app tools plus the two resource tools, unchanged), followed by the Pattern 2 built-ins of an
`AppLyMcpService` built in `lib.rs` over `SecurityValidator::for_hosted_agent([agent].security)`.
`AgentSessionManager::with_builtin_tools` installs it; without it (tests) runs get the JS tools
only.

- `tools/list` = JS tools + resource tools + the built-ins whose gate is on (the same filtering as
  Pattern 2: gated-off tools are absent; page and window tools only with a window).
- `call`: a built-in name goes to the built-in service (`validate_tool_call`, then the handler,
  run with `tauri::async_runtime::block_on` on the MCP server thread); a refusal or failure is an
  in-band tool error naming `[agent.security] <key>`. Any other name goes to the registry. JS tools
  cannot take built-in names (`validate_tool_name`), and the built-in service is built without the
  registry, so nothing is listed twice.
- `[agent.security]` takes the `[mcp.security]` keys with **deny-most** defaults: absent table or
  unset key = off, `allowDatabase` included (it defaults to true in `[mcp.security]`). Ignored:
  `requireAuth` (no endpoint, no token), `allowAppTools` (the JS tools are always served),
  `restrictFileAccess` (always true). Always on: file tools confined to `dataPath` (reserved
  names refused on write/delete), window geometry and screens (GUI), `log`, `show_notification`,
  `get_settings`, `get_config`. Config only: nothing in page JS reads or changes it.
- It is not the CLI gateway default (`default_security_validator(...).narrowed_by(...)`, where
  config can only narrow and databases stay on); `[agent.security]` opens gates from all-off.
- `allowElementInteraction` needs no token here (the server is not a configured network
  endpoint), but see the security notes: it equals full app privilege and the in-process server
  is unauthenticated (H5).
- The config is read at startup: a change needs an app restart. Sessions started (or resumed)
  after it get the new tool set; a run already going keeps the server it was given, whose
  listing follows the startup config.

### Harness capabilities

- `permission_modes(harness)` comes from agent-manager's `Harness::modes()`. Both claude variants
  report Claude Code's six modes. codex reports `read-only`, `workspace-write` and
  `danger-full-access`. opencode reports none.
- `isolation_supported()` is true on macOS only, and only when `isolate::ensure_can_confine()`
  passes (the app is not itself sandboxed).
- `IoCapabilities::of(harness)` maps agent-manager's `io_support()`: `steer` (structured,
  multi-turn and steerable: native codex), `multiTurn`, `supportsAttachments` (any structured
  bridge), `inlineAttachments` (an ACP bridge), `supportsResume` (any structured bridge),
  `liveConfig` (structured, multi-turn, and an ACP bridge or native codex: the bridges that take
  `AgentInput::SetConfigOption`; Claude Code's stream-json bridge refuses it, so a change there
  needs `stop` + `resume(id, overrides)`).
- `HarnessEntry` and `BuiltinHarness { id, permissionModes, supportsIsolation, ...io }` carry these
  values (flattened). `harness_report` adds a top-level `supportsIsolation`. An entry's
  `nativeConfig` is the value for an unisolated run.
- Discovery (`listModels` / `listThinking`): `discover` calls `Harness::discover_models` /
  `discover_thinking` on `spawn_blocking`, keyed `models:<id>` / `thinking:<id>` in a
  process-lifetime `DiscoveryCache` (successes only). agent-manager's probe takes no launch
  override, so it runs the `PATH` binary with the app's environment and ignores an entry's
  `executable` / `env`. Claude Code: models via a headless `claude -p` stream-json `/model`
  request (no tokens billed, login needed), levels from `claude --help` (`--effort`, same for
  every model, no default).

### Commands and ACL

All commands are registered in `lib.rs`:

```
shell_agent_is_enabled, shell_agent_config, shell_agent_initialize
shell_agent_setup_harness / _remove_harness / _list_harnesses
shell_agent_register_tool / _unregister_tool / _list_tools
shell_agent_register_resource / _unregister_resource / _list_resources
shell_agent_list_models / _list_thinking
shell_agent_start / _stop / _list_sessions
shell_agent_send / _set_config_option / _cancel / _answer_permission / _tool_result
shell_agent_list_history / _read_transcript / _resume / _delete
shell_agent_chat_open, shell_agent_window_open / _close / _list
```

`start`, `send`, `set_config_option`, `read_transcript`, `resume` and `delete` (plus the two
discovery commands) are `async` and run their work on a blocking task (`blocking` in
`commands.rs`), off the main thread: they spawn harnesses, do file I/O, wait for pumps.

`lib.rs` concatenates `scripts/shell-agent.js` into the init script.

Tauri v2 checks every `invoke` against the compiled-in ACL:

- `permissions/shell.toml` (`shell-commands`) lists every command id. A command missing there
  fails with `not allowed. Command not found`, which `shell.agent.isEnabled()` reports as `false`.
- `capabilities/default.json` maps `main` and `agent-*` to the full surface.
  `capabilities/child-window.json` grants `shell-window-*` (remote child windows) only
  `shell-eval-result`. A window whose label matches no capability gets nothing, not even event
  listeners.

A new command or window-label pattern must touch both files.

### Built-in chat (`ui/agent-chat.html` + `ui/agent-chat/`)

The chat is embedded in the executable and served under the reserved `__app-ly__/` prefix, which
app contents cannot shadow, with its own fixed CSP (`EMBEDDED_CONTENT_SECURITY_POLICY`:
`default-src 'none'`, IPC only). The page is `agent-chat.html`; its assets `agent-chat/style.css`,
`agent-chat/lib.js` (components and the `AC.mountChat` controller) and `agent-chat/bridge.js`
(the `shell.agent` wiring) are served by `embedded_asset` in `lib.rs`; a new asset needs a new
arm there. It opens from **View → Agent Chat**, `Cmd/Ctrl+Shift+A`, `shell.agent.openChat()`
and `openWindow()` without a `url`.

It is a plain client of `shell.agent`: sessions rail over `history()` (resume, delete),
new-session dialog from `listHarnesses()` / `listModels()` / `listThinking()`, composer with
attachments, message queue and steer, markdown rendering, permission cards with the harness's
options, plans updated in place, `log` rows, token rings from `usage` events. Transcripts are
server-side (above); `localStorage` holds only `app-ly.chat.*` UI preferences (theme, accent,
selected session, and `settings` = last harness + model, migrated once from
`__app-ly__.agent-chat-settings`). `agent-chat-settings.json` is no longer read or written (the
name stays reserved). Behavior changes from the previous chat: configured `-acp` harnesses are
listed (unconfigured built-in `-acp` ids stay hidden); "Allow for this session" is left to the
harness's own rule instead of a UI shortcut per tool kind; markdown links open in the system
browser (`shell.openWindow(url, { target: "browser" })`); native OS drag-drop is disabled on
built-in chat windows (`agent_window.rs`) so the page's HTML5 drop gets the files. Closing the
window stops only the sessions it started or resumed.

Design, data model, hook contract and limitations: [`agent-chat-ui.md`](agent-chat-ui.md). The
visual reference is `_design/storyboard.html`; `_design/agent-chat.html` is an obsolete prototype.

## Pattern 2 — external MCP endpoint

### Streamable HTTP contract

| Aspect | Behaviour |
|---|---|
| `POST /mcp` request | `200`, one JSON response; no SSE, no `Mcp-Session-Id` |
| notifications / client responses | `202`, no body |
| JSON array body | JSON-RPC batch; empty array → `-32600` |
| `GET` / `DELETE /mcp` | `405` |
| protocol version | `2025-06-18`, `2025-03-26`, `2024-11-05` echoed; anything else → `2025-06-18` |
| errors | echo the request id; parse error → `-32700` with `id: null`; an auth failure is `401` with `id: null` |
| limits | auth runs before the body is read; batches hold at most 32 messages (`MAX_BATCH_LEN`) |
| tool results | text content, plus `structuredContent` for objects; failures and refusals are in-band `isError: true` |
| unknown tool / gated-off app tool | `-32602` |
| unknown resource | `-32002` |
| auth | with a token: missing or wrong `Authorization: Bearer` → `401` (scheme case-insensitive, constant-time compare). `requireAuth` without a token → every request denied ("Authentication not configured") |
| browser requests | before auth: non-loopback `Origin` → `403`; non-loopback `Host` while bound to loopback → `403` (DNS rebinding); `Content-Type` other than `application/json` → `415` |
| exposure | a non-loopback `host` without a token, or `allowElementInteraction` without a token: the server refuses to start (logged; the GUI keeps running). The token is resolved flag > `APP_LY_MCP_TOKEN` > `[mcp] token`; an empty value counts as none |
| `/health`, `/info` | `/health` is open (status only). `/info` gets the same `Origin`/`Host` checks and needs the token when one is set |

Verified with real clients: claude and opencode. codex passes a replay test of the rmcp handshake
only.

### Tool gating

| Group | Tools | Gate |
|---|---|---|
| page tools | `eval_window`, `query_elements`, `click_element`, `fill_element`, `get_window_body`, `navigate` | `allowElementInteraction` (equal to full app privilege: `eval_window` runs with `window.shell`, including `shell.agent.*` on `main`, which is why a token is mandatory). GUI only. `window` defaults to `main`; `agent-*` windows are refused; `timeoutMs` is clamped to 120000. `navigate` goes through `check_navigate_url`: `shell://localhost` (or the Windows `shell.localhost` form, no port) app pages except `__app-ly__/`, and `http(s)` only in non-`main` windows; `javascript:`, `data:`, `file:` and other hosts are refused |
| window management | `open_window`, `list_windows`, `close_window`, `toggle_devtools` | `allowElementInteraction` (child-window URLs can carry OAuth codes, and opened windows are page-tool targets); `toggle_devtools` also needs `showDevMenu`; GUI only |
| window / screen | `refresh_window`, `get/set_window_size`, `get/set_window_position`, `minimize_window`, `get_screens`, `get_screen_at`; `app://screens`, `app://window` | GUI only |
| commands | `execute_command`, `list_commands` | `[mcp.security] allowedCommands` ∩ `[[allowedCommands]]` (absent or empty = no commands). `list_commands`, `get_config`, `app://commands` and `app://config` show only that subset, without `env` |
| files | `read_file`, `write_file`, `delete_file`, `list_files` | containment in `dataPath` (`restrictFileAccess`); writes and deletes also refuse reserved names (`validate_not_reserved`: `CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `opencode.json`, `opencode.jsonc`, `.mcp.json`, `agent-chat-settings.json`, `.claude`, `.codex`, `agent`, any dot-name). Paths in results are relative to the `app.toml` directory |
| databases | `db_query`, `db_execute`, `db_close` | `allowDatabase` (default true) |
| fetch | `http_fetch` | `allowFetch`. http(s) only. Loopback, private, link-local and special-use targets are refused on the URL, every redirect and the DNS answers, with no system proxy, unless `fetchAllowPrivate`. 10 s connect / 60 s total, 10 MB body cap |
| clipboard | `read_clipboard`, `write_clipboard` | `allowClipboard` |
| misc | `show_notification` (one per second), `log` (sanitised, capped lines) | none |
| app tools | `shell.tools` + `registerResource` | `allowAppTools`; GUI only |

The same gates, from `[agent.security]`, decide what hosted harnesses get (Pattern 1, see
[Built-in tools for hosted harnesses](#built-in-tools-for-hosted-harnesses-hosted_toolsrs-agentsecurity)),
with these differences: every gate defaults off (`allowDatabase` too); `allowElementInteraction`
needs no token; `allowAppTools`, `requireAuth` and `restrictFileAccess` are ignored (JS tools are
always served, files are always confined); refusals name `[agent.security]`.

A built-in tool whose gate is off is left out of `tools/list`, and a call gets an in-band
`isError` that names the key to set. Page tools run through the WebDriver in-page harness.

### CLI gateway and headless server

- `app-ly agent list-tools | list-resources | call-tool | read-resource` runs tools in-process.
  It uses a deny-most validator (`security.rs`): no commands, page/window, fetch, clipboard or app
  tools, and files restricted. `[mcp.security]` can only narrow it.
- `app-ly --mcp-server <port> [--mcp-token <t>]` serves the endpoint headless on `127.0.0.1`. It
  ignores `[mcp]` `host`/`port`/`enabled` and reads `token` and `[mcp.security]`. It hides
  window/page tools and has no app tools; `execute_command` and `db_*` work.

### Security notes

- Pattern 1: the harness is a real subprocess, limited by `allowedHarnesses` and optional isol8.
  JS tool handlers run in the app's own webview, which is the same trust domain as the app. Page
  JS is **not** trusted with what `app.toml` controls: binary and env (`allowJsHarnessConfig`),
  isolation (`allowJsIsolationOverride`), non-attended permission modes (`allowedPermissionModes`)
  and other windows' sessions are all closed to it by default; env values are redacted (`***`) in
  every report (`serialize_redacted_env`, also `app-ly info --json`). Harnesses run in
  `dataPath/agent/work/<id>` (isolated runs in `dataPath/agent/work-isolated/<id>/<session>`), so
  Pattern 2 file writes cannot plant `CLAUDE.md` / `AGENTS.md` / `opencode.json` in their cwd, and
  a confined run cannot plant them for a later unconfined one.
- Stored sessions: ids are canonical uuids (no path tricks), stored data sits under the reserved
  `dataPath/agent`, listing/transcript/resume/delete follow window ownership, instructions are
  never listed, `resume` re-runs every `[agent]` check and never continues an isolated session
  unconfined or switches its config strategy. An isolated non-native run can write only its own
  `sessions/<id>/config/` and its own work dir; the transcript and sidecar are written by app-ly.
  The harness can write in the work dir, so attachment writes and deletes never follow a symlink
  there.
- `thinking` (`validate_thinking`) and `setConfigOption` ids/values (`validate_config_token`) are
  short checked tokens from page JS, never flags; a permission mode reached through
  `setConfigOption` passes the same allowlist as `start`.
- **Known gap (audit H5): the in-process MCP server has no authentication.** agent-manager's
  `inproc-mcp` server binds `127.0.0.1:0` and dispatches any body it receives: no path, method,
  `Origin`, `Host`, `Content-Type` or token check, unbounded body, one request at a time. While a
  session is live, any local process that finds the port can call every `shell.tools` handler,
  read JS resources and call every built-in `[agent.security]` turned on (page tools included),
  bypassing `allowAppTools` and `token`. Fixing it needs a change in
  agent-manager (random per-run bearer token in the injected headers, constant-time compare,
  POST + JSON only, reject `Origin` and non-loopback `Host`, body cap and read timeout); app-ly can
  only wire the token once that exists. Until then treat `shell.tools` handlers as reachable by
  local processes during a hosted session.
- Pattern 1 built-ins (`[agent.security]`): `allowElementInteraction` hands the hosted agent full
  app privilege. `eval_window` on `main` runs with `window.shell`, `shell.agent.*` included, so the
  agent can `start` other harnesses, `setConfigOption` / `answerPermission` its own or other
  sessions (as far as `main`'s window ownership reaches), register tools, run allowlisted commands
  from JS, and so on. isol8 does not bound this: the tools run in the unconfined app process, so
  an isolated run with the gate on is effectively unconfined. Same for the always-on file tools,
  limited to `dataPath` (reserved names refused): an isolated run can read and write app data
  outside its sandbox. `agent-*` windows are never targetable and `navigate` refuses
  `__app-ly__/`, as in Pattern 2. Off by default; config only. **H5 makes this worse**: the
  in-process server has no auth, so while a session runs any local process that finds its port
  gets whatever `[agent.security]` turned on, page tools included. Turn `allowElementInteraction`
  on only for trusted single-user machines until H5 is fixed upstream.
- Pattern 2: every call passes `SecurityValidator::validate_tool_call`. Resources are `app://`
  only, plus the gated JS resources.
- File containment is lexical first (`lexical_absolute`): a new file cannot be canonicalized, and
  on macOS `/tmp` resolves to `/private/tmp`, which rejected every legitimate path under a `/tmp`
  data root. Then `check_resolved_containment` canonicalizes any existing path and refuses a
  symlink that leads out of `dataPath` (a dangling symlink too). The Pattern 2 file tools and `db.rs`
  (database names; reserved and dot-names are refused too) do this; `saveFile`/`readFile` still follow
  symlinks inside `dataPath`, and SQLite side files (`-wal`, `-journal`) are not checked.
- SQLite connections (`db.rs`, every caller) install an authorizer through raw FFI
  (`sqlite3_set_authorizer`; rusqlite's `hooks` feature is off). It denies every `ATTACH` except a
  non-NULL `''` (what `VACUUM` attaches) or `:memory:`: SQLite hands the authorizer a NULL name for
  a bound parameter or expression, so `ATTACH ?1` is denied too. `VACUUM INTO` is stopped the same
  way, and `SQLITE_LIMIT_ATTACHED` is 1.

## Testing

- Manual: open the built-in chat (**View → Agent Chat**), pick a harness and run a conversation;
  stop it, resume it from the rail, delete it.
- `example/contents/agent-test.html` exercises the whole Pattern 1 surface from JS (init,
  listing, tool/resource registration, start/send/cancel/stop, events, permission auto-approval).
- With `[webdriver]` on, drive it from outside, which is how the chat was verified end to end:

  ```bash
  SID=$(curl -s -X POST http://127.0.0.1:4444/session \
    -H 'Content-Type: application/json' -d '{"capabilities":{"alwaysMatch":{}}}' \
    | python3 -c 'import sys,json;print(json.load(sys.stdin)["value"]["sessionId"])')
  curl -s -X POST http://127.0.0.1:4444/session/$SID/execute/sync \
    -H 'Content-Type: application/json' \
    -d '{"script":"return await window.shell.agent.openChat()","args":[]}'
  curl -s -X POST http://127.0.0.1:4444/session/$SID/window \
    -H 'Content-Type: application/json' -d '{"handle":"<agent-window-id>"}'
  ```

- Pattern 2 with real clients: `tmp/mcp-workspace/` (scratch, not shipped).
- Unit tests: `cargo test --no-default-features`. The default build needs the Swift bridge for
  `ai-apple`.

## Harness status

Last verified live on 2026-10-20, macOS, through the previous built-in chat. "Ephemeral" below is
the pre-history config strategy; non-native runs now use a persistent per-session dir:

| Harness | Status | Notes |
|---|---|---|
| `opencode` | works | needs no login; ephemeral config is fine |
| `claude` | works with native config | the ephemeral dir hides the `~/.claude` login, which the `nativeConfig` default fixes |
| `codex` | live re-run pending | the ephemeral strategy sets `CODEX_HOME` to the run dir, which hides `~/.codex/auth.json`, so codex 401s on `wss://api.openai.com/v1/responses`. The `nativeConfig` default addresses this; code is unit-tested but not re-run live |

## Maintainer troubleshooting

| Symptom | Cause |
|---|---|
| `isEnabled()` false / chat says "not enabled" although `[agent]` is configured | a `shell_agent_*` command is missing from `permissions/shell.toml`, or the window label is not in a capability |
| a new window can't even listen to events | its label matches no capability file |
| the app loads the wrong `app.toml` | run `app-ly info`. On macOS a bare binary (`target/debug`) ignores a config beside it; only a real `.app` bundle uses its folder. In release a bundled `app.toml` beats a sibling unless it sets `allowSiblingConfig = true` (see [Config discovery](README.md#config-discovery)) |
| `start` rejects a permission mode / `setupHarness` rejects `executable` | the permission-mode allowlist and JS-harness-config gates; set `allowedPermissionModes` / `allowJsHarnessConfig` in `[agent]` |
| a tool call is answered by the wrong window | a listener without its own `WebviewWindow` target, or the owning window check was bypassed in `shell_agent_tool_result` |

## Open items

Audited against the code on 2026-11-21.

- **Built-in chat rewrite** (`ui/agent-chat/`): the new UI renders markdown, updates plans in
  place and lists stored sessions; titles come from the backend sidecar. Not yet verified live
  end to end (`bridge.js` in progress). See [`agent-chat-ui.md`](agent-chat-ui.md#13-known-limitations)
  for its limitations: harness-specific effort vocabularies, steer only on native codex, native
  claude/codex receive attachments as path notes only, no event timestamps (durations measured in
  the UI, none on replay), discovery ignores `executable` / `env`.
- **(B2) ACP file access escapes isolation**: agent-manager's ACP client serves
  `fs/read_text_file` and `fs/write_text_file` in the unconfined app process with only a lexical
  check against the cwd, and always advertises the fs capability. A symlink planted by an
  isolated ACP run (claude-code-acp, codex-acp, opencode, copilot, grok, registry agents) in its
  work dir can make the app read or write outside the sandbox. Needs an agent-manager switch: do
  not advertise fs for isolated runs, or resolve paths with an `openat` / `O_NOFOLLOW` walk.
- **(B3) Registry ACP harnesses keep their real config home**: agent-manager grants registry ACP
  agents their real config home read-write even when isolated (by design upstream), so a confined
  run can leave config there that a later unconfined run loads.
- **Harness-initiated mode switches are not recorded**: a mode the harness switches to by itself
  (e.g. after plan exit) is not written to the sidecar; `resume` re-checks the stored mode anyway.
- **Stored sessions grow unbounded**: nothing prunes `dataPath/agent/sessions/` or the work-dir
  `attachments/`; only `deleteSession` removes them. Native Codex records under `~/.codex` are not
  removed by `deleteSession`.
- **codex**: no live Pattern 1 session and no live codex-as-MCP-client run since the
  `nativeConfig` fix. isol8 combined with codex's own Seatbelt sandbox is untested (the nested
  sandbox may fail).
- **codex from Finder**: the npm `codex` is a node script under nvm, and a Finder-launched app
  lacks the nvm `PATH`. app-ly does not augment `PATH`. The workaround is `executable` pointing at
  the native binary (e.g.
  `~/.nvm/versions/node/<ver>/lib/node_modules/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex`)
  or `PATH` in the harness `env`.
- **`tauri.conf.json` `csp` does not cover app pages**: it applies only to `tauri://` assets and has no effect on `shell://` pages. Their policy comes from the `shell://` handler (`contentSecurityPolicy` / built-in default, or the fixed `EMBEDDED_CONTENT_SECURITY_POLICY` for the chat page). Editing the `csp` in `tauri.conf.json` will not change what agent or app pages may do.
- **Agent chat windows have no popup handler**: `_blank` / `window.open` inside `agent-*` windows
  does nothing (`agent_window.rs` sets no `on_new_window`).
- **Hosted-agent built-ins (`[agent.security]`) not verified live**: unit-tested (listing,
  gating, `agent-*` refusal, JS tools alongside) but no recorded run of a real harness calling
  `query_elements` / `eval_window`. Combined with H5 (no auth on the in-process server),
  `allowElementInteraction` there is reachable by local processes during a session.
- **Popups / Window menu**: `maxWindows`, View → Allow Popups (including the macOS native confirm
  dialog) and the Window menu (New Window…, window list) have unit coverage but no recorded live
  run.
