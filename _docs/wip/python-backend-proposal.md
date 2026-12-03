# Proposal: optional Python backend (embedded uv + MCP over stdio)

Status: **draft** · Date: 2026-12-02 · Target: `app-ly` shell (Tauri, currently v0.29.0)

## 1. Summary

Add an **optional** Python backend to the shell. An app author drops a standard
[uv project](https://docs.astral.sh/uv/) next to `app.toml`, names a bootstrap file in config,
and writes business logic in Python. The frontend stays plain HTML/JS and calls Python as if it
were local functions:

```js
await shell.py.invoice_total(items, 0.22);           // JS Proxy
await shell.py.invoke("invoice_total", items, 0.22); // explicit form
shell.py._meta.tools.invoice_total.params;           // reflection
```

Key decisions (from the brief):

| # | Decision |
|---|----------|
| 1 | `uv` is **embedded in the executable** and manages the backend's dependencies. |
| 2 | Python itself lives in a **common directory shared by every app-ly app**, *or* the **system Python** is used, selectable in `app.toml`. |
| 3 | Backend folder + bootstrap file are **declared in `app.toml`** and follow **uv project conventions** (`pyproject.toml`, `uv.lock`, `.python-version`). |
| 4 | Shell ⇄ backend talk **MCP (v2) over stdio**. |
| 5 | Communication is **bidirectional**: calls (JS → Python) and subscriptions/notifications (Python → JS). |
| 6 | JS API: `shell.py.<fn>(...)` via `Proxy`, `shell.py.invoke(name, ...)`, and reflection via `shell.py._meta`. |

The feature is off unless `[python]` is present in `app.toml`. Apps that don't use it pay nothing at
runtime (see §11 for the binary-size question).

## 2. Goals and non-goals

**Goals**

- Business logic in Python, UI in JS, in a single distributable folder (`app-ly` executable + `app.toml` + `contents/` + `backend/`).
- Dependencies handled by uv from a lockfile; no manual `pip`, no Python install by the end user.
- One shared Python/uv/cache location so ten apps don't download ten Pythons.
- Standard protocol (MCP), so the backend is debuggable with stock tools (MCP Inspector) and its tools can later be handed to `shell.ai`.
- Dev loop with hot reload.

**Non-goals (this proposal)**

- Embedding an interpreter in-process (RustPython) — rejected in §13.
- Exposing a network API; there are no listening ports.
- Sandboxing the Python code. It is **trusted app code running with the user's privileges**. The security boundary is "which tools JS may call" (§10).
- Replacing `[[allowedCommands]]`; it stays as is.

## 3. Architecture

```
┌──────────────────────── webview (contents/) ───────────────────────┐
│  shell.py.fn(...) / invoke / subscribe / on / _meta                │
└───────────────▲──────────────────────────────┬─────────────────────┘
                │ Tauri events                 │ Tauri invoke (shell_py_*)
┌───────────────┴──────────────────────────────▼─────────────────────┐
│ shell (Rust): py.rs                                                │
│  ├─ Resolver   : find/extract uv, find/install Python              │
│  ├─ Syncer     : `uv sync` (progress → events)                     │
│  ├─ Supervisor : spawn, restart, kill tree, stderr ring buffer     │
│  ├─ MCP client : tools/call, lists, subscriptions, notifications   │
│  └─ Watcher    : dev hot reload                                    │
└───────────────▲──────────────────────────────┬─────────────────────┘
                │ stdout (JSON-RPC, 1 msg/line)│ stdin
┌───────────────┴──────────────────────────────▼─────────────────────┐
│ uv run --no-sync <entry>   →   python  →  MCP server (user code)   │
└────────────────────────────────────────────────────────────────────┘
```

New Rust module `src-tauri/src/py.rs` (supervision may reuse parts of `process.rs`: spawn,
deadlines, kill). New Tauri commands go into `permissions/shell.toml` (required, otherwise the
frontend `invoke` is silently denied):
`shell_py_call`, `shell_py_meta`, `shell_py_subscribe`, `shell_py_unsubscribe`,
`shell_py_status`, `shell_py_restart`, `shell_py_logs`.
Events reach JS through a single channel, e.g. `shell://py-event`.

## 4. Configuration (`app.toml`)

```toml
[python]
enabled      = true
project      = "backend"        # uv project dir, relative to app.toml (pyproject.toml + uv.lock live here)
entry        = "main.py"        # bootstrap file, relative to `project`; it starts the MCP server
autostart    = true             # false = start lazily on first shell.py use
hotReload    = "auto"           # "auto" (dev builds / showDevMenu only) | true | false
restart      = "on-failure"     # "never" | "on-failure" | "always" (with backoff)
callTimeoutMs = 60000           # default per-call deadline; overridable per call

[python.uv]
source  = "embedded"            # "embedded" | "system" (PATH) | "path"
path    = ""                    # used when source = "path"
mode    = "auto"                # "locked" (release default) | "frozen" | "auto" (dev default: may update uv.lock)
offline = false

[python.interpreter]
prefer  = "managed"             # managed | system | only-managed | only-system  (→ uv python preference)
version = ""                    # empty = .python-version / requires-python from pyproject
path    = ""                    # explicit interpreter executable; overrides `prefer`

[python.paths]
home = "shared"                 # "shared" = common per-user dir | "app" = under dataPath | "<path>"
venv = "app"                    # "app" = <dataPath>/.venv | "shared" = <home>/envs/<app-id> | "<path>"

[python.env]                    # extra environment for the backend process (config only, never from JS)
MYAPP_MODE = "prod"

[python.expose]                 # which MCP tools JS may call (regex, implicitly anchored)
allow = [".*"]
deny  = ["^_.*"]
```

Rules, consistent with the rest of the shell: all paths are relative to the directory containing
`app.toml`; `program`/`cwd`/`env` can only come from config, never from JS; unknown keys are ignored.

### Mapping to uv

| Setting | uv behaviour (to be confirmed in the spike, §14) |
|---------|--------------------------------------------------|
| `interpreter.prefer` | `--python-preference` (`only-managed`, `managed`, `system`, `only-system`) |
| `interpreter.path` | `--python <path>` |
| `interpreter.version` | `--python <spec>` or `.python-version` |
| `paths.home` | `UV_PYTHON_INSTALL_DIR`, `UV_CACHE_DIR` set under the shared home |
| `paths.venv` | `UV_PROJECT_ENVIRONMENT` |
| `uv.mode = locked / frozen` | `uv sync --locked` / `--frozen` |
| `uv.offline` | `--offline` (and no Python downloads when combined with `only-system`) |
| always | `--no-config` (ignore the user's global uv config so behaviour is reproducible) |

## 5. Embedded uv and the shared home

### 5.1 Embedding

- The `uv` binary for each target is embedded at build time (`include_bytes!`, compressed, e.g. zstd) behind a Cargo feature `python-embed-uv`.
- A `build.rs` step fetches the **pinned** uv release for the target triple, **verifies its SHA-256**, and caches it. Dev builds can leave the feature off and use `uv.source = "system"`.
- At first use the shell extracts it to `<home>/uv/<uv-version>/uv[.exe]` using a lock file and an atomic rename, then verifies the hash again. The version in the path lets apps built with different shell versions coexist.
- Size impact is **tens of MB per platform** (to be measured). Compression helps, but it is a real cost on the plain-exe Windows release.

### 5.2 Shared home

| Platform | Default `home` |
|----------|----------------|
| macOS | `~/Library/Application Support/app-ly/` |
| Windows | `%LOCALAPPDATA%\app-ly\` |
| Linux | `$XDG_DATA_HOME/app-ly/` (`~/.local/share/app-ly/`) |

```
<home>/
├── uv/<uv-version>/uv          # extracted, hash-verified
├── python/                     # UV_PYTHON_INSTALL_DIR: managed interpreters, shared by all apps
├── cache/                      # UV_CACHE_DIR: wheels/sdists, shared by all apps
└── envs/<app-id>/              # optional shared venvs (paths.venv = "shared")
```

- **Default venv is per app** (`<dataPath>/.venv`): apps stay self-contained and movable, and nothing is ever written inside a signed `.app` bundle.
- **Sharing the interpreter and cache** is where the disk and bandwidth savings are; venvs are cheap (uv links from the cache).
- Concurrency: several apps may start at once. Our own lock covers uv extraction; uv's own locking is expected to serialize cache/interpreter installs (to verify).
- `app-ly py gc` prunes old uv versions, unused interpreters and orphaned envs.

### 5.3 System Python

With `prefer = "system"` / `"only-system"` (or `interpreter.path`), uv uses an interpreter found on the machine and downloads nothing. This suits locked-down or offline environments. `only-system` + `offline = true` guarantees no network access at all, provided all wheels are already in the cache or vendored.

## 6. Backend project layout

Standard uv project, nothing proprietary:

```
myapp/
├── app-ly(.exe) | app-ly.app
├── app.toml
├── contents/                 # JS UI
└── backend/                  # [python].project
    ├── pyproject.toml        # requires-python, dependencies (including the MCP SDK)
    ├── uv.lock               # committed; release runs `uv sync --locked`
    ├── .python-version
    ├── main.py               # [python].entry  (bootstrap)
    └── src/myapp/…           # the author's modules
```

Bootstrap example (`main.py`; SDK names follow the v2 docs and must be confirmed in the spike):

```python
from mcp.server.mcpserver import Context, MCPServer

mcp = MCPServer("myapp")

@mcp.tool()
def invoice_total(items: list[dict], vat: float = 0.22) -> float:
    """Gross total for a list of {qty, price} items."""
    return round(sum(i["qty"] * i["price"] for i in items) * (1 + vat), 2)

@mcp.tool()
async def rebuild_report(year: int, ctx: Context) -> str:
    await ctx.report_progress(0.5, 1.0, "aggregating")
    ...
    await ctx.notify_resource_updated("report://current")
    return "ok"

@mcp.resource("report://current")
def current_report() -> str: ...

if __name__ == "__main__":
    mcp.run("stdio")
```

The shell **never injects code into the backend**: the author owns the bootstrap and depends on the
MCP SDK like any other library (pinned in `uv.lock`). A scaffold command (`app-ly py init`) writes a
working `pyproject.toml` + `main.py`.

## 7. Lifecycle

```
disabled → resolving-uv → resolving-python → syncing → starting → ready
                                                         ↑            │
                                          restarting ←───┴── failed ←─┘
```

1. **Resolve uv** (embedded → extract/verify; system → `PATH`; path → given).
2. **Resolve Python** according to `[python.interpreter]` (uv installs a managed one into the shared `python/` dir when allowed).
3. **Sync** deps: `uv sync --locked|--frozen` with `UV_PROJECT_ENVIRONMENT` etc. uv's stderr is streamed as `py:status` events (phase + log lines) so the page can show first-run progress.
4. **Start**: `uv run --no-sync <entry>` with cwd = project dir, `PYTHONUNBUFFERED=1`, `PYTHONUTF8=1`, plus `[python.env]`. Then the MCP handshake and initial `tools/list`, `resources/list`.
5. **Run**: supervisor restarts per policy (exponential backoff, cap), stderr goes to a ring buffer (`shell.py.logs`, dev console).
6. **Stop**: on app exit, close stdin, wait briefly, then kill the **whole process tree** (uv spawns Python; on Windows use a Job Object). No orphans, which `process.rs` does not guarantee today.

Hot reload (dev only): watch `project/**/*.py`, `pyproject.toml`, `uv.lock` (debounced). Source change → restart worker. Dependency change → re-sync, then restart. After restart the shell re-lists tools, re-establishes subscriptions, emits `py:restarted`; in-flight calls fail with a typed `ShellPyRestarted` error. State inside the Python process is lost by design; apps that need continuity should use snapshot + resubscribe (§9).

## 8. Protocol: MCP over stdio

Transport is newline-delimited JSON-RPC over the child's stdin/stdout; nothing else may be written to
stdout (backend logging goes to stderr). Target: **spec revision 2026-07-28 and the Python SDK v2**.

### 8.1 Who can say what

| Need | Direction | MCP mechanism |
|------|-----------|---------------|
| Call a function | JS → Py | `tools/call` |
| Discover functions/params/types | JS → Py | `tools/list` (`inputSchema`, `outputSchema`, `annotations`) |
| Read data | JS → Py | `resources/read`, `resources/list`, templates |
| Progress of a call | Py → JS | `notifications/progress` (via `progressToken`) |
| Events / logs | Py → JS | `notifications/message` (`logger` = topic) |
| "This data changed" | Py → JS | resource subscriptions (`subscriptions/listen`, `notifications/resources/updated`) |
| "Function list changed" | Py → JS | `notifications/tools/list_changed` → `_meta` refresh |
| Cancel a call | JS → Py | `notifications/cancelled` |
| Ask the on-device model | Py → shell | sampling → `shell.ai` (proposed mapping) |
| Ask the user (native dialog) | Py → shell | elicitation (proposed mapping) |
| Folders the backend may use | Py → shell | roots (`dataPath`, allowed dirs) |
| db / fetch / keychain / notify | Py → shell | **not available in plain MCP over stdio**, see 8.2 |

### 8.2 The honest limitation of "bidirectional"

The current spec says the server **must not write JSON-RPC requests to stdout**; server-to-client
interaction goes through input-required replies. So Python cannot call arbitrary shell services
mid-function over the same pipe. Options, in order of preference:

1. **Don't need it.** CPython has `sqlite3`, `httpx`, and file access; the shell passes `dataPath` as an env var. Most backends need nothing else.
2. **Use the client features** that do exist: sampling → `shell.ai`, elicitation → native prompt, roots → allowed folders.
3. **Phase 3, only if proven necessary:** the shell hosts a small second MCP server (secrets, notify, db) on a side channel (named pipe / Unix socket, path passed via env), and the backend connects to it as an MCP *client*. Standard protocol, no custom RPC, but more moving parts.

### 8.3 Rust client

Preferred: the official `rmcp` crate (has a child-process stdio client). **Unverified:** whether it
already supports the 2026-07-28 revision and `subscriptions/listen`. Fallback: a minimal in-house
client over our own spawn code; the subset needed is small (initialize/handshake, `tools/list`,
`tools/call`, `resources/*`, `subscriptions/listen`, a few notifications). The shell's JS API (§9)
hides this choice.

## 9. JavaScript API

### 9.1 Calling

```js
// Proxy: positional arguments, mapped to parameter names via the tool's inputSchema
await shell.py.invoice_total(items, 0.22);
await shell.py.invoiceTotal(items, 0.22);      // camelCase alias for snake_case tools

// Explicit
await shell.py.invoke("invoice_total", items, 0.22);

// Named arguments
await shell.py.invoice_total.named({ items, vat: 0.22 });
await shell.py.invoke.named("invoice_total", { items, vat: 0.22 });

// Per-call options (timeout, cancellation, progress)
await shell.py.withOptions({ timeoutMs: 5000, signal, onProgress: p => bar.value = p.pct })
              .rebuild_report(2026);

// Streaming-style view of one call: progress events then the final value
for await (const ev of shell.py.rebuild_report.stream(2026)) { /* {type:"progress"|"result", ...} */ }
```

Semantics:

- **Positional → named**: arguments map in the order of `inputSchema.properties` (Python parameter order). Missing optional params are omitted so Python defaults apply; too many arguments or a missing required one throws before anything is sent.
- **Results**: `structuredContent` if present, else the JSON-parsed text content. `isError` becomes a thrown `ShellPyError { code, name, message, data, traceback? }` (traceback in dev only).
- **Reserved names** on `shell.py`: `invoke`, `withOptions`, `on`, `subscribe`, `ready`, `status`, `restart`, `logs`, `_meta`. A tool with a reserved name is still reachable through `invoke`.
- **Proxy details that matter**: `then` returns `undefined` (so `await shell.py` or returning it from an async function doesn't treat it as a thenable); unknown names fail **at call time** with a clear error, not at property access, because metadata loads asynchronously; `has`/`ownKeys` reflect the known tools once ready, which gives console autocompletion.
- `await shell.py.ready` resolves when the backend is connected and the initial lists are loaded.

### 9.2 Reflection: `shell.py._meta`

A synchronous snapshot, empty until `ready`:

```js
shell.py._meta = {
  status: "ready",                       // lifecycle state (§7)
  protocolVersion: "2026-07-28",
  server: { name: "myapp", version: "1.2.0" },
  capabilities: { tools: {...}, resources: { subscribe: true }, ... },
  python: { version: "3.12.8", executable: "…", source: "managed" | "system" },
  uv:     { version: "0.12.x", source: "embedded" },
  tools: {
    invoice_total: {
      description: "Gross total for a list of {qty, price} items.",
      params: [ { name: "items", required: true,  schema: {...} },
                { name: "vat",   required: false, schema: {type:"number"}, default: 0.22 } ],
      returns: { type: "number" },       // outputSchema, when declared
      annotations: { readOnlyHint: false, ... },
    },
  },
  resources: [...], resourceTemplates: [...],
};
shell.py._meta.onChange(cb);             // tools/resources list changed or backend restarted
await shell.py._meta.refresh();          // force re-list
```

Optional dev tooling: `app-ly py types` generates a `.d.ts` for `shell.py` from `_meta`, so editors
autocomplete Python functions.

### 9.3 Subscriptions and events

```js
// Resource-style: "something changed" → shell re-reads and hands you the new contents
const sub = await shell.py.subscribe("report://current", ({ uri, contents }) => render(contents));
sub.unsubscribe();

// Event-style (notifications/message by logger name) and lifecycle
const off = shell.py.on("prices", e => update(e.data));
shell.py.on("py:status",    s => showBanner(s));   // phases during first-run sync, errors
shell.py.on("py:restarted", () => {});
```

- Resource notifications carry only the URI; the default is auto-read on notification (`{ read: false }` to opt out).
- **No replay:** events emitted while nothing is listening are lost. After a restart or reconnect the shell re-subscribes and delivers a fresh read, so UIs should treat a subscription as "latest value", not an event log.
- High-frequency topics should be coalesced by the backend or by a per-topic throttle in `py.rs`.
- Page reload/navigation drops all of that page's subscriptions.

## 10. Security

- JS can only call **tools the backend exposes**, filtered by `[python.expose]`. It cannot choose programs, paths, env or arguments of the process.
- The backend is trusted code with user privileges. Document this plainly; a malicious `backend/` folder is equivalent to a malicious executable.
- uv binary: embedded with a pinned hash, re-verified after extraction. No network fetch of tooling at runtime unless `source` says otherwise.
- Python/wheel downloads go through uv's normal index handling; supply-chain control is the lockfile (`--locked`) plus optionally `uv.offline`.
- `--no-config` avoids picking up arbitrary user/system uv config. Evaluate Python isolation flags in the spike.
- Bind nothing to the network: stdio only.
- Platform notes to test: macOS arm64 requires executables to be signed (ad-hoc is enough), check the extracted uv; Windows SmartScreen/AV reactions to a freshly written `.exe`.

## 11. Build, CI and distribution

- Cargo features: `python` (MCP client, supervisor, JS API) and `python-embed-uv` (bundles uv). Default for release builds is a **decision for the maintainer**: always on is simplest for "one binary for all apps"; off-by-default keeps the shell lean.
- `build.rs` downloads the pinned uv per target with checksum verification; cached in CI.
- Release workflow: no structural change (the Windows zip still contains one exe, macOS dmg/app as today); uv travels inside the binary.
- New CI job: build `example/backend`, `uv sync --locked`, run backend unit tests (`pytest`), then an end-to-end smoke test using the existing **WebDriver endpoint** (`shell.py.ping()` round trip, subscription, restart).
- `justfile`: `py-sync`, `py-test`, `py-dev`.
- Docs: `_docs/python.md` (author guide), updates to `_docs/README.md`, `js-api.md`, `app.toml.example`.
- Headless CLI additions: `app-ly py status|doctor|sync|gc|types|init` and `app-ly py call <fn> [args…]` for testing without a window.

## 12. Phasing and acceptance criteria

| Phase | Scope | Done when |
|-------|-------|-----------|
| 0 – Spike | Verify §14 open questions with a throwaway FastMCP v1/v2 server and a Rust client | Written findings; go/no-go on `rmcp` vs own client |
| 1 – Core | Config, uv resolution (system + embedded), shared home, sync, supervisor, MCP client, `shell.py` Proxy + `invoke` + `_meta`, `example/backend` | Example app calls Python, errors propagate, no orphan processes after exit |
| 2 – Push & DX | Subscriptions, progress, `py:status`, hot reload, `app-ly py` CLI, `.d.ts` generation | Edit a `.py` file → UI sees new behaviour; first-run progress visible |
| 3 – Host services | Sampling → `shell.ai`, elicitation, roots; optional shell-host MCP server | A tool can ask the on-device model and the user mid-call |
| 4 – Hardening | gc, offline mode, Windows tree-kill, signing checks, docs | Clean-machine test on macOS arm64 and Windows x64 |

## 13. Alternatives considered

- **Custom JSON-RPC over stdio** (earlier idea): simplest, but we would own the protocol, tooling and schema story. MCP gives all three; kept as fallback if the spec churn in §14 bites.
- **RustPython embedded**: attractive (no external interpreter, in-process), but no C extensions, and the official MCP Python SDK needs pydantic v2, so it is incompatible with this design. Out of scope.
- **Local HTTP server (FastAPI)**: ports, DNS-rebinding/token concerns, no benefit over stdio here.
- **PyInstaller-frozen backend sidecar**: no uv/Python at runtime, but per-platform builds and signing for each app; worth revisiting only if uv-at-runtime proves unacceptable.

## 14. Open questions / things to verify

Verified from documentation while preparing this draft:

- Stdio transport is newline-delimited JSON-RPC; the server must not write JSON-RPC requests to stdout (spec 2026-07-28).
- Resource subscriptions exist; before the newest revision via `resources/subscribe`, now via `subscriptions/listen`. Python SDK v2 docs show `ctx.notify_resource_updated(uri)`; v1.x uses low-level handlers plus `session.send_resource_updated(uri)`.
- `rmcp` is the official Rust SDK and ships a child-process stdio client.

**Not verified; resolve in the Phase 0 spike:**

1. Python SDK v2 **release status** and exact import/`run` API (docs describe it as upcoming at time of writing).
2. `rmcp` support for the 2026-07-28 revision, `subscriptions/listen`, and server notifications outside a request.
3. Handshake details in the new revision (the spec moves per-request metadata into `_meta`); whether an `initialize` step is still required.
4. The input-required (multi round-trip) flow in practice, i.e. whether sampling/elicitation/roots can be mapped to `shell.ai`, native dialogs and folders as proposed in §8.
5. uv specifics: flag/env names in §4's table, locking behaviour with several concurrent apps, uv binary size and licence terms for redistribution, behaviour of `uv run --no-sync` with a custom `UV_PROJECT_ENVIRONMENT`.
6. Whether `shell.ai` is available outside macOS (today the non-Apple backend is a stub), which limits the sampling mapping to macOS.
7. Default of the `python-embed-uv` feature, and acceptable binary-size growth for the Windows plain-exe release.
8. Positional-argument mapping relies on `inputSchema.properties` order; confirm both SDKs emit parameters in declaration order.

## 15. References

- MCP stdio transport (2026-07-28): https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio
- MCP resources / subscriptions: https://modelcontextprotocol.io/specification/latest/server/resources
- Python SDK v2 subscriptions: https://py.sdk.modelcontextprotocol.io/v2/handlers/subscriptions/
- Python SDK v1 server docs: https://py.sdk.modelcontextprotocol.io/v1/server/
- `rmcp` (Rust SDK): https://docs.rs/crate/rmcp/3.7.0
- uv docs: https://docs.astral.sh/uv/