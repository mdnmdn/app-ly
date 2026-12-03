# Agent Chat — integration guide

For the developer wiring this UI to a real backend (agent harnesses: opencode, Claude Code, Codex, Gemini CLI, …).
It describes **every feature**, the **data the UI expects**, and **exactly where to plug in**.

Nothing here requires a framework: vanilla JS, one stylesheet, no build step.

---

## 1. Files

| File | Role | Touch it? |
|---|---|---|
| `chat.html` | Page shell (empty containers with ids). | Rarely — only to change layout. |
| `style.css` | All styles + themes. | To add themes/accents. |
| `lib.js` | Component renderers + the chat controller `AC.mountChat()`. No demo code. | Only to add the backend hooks listed in §9. |
| `demo.js` | Fake data + scripted agent. | **Replace entirely** with your bridge. |
| `storyboard.html` | Every component in every state, rendered by `lib.js`. | Use as visual reference / regression page. |
| `agent-chat.html` | Original single-file prototype. Frozen. | No. |

Load order in any page: `style.css` → `lib.js` → your bridge script (today `demo.js`).

---

## 2. Boot

```js
const chat = AC.mountChat({
  harness:  HARNESS,   // §3.1 — which harnesses/models exist
  sessions: sessions,  // §3.2 — sessions loaded from your storage
  agent:    agent,     // §5   — async fn that runs ONE agent turn
});
```

`mountChat` returns:

| Member | Use |
|---|---|
| `chat.sessions` | The live array (same reference you passed). Mutate + `chat.render()`. |
| `chat.send(session, {md, files})` | Programmatically send a user message (starts a turn). |
| `chat.run(session, script)` | Run an agent script **without** a user message (e.g. reattach to a turn already in progress on the backend). |
| `chat.render()` | Re-render everything after you mutate state from outside. |
| `chat.active` | Currently selected session. |

The UI keeps all state **in memory** on the session objects. Persisting is your job (see §9).

---

## 3. Data model

### 3.1 Harness catalogue

```js
const HARNESS = {
  opencode: { label: 'opencode',    mark: 'OC', models: ['opencode/big-pickle', 'openai/gpt-5'] },
  claude:   { label: 'Claude Code', mark: 'CC', models: ['claude-opus-5-5', 'claude-sonnet-5-5'] },
  // key → used as session.harness
};
```

- `mark` = 2-letter monogram shown in the session list and the new-session dialog.
- `models` = options of the Model dropdown, **first one is the default**. Load this from the backend (e.g. `harness --list-models`).

### 3.2 Session

```ts
type Session = {
  id: string;
  title: string;                 // 'Untitled session' is auto-replaced by the first message
  harness: keyof HARNESS;
  model: string;
  effort: 'off' | 'low' | 'medium' | 'high' | 'max';
  isolated: boolean;
  live: boolean;                 // true = process running ("Active" group), false = offline ("Recent" group)
  updated: number;               // epoch ms — list sort + relative time ("4m", "1d")
  usage: Usage;
  items: Item[];                 // the transcript, in order
};

type Usage = {
  input: number; output: number; cacheRead: number; cacheWrite: number;  // cumulative for the session
  ctx: number;    ctxMax: number;                                        // current context fill / window size
};
```

`mountChat` adds runtime-only fields to each session — **do not persist these**:
`phase, detail, draft, files, queue, allow, run, permResolve, editQ, editVal, hist, histStash`.

### 3.3 Transcript items (`session.items[]`)

Each item has a `t` (type). The renderer is `AC.renderItem(item, index)`.

| `t` | Shape | Renders as |
|---|---|---|
| `sys` | `{ text }` | Centered divider line ("Session started · …", "Turn cancelled"). |
| `user` | `{ md, files?: File[], steer?: true }` | Right bubble, markdown. `steer` adds "Pulled into the running turn". |
| `asst` | `{ md }` | Full-width markdown answer. |
| `think` | `{ md, secs, st?: 'run' }` | Collapsible "Thought for Ns"; shimmering "Thinking" while `st:'run'`. |
| `tools` | `{ ms, calls: Call[], open? }` | One collapsible group per burst of tool calls. |
| `perm` | `{ tool, cmd, reason, st }` | Permission card (see §6). `st: 'pending' \| 'allow' \| 'always' \| 'deny' \| 'cancel'`. |

