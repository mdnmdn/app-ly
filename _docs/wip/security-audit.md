# Security audit — app-ly

Date: 2026-11-21. Scope: the working tree on `main` at v0.29.0 plus the uncommitted agent work
(`src-tauri/src/agent/`, `src-tauri/ui/`, `shell-agent.js`).

## Method and limits

- Static review of all Rust modules, the injected scripts, the embedded chat UI, the Tauri
  capabilities, and the pinned `agent-manager` checkout in `~/.cargo/git`.
- Nothing was built or run. The only executed check is a SQLite authorizer probe for H1 (system
  SQLite via Python, not the app's bundled build).
- `cargo audit` is not installed, so there was no advisory scan of `Cargo.lock`.
- Windows and Linux behaviour was read, not tested.
- Each finding is marked **Confirmed** (the full path was traced in code) or **Plausible** (one
  link is unverified; the link is named). The High findings and M5, M8 were re-read against the
  source after the first pass.

## Threat model

| Attacker | What they start with |
|---|---|
| Remote web page in a child window or popup | Runs in a `shell-window-*` webview |
| Web page in the user's normal browser | Can send requests to `127.0.0.1` listeners |
| Compromised app contents (XSS in the app's HTML) | Full `window.shell` in `main` |
| External MCP client (Pattern 2) | Whatever `[mcp.security]` grants; any local process when no token is set |
| Hosted harness (Pattern 1) | `shell.tools` plus whatever `[agent.security]` grants; any local process that finds the in-process port while a session runs (H5) |
| Other local process or local user | Loopback ports, shared temp directories |
| Someone who can write next to the app bundle | A sibling `app.toml` |

`app.toml` itself is treated as trusted and code-equivalent.

## Summary

The outer boundary is in good shape: remote pages in child windows cannot invoke privileged
commands, the `shell://` handler does not traverse, the Pattern 2 MCP front door (Origin, Host,
Content-Type, token, per-call gates, `http_fetch` SSRF filter) matches its documentation, and the
subprocess allowlist validator is correct.

The problems cluster in three places:

1. **Two stated guarantees do not hold.** `db_*` can leave `dataPath` (H1), and code can be
   executed without any `[[allowedCommands]]` entry (H2, H6).
2. **The WebDriver endpoint and the Pattern 1 in-process MCP server lack the browser-request
   defences that `/mcp` already has** (H3, H4, H5).
3. **With `[agent]` enabled, page JS controls things the config is documented to control**:
   the harness binary and environment, isolation, and permission modes (H6, M1, M2). Combined
   with `[mcp]`, a low-privilege MCP client can steer the hosted harness (M3, M4).

| ID | Severity | Finding | Status | Fix status |
|---|---|---|---|---|
| H1 | High | SQLite `ATTACH` guard bypassed by non-literal filenames | Confirmed | Fixed |
| H2 | High | `saveFile` + `openFile` executes code without `allowedCommands` | Confirmed on Windows by reading; Plausible on macOS | Fixed |
| H3 | High | WebDriver has no Host/Origin check (DNS rebinding to execute-script) | Confirmed; needs WebDriver on without a token | Fixed |
| H4 | High | WebDriver on a non-loopback host without a token only warns | Confirmed; config-dependent | Fixed |
| H5 | High | Pattern 1 in-process MCP server has no authentication | Confirmed for local processes; Plausible from a browser | **Not fixed** |
| H6 | High | Page JS chooses the harness binary and environment | Confirmed | Fixed |
| M1 | Medium | `[agent] isolate` can be turned off from JS | Confirmed | Fixed |
| M2 | Medium | Unattended permission modes and permission answers open to any page script | Confirmed (codex); Plausible (claude) | Fixed |
| M3 | Medium | `dataPath` is both the MCP write target and the harness cwd / chat settings store | Confirmed | Fixed |
| M4 | Medium | Page tools reach the agent API despite the `agent-*` exclusion | Confirmed | Fixed |
| M5 | Medium | Auth callback matched by substring on an unvalidated `sid` | Confirmed | Fixed |
| M6 | Medium | `authViaBrowser` passes an unvalidated URL to the OS opener | Plausible | Fixed |
| M7 | Medium | WebSocket server accepts any Origin and hides it from the app | Confirmed | Fixed |
| M8 | Medium | `httpStop()` / `wsStop()` do not stop the listeners | Confirmed | Fixed |
| M9 | Medium | `app-ly ai` gives the model every allowed command with no confirmation | Confirmed | Fixed (residual) |
| M10 | Medium | `[settings]` and `.env` values are injected into remote pages | Confirmed by reading; one link Plausible | Fixed (residual) |
| M11 | Medium | No effective CSP on `shell://` pages | Confirmed | Partial |
| M12 | Medium/Low | The popup prompt is answered by the untrusted page (Windows/Linux) | Confirmed by reading | Fixed |
| M13 | Medium/Low | An `app.toml` beside the bundle overrides the bundled one; docs state the opposite order | Confirmed logic; exploitation situational | Fixed (residual) |
| L1–L12 | Low | See [Low findings](#low-findings) | | See [Fix status](#fix-status) |

## Fix status

Recorded after the fix pass of 2026-11-21. "Fixed" means the code change and its unit tests are in
the working tree; nothing was run end to end on Windows or Linux. The audit text below is kept as
written at the time of review and describes the pre-fix behavior.

| ID | Status | What changed | Residual / notes |
|---|---|---|---|
| H1 | Fixed | `ATTACH` denied unless the filename is a non-NULL `""` or `:memory:`; `SQLITE_LIMIT_ATTACHED = 1` | Symlinks inside `dataPath` are still followed (see L12) |
| H2 | Fixed | `openFile` extension allowlist; shell metacharacters, leading `-`/`.`, trailing dot/space, no extension and directories refused; Windows uses `ShellExecuteW` instead of `cmd /C start` | Allowed types still open in whatever app the OS associates; viewer vulnerabilities are out of scope |
| H3 | Fixed | Origin/Host checks (403) and JSON `Content-Type` (415) before auth; session id removed from the "already running" error | A token is still optional on loopback |
| H4 | Fixed | A non-loopback host without a token refuses to start; token from `APP_LY_WEBDRIVER_TOKEN` (flag > env > config) | `--webdriver-token` on the command line is still visible in `ps` |
| H5 | **Not fixed** | None in app-ly | Needs an agent-manager change: per-run bearer token in the injected server headers, request checks (POST + JSON, no `Origin`, loopback `Host`), body cap and read timeout. Until then any local process that finds the loopback port of a live hosted session can call `shell.tools` handlers, and (since 2026-12) every built-in `[agent.security]` turns on, page tools included |
| H6 | Fixed | `setupHarness` rejects `executable`/`env` unless `[agent] allowJsHarnessConfig`; rejects unknown harnesses and names/aliases of config entries | Config-supplied entries remain trusted |
| M1 | Fixed | A configured `isolate` is a floor (`allowJsIsolationOverride` lifts it); `nativeConfig = true` on isolated runs only from config | |
| M2 | Fixed | Permission modes are an allowlist of attended modes per harness (claude-code/-acp `default`, `acceptEdits`, `manual`, `plan`; codex/-acp `read-only`, `workspace-write`, `restricted`; grok `default`, `acceptEdits`, `plan`); anything else (`bypassPermissions`, `dontAsk`, `auto`, `danger-full-access`, unknown future modes) is refused unless in `allowedPermissionModes`. Sessions are controlled (`stop`/`send`/`cancel`/`answerPermission`/`listSessions`) and their events delivered only to the owning window plus built-in chat windows, tracked by label at creation (`openChat`, menu, shortcut, `openWindow()` without a URL); custom `openWindow({ url })` windows reach only their own sessions | The `agent-*` label prefix grants nothing. A built-in chat window can control every session by design. `shell.evalWindow`/`getWindowBody`/`closeWindow` and MCP `close_window` refuse `agent-*` ids, and WebDriver hides them without a token |
| M3 | Fixed | Harness cwd is `dataPath/agent/work/<harness-id>`; chat settings in `localStorage` (harness and model only); MCP file tools refuse reserved names and dot-names; `db_*` (webview, CLI, MCP) applies the same reserved-name and dot-name check in `db.rs` | Reserved-name list must track what harnesses read from their cwd |
| M4 | Fixed | The MCP server refuses to start with `allowElementInteraction` and no token; `navigate` limited to shell app pages (never `__app-ly__/`) and, outside `main`, `http(s)` | `eval_window` on `main` still equals full app privilege, by design |
| M5 | Fixed | Pending flows keyed by exact 32-hex `sid` from a CSPRNG; callback must be `GET` on the exact path | |
| M6 | Fixed | `authUrl` must be `http(s)`; `returnUrl` must be `http(s)` on loopback | |
| M7 | Fixed | `wsStart({ port, allowedOrigins })`: loopback, no-`Origin` and the app's own shell origins (`shell://localhost`, Windows `http(s)://shell.localhost`) by default, `"*"` allowed; connection event carries `{ id, origin, path }` | |
| M8 | Fixed | `httpStop`/`wsStop` close the listener; pending requests answer 503, connections closed. WebDriver and `httpStart` now use a custom HTTP/1.1 layer that owns every socket, so refused connections really close | |
| M9 | Fixed (residual) | `app-ly ai --tool NAME` (repeatable, none by default), 16 tool calls per run, warning for entries with unrestricted arguments | No per-call confirmation; a named unrestricted entry still lets the model pass anything |
| M10 | Fixed (residual) | The init script runs only on the shell origin (so `window.shell` and `.env` settings never reach a remote page); agent windows load only `shell://localhost` URLs behind a navigation guard; Windows `main` gets a top-level navigation guard | On macOS/Linux `main` can still navigate off-origin (the engine hook cannot tell frames apart); it just loses the API. Remote iframe IPC is still not reviewed |
| M11 | Partial | Default `Content-Security-Policy` plus `nosniff` on `shell://` pages; `contentSecurityPolicy` key (`""`/`"off"` disables); fixed strict policy for the agent chat page | The default keeps `'unsafe-inline'` and `'unsafe-eval'` (existing apps and the eval bridge need them), so it does **not** stop inline-script XSS. It stops remote script/style/font loads, `<base>`, form posts and page-level remote network calls. Apps should set a stricter policy |
| M12 | Fixed | The Windows/Linux popup prompt is shown in the main window, not the requesting page; one prompt at a time app-wide (extra requests dropped); an unanswered prompt counts as refused after 120 s but stays open until answered (slot released after 10 min if `main` navigated) | A compromised `main` can still answer it. The prompt needs `unsafe-eval`: a stricter app CSP without it makes the popup be refused on Windows/Linux |
| M13 | Fixed (residual) | Release order is now `--config`, then the bundled `app.toml`; a sibling replaces it only when the bundled file sets `allowSiblingConfig = true` (a sibling is used when nothing is bundled); `./app.toml` is debug only; docs corrected; an ignored sibling is reported on stderr | Apps with no bundled config still trust a sibling `app.toml`; with `allowSiblingConfig = true` it is trusted code. Breaking for deployments that relied on a sibling overriding the bundle |

| ID | Status | What changed | Residual / notes |
|---|---|---|---|
| L1 | Fixed | Custom HTTP/1.1 layer for WebDriver and JS HTTP (one request per connection, `Connection: close`, 16 KiB headers/431, chunked uploads 411, 30 s deadline reset per read/408, `Expect: 100-continue`); body caps (8 MiB/413, body not read; auth 8 KiB), in-flight caps (WebDriver 32, JS HTTP 64, auth 16 connections), WebSocket 64 connections / 4 MiB messages / 10 s handshake, unanswered HTTP requests expire after 60 s (504) | |
| L2 | Partial | Process groups on Unix (timeout and `kill` reach descendants); `run()` output capped at 10 MB per stream; children killed on app exit; stdin write outside the map lock; `signal_exit` signals only unreaped children and the group only when the child leads it | `timeoutMs` in config is still only a default; `maxTimeoutMs` is not implemented. Windows has no process-group handling |
| L3 | Fixed | Example changed to `^[\w.][\w./-]*$` in AGENTS.md, `app.toml.example` and the docs | Auto-inserted `--` not done |
| L4 | Fixed | Per-run `0700` staging directory with random name, symlinks refused, deleted on exit | |
| L5 | Fixed | `toggleDevtools` (command, MCP, WebDriver route) needs `showDevMenu` | The `devtools` feature still compiles the inspector into release builds |
| L6 | Partial | An empty/blank `keychainPrefix` fails config validation (the keyring fallback to `app-ly` is only a backstop); the per-call `println!` of prefix and service is gone | No per-deployment default prefix: deployments without a prefix still share `app-ly/` |
| L7 | Fixed (by design) | `shell.fetch` has a 60 s timeout and a 50 MiB cap | Private and loopback hosts stay reachable on purpose; no host allowlist |
| L8 | Fixed | `agentWindowClose` only closes tracked `agent-*` windows | |
| L9 | Fixed | `/mcp` authenticates before reading the body; batches capped at 32; `show_notification` limited to one per second; 401 carries `id: null`; `get_settings`/`get_config`/`list_files` return paths relative to `app.toml` | `log` is not gated (output is sanitised and capped) |
| L10 | Fixed | Harness `env` values shown as `***` to JS and in `app-ly info` | |
| L11 | Fixed | `shell://` never serves dot-files, dot-directories, `app.toml` or the loaded config | |
| L12 | Partial | MCP file tools and `db_*` refuse paths through symlinks that resolve outside `dataPath` (dangling ones too); `shell.log` strips control characters and caps lines at 8 KiB | `saveFile`/`readFile` still follow symlinks inside `dataPath`, and SQLite side files (`-wal`, `-journal`) are not checked; `restrictFileAccess = false` still changes nothing for containment of `shell.*` calls |

**Review round.** A follow-up review of the fix pass found three major issues, all fixed: (1) socket leak from `mem::forget` on refused connections in the WebDriver/HTTP servers, replaced by a custom HTTP/1.1 layer that owns the sockets (L1, M8); (2) session-binding bypass through `evalWindow` and the `agent-*` label (any page could open an `agent-*` window or eval into one), fixed by tracking built-in chat windows by id, refusing `agent-*` ids in window commands and gating them in WebDriver behind a token (M2); (3) reserved names (`CLAUDE.md`, `.mcp.json`, ...) reachable through `db_*`, fixed by validation in `db.rs` (M3). H5 is still not fixed.

**Agent sessions round (2026-12).** Stored sessions, resume, attachments and `setConfigOption` were reviewed when they were added. Fixed:
- `setConfigOption` is an allowlist (model, thinking, permission-mode options; advertised ids only after the harness's first `config_option_update`), and mode values follow the `start()` permission-mode rules, also when they come in under a model or thinking option.
- `answerPermission` accepts only an option the pending request offered, and never one naming a refused permission mode (e.g. claude-code-acp's plan-exit `bypassPermissions`). Cancelling is always forwarded. At most 256 pending requests are tracked per session.
- Isolated runs get a per-session work dir (`dataPath/agent/work-isolated/<harness>/<session>`), so they cannot plant project files or hooks for a later unconfined run.
- Resume scrubs the sandbox-writable `sessions/<id>/config/` of symlinks, special files and hard-linked files before the unconfined provisioning writes there. Only one run per session id may exist at a time.
- On Unix, attachments are written through an `openat` `O_NOFOLLOW`/`O_EXCL` chain.

Open:
- Other platforms check each path component instead, which leaves a residual race on Windows.
- **B2**: agent-manager's ACP client serves `fs/read_text_file` / `fs/write_text_file` in the unconfined app process with only a lexical cwd check, and it always advertises the fs capability. A symlink planted by an isolated ACP run (claude-code-acp, codex-acp, opencode, copilot, grok, registry agents) can make the app read or write outside the sandbox. This needs an upstream switch: do not advertise fs for isolated runs, or resolve paths with an `openat` / `O_NOFOLLOW` walk.
- **B3**: registry ACP harnesses get their real config home read-write even when isolated (agent-manager by design), so a confined run can leave config that a later unconfined run loads.
- Mode switches the harness makes on its own (e.g. after plan exit) are not recorded to the sidecar. `resume` re-checks the stored mode anyway.

**Hosted-agent built-ins round (2026-12).** Hosted harnesses (Pattern 1) can now get the Pattern 2
built-in tools, from a new `[agent.security]` table (`hosted_tools.rs`,
`SecurityValidator::for_hosted_agent`). Reviewed when added:
- Deny-most: an absent table or unset key leaves every gate off, `allowDatabase` included (it
  defaults on in `[mcp.security]`). Always on: file tools confined to `dataPath` with reserved
  names refused, window geometry/screens, `log` (sanitised), `show_notification` (rate-limited),
  `get_settings`/`get_config` (relative paths, command subset without `env`). `requireAuth`,
  `allowAppTools` and `restrictFileAccess` are ignored (the last is forced true). Config only: page
  JS cannot read or widen it. Unit tests cover the defaults, listing per gate, refusals naming
  `[agent.security]`, `agent-*` refusal, and JS tools still listed alongside.
- `allowElementInteraction` needs no token here, but equals full app privilege: `eval_window` on
  `main` runs with `window.shell`, `shell.agent.*` included (start other harnesses, change config
  options, answer permissions for sessions `main` owns, register tools). `agent-*` windows stay
  untargetable and `navigate` keeps refusing `__app-ly__/` (the M4 controls), so the agent cannot
  drive the built-in chat directly. Logged on stderr at startup when on.
- isol8 does not bound the built-ins: they run in the unconfined app process. An isolated run
  with `allowElementInteraction` is effectively unconfined, and even the default file tools let an
  isolated run read and write `dataPath` outside its sandbox (reserved names, `agent/` included,
  stay refused, so it cannot plant harness config in its own or another run's work dir).
- **Open, depends on H5**: the in-process server is unauthenticated, so every built-in turned on
  in `[agent.security]` is reachable by any local process that finds the port while a session
  runs. With `allowElementInteraction` that is full app privilege for local processes, without
  the token Pattern 2 demands. Until H5 is fixed upstream, document it as for trusted single-user
  machines only.

**Informational items:** not addressed (no code change): `agent-*` windows listed as WebDriver
handles (now hidden without a token), `PATH` resolution of bare `program` names (docs now say to use absolute paths),
`cancel()` not stopping later AI tool dispatches, the Windows `shell.localhost` loopback-port
question (the new navigation guard compares the exact origin, but this was not tested), and the
breadth of `core:default`.

**Dependencies:** not addressed. `agent-manager`/`isol8` remain git dependencies on one account;
`rusqlite 0.32`'s bundled SQLite has not been checked against advisories; deprecated and
duplicated crates (`serde_yaml`, `tiny_http` (now only transitive, via agent-manager), `warp`, two `reqwest` versions) are unchanged;
`cargo audit` is still not run in CI.

**Not covered by the fix pass:** runtime and cross-platform testing, remote-iframe IPC, a review of
agent-manager/isol8 beyond the in-process MCP server, and build/signing/distribution.

---

## High

### H1 — SQLite `ATTACH` guard bypassed by non-literal filenames

**Where:** `src-tauri/src/db.rs:128`

```rust
if action != ffi::SQLITE_ATTACH || arg1.is_null() {
    return ffi::SQLITE_OK;
}
```

SQLite passes the filename to the authorizer only when it is a string literal; for a bound
parameter or an expression it passes NULL, and the guard allows NULL. Probe result:

```
ATTACH ? AS p                    -> (24, None, ...)
ATTACH (':mem'||'ory:') AS q     -> (24, None, ...)
ATTACH ':memory:' AS r           -> (24, ':memory:', ...)
```

**Attack:** `dbExecute("app.db", "ATTACH ?1 AS x", ["/any/path.db"])`, then `SELECT … FROM x.…`
or `CREATE TABLE x.…` on the cached connection. Available to app-content script, to the CLI, and
to external MCP clients through `db_query` / `db_execute` (`allowDatabase` defaults to true, and
the endpoint is tokenless by default).

**Outcome:** read any SQLite file the user can read; create or modify SQLite-format files
anywhere the user can write. The AGENTS.md statement that `db_*` cannot leave `dataPath` is
false. The existing test (`db.rs:452`) covers only literal filenames.

**Fix:** for `SQLITE_ATTACH`, deny when `arg1` is NULL; allow only a non-null `""` or
`:memory:`. Plain `VACUUM` keeps working because it attaches a literal `''`. Add tests for
`ATTACH ?1` and `ATTACH ('a'||'b')`. Setting `SQLITE_LIMIT_ATTACHED` to 0 is a second layer.

### H2 — `saveFile` + `openFile` executes code without `allowedCommands`

**Where:** `src-tauri/src/commands.rs:21-31` (`validate_filename`), `:98-142` (`open_path`),
`:155-160` (`shell_open_file`)

`validate_filename` rejects only `/`, `\`, `..` and NUL, so any extension and any shell
metacharacter is accepted. `shell_open_file` hands the file to the OS opener.

- **Windows, file association:** `saveFile("x.bat", "calc")` then `openFile("x.bat")` runs
  `cmd /C start "" <path>`, which executes the script. Same for `.cmd`, `.vbs`, `.js`, `.hta`.
- **Windows, command injection:** Rust quotes an argument only if it contains spaces or quotes.
  A file named `a&calc` is legal on NTFS and passes validation, giving
  `cmd /C start "" C:\…\a&calc`.
- **macOS (Plausible):** `open` on a `.terminal` plist runs its `CommandString` in Terminal.
  Not verified on current macOS.
- **Linux:** `xdg-open` behaviour depends on the desktop's associations; not analysed further.

**Outcome:** XSS in app contents becomes arbitrary code execution as the user, even with no
`[[allowedCommands]]`.

**Fix:** restrict `openFile` to an allowlist of inert document extensions (or deny executable and
script types). On Windows replace `cmd /C start` with `ShellExecuteW` or the `open` crate, which
is already a dependency.

### H3 — WebDriver has no Host/Origin check

**Where:** `src-tauri/src/webdriver.rs:1306-1309` (auth), `:1413-1462` (request loop), `:750`

- Without a token, `authorized` returns `true` unconditionally. A token is optional.
- The loop never inspects `Host` or `Origin`, and parses the body as JSON whatever the
  `Content-Type`.
- The "already running" error returns the live session id.

**Attack:** WebDriver enabled without a token. The user visits `http://evil.example:4444/` in
their normal browser and the name is rebound to `127.0.0.1`. The page is now same-origin with the
endpoint: it creates or learns a session and posts `execute/sync` with a script that uses
`window.shell`.

**Limits:** a plain cross-origin page cannot read responses (no CORS headers are sent), though it
can blind-POST to `/session` and occupy the single session slot. A token defeats rebinding.

**Fix:** apply the `/mcp` checks before auth: reject a non-loopback `Host` when bound to
loopback, reject a non-loopback `Origin`, require `Content-Type: application/json`. Remove the
session id from the error message.

### H4 — WebDriver on a non-loopback host without a token only warns

**Where:** `src-tauri/src/webdriver.rs:1386-1395`

With `[webdriver] host = "0.0.0.0"` (or `--webdriver-host`) and no token, the server logs a
warning and starts. Anyone on the network gets execute-script. The MCP server refuses to start
in the same situation.

**Fix:** refuse to start. Related, Low: `--webdriver-token` and `--mcp-token` are visible in
`ps`; accept the token from an environment variable or file.

### H5 — Pattern 1 in-process MCP server has no authentication

**Where:** `agent-manager` `src/mcp/server.rs:66`, `:101-134` (pinned checkout); wired in
`src-tauri/src/agent/session.rs:492-495`

The server binds `127.0.0.1:0` and `handle_request` dispatches any body it receives. It does not
look at path, method, `Origin`, `Host`, `Content-Type` or a token. The body read is unbounded and
requests are served one at a time.

**Attack:**

- **Local process (Confirmed):** while a hosted session is alive, any local process that finds
  the port can call every `shell.tools` handler and read JS resources. This bypasses
  `allowAppTools`, `token` and `requireAuth`, and works with no `[mcp]` table at all.
- **Browser (Plausible):** a `no-cors` POST is a simple request, so tool side effects would run
  blind; with DNS rebinding the responses become readable. Unverified: discovering the random
  port from a page, and browser local-network permission prompts.
- **DoS:** a stalled body blocks the harness's tools.

**Fix (in agent-manager):** a random per-run bearer token placed in the injected server headers
and compared in constant time; `POST` with `application/json` only; reject any `Origin` and any
non-loopback `Host`; cap the body and add a read timeout.

### H6 — Page JS chooses the harness binary and environment

**Where:** `src-tauri/src/agent/commands.rs:121-135`, `session.rs:301-317`, `:510-519`

`shell_agent_setup_harness` checks only that the *name* is allowed. `setup_harness` then inserts
the JS entry over any config entry of the same name, and at start:

```rust
if let Some(executable) = &entry.executable {
    provisioned.launch.program = executable.clone();
}
```

JS-supplied env keys likewise replace the provisioned ones.

**Attack:** any script in `main` or an `agent-*` window calls
`shell.agent.setupHarness({ name: "claude", executable: "/any/binary", env: {…} })` and then
`shell.agent.start({ harness: "claude" })`. The shell spawns that binary. `allowedHarnesses`
does not bound it. Env alone can also redirect a legitimate harness (for example its config
directory); that end-to-end chain was not verified.

**Why it matters:** the shell's rule for subprocesses is that `program`, `cwd` and `env` come
only from config, never from JS. With `[agent]` enabled that rule no longer holds, so XSS in app
contents is arbitrary execution.

**Fix:** remove `executable` and `env` from the JS `setupHarness`, or gate them behind an
explicit config opt-in (default off). Never let a JS entry replace a config entry.

---

## Medium

### M1 — `[agent] isolate` can be turned off from JS

**Where:** `src-tauri/src/agent/session.rs:125-137`, `commands.rs:269`

`resolve_isolation` lets the request win: `IsolateRequest::Off` yields `Isolation::None`, and a
caller-named profile replaces the configured one. AGENTS.md describes `isolate` as the profile
"to confine every run in". `setupHarness({ nativeConfig: true })` also gives an isolated run
write access to the real `~/.claude` / `~/.codex` (`session.rs:205-211`).

**Fix:** treat a configured `isolate` as a floor; ignore `false` and other profile names unless
config opts in. Honour `nativeConfig = true` on isolated runs only from config entries.

### M2 — Unattended permission modes and unbound permission answers

**Where:** `session.rs:163-185`, `:641-661`; `commands.rs:270-273`, `:324-335`

- `accepted_permission_mode` accepts any mode the harness lists. Codex lists
  `danger-full-access`; Claude lists a skip-all-prompts mode (possibly inert in `-p` mode, hence
  Plausible there).
- `shell_agent_answer_permission` takes only a session id and request id. Events are emitted to
  every privileged window and session ids are listable, so any page script can answer prompts
  for a session the user started in the chat window.

**Outcome:** the permission prompt is not a boundary against app-content script.

**Fix:** make unattended modes opt-in through config (for example
`[agent] allowedPermissionModes`). Record the starting window on the session and accept `send`,
`answerPermission` and `stop` only from it or from `agent-*` windows.

### M3 — `dataPath` is shared between Pattern 2 writes and the hosted harness

**Where:** `src-tauri/src/agent/mcp_service.rs:1144-1169` (`write_file`, not gated),
`session.rs:437` (`cwd = data_root`), `src-tauri/ui/agent-chat.html:520`, `:955-961`,
`:1085-1142`

Needs both `[mcp]` and `[agent]`. An MCP client with only the default tools writes:

- `agent-chat-settings.json` with attacker `instructions`, a permissive `permissionMode` and
  `isolate: false`. The chat pre-fills from it, and the next Start uses those values.
- `CLAUDE.md` / `AGENTS.md` in `dataPath`, which the harness loads from its cwd.
- `opencode.json` with a local MCP command (Plausible; cwd config merge not verified).

**Fix:** run harnesses in a dedicated subdirectory (`dataPath/agent/work/<id>`; file tools cannot
reach subdirectories). Store chat settings under `dataPath/agent/` and do not silently restore
`permissionMode`, `isolate: false` or `instructions`. Refuse the reserved names in Pattern 2
file tools.

### M4 — Page tools reach the agent API despite the `agent-*` exclusion

**Where:** `mcp_service.rs:62-65`, `:987-999`, `:1050-1069`

`eval_window` on `main` runs with the full `window.shell`, including `shell.agent.*`. `navigate`
has no URL restriction, so `main` can be sent to `shell://localhost/__app-ly__/agent-chat` and
driven there. With `allowElementInteraction = true` and `[agent]`, an MCP client therefore gets
H6, M1 and M2. The docs do say the gate equals full app privilege; the code comment claiming the
prefix check keeps clients from steering the harness is wrong.

**Fix:** refuse `allowElementInteraction` without a token. Restrict `navigate` to `shell://`
paths outside `__app-ly__/` (plus http(s) if intended).

### M5 — Auth callback matched by substring on an unvalidated `sid`

**Where:** `src-tauri/src/auth.rs:149-163`

```rust
if key.contains(&format!("sid={}", sid)) {
```

`sid` comes from the request and is not checked for length or equality. An empty `sid` matches
every pending flow. Method and path are ignored.

**Attack:** during a pending flow (120 s by default), a web page or local process requests
`http://127.0.0.1:<port>/x?sid=&authCode=ATTACKER`. `authViaBrowser()` resolves with the
attacker's code: login CSRF into the attacker's account. `?sid=&error=x` aborts the flow. A page
has to scan the ephemeral port range to find the listener.

**Fix:** key pending flows by the sid and look up exactly, requiring the full-length hex value.
Require `GET` on the callback path. Generate the sid from a CSPRNG instead of `RandomState`
(`:41-45`).

### M6 — `authViaBrowser` passes an unvalidated URL to the OS opener

**Where:** `src-tauri/src/auth.rs:242-248`

`open::that(&browser_url)` runs with no scheme check, although the docs say `authUrl` is
http(s). Page script can pass `file:///…#` or a custom scheme; the appended `?returnUrl=` lands
in the fragment. A non-loopback `returnUrl` is not rejected either, though `js-api.md` lists it
as an error. Unverified: that the OS actually launches such targets.

**Fix:** parse the URL and require `http` or `https`; require a loopback `returnUrl` host.

### M7 — WebSocket server accepts any Origin

**Where:** `src-tauri/src/server.rs:258`, `:279-283`

`tungstenite::accept(stream)` is used with no header callback, and the connection event carries
only an id. WebSockets are not subject to the same-origin policy, so any page in the user's
browser can connect to an app's `wsStart` port, send into `onWsMessage`, and receive what the
app sends. The app cannot filter because it never sees the origin.

**Fix:** use `accept_hdr`, reject non-loopback origins by default with an `allowedOrigins`
option, and include `origin` and `path` in the connection event.

### M8 — `httpStop()` / `wsStop()` do not stop the listeners

**Where:** `src-tauri/src/server.rs:98`, `:183-188`, `:223`, `:375-380`

Stop only drops the sender (`shutdown_tx.take()`); nothing ever sends on it. The loops test
`shutdown_rx.try_recv().is_ok()`, and a dropped sender yields `Err(Disconnected)`. The thread
keeps accepting and the port stays bound until the process exits. `auth.rs:132-135` handles
`Disconnected` correctly.

**Fix:** break on `Ok(()) | Err(TryRecvError::Disconnected)` and clear pending requests and
connections on stop.

### M9 — `app-ly ai` gives the model every allowed command with no confirmation

**Where:** `src-tauri/src/cli.rs:774-804`, `:817-828`

The CLI bridge exposes all `[[allowedCommands]]` as tools and runs calls immediately, feeding
output back so calls can chain. With untrusted text in the prompt (`curl … | app-ly ai -`),
injected instructions run programs. Arguments still pass `validate_args`, but an entry with
neither `args` nor `extraArgs` is unrestricted. The GUI path is sound: there the model reaches
only the handlers the page passed in `options.tools`.

**Fix:** make tools opt-in (`--tool name`), or confirm each call on a TTY. At minimum exclude
entries with unrestricted arguments and cap the call count.

### M10 — `[settings]` and `.env` values are injected into remote pages

**Where:** `src-tauri/src/lib.rs:69-78`, `:489-501`; `config.rs:292-298`;
`agent/agent_window.rs:120-131`

The init script inlines `window.__SHELL_SETTINGS__`, which merges `.env` (described in the code
as the local-secrets use case). The main window has no navigation guard, so a plain link or
`location = …` moves it to a remote origin; `shell.agent.openWindow({ url })` accepts any URL and
uses the same init script. The remote page cannot invoke commands, but it reads the settings
object. Unverified: that the init script runs on remote main-frame documents (documented wry
behaviour, not run-tested).

**Fix:** add `on_navigation` to main and agent windows allowing only the shell origin, routing
other URLs to the popup policy. Make the init script return early off the shell origin. Better:
serve settings through a command.

### M11 — No effective CSP on `shell://` pages

**Where:** `src-tauri/src/lib.rs:195-199`; `src-tauri/tauri.conf.json` (`"csp": "unsafe-eval"`)

`serve_shell_request` sets only `Content-Type`, and the configured value is a bare keyword with
no directive, so it restricts nothing. Any HTML injection in app contents becomes full
`window.shell` access: all `dataPath` files and databases, keychain items under the prefix, the
clipboard, unrestricted `shell.fetch`, `evalWindow` into every child window, every allowed
command, and the agent API. This is what turns H1, H2 and H6 into consequences of a single XSS.

**Fix:** send a `Content-Security-Policy` header from the protocol handler, for example
`default-src 'self' shell:; script-src 'self'; object-src 'none'; base-uri 'none'`, with an
`app.toml` setting to relax it. Add `X-Content-Type-Options: nosniff`.

### M12 — The popup prompt is answered by the untrusted page (Windows/Linux)

**Where:** `src-tauri/src/commands.rs:1182-1185`, `:1262-1275`

With Allow Popups unticked, the shell evals `window.confirm(…)` in the window that requested the
popup. That page can redefine `confirm` or forge the eval result. Every popup is auto-approved;
the numeric caps still hold. macOS uses a native dialog and is unaffected.

**Fix:** use a native dialog everywhere, or prompt in the main window.

### M13 — A sibling `app.toml` overrides the bundled one

**Where:** `src-tauri/src/config.rs:507-533`, `src-tauri/src/paths.rs:10-44`

Release order in code is `--config`, then the folder containing the `.app` (or the exe), then the
bundled resource. AGENTS.md lists the bundled file first. A release build does not read
`./app.toml` from the working directory; only debug builds do.

**Attack:** the app sits in a user-writable folder such as `~/Downloads`. Something drops an
`app.toml` and an HTML file there; the next launch loads the attacker's contents and
`allowedCommands` under the app's identity. macOS translocation prevents this for quarantined
bundles, not for locally built ones or for portable Windows/Linux executables.

**Fix:** correct the documented order. Consider honouring the sibling file only when the bundled
config opts in, or not letting it widen `allowedCommands`, `[webdriver]`, `[mcp]` or `[agent]`.

---

## Low findings

| ID | Finding | Where | Fix |
|---|---|---|---|
| L1 | Unbounded request bodies and no read timeouts on the WebDriver, JS HTTP, WebSocket and auth listeners; unanswered JS HTTP requests are kept forever; no WebSocket connection cap | `webdriver.rs:1431`, `server.rs:113-123`, `:235`, `:258`, `auth.rs:88` | `take(limit)`, read timeouts, caps, expiry |
| L2 | Spawned children are not killed on app exit; timeout and `kill` reach only the direct child; `run()` output is unbounded; `shell_process_write` does a blocking write while holding the process map lock; `timeoutMs` in config is a default that JS can raise or clear | `process.rs:215`, `:266-270`, `:291-307`, `:526-537`, `:629` | Kill on `RunEvent::Exit`, use process groups, cap output, write outside the lock, optional `maxTimeoutMs` |
| L3 | The documented allowlist example lets extras start with `-`, so `git diff --no-index <file> /dev/null`-style option injection passes validation (git's acceptance not verified) | AGENTS.md, `app.toml.example`, `process.rs:130-173` | Use `^[\w.][\w./-]*$` in the example; consider an auto-inserted `--` |
| L4 | Clipboard staging uses a predictable `temp_dir()/app-ly-clipboard-<pid>`, follows a pre-planted symlink, leaves files world-readable, and never cleans up; on Windows `C:name` is not re-checked after the join (Plausible) | `transfer.rs:271`, `:291-309` | Random 0700 directory, refuse symlinks, `starts_with` re-check, delete on exit |
| L5 | `shell_toggle_devtools` has no `showDevMenu` check in Rust; the `devtools` feature compiles the inspector into every release window | `commands.rs:607-615`, `Cargo.toml:24` | Check the setting in Rust |
| L6 | `keychainPrefix` is a namespace, not a boundary: every deployment without a prefix shares `app-ly/`, and all deployments are the same signed binary. An empty prefix removes namespacing. Each call prints prefix and service to stdout | `keyring.rs:8-14`, `:24-27` | Per-deployment default prefix, reject empty, drop the `println!` |
| L7 | `shell.fetch` has no private-address filter, timeout or body cap (scheme check is sound). By design, but it is an SSRF primitive under XSS | `commands.rs:462-467`, `:508-511` | Optional host allowlist in `app.toml`; default timeouts and cap |
| L8 | `shell_agent_window_close` closes any window, including `main` | `agent/commands.rs:383-390`, `agent_window.rs:86-94` | Require the id to be a tracked agent window |
| L9 | `/mcp` parses up to 16 MB of JSON before auth and has no batch cap; `show_notification` and `log` are not gated; `get_settings` / `get_config` / `list_files` return absolute paths | `mcp_server.rs:334-370`, `mcp_service.rs:1440-1474` | Authenticate first, cap batches, gate notifications |
| L10 | Harness `env` (API keys) is returned to page JS and printed by `app-ly info --json` | `agent/commands.rs:105-108`, `cli.rs:647-650` | Redact values |
| L11 | With `contents` set to an HTML file, the web root is its parent directory, so the page can fetch `shell://localhost/app.toml` (tokens, command env) and `.env` when they sit beside it | `paths.rs:93-103` | Deny `app.toml` and dot-files in the handler, or document |
| L12 | File containment is lexical: a symlink inside `dataPath` is followed by file tools and SQLite. `restrictFileAccess = false` changes nothing in practice. `shell_log` writes unsanitised text with no size limit | `security.rs:288-299`, `db.rs:97-104`, `commands.rs:170` | Document or canonicalise; sanitise log lines |

Informational:

- WebDriver lists `agent-*` windows as handles (`webdriver.rs:563`); MCP page tools exclude them.
- Bare `program` names resolve through `PATH` at each spawn. Use absolute paths in production
  configs.
- `cancel()` on an AI request does not stop later tool dispatches (`ai.rs:546-576`).
- On Windows, Tauri treats `http(s)://shell.localhost[:port]` as local. If `main` reached a
  listener on a loopback port under that name it would get the full capability (Plausible; the
  navigation guard in M10 closes it if it compares the port).
- `core:default` on main and agent windows is broader than `window.shell` needs.

## Dependencies

- **`agent-manager`** is a git dependency on a personal monorepo, pinned to a commit SHA, and
  pulls **`isol8`** the same way. Pinning is correct. The sandbox and the process launcher rest
  on those two repositories and one GitHub account; there is no crates.io release.
- `Cargo.lock` changes for the agent work are uncommitted.
- `rusqlite 0.32` bundles an older SQLite, and `db_*` hands arbitrary SQL to MCP clients. Check
  the bundled version against SQLite advisories and consider upgrading.
- `serde_yaml 0.9` is deprecated (transitive). `tiny_http 0.12` is lightly maintained and is the
  server in H3 and H5. `warp 0.3` keeps a hyper 0.14 stack beside hyper 1. `reqwest` is present
  in two versions.
- Run `cargo audit` in CI; it was not available for this review.

## Checked and found sound

- **Capability scoping.** `default` covers `main` and `agent-*` on local origins only.
  `shell-window-*` windows hold only `shell_eval_result`, get no `window.shell`, and cannot call
  agent commands or receive agent events. Eval request ids are unguessable and single-use.
- **`shell://` handler.** Paths are canonicalised and checked against the canonical root;
  encoded `..` is not decoded; symlinks out of `contents` are refused; `__app-ly__/` cannot be
  shadowed.
- **Data files.** `saveFile` / `readFile` / delete / rename are confined to the top level of
  `dataPath`, including the Windows `C:name` case. Database names get the same validation;
  literal `ATTACH` and `VACUUM INTO` are denied; extension loading is off.
- **Windows and popups.** `openWindow` and New Window accept only http(s). Child navigation
  refuses `shell`, `tauri`, `asset`, `file` and the `*.localhost` forms. Popup caps use an atomic
  reservation. macOS dialogs pass the URL as an argument, not script text.
- **Clipboard and file drop.** No paths reach JS; bodies are capped at 8 MiB; drop events go to
  `main` only.
- **Listeners.** JS HTTP, WebSocket and auth listeners hard-code `127.0.0.1`. The WebDriver
  token compare is constant-time and runs before the body read. WebDriver emits no CORS headers,
  and harness script values are JSON-encoded.
- **Subprocess allowlist.** Patterns compile as `^(?:P)$` with no multiline mode, so a trailing
  newline does not pass. Extra arguments without `extraArgs` are rejected; `maxArgs` has no
  off-by-one. JS supplies only name, args, timeout and stdin. No shell is involved.
- **Pattern 2 front door.** Origin parsing refuses `null`, userinfo, `localhost.evil.com` and
  `127.0.0.1.evil.com`; Host is checked on loopback binds; 415 without JSON; browser checks run
  before auth; GET/DELETE return 405; `/health` is status only. Token compare is constant-time;
  `requireAuth` without a token denies all; a non-loopback bind without a token refuses to
  start; headless always binds loopback.
- **Pattern 2 tools.** Every built-in is gated at call time, not only in `tools/list`.
  `http_fetch` normalises IP literals, resolves through a public-only resolver that reqwest then
  connects to (no check-then-connect gap), rechecks every redirect, and enforces the 10 MB cap on
  streamed chunks. Commands are limited to the intersection of the two allowlists and still pass
  `validate_args`; `env` is never returned. The `app-ly agent` gateway can only be narrowed.
- **Tool registry.** Per-window ownership, targeted delivery and cleanup on navigation hold.
- **Chat UI.** Agent text, tool output, logs and permission options are rendered through
  `textContent`. No `innerHTML` sink, markdown renderer, link handling or external script.
- **AI.** Schema translation has no panicking paths; the GUI tool bridge waits are bounded and
  call ids are unguessable.

## Not covered

- Runtime testing on any platform; all Windows and Linux findings are from reading.
- IPC from a remote iframe inside the main window, and `shell://` subresource loads from a
  remote child-window page.
- A full review of `agent-manager` and `isol8` beyond the in-process MCP server, the harness
  mode lists and the launch path.
- Build, signing, notarisation and update distribution.

## Suggested order of work

1. **H1** — one-line guard change plus tests.
2. **H3, H4** — port the `/mcp` request checks to WebDriver; refuse non-loopback without a token.
3. **H6, M1, M2** — decide what page JS may control in `[agent]`; make executable, env,
   unisolated runs and unattended modes config opt-ins.
4. **H2** — extension allowlist for `openFile`; drop `cmd /C start`.
5. **H5** — token and request checks in agent-manager's in-process server.
6. **M11, M10** — CSP header and navigation guard; these shrink the blast radius of every
   content-compromise finding.
7. **M3, M4** — separate the harness working directory and chat settings from `dataPath`.
8. **M5, M6, M7, M8** — auth callback and server fixes; all small.
9. **M9, M12, M13**, then the Low table.
10. Correct AGENTS.md: config discovery order, the `db_*` confinement claim (until H1 is fixed),
    the `isolate` description, and the allowlist example.
