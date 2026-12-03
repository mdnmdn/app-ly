# Built-in Agent Chat — UI design and integration

Maintainer reference for app-ly's built-in agent chat window: what each piece of the UI does, the
data it expects, and where it meets `shell.agent`. For the JS API itself see
[`js-api.md`](js-api.md#shellagent); for the Rust side (sessions, storage, security) see
[`agents.md`](agents.md).

The chat is vanilla JS, one stylesheet, no build step and no framework. It renders
everything itself (markdown included) and talks to the backend only through `window.shell.agent`.

## Design reference

The visual design lives in [`_design/`](../_design/) and is not shipped:

| File | Role |
|---|---|
| [`_design/storyboard.html`](../_design/storyboard.html) | Every component in every state. Use it as the visual reference and regression page |
| [`_design/chat.html`](../_design/chat.html), [`style.css`](../_design/style.css), [`lib.js`](../_design/lib.js), [`demo.js`](../_design/demo.js) | The designer's prototype: page shell, styles, components, and a scripted fake agent |
| [`_design/integration.md`](../_design/integration.md) | The designer's integration guide. This document replaces it for app-ly; where they differ, this one and the code win |
| [`_design/agent-chat.html`](../_design/agent-chat.html) | Obsolete single-file prototype. Frozen; do not use |

The shipped `lib.js` has moved on from `_design/lib.js`: backend hooks, `rt.text`/`rt.end`/
`rt.signal`, harness-driven new-session fields, permission options from the harness, `plan` and
`log` items, and `app-ly.chat.*` storage keys.

## 1. Files, serving and CSP

| File | Role |
|---|---|
| [`src-tauri/ui/agent-chat.html`](../src-tauri/ui/agent-chat.html) | Page shell: empty containers with fixed ids (below), loads the three assets |
| [`src-tauri/ui/agent-chat/style.css`](../src-tauri/ui/agent-chat/style.css) | All styles, themes and accents |
| [`src-tauri/ui/agent-chat/lib.js`](../src-tauri/ui/agent-chat/lib.js) | Component renderers (`AC.*`) and the chat controller `AC.mountChat()`. No backend code |
| [`src-tauri/ui/agent-chat/bridge.js`](../src-tauri/ui/agent-chat/bridge.js) | The bridge: builds the harness catalogue and sessions from `shell.agent`, implements `cfg.agent` and the hooks. See [Bridge mapping](#9-bridge-mapping) |

Load order: `style.css` → `lib.js` → `bridge.js`.

All four are compiled into the executable (`include_bytes!` in `embedded_asset`,
[`src-tauri/src/lib.rs`](../src-tauri/src/lib.rs)) and served under the reserved `__app-ly__/`
prefix, which is checked before the app's `contents/` and so cannot be shadowed:

| URL | Content |
|---|---|
| `shell://localhost/__app-ly__/agent-chat` | `agent-chat.html` |
| `shell://localhost/__app-ly__/agent-chat/style.css` | `text/css` |
| `shell://localhost/__app-ly__/agent-chat/lib.js` | `text/javascript` |
| `shell://localhost/__app-ly__/agent-chat/bridge.js` | `text/javascript` |

The page refers to its assets relatively (`agent-chat/lib.js`), so they resolve under the same
prefix. Any other `__app-ly__/` path is a 404. A new asset needs a new arm in `embedded_asset`.

Every embedded response carries the fixed `EMBEDDED_CONTENT_SECURITY_POLICY`, independent of the
app's `contentSecurityPolicy`: `default-src 'none'`, scripts and styles from `'self'`/`shell:`
(plus inline), images from `'self'`/`shell:`/`data:`/`blob:`, `connect-src` Tauri IPC only,
`frame-src`/`object-src` none, `base-uri`/`form-action` none. `'unsafe-eval'` is there for the
WebDriver / `evalWindow` eval bridge. The consequences for the UI:

- no network, no remote fonts, images or scripts; the icon sprite is injected inline by `lib.js`;
- image thumbnails use `blob:` object URLs;
- links in rendered markdown are `http(s)` only and carry `data-ext-link` (no `target`). Agent
  windows have no popup handler and a navigation guard that keeps them on the chat page, so the
  bridge intercepts every link click (capture phase, also middle-click) and opens `http(s)` URLs
  in the system browser with `shell.openWindow(url, { target: "browser" })`; anything else is
  swallowed.
- native (OS) file drag-drop is disabled on built-in chat windows (`agent_window.rs`), so the
  page's HTML5 `drop` handler receives the files; `shell.onFileDrop` does not fire there.

The window is opened by **View → Agent Chat**, `Cmd/Ctrl+Shift+A`, `shell.agent.openChat()` and
`shell.agent.openWindow()` without a `url`. Those windows are recorded as built-in chat windows
(`PrivilegedWindows`), which is what lets them see and control every session and every stored
session. A navigation guard keeps them on the chat page.

Page shell ids `mountChat` expects: `app`, `themeBtn`, `themePop`, `newBtn`, `search`,
`sessions`, `sessCount`, `scrim`, `main`, `menuBtn`, `statusInd`, `title`, `metaLine` (a button),
`settingsPop`, `usage`, `headActions`, `thread`, `threadInner`, `composerWrap`, `fileInput`,
`announce`.
`mountChat` adds the `#dlg` (new session) and `#delDlg` (delete) dialogs and the drop zone itself.

## 2. Boot and the returned API

```js
const chat = AC.mountChat({
  harness,   // §3.1 harness catalogue
  sessions,  // §3.2 the session array (kept by reference)
  agent,     // §4   async (session, message, rt) => …, runs one turn
  maxFiles,  // optional per-message attachment limits (the bridge passes 10 and 10 MB)
  maxBytes,
  // optional hooks, §5
});
```

`mountChat` returns:

| Member | Use |
|---|---|
| `chat.sessions` | The live array (the one passed in). Mutate, then `chat.render()` |
| `chat.send(session, { md, files })` | Send a user message (starts a turn through `cfg.agent`) |
| `chat.run(session, script, onFail?)` | Run a turn script without a user message, e.g. reattach to a turn already running. `onFail(error)` returning `true` means it handled a failure itself (no "Turn failed" item) |
| `chat.render()` | Re-render everything after outside mutation |
| `chat.active` | The selected session (getter) |
| `chat.harness` / `chat.setHarness(cat)` | Read / replace the harness catalogue (e.g. after model discovery finishes) |
| `chat.refreshSettings()` | Re-read `cfg.settingsFor` for the open settings popover (e.g. after model discovery); rebuilt only if its options changed and no select has focus |
| `chat.addSession(s)` | Add a session (no-op returning the existing one if the id is known) |
| `chat.select(id)` | Select a session |
| `chat.phase(s, name, detail?)` | Set a session's phase from outside a turn |
| `chat.paint(s)` | Repaint one session |
| `chat.stopTurn(s)` | End the turn in the UI without calling `onStopTurn` (the backend already ended it) |
| `chat.settlePerm(s, item, st, label?)` | Settle a pending permission card from outside (answered in another window, turn over): `st` is `allow`, `always`, `deny` or `cancel`, `label` the receipt text. Its `rt.ask` promise resolves with `null` |

`cfg.maxFiles` / `cfg.maxBytes` are checked before a message is sent or queued (§7.3).

## 3. Data model

### 3.1 Harness catalogue

```ts
type Catalogue = { [key: string]: Harness };   // key = session.harness

type Harness = {
  label: string;
  mark?: string;                    // 2-letter monogram; derived from label/key when absent
  models?: string[];                // dropdown options; absent/empty = free-text model field
  defaultModel?: string;
  modelPlaceholder?: string;        // free-text placeholder (default "Harness default")
  efforts?: string[] | false;       // absent = off/low/medium/high/max; false or [] = field hidden
  defaultEffort?: string;           // else "medium" if offered, else the first
  isolation?: true | false | 'forced';  // true/absent = user toggle; false = unsupported (off, disabled);
                                         // 'forced' = required by config (on, disabled)
  isolationDefault?: boolean;
  isolationHint?: string;           // sub-text when disabled or forced
  permissionModes?: (string | { id, label })[];  // absent/empty = field hidden
  defaultPermissionMode?: string;
  steer?: boolean;                  // true = "Send now" joins a running turn; absent/false = queue only
  attachments?: false;              // no attach button, no drop
  multiTurn?: false;                // one turn per process: the queue is not drained, Resume continues
  liveConfig?: boolean;             // bridge only (lib ignores it): setConfigOption works on the live process
};
```

A session whose `harness` key is missing from the catalogue still renders (label = key, mark
derived). The new-session dialog is rebuilt from the catalogue every time it opens.

How these map from the backend:

- `models` ← `shell.agent.listModels(name)` (`id`s; the entry with `default: true` →
  `defaultModel`). Discovery can fail (no binary, no login): then leave `models` empty for a
  free-text field.
- `efforts` ← `shell.agent.listThinking(name)`: the `levels[].value` of the chosen model,
  `defaultLevel` → `defaultEffort`. Empty levels (or discovery not done yet) → `false`, so the
  bridge never shows `lib.js`'s fallback five. These are the harness's own words,
  not a fixed scale (see [Known limitations](#13-known-limitations)); the chosen value is
  passed to `start({ thinking })`.
- `isolation` ← `supportsIsolation` (false → `false`); a configured `[agent] isolate` without
  `allowJsIsolationOverride` (from `shell.agent.config()`) → `'forced'`.
- `permissionModes` ← the entry's `permissionModes` (already filtered to what `start` accepts).
- `steer` ← the entry's `steer` flag (only `true` enables steering), `attachments` ←
  `supportsAttachments`, `multiTurn` ← `multiTurn` (both assumed unless reported `false`),
  `liveConfig` ← `liveConfig` (only `true` counts).

### 3.2 Session

```ts
type Session = {
  id: string;                    // the app-ly sessionId (uuid)
  title: string;                 // 'Untitled session' is replaced by the first message (48 chars)
  harness: string;               // catalogue key
  model: string;
  effort: string | null;         // the thinking level
  permissionMode?: string | null;
  isolated: boolean;
  live: boolean;                 // true = process running ("Active"), false = stored ("Recent")
  updated: number;               // epoch ms: sort order and relative time
  usage: Usage;
  items: Item[];                 // the transcript, in order
  allow?: { [tool: string]: true };   // "Allow for this session"
};

type Usage = {
  input: number; output: number; cacheRead: number; cacheWrite: number;  // session totals
  ctx: number; ctxMax: number;                                           // context fill / window
};
```

`mountChat` adds runtime-only fields; never persist them: `phase, detail, draft, files, queue,
run, editQ, editVal, editFocus, hist, histStash, resuming, applying`.

### 3.3 Transcript items (`session.items[]`)

Each item has a type `t`; `AC.renderItem(item, index)` renders it.

| `t` | Shape | Renders as |
|---|---|---|
| `sys` | `{ text }` | Centered divider ("Session started · …", "Turn cancelled", errors) |
| `user` | `{ md, files?, steer?, failed? }` | Right bubble, markdown; `steer` adds "Pulled into the running turn"; `failed` (an error text) marks it "Not sent · … · restored to the composer" |
| `asst` | `{ md }` | Full-width markdown answer |
| `think` | `{ md, secs, st?: 'run' }` | Collapsible "Thought for Ns"; shimmering "Thinking" while `st: 'run'` |
| `tools` | `{ ms, calls: Call[], open? }` | One collapsible group per burst of tool calls |
| `perm` | `{ tool, cmd?, reason?, title?, options?, st, choice?, choiceLabel? }` | Permission card (§6) |
| `plan` | `{ entries: [{ content, status }] }` | Plan checklist with `done/total`; `status`: `pending`, `in_progress`, `completed`. Update the same item in place |
| `log` | `{ level: 'warn' \| 'error', text }` | Muted diagnostic row (harness `log` events) |

```ts
type Call = {
  k: string;               // kind, shown uppercase: read, list, grep, edit, write, bash, or any string
  target: string;          // path / command (ellipsized)
  st?: 'run' | 'wait' | 'err';   // omitted = done
  note?: string;           // right-side note ('exit 0', 'denied', ...)
  input?: string; output?: string;   // shown expanded (non-diff calls)
  diff?: string[];         // unified-diff lines ('@@…', '+…', '-…', ' …')
  add?: number; del?: number;
  open?: boolean;
};

type File = { name: string; size: number; type?: string; url?: string; file?: File };
```

Grouping rule: consecutive tool calls between two thinking/answer items share one `tools` item;
start a new one after any `think`, `asst` or `user`. The group header is derived (count, kind
counts, `+add −del`, `ms`, status icon) and a group with a running or waiting call is forced open.

`think.secs` and `tools.ms` are measured by the bridge while live: the harness events carry no
timestamps. Replayed items have no duration; they render without a number ("Thought", no time on
the tool group) rather than "0s".

### 3.4 Markdown

`AC.md(src)` renders a small subset: fenced code (language label + Copy), `#`–`###`, `-`/`*`
and `1.` lists, `>` quotes, pipe tables, `---`, inline code, `**bold**`, `*italic*` and
`[links](https://…)`. HTML is escaped first, so model output is safe to render. It is not
CommonMark; keep the `.code` / `.code-head` / `[data-copy]` markup if it is ever replaced.

## 4. Turns: `cfg.agent(session, message, rt)`

Called once per user turn with `message = { md, files }`. The turn talks to the UI only through
`rt`:

| `rt.` | Does |
|---|---|
| `push(item)` | Append an item, repaint, return the same object (mutate it later, then `paint()`) |
| `phase(name, detail?)` | Set the status (§5.1) and repaint |
| `paint()` | Repaint after mutating items |
| `text(delta)` | Stream the answer: extends the last `asst` item, or starts a new one if anything else came after it; sets phase `active`; repaints at most once per frame. Returns the item |
| `ask(perm)` | Permission card (§6). Resolves with the chosen option id, or `null` when the card was settled from outside (`chat.settlePerm`) and there is nothing to answer |
| `end()` | End the turn: phase `idle`, `updated` bumped, then the next queued message is sent |
| `finish(md, cost?)` | Append `md` as an answer, then `end()`. `cost` is prototype arithmetic; pass `0` |
| `wait(ms)` | Cancellable delay (demo/testing) |
| `signal` / `cancelled` | `AbortSignal` / boolean: the user stopped the turn |

A turn stays busy until `rt.end()` or `rt.finish()`, even after the `agent` function returns,
so an event-driven bridge can return at once and end the turn from its event handler. After the
user stops a turn every `rt` call is ignored, and pending `rt.wait`/`rt.ask` reject with an
internal symbol that the controller swallows. A thrown error ends the turn with a
"Turn failed · …" `sys` item, except an error with `unsent: true`: it means nothing reached the
backend, so the `user` item is marked `failed` ("Not sent") and the message (text and files) goes
back into the composer, ahead of anything typed since. The same `unsent` contract applies to
`onSteer`.

## 5. Hooks and phases

### 5.1 Phases

One status indicator left of the title; label and description only in its tooltip, every
change announced to screen readers.

| Phase | Meaning | Visual |
|---|---|---|
| `offline` | No process (stored session) | hollow dot |
| `idle` | Ready for input | green dot |
| `thinking` | Reasoning streaming | violet + spinner |
| `tool` | A non-edit tool running | teal + spinner |
| `edit` | A file-modifying tool running | teal + spinner |
| `waiting` | Blocked on a permission answer | amber pulse |
| `active` | Streaming the answer | accent + spinner |

`detail` (e.g. `bash · npm test`) shows in the tooltip. A session is **busy** when a turn is
running or the phase is anything but `idle`/`offline`: Enter queues instead of sending and Send
becomes Stop.

### 5.2 Backend hooks

All optional, on `cfg`. Errors in a hook become a `sys` item in the session (or a console error).

| Hook | Called | Awaited | Effect of a rejection |
|---|---|---|---|
| `onCreateSession(fields)` | "Start session" in the dialog. `fields = { harness, model, effort, isolated, permissionMode, instructions }` | yes; returns a session patch or an id | error shown in the dialog, nothing created |
| `onResume(session)` | Resume button on an offline session | yes; may return a session patch (e.g. a new id) | session stays offline |
| `onDelete(session)` | Delete dialog confirmed | yes | session kept |
| `onStopTurn(session)` | Stop button during a turn | no | `sys` error item |
| `onStopSession(session)` | ⋮ → Stop session | no | `sys` error item |
| `onSteer(session, message)` | "Send now" on a queued message while busy | no | an `unsent` error marks the steer item "Not sent" and puts the message back in the queue; any other error is a `sys` item |
| `onAllowAlways(session, tool)` | An `allow_always` choice (lib has just set `session.allow[tool]`) | no | `sys` error item |
| `onAttach(session, files)` | Files added (picker or drop) | no | `sys` error item |
| `onChangeSettings(session, change)` | A select in the session settings popover changed (§7.5). `change` is one of `{ model }`, `{ effort }`, `{ permissionMode }` (ids; `''` = harness default) | yes; may return a session patch | error line in the popover, the select reverts to the session's value |
| `onSessionChange(session)` | Any repaint of the session, debounced 300 ms | no | console error |

On a successful `onChangeSettings` the session's field takes the new value (`effort` /
`permissionMode` `''` → `null`), then the returned patch is merged (the bridge returns the
permission mode's label, or the values the restarted run got), and the header repaints. Without
the hook the change is local only.

`settingsFor(session)` (optional, synchronous) describes the popover:
`{ model?, effort?, mode?, note?, busyNote?, locked?, idleOnly? }`, each field `{ options: [{
value, label, disabled?, hint? }], value }` or `null`. A field with fewer than two options is
hidden; a disabled option shows "· not allowed" and its `hint` (also listed under the selects).
`note` is the line under the selects, `busyNote` replaces it while the session is busy (the selects
are disabled then unless `idleOnly === false`), `locked` disables everything. Without the hook the
fields come from the catalogue entry (`models`, `effortsOf`, `permissionModes`).

`onCreateSession` with no hook (or returning nothing) creates a local session with a temporary
`s<timestamp>` id; a returned string becomes the id, a returned object is merged in.

## 6. Permissions

`rt.ask({ tool, cmd?, reason?, title?, options? })` shows a card: title (default "Allow `tool`
to run this command?"), reason, the exact command, and one button per option.

- `options` are `[{ id, label, kind }]` with ACP kinds `allow_once`, `allow_always`,
  `reject_once`, `reject_always`; harness `permission_request.options` map onto them
  (`optionId` → `id`, `name` → `label`). Without options the defaults are Allow once (`allow`),
  Allow for this session (`always`), Deny (`deny`).
- The answer resolves with the option id; the bridge passes it to
  `shell.agent.answerPermission(sessionId, requestId, id)`.
- Options whose id names a permission mode the app does not allow (not in the harness's
  `permissionModes` from `listHarnesses()`, e.g. claude-code-acp's plan-exit
  `bypassPermissions`) are hidden from the card: the backend would refuse them anyway.
- If `answerPermission` rejects (no longer pending, option not offered, refused mode), the card
  re-opens with the error so the user can pick another option or cancel.
- After a decision the card collapses to a receipt (the chosen label for harness options).
- An `allow_always` choice sets `session.allow[tool]`, and later asks for that tool would resolve
  at once with the `allow_always` option. The app-ly bridge undoes that in `onAllowAlways`:
  "Allow for this session" is delegated to the harness, which records the rule scoped to what it
  offered; the UI no longer auto-allows every later request of the same tool kind.
- Stop while waiting: the card becomes "Cancelled" and the promise rejects; the bridge then
  answers the request with no option (`answerPermission(id, requestId)` = cancelled).
- Settled from outside: `chat.settlePerm` collapses the card (e.g. "Allowed", "Did not run",
  "Cancelled") and `rt.ask` resolves `null`; the bridge then answers nothing.
- Several pending cards can coexist; the phase leaves `waiting` when the last one is answered.

## 7. User-facing features

### 7.1 Sessions rail

- Grouped **Active** (`live`) and **Recent** (stored, offline), each newest first.
- Row: harness mark, title, `model · effort`, relative time. Search filters on title, harness
  key and model, client side.
- Switching sessions never stops a turn; each session keeps its own draft, attachments, queue
  and scroll.
- The rail is the stored history: `shell.agent.history()` lists every stored session (the
  built-in chat sees all of them), `live` tells which have a running process. Selecting a stored
  session loads its transcript with `shell.agent.transcript(id)`.
- Sessions started elsewhere (an app page, another chat window) appear when their first event
  arrives.
- Footer: session count. The last selected id is kept in `localStorage['app-ly.chat.active']`.

### 7.2 New session (button or `Cmd/Ctrl+N`)

Fields come from the catalogue entry of the selected harness: Harness (card radio), Model
(dropdown or free text), Thinking effort (hidden when the harness has none), Permission mode
(hidden when none), Isolated session (toggle, disabled when unsupported or forced),
Instructions (sent as the initial system prompt). "Start session" awaits `onCreateSession`;
the dialog shows "Starting…" and stays open with the error on failure. The bridge maps the
fields to `shell.agent.start({ harness, model, thinking: effort, isolate, permissionMode,
instructions })`.

### 7.3 Composer

- Auto-growing textarea (max 40vh); ⤢ toggles a tall editor.
- **Enter** sends (idle) or queues (busy); **Shift+Enter** newline.
- **↑/↓** walk this session's earlier messages when the caret is on the first/last line; going
  past the newest restores the unsent draft.
- **Attach**: 📎 or drop anywhere on the chat (HTML5 drop; native drag-drop is off in these windows). Chips show name and size, yellow above 200 KB,
  red above 350 KB (`AC.sizeCls`). Each entry keeps the raw `File` (`file`), so the bridge can
  read the bytes and send them base64 with `shell.agent.send(id, { text, files })`. The
  backend caps a prompt at 10 files / 10 MB; it saves them under the harness working dir
  (`attachments/<sessionId>/<name>`) and appends a note naming the paths.
  A harness with `attachments: false` gets no attach button and no drop target.
- Over `cfg.maxFiles` / `cfg.maxBytes`, Send and Queue are disabled and an error line says
  "Cannot send: … Remove some attachments."
- Send is disabled when empty and becomes **Stop** (current turn only) while busy.
- A message that never reached the backend (an `unsent` failure: read error, refused send,
  one-shot harness) is marked "Not sent" in the thread and restored to the composer, draft and
  files.
- An offline session shows "This session is offline · **Resume**" instead of the composer.

### 7.4 Queue and steer

- **Queue** (or Enter while busy) moves the draft and its files to `session.queue`.
- Each queued row: index, preview, edit (inline; Enter saves, Esc cancels, empty deletes;
  double-click also edits), **Send now**, delete.
- When a turn ends, the first queued message not being edited is sent automatically, except on a
  one-shot harness (`multiTurn: false`): there the queue waits, and a second prompt is refused
  ("takes one prompt per run; resume the session to continue", restored to the composer) until
  the session is resumed.
- **Send now** while busy is a *steer*: the message is appended to the transcript as a `user`
  item with `steer: true` and handed to `onSteer`. The backend decides what that means: on a
  harness whose `listHarnesses()` entry has `steer: true` (today only native Codex) a `send()`
  during a turn joins that turn; on every other harness it queues behind the turn in the
  harness. Only a catalogue entry with `steer: true` shows "Send now" while busy; anything else
  (including a harness missing from the catalogue) is queue only. The bridge fills `steer` from
  `listHarnesses()`. A steer that fails before reaching the backend is marked "Not sent" and goes
  back into the queue at its old position.
- The queue is memory only. Stop session clears it; a session that ends on its own keeps it
  (§7.6).

### 7.5 Header

- Status indicator · title · meta line (`Harness / model · effort · permission mode` + 🔒 when
  isolated, and a small chevron). The meta line is a button that opens the **session settings**
  popover.
- **Session settings popover**: styled like the token popover (`.settings-pop`, `.pop-title`,
  `.pop-sep`) but click-to-open, since it holds controls (`aria-haspopup="dialog"`,
  `aria-expanded`). Closes on an outside click or Escape (focus returns to the meta line) and when
  another session is selected. Title "Session settings", then Model, Effort and Permission mode
  selects from `cfg.settingsFor` (§5.2), a note on how a change applies, and an inline error line.
  A change applies at once through `onChangeSettings`; while it applies ("Applying…") and while the
  session is busy ("Available when the current turn ends.") the selects are disabled. Header
  repaints (every streamed frame) do not rebuild it: they only sync values, disabled state and the
  note, so an open select keeps its state; it is rebuilt when its option lists or values change and
  no select has focus. Narrow windows pin it below the header like the token popover.
- Token rings (§8).
- ⋮ menu: **Stop session** (disabled when offline) and **Delete session…** (confirmation).

### 7.6 Session lifecycle

| Action | UI | Backend |
|---|---|---|
| Stop turn (■) | running calls → ✕ cancelled, pending permission → Cancelled, "Turn cancelled", `idle` | `shell.agent.cancel(id)` |
| Stop session (⋮) | stop turn, `live = false`, draft/files/queue cleared, "Session stopped", `offline` | `shell.agent.stop(id)` |
| Session ends on its own (`session_ended`) | open calls → ✕ interrupted, pending cards → Cancelled, "Session ended (<reason>)", `offline`; draft, files and queue are **kept** with a note ("N queued messages kept · Resume to send them"; on a one-shot harness also "runs one turn per process · Resume to continue") | none |
| Resume | "Resuming…", then `live = true`, "Session resumed", `idle` | `shell.agent.resume(id)`; same id, new process, harness resume |
| Resumed in another window | "Session resumed (another window)", `live = true`, `idle` | none |
| Delete (⋮ → confirm) | stops the turn, removes the session, selects the newest | `shell.agent.deleteSession(id)` |

### 7.7 Thread affordances

Code blocks have Copy (clipboard API). Tool groups expand per group and per call, with
**Expand all / Collapse all** for groups of more than one call. Open/closed `<details>` survive
repaints; the thread sticks to the bottom only if the user was already near it.

### 7.8 Empty states

New session without messages: harness mark, "Ready when you are", config summary. No sessions:
"No sessions yet" + Start a session. Search without matches: "No sessions match “…”".

### 7.9 Theming

- Themes `light, dark, dim, midnight, mist, contrast`; accents `blue, indigo, violet, pink, red,
  orange, green, teal`. Picker: palette button in the rail head. Default dark/blue.
- Add a theme with one `[data-theme="name"] { color-scheme; --bg; --surface; --fg; --muted;
  --border; --label? }` block in `style.css`, an accent with `[data-accent="name"] { --accent-h:
  <hue>; }`. The picker discovers both from the stylesheet.
- Requires CSS `light-dark()` (Safari 17.5+, so macOS 14.5+ WebKit).

### 7.10 Narrow windows (≤ 820 px)

The rail becomes an off-canvas drawer (☰, tap the scrim to close), with larger touch targets
and compact tool rows.

## 8. Token usage rings

Two 20 px rings in the header; the numbers are in the hover/focus popup.

| Ring | Value |
|---|---|
| Total | input + cache share vs output share of `input + output + cacheRead + cacheWrite` |
| Context | `ctx / ctxMax`; amber above 80 %, red above 95 % |

They are fed from `usage` events (`{ used, size, cost, model, spend, subagent }`):

- `spend` is a flow (this report only): add `input`, `output + thinking`, `cacheRead`,
  `cacheWrite` to the session totals (thinking tokens count as output). `null` means the harness reported none.
- `used` / `size` are levels: set `ctx = used`, and `ctxMax = size` when `size > 0`.
- A `subagent: true` report adds spend but never moves `ctx`.

These are the same rules the backend uses for the stored totals (`history()` → `usage`), so a
stored session can seed its rings from `history()` (`used` → `ctx`, `size` → `ctxMax`) without
replaying the transcript. `cost` is tracked by the backend but not shown today.

The legacy `session_update` / `usage_update` that the backend still emits alongside every `usage`
event (a public contract, asserted by a test) is ignored by this UI.

## 9. Bridge mapping

[`bridge.js`](../src-tauri/ui/agent-chat/bridge.js) connects `AC.mountChat` to
`window.shell.agent`. It persists nothing itself: transcripts are the backend's, and its only
`localStorage` entry is `app-ly.chat.settings` (§10).

### 9.1 Boot

1. No `window.shell.agent`, or `isEnabled()` false → an "unavailable" screen ("Agent hosting is
   not enabled · Add an [agent] table to app.toml"); nothing else runs.
2. `onUpdate` is subscribed first; events that arrive during boot are buffered and replayed
   after mount.
3. **Catalogue** from `listHarnesses()` + `config()`: every registry entry (config or
   `setupHarness`) under its own name, then every built-in id without an entry, labelled
   "(built-in)". Built-in `-acp` ids (and the `claude-acp` / `codex-acp` aliases) are hidden
   unless a registry entry names them. **Behavior change**: the previous chat hid every `-acp`
   harness; a configured `-acp` entry is now shown. Each entry gets `steer`, `supportsResume`,
   the permission modes (plus a leading "Default" that sends no mode), and `isolation` from
   `supportsIsolation` / `[agent] isolate` / `allowJsIsolationOverride` (§3.1). The default
   model is the remembered one for that harness, else `[agent] defaultModel`.
4. **Models and thinking are discovered lazily**: when the new-session dialog selects a harness,
   `listModels` and `listThinking` run once per harness (in-memory cache, on top of the backend's
   cache); the model field says "Loading models…" and the dialog's fields are re-rendered when
   they answer, keeping what the user already chose. A failure leaves a free-text model and no
   effort field. Changing the model refreshes the effort levels for that model.
5. **Sessions** from `history()` (fallback: `listSessions()`), one per entry: `id = sessionId`,
   `harness = name`, `effort = thinking`, `isolated` from `isolate`, `live`, `updated =
   updatedAt`, usage from the stored totals (`output` includes thinking, `ctx = used`, `ctxMax =
   size`). Items start empty.
6. `mountChat` with `agent: runTurn` and the hooks (§9.5). Live sessions replay their transcript
   at once (so a running turn reattaches); offline ones replay when first shown. With no
   sessions and at least one harness, the new-session dialog opens.

### 9.2 Transcript replay

`load(session)` calls `transcript(id)` once, resets items and the summed usage, and feeds every
stored event through the same reducer as live events with `live = false` (no phases, no `rt`,
no timing). Events that arrive while the transcript loads are buffered; the overlap between the
transcript tail and that buffer (an event is recorded before it is emitted) is dropped, the rest
is applied live. The stored title wins over one derived during replay. `session_started` on
replay becomes "Session started · …" the first time and "Session resumed" after.

Replayed permission cards never answer anything. At the end of the replay each pending card is
resolved from what the call did next: `in_progress` → "Allowed"; a call that completed or failed
while waiting → "Allowed" / "Did not run"; otherwise "Cancelled". Exception: if the session is
live and its turn is still open, the bridge reattaches (`chat.run`, phase from the last item) and
the **newest** pending request of that turn is asked again live (older ones are cancelled).

### 9.3 Event → item mapping

One reducer per session; `live` adds phases, `rt` and timing.

| Event | Effect |
|---|---|
| `session_started` | Model and mode into the header. Live: expected after `start`/`resume` and ignored; otherwise (another window resumed it) the session turns live with "Session resumed (another window)", phase `idle` |
| `user_message_chunk` | `user` item; the backend's attachment note is parsed back into file chips. Live: skipped while this window has un-echoed prompts of its own (counter incremented per `send`), on the assumption that each `send` produces exactly one echo chunk. Anything else (another window's prompt) opens a turn |
| `agent_thought_chunk` | Appended to the open `think` item, or a new one (`st: 'run'`); phase `thinking`. Closed by the next non-thought item, at which point the live duration is set (`secs`, at least 1) |
| `agent_message_chunk` | Appended to the current `asst` item or a new one; phase `active` |
| `tool_call` / `tool_call_update` | Merged by `toolCallId` into one call; a new call joins the current `tools` group, or starts one after any other item. Live: phase `edit` for edit/write/delete/move, else `tool`, detail `kind · target`; group `ms` = first call start to last completion |
| `plan` | One `plan` item per turn, replaced in place (ACP plans are full replacements); never opens a turn. A new plan item ends the current tool group |
| `current_mode_update`, `config_option_update` | Header: mode, model, effort. `config_option_update` also records, per kind, the option id and its offered values for the settings popover (§9.5) |
| `session_info_update` | Title (the harness's title wins) |
| `usage_update` (legacy) | Ignored: the `usage` event carries the same data |
| `permission_request` | Its `toolCall` is merged into the call (clock icon, "awaiting permission"); live: `rt.ask` with the harness options (§6), the answer goes to `answerPermission(id, requestId, optionId)`; a stopped turn answers with no option (cancelled). When the harness offers no `reject_*` option a "Cancel" option is added, which also answers with no option. A call that moves on while its card is still open (status changes to `in_progress`, `completed` or `failed`: answered in another window) settles the card through `chat.settlePerm` ("Allowed" / "Did not run") without answering; so do `turn_ended` and `session_ended` (→ "Cancelled") |
| `usage` | Summed into the rings (§8); a `subagent` report adds spend but never changes `ctx` |
| `log` | `log` item (warn / error); ends the current tool group |
| `rate_limit` | A warn `log` row "Rate limit: <status> · 5h window N%" only when `status` is not `allowed`; ends the current tool group |
| `compacted` | `sys` item "Context compacted"; ends the current tool group |
| `turn_ended` | Open calls settle (done, or ✕ `cancelled` for `stopReason: cancelled`), pending cards → Cancelled. `error` → error row "Turn failed · …"; `max_tokens`, `max_turn_requests`, `refusal` → warn rows; a cancel the user did not ask for → "Turn cancelled". Ends the turn (`rt.end()`, then the queue drains) |
| `session_ended` | Swallowed when it is the `stopped` end of a settings restart (§9.5). Otherwise: open calls → ✕ `interrupted`, pending cards settled as Cancelled, "Session ended (<reason>)" plus the kept-queue / one-shot notes (§7.6), phase `offline`; draft, files and queue are kept |

Tool call kind (`Call.k`) comes from the ACP `kind`, mapped `read`, `edit`, `delete`, `move`,
`fetch`, `think` as is, `search` → `grep`, `execute` → `bash`, `switch_mode` → `mode`; `_meta.toolKind:
"delegate"` → `agent`. For `other` or no kind, a one-word title names the tool (`Bash`, `Read`,
`Glob` → `list`, `Task` → `agent`, `TodoWrite` → `plan`, `apply_patch` → `edit`, `mcp__…__name` →
`name`, ...); a call with a `command` is `bash`; else `tool`. An edit whose diff creates a file
becomes `write`. The target is the command (an argv is joined, `bash -lc "<script>"` unwrapped),
else the first location, else a path / url / pattern / query input field, else the title. Opaque
ids (`toolu_…`, `call_…`, uuids) are never used as labels. Input and output are clipped to 20 000
characters. Diff content (`oldText` / `newText`) becomes unified-diff lines with 3 lines of
context, `+add −del` counted, capped at 400 lines. `exit_code` gives the note `exit N`.

### 9.4 Turns

`runTurn(session, message, rt)` (the `agent` function) encodes attachments, counts one expected
echo and calls `shell.agent.send`, then returns. On a one-shot harness (`multiTurn: false`) that
was already prompted in this run it throws `unsent` instead. Every failure before the prompt
reaches the backend (encoding, the send itself) is thrown as `unsent` (§4), with the counters
rolled back. Otherwise the turn stays busy until `turn_ended` calls
`rt.end()`. Events for a live session with no UI turn (a prompt from another window, a reattach)
open one with `chat.run`.

Turns are counted per session while live: `started` (each prompt this window sends, each
`user_message_chunk`, and a turn opened by events from elsewhere) and `ended` (each `turn_ended`).
Stopping a turn records `cancelAt = ended + 1`, the ordinal of the oldest turn not yet ended (`0`
when no backend turn is open, so there is nothing to wait for). While `started <= cancelAt` the
stopped turn's trailing events set no phase and open no turn. Its own `turn_ended` (the one that
brings `ended` to `cancelAt`) is swallowed: lib already closed the turn and said "Turn
cancelled". If a newer prompt is already running by then, only an end with `stopReason:
"cancelled"` is taken as the stopped turn's; any other end is treated as the running turn's (at
worst that turn ends early in the UI and its next event reattaches it, rather than its real end
being swallowed and the UI left busy). After the last `turn_ended`, a turn stays open if more
prompts were queued behind it on the backend. Counting restarts at the end of a transcript
replay and on `session_ended`.

### 9.5 Hooks

| Hook | Implementation |
|---|---|
| `onCreateSession(fields)` | `start({ harness, model, instructions, permissionMode?, thinking: effort?, isolate? })`. `isolate` is sent only when the toggle differs from the configured default (and never when isolation is unsupported or forced), so an untouched toggle keeps `[agent] isolate`. Saves `{ harness, model }` to `app-ly.chat.settings`. Returns the session patch (id, model, effort, permission mode and isolation the run actually got) plus a "Session started · <harness> · isolated / not isolated" item. Events that arrived before `start` answered are replayed into it |
| `onResume(s)` | Rejects if the harness reports `supportsResume: false`; waits for a loading transcript; `resume(id, pending)` with the settings chosen while offline (if any); returns the run's model / effort / mode / isolation |
| `settingsFor(s)` | Fields for the popover (below); starts `listModels` / `listThinking` discovery for the harness once and calls `chat.refreshSettings()` when it answers |
| `onChangeSettings(s, change)` | Applies one change (below) |
| `onDelete(s)` | `deleteSession(id)` |
| `onStopTurn(s)` | `cancel(id)` |
| `onStopSession(s)` | `stop(id)` |
| `onSteer(s, m)` | Rejects `unsent` unless the harness has `steer: true`; else encodes and `send(id, …)`s like a turn (an encoding or send failure is `unsent` too) |
| `onAllowAlways(s, tool)` | Removes `s.allow[tool]` again (delegated to the harness, §6) |
| `onAttach` | No-op: bytes are read at send time |

**Session settings.** Options per field: the values the harness advertised in its last
`config_option_update` for that kind (model / thought level / mode; the reducer keeps the option
`id` and its `options`), else discovery (`listModels` ids; `listThinking` levels of the session's
model) and the entry's permission modes. The current value is always listed. Permission modes the
app does not allow (not in `allowedModes`, the same set the permission card uses) are disabled with
the `[agent] allowedPermissionModes` hint. A change applies by session state:

| Session | Harness | How | Note shown |
|---|---|---|---|
| live, idle | `liveConfig: true` (native codex, ACP) | `setConfigOption(id, <advertised id> \| 'model' \| 'thinking' \| 'mode', value)`; the backend checks it (`check_config_change`) and stores model / thinking / mode for a later resume. A blank value ("Harness default", "Default") cannot be set live, so it is offered only as the current value, disabled | "Applied to the running session, from the next turn." |
| live, idle | `liveConfig` false, `supportsResume` | Restart: `stop(id)` (only the process; the stored session stays), then `resume(id, { model, thinking, permissionMode })`. The stop's `session_ended` (`reason: "stopped"`) is swallowed (counter, reset 5 s later), `session_started` is expected; resume drops the replayed history, so the transcript is not duplicated. Phase `active` ("Restarting the harness…") meanwhile, then "Settings applied · harness restarted" and `idle`. If the resume fails the session goes offline with "Session stopped to apply the settings; restarting failed · …" | "A change restarts the harness process; the conversation continues." |
| live, busy | any | Disabled: a restart would cut the turn short, and one rule for both live paths is predictable | "Available when the current turn ends." |
| offline | `supportsResume` | Kept as pending overrides (and shown in the header) and passed to `resume(id, pending)` by Resume; a failed resume keeps them; a resume from another window drops them | "Applied when you resume the session." |
| any | no way to apply (`supportsResume: false` and not live-configurable) | locked | "… cannot change its settings once started." |

**Attachments**: each chip keeps the raw `File`; at send time the bridge checks ≤ 10 files and
≤ 10 MB in total (by `File.size`), reads each with `FileReader.readAsDataURL`, strips the `data:`
prefix and sends `{ text, files: [{ name, mime: type || "application/octet-stream", data }] }`.
A message without files is sent as a plain string.

**Unload**: closing or reloading the window stops only the sessions this window started or
resumed (live ones). Sessions it merely shows (started by an app page or another chat window)
keep running.

## 10. Persistence

Transcripts and session metadata are stored **server-side**, by the Rust backend, under
`dataPath/agent/sessions/<sessionId>/`:

| Entry | Content |
|---|---|
| `meta.json` | agent-manager's session record |
| `transcript.jsonl` | every agent event, one per line (a resume appends) |
| `app-ly.json` | app-ly's sidecar: title, harness, model, thinking, isolate, permission mode, instructions, nativeConfig, harness session id, owner, timestamps, cumulative usage |
| `config/` | the run's persistent config dir (non-native runs), so a resume finds the conversation |

The UI never persists transcripts. `history()` gives the list, `transcript(id)` the events as
the same `{ sessionId, event }` envelopes `onUpdate` delivers, so live and stored sessions go
through one rendering path. The title comes from the first user message (or a harness
`session_info_update`), cut to 80 characters.

Not stored: drafts, queues and UI timing (`think.secs`, `tools.ms`), so a replayed transcript
shows no durations. "Allow for this session" rules live in the harness.

`localStorage` holds UI preferences only, under `app-ly.chat.*`: `active`, `theme`, `accent`, and
`settings` (`{ harness, model }`, the last picks in the new-session dialog; never instructions,
isolation or permission mode, so nothing stored can widen the next session). `settings` is
migrated once from the previous chat's `__app-ly__.agent-chat-settings` key.
The shell origin's storage is shared with the app's own pages, so the prefix avoids collisions,
and transcripts never go there (other pages on the origin could read them, and they belong to
the backend's access control). Storage access is wrapped in try/catch.

## 11. Accessibility contract

Keep these when extending:

- Status changes are announced through `#announce` (`role=status`, polite).
- Icon-only buttons have `aria-label`; the ⋮ menu supports ↑/↓/Esc; dialogs are native
  `<dialog>` (focus trap and Esc).
- The permission card and the plan are `role=group`; the status tooltip is wired with
  `aria-describedby`; `log` rows carry a screen-reader "Warning:"/"Error:" prefix.
- `prefers-reduced-motion` stops spinners, shimmer and transitions; motion is never the only
  signal.

## 12. Access control in the chat

The built-in chat windows see every live and stored session. Other windows see only sessions
whose recorded owner is their own label. `main` keeps its label across runs; a custom
`openWindow({ url })` window gets a fresh `agent-<uuid>` label each time, so once it closes
only the built-in chat reaches its history. A resumed session keeps its original owner: its
events go to that window (if open) and to the built-in chat windows.

## 13. Known limitations

| Limitation | Notes |
|---|---|
| Effort levels are per harness | `listThinking` reports each harness's own vocabulary (`low`/`medium`/`high`, `xhigh`, …), not a fixed scale. The default `off/low/medium/high/max` list in `lib.js` is only a fallback when the catalogue gives no `efforts`; `off` and `max` may not exist for a harness. Claude reports the same levels for every model, with no default |
| Steer is native Codex only | Only `codex` reports `steer: true`; elsewhere a mid-turn `send` queues in the harness |
| Attachments on native claude / codex | Their bridges forward text only: the files are saved and the model gets a path note, not the content inline. ACP harnesses (`inlineAttachments: true`) also get images inline and other files as resource links |
| No timestamps for thinking / tools | Durations are measured in the UI while live; replayed transcripts show none |
| Discovery ignores the entry's `executable` / `env` | `listModels` / `listThinking` run the harness from `PATH` with the app's environment; a Finder-launched app may not find an nvm-installed binary even when `executable` is configured. Results (successes only) are cached per harness for the app's lifetime |
| Claude discovery needs a login | It launches `claude -p` with a `/model` request (no tokens billed) and `claude --help` for effort levels |
| Minimal markdown | Not CommonMark; HTML is escaped |
| Full thread re-render on paint | Fine for hundreds of items; answer streaming is coalesced to one repaint per frame |
| Attachment size colours hard-coded | `AC.sizeCls` (200 KB / 350 KB); the real limit is the backend's 10 MB per prompt |
| Settings change between turns only | The popover disables its selects while a turn runs. On native Claude Code (no `liveConfig`) a change restarts the process (stop + resume with overrides), which takes a few seconds; a harness without resume support cannot change settings at all |
| Settings popover option labels | Advertised options carry the harness's names; discovered efforts are capitalised ids; a disabled option's hint is a `title` (native select menus may not show it), so the hints are also listed under the selects |
| `shell.onFileDrop` does not reach custom agent windows | Native drops are emitted to `main` only, and the built-in chat turns the native handler off; a custom `openWindow({ url })` agent window has to use HTML5 drag-and-drop itself |