```ts
type Call = {
  k: 'read' | 'list' | 'grep' | 'edit' | 'write' | 'bash' | string;  // shown uppercase; any string works
  target: string;          // path / command shown in the row (ellipsized)
  st?: 'run' | 'wait' | 'err';   // omitted = done
  note?: string;           // right-side note, e.g. '3 matches', 'exit 0', 'denied'
  input?: string; output?: string;        // shown when expanded (non-edit calls)
  diff?: string[];         // edit/write calls: unified-diff lines ('@@…', '+…', '-…', ' …')
  add?: number; del?: number;             // line counts → "+12 −3" on the row and group
  open?: boolean;          // start expanded
};

type File = { name: string; size: number; url?: string };  // url = thumbnail for images
```

**Grouping rule:** consecutive tool calls between two thinking/assistant items should go in the **same** `tools` item. Start a new `tools` item after any `think`/`asst`/`user`.

The group header is derived: call count, kind counts (`READ 2 · GREP 1`), total `+add −del`, duration `ms`, and a status icon (spinner if any call `run`, clock if any `wait`, ✕ if any `err`, ✓ otherwise). A group with a running/waiting call is forced open.

### 3.4 Markdown

`AC.md(src)` supports: fenced code (with language label + Copy button), `#`–`###`, `-`/`*` lists, `1.` lists, `>` quotes, pipe tables, `---`, inline `code`, `**bold**`, `*italic*`, `[links](https://…)`. HTML is escaped (safe for untrusted model output).
It is intentionally minimal — swap for `marked` / `markdown-it` + sanitizer if you need full CommonMark; keep the `.code` / `.code-head` / `[data-copy]` markup for fenced blocks so Copy keeps working.

---

## 4. Agent status (phase)

One indicator, left of the session title. Label + description show only in its tooltip; screen readers get an announcement on every change.

| Phase | Meaning | Set when (harness event) | Visual |
|---|---|---|---|
| `offline` | Process not running | session stopped / never started / crashed | hollow dot |
| `idle` | Ready for input | turn finished | green dot |
| `thinking` | Reasoning tokens streaming | thinking/reasoning block started | violet + spinner |
| `tool` | A non-edit tool is running | tool_use start (read, grep, bash, …) | teal + spinner |
| `edit` | A file-modifying tool is running | edit/write/patch start | teal + spinner |
| `waiting` | Blocked on user permission | permission request | amber pulse |
| `active` | Streaming the final answer | assistant text started | accent + spinner |

`detail` (string) is shown in the tooltip, e.g. `read · src/App.tsx`, `bash · pnpm tsc`.

Any phase other than `idle`/`offline` counts as **busy**: Enter queues instead of sending, the Send button becomes Stop.

---

## 5. The agent bridge — `agent(session, message, rt)`

Called once per user turn. `message = { md: string, files: File[] }`. Drive the UI **only** through `rt`:

| `rt.` | Does |
|---|---|
| `push(item)` | Append a transcript item, repaint, **returns the same object** — mutate it later and call `paint()`. |
| `phase(name, detail?)` | Set agent status (§4) and repaint. |
| `paint()` | Repaint after mutating items/calls. |
| `ask({ tool, cmd, reason })` | Show a permission card, set phase `waiting`, resolve with `'allow' \| 'always' \| 'deny'`. Resolves `'always'` immediately if the user already allowed that `tool` for this session. |
| `wait(ms)` | Cancellable delay (demo only — you'll await real events instead). |
| `finish(replyMd, tokenCost?)` | Append the final answer, set `idle`, then **auto-send the next queued message** (§7.4). |

**Cancellation:** when the user presses Stop, the pending `rt.wait()` / `rt.ask()` rejects with an internal symbol that `run()` swallows. If you await your own promises (sockets, IPC), also listen for cancellation (see §9, hook `onStopTurn`) and stop the backend process; otherwise your code keeps running after the UI has stopped.

### Mapping a streaming harness to `rt`

```js
async function agent(s, m, rt) {
  const stream = backend.startTurn(s.id, m);            // your IPC / websocket
  let group = null, think = null, text = null;
  for await (const ev of stream) {
    switch (ev.type) {
      case 'thinking_start': think = rt.push({ t: 'think', st: 'run', secs: 0, md: '' }); rt.phase('thinking'); group = null; break;
      case 'thinking_delta': think.md += ev.text; rt.paint(); break;
      case 'thinking_end':   think.st = 'ok'; think.secs = ev.secs; rt.paint(); break;
      case 'tool_start': {
        group ??= rt.push({ t: 'tools', ms: 0, calls: [] });
        const call = { k: ev.kind, target: ev.target, input: ev.input, st: 'run' };
        group.calls.push(call); ev.ref = call;
        rt.phase(isEdit(ev.kind) ? 'edit' : 'tool', `${ev.kind} · ${ev.target}`); break;
      }
      case 'tool_end':        Object.assign(ev.ref, { st: ev.error ? 'err' : undefined, output: ev.output, diff: ev.diff, add: ev.add, del: ev.del, note: ev.note }); group.ms += ev.ms; rt.paint(); break;
      case 'permission':      ev.reply(await rt.ask({ tool: ev.tool, cmd: ev.cmd, reason: ev.reason })); break;
      case 'usage':           Object.assign(s.usage, ev.usage); rt.paint(); break;   // see §8
      case 'text_delta':      rt.phase('active'); /* buffer */ text = (text || '') + ev.text; break;
      case 'done':            return rt.finish(text || '', 0);
    }
  }
}
```

Notes:
- `rt.finish(md, cost)` adds `cost` to `input`, `cost/6` to `output` and `ctx` — **demo arithmetic**. With real usage events, pass `0` and set `s.usage` yourself.
- The final answer is appended in one piece by `finish`. For token-by-token streaming of the answer, `push({t:'asst', md:''})` yourself, append to `md` + `paint()`, then end the turn without `finish` (see hook `onTurnEnd`, §9) — or extend `finish` to accept an existing item.
- To reattach to a turn already running on the backend after reload, call `chat.run(session, rt => resumeStream(session, rt))` at boot (demo does this for session `s2`).

---

## 6. Permissions

- Card shows: tool name, reason sentence, exact command, and three actions: **Allow once**, **Allow for this session**, **Deny**.
- The tool call row shows a clock + "awaiting permission"; the group is forced open.
- After a decision the card collapses to a receipt: "Allowed once / Allowed for this session / Denied / Cancelled · `bash` · cmd".
- "Allow for this session" stores `session.allow[tool] = true` (memory only). Subsequent `rt.ask` for that tool resolves instantly. Persist/forward this to the harness if it has its own allow-list.
- Stop while waiting → card becomes "Cancelled", call becomes ✕ `cancelled`.

---

## 7. User-facing features

### 7.1 Sessions (left rail)
- Grouped **Active** (`live: true`) / **Recent** (`live: false`), each sorted by `updated` desc.
- Row: harness mark, title, `model · effort`, relative time.
- **Search** filters by title + harness key + model (client-side).
- Click a row = switch session. Sessions are fully independent: switching does **not** stop a running turn; each keeps its own draft, attachments, queue and scroll.
- Footer: session count. Last active session id persisted in `localStorage['ac.active']`.

### 7.2 New session (button or ⌘/Ctrl+N)
Dialog fields: Harness (card radio), Model (dropdown, repopulated per harness), Thinking effort (Off/Low/Medium/High/Max, default Medium), Isolated session (switch + ⓘ tooltip — **placeholder copy to replace**), Instructions (optional system prompt).
On "Start session" the UI creates the session object locally and selects it. ⚠ It does **not** call the backend and **drops the Instructions value** today — see hook `onCreateSession` (§9).

### 7.3 Composer
- Auto-growing textarea (max 40vh); ⤢ button toggles a tall editor (52vh).
- **Enter** = send (idle) or queue (busy). **Shift+Enter** = newline.
- **↑ / ↓** = cycle through this session's previous user messages (only when the caret is on the first/last line). Going past the newest restores the unsent draft.
- **Attach**: 📎 button or drag-and-drop anywhere on the chat (dashed overlay). Chips show name + size; **yellow > 200 KB, red > 350 KB** (constants in `AC.sizeCls`). Each chip removable.
- Send button: disabled when empty; becomes **Stop** (stops the current turn only) while busy.
- Offline session: composer replaced by "This session is offline · **Resume**".

⚠ Attachments carry only `{name, size, url}` (url = object-URL for image thumbnails). **File bytes are not read.** In the bridge, keep a reference to the `File` objects (extend `addFiles` in `lib.js`) or upload on attach.

### 7.4 Message queue (while the agent is working)
- **Queue** button / Enter adds the draft (+ files) to `session.queue`.
- Each queued row: index, preview, **✎ edit** (inline; Enter saves, Esc cancels, empty save deletes; also double-click text), **Send now**, **🗑 delete**.
- **Send now** while busy = *steer*: inserts the message into the running turn as a `user` item with `steer: true`. ⚠ The UI only appends it to the transcript — your bridge must forward it to the harness (hook `onSteer`, §9).
- When a turn finishes (`rt.finish`), the first queued message (skipping one being edited) is sent automatically.
- Queue is memory-only; cleared on Stop session.

### 7.5 Header
- Status indicator (§4) · title · meta line: `Harness / model · effort` + 🔒 if isolated.
- **Token rings** (§8).
- **⋮ menu**: *Stop session* (disabled when offline) and *Delete session…* (confirmation dialog).

### 7.6 Session lifecycle actions
| Action | UI effect | Backend call needed |
|---|---|---|
| Stop turn (■ in composer) | cancels `rt`, running calls → ✕ cancelled, pending permission → Cancelled, adds "Turn cancelled", phase `idle` | interrupt the harness turn |
| Stop session (⋮) | stop turn + `live=false`, clears draft/files/queue, adds "Session stopped", phase `offline` | kill the process |
| Resume (offline composer) | `live=true`, adds "Session resumed", phase `idle` | restart process with same session id / history |
| Delete (⋮ → confirm) | stops turn, removes from list, selects most recent | delete stored transcript |

### 7.7 Thread affordances
- Code blocks: **Copy** button (clipboard API).
- Tool groups: expand group, expand each call, **Expand all / Collapse all** (groups with >1 call).
- Open/closed state of `<details>` is preserved across repaints; auto-scroll sticks to bottom only if the user was already near the bottom.

### 7.8 Empty states
- New session with no messages: harness mark + "Ready when you are" + config summary.
- No sessions at all: "No sessions yet" + Start a session.
- Search with no match: "No sessions match “…”".

### 7.9 Theming
- Themes: `light, dark, dim, midnight, mist, contrast`; accents: `blue, indigo, violet, pink, red, orange, green, teal`. Picker = palette button (rail head).
- Persisted in `localStorage['ac.theme']`, `['ac.accent']`.
- **Add a theme**: one `[data-theme="name"] { color-scheme; --bg; --surface; --fg; --muted; --border; --label? }` block in `style.css`. **Add an accent**: `[data-accent="name"] { --accent-h: <hue>; }`. The picker discovers them from the stylesheet (fallback list in `lib.js` when stylesheet rules are unreadable, e.g. `file://`).
- Requires `light-dark()` CSS (Safari 17.5+, Chromium 123+). Tauri on macOS 14.5+ is fine.

### 7.10 Mobile (≤ 820 px)
Rail becomes an off-canvas drawer (☰ button, tap scrim to close), 40–44 px touch targets, safe-area insets, 16 px textarea (no iOS zoom), compact tool rows, full-width permission buttons.

---

## 8. Token usage rings

Two 20 px rings in the header; numbers only in the hover/focus popup.

| Ring | Value | Notes |
|---|---|---|
| Total | segmented: input+cache vs output share of `input+output+cacheRead+cacheWrite` | accent color |
| Context | `ctx / ctxMax` | neutral; **amber > 80 %**, **red > 95 %** |

Popup: context % + `ctx / ctxMax` + bar, then Input, Cache read, Cache write, Output, Total (all `toLocaleString`).
Feed it by assigning `session.usage` fields from harness usage events and calling `rt.paint()` (inside a turn) or `chat.render()` (outside).

---

## 9. Integration hooks to add

The prototype mutates state locally. These are the places in `lib.js → AC.mountChat` where a backend call belongs. Suggested approach: add optional callbacks to the `cfg` object and invoke them at these points.

| Hook (suggested name) | Where in `lib.js` | Payload |
|---|---|---|
| `onCreateSession(fields)` → returns session (or id) | `dlg` `close` handler | `{harness, model, effort, isolated, instructions}` (read `form.elements.instr.value` — currently ignored) |
| `onStopTurn(session)` | `stopTurn()` | interrupt running turn |
| `onStopSession(session)` | `bindMenu(... action === 'stop')` | kill process |
| `onResume(session)` | `wrap` click handler, `[data-resume]` | restart process |
| `onDelete(session)` | `delDlg` `close` handler | delete persisted data |
| `onSteer(session, message)` | `pullNow()` when busy | inject mid-turn message |
| `onAllowAlways(session, tool)` | `rt.ask` → `'always'` branch | persist allow-list |
| `onAttach(session, File[])` | `addFiles()` | upload / keep raw `File` |
| `onSessionChange(session)` | anywhere you want autosave (e.g. inside `paint`) | persist transcript/title/usage |

Everything else (rendering, queue, history, menus, theme, a11y) needs no backend.

---

## 10. Persistence checklist

Persist per session: `id, title, harness, model, effort, isolated, live, updated, usage, items` (+ `allow` if you want "Allow for this session" to survive reloads).
Do **not** persist runtime fields (§3.2). On load, any item left in a running state (`think.st:'run'`, call `st:'run'|'wait'`, `perm.st:'pending'`) should either be reattached with `chat.run()` or normalized to cancelled.

`localStorage` keys used by the UI: `ac.active`, `ac.theme`, `ac.accent` (all wrapped in try/catch; safe in sandboxed iframes).

---

## 11. Accessibility contract (keep when extending)

- Status changes are announced via `#announce` (`role=status`, polite).
- Icon-only buttons have `aria-label`; menu supports ↑/↓/Esc; dialogs are native `<dialog>` (focus trap + Esc for free).
- Permission card is `role=group`; status tooltip is wired with `aria-describedby`.
- `prefers-reduced-motion` stops spinners/shimmer/transitions — never use motion as the only signal.

---

## 12. Known prototype shortcuts

| Shortcut | Upgrade path |
|---|---|
| Minimal markdown renderer | `marked` / `markdown-it` + DOMPurify |
| Full re-render of the thread on every `paint()` | fine for hundreds of items; switch to keyed append/patch for very long transcripts or token streaming |
| Image object-URLs never revoked | revoke on chip removal / send |
| Attachment size thresholds hard-coded | move `AC.sizeCls` limits to config |
| `rt.finish` usage arithmetic | pass real usage, cost `0` |
| Isolated tooltip copy is a placeholder | replace text in `AC.tpl.newSessionForm` |
| Harness/model lists are static demo data | load from backend at boot |
