/* Agent Chat — demo data + scripted agent for chat.html (prototype only).
 * Replace this file with the real harness bridge: build `sessions` from storage
 * and implement `agent(session, message, rt)` by forwarding harness events to rt.
 */
const HARNESS = {
  opencode: { label: 'opencode', mark: 'OC', models: ['opencode/big-pickle', 'anthropic/claude-sonnet-5-5', 'openai/gpt-5'] },
  claude:   { label: 'Claude Code', mark: 'CC', models: ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5'] },
  codex:    { label: 'Codex', mark: 'CX', models: ['gpt-5-codex', 'gpt-5', 'gpt-5-mini'] },
  gemini:   { label: 'Gemini CLI', mark: 'GM', models: ['gemini-2.5-pro', 'gemini-2.5-flash'] },
};
const H = 3600e3, now = Date.now();

const sessions = [
  { id: 's1', title: 'Token rings in status bar', harness: 'claude', model: 'claude-sonnet-5-5', effort: 'high', isolated: true, live: true, updated: now - 4 * 60e3,
    usage: { input: 812400, output: 96300, cacheRead: 3910000, cacheWrite: 214000, ctx: 61000, ctxMax: 200000 },
    items: [
      { t: 'sys', text: 'Session started · Claude Code · isolated' },
      { t: 'user', md: 'The status bar shows `context 31681 / 200000` as plain text. Replace it with two rings — **total tokens** and **context usage**. Keep it inside `StatusBar.tsx`.' },
      { t: 'think', secs: 4, md: 'Need to find where usage events land. Probably the session store receives `usage` from the harness bridge. Grep for `contextTokens` first, then read StatusBar and the store before touching anything.' },
      { t: 'tools', ms: 1840, calls: [
        { k: 'grep', target: 'contextTokens  src/', note: '3 matches', input: 'rg -n "contextTokens" src/', output: 'src/store/session.ts:42:  contextTokens: number\nsrc/store/session.ts:88:    s.contextTokens = ev.usage.context\nsrc/components/StatusBar.tsx:19:  context {contextTokens} / {contextMax}' },
        { k: 'read', target: 'src/components/StatusBar.tsx', note: '34 lines', input: 'src/components/StatusBar.tsx', output: 'export function StatusBar() {\n  const { status, contextTokens, contextMax } = useSession()\n  return (\n    <footer className="status">\n      <span>{status}</span>\n      <span>context {contextTokens} / {contextMax}</span>\n    </footer>\n  )\n}' },
        { k: 'read', target: 'src/store/session.ts', note: '112 lines', input: 'src/store/session.ts  (lines 30–100)', output: 'interface SessionState {\n  status: string\n  contextTokens: number\n  contextMax: number\n  totalTokens: number\n}' },
      ]},
      { t: 'think', secs: 2, md: '`totalTokens` already exists in the store, so no new plumbing. A small `TokenRing` component with `stroke-dasharray` is enough — no chart library.' },
      { t: 'tools', ms: 6120, calls: [
        { k: 'write', target: 'src/components/TokenRing.tsx', note: '+38', add: 38, diff: ['@@ new file @@', '+export function TokenRing({ value, max, size = 16 }: Props) {', '+  const r = (size - 3) / 2, c = 2 * Math.PI * r', '+  const pct = Math.min(value / max, 1)', '+  return (', '+    <svg width={size} height={size} className="ring">', '+      <circle r={r} cx={size/2} cy={size/2} className="track" />', '+      <circle r={r} cx={size/2} cy={size/2}', '+        strokeDasharray={`${pct * c} ${c}`} />', '+    </svg>', '+  )', '+}'] },
        { k: 'edit', target: 'src/components/StatusBar.tsx', note: '+9 −2', add: 9, del: 2, diff: ['@@ -14,8 +14,15 @@', '   return (', '     <footer className="status">', '       <span>{status}</span>', '-      <span>context {contextTokens} / {contextMax}</span>', '-    </footer>', '+      <span className="usage">', '+        <TokenRing value={totalTokens} max={totalTokens} />', '+        {fmt(totalTokens)} tot', '+        <TokenRing value={contextTokens} max={contextMax} />', '+        {fmt(contextTokens)} ctx', '+      </span>', '+    </footer>'] },
        { k: 'bash', target: 'pnpm tsc --noEmit', note: 'exit 0', input: 'pnpm tsc --noEmit', output: '✓ no type errors (2.9s)' },
      ]},
      { t: 'asst', md: 'Done. The status bar now renders two rings instead of the raw counter:\n\n- **Total** — cumulative tokens for the session\n- **Context** — `used / window`, turns amber past 80% and red past 95%\n\n```tsx\n<TokenRing value={contextTokens} max={contextMax} />\n```\n\n| File | Change |\n|---|---|\n| `TokenRing.tsx` | new · 38 lines |\n| `StatusBar.tsx` | swapped text for rings |\n\nTypecheck passes. Want a hover popover with the input / output / cache breakdown next?' },
    ]},
  { id: 's2', title: 'Fix xterm resize on panel drag', harness: 'codex', model: 'gpt-5-codex', effort: 'high', isolated: false, live: true, updated: now - 52 * 60e3,
    usage: { input: 204000, output: 31200, cacheRead: 640000, cacheWrite: 0, ctx: 168000, ctxMax: 200000 },
    items: [
      { t: 'sys', text: 'Session started · Codex · not isolated' },
      { t: 'user', md: 'The agent terminal panel keeps the old cols/rows after I drag the splitter. Fix it.' },
      { t: 'think', secs: 3, md: 'xterm needs `fitAddon.fit()` after the container resizes. A `ResizeObserver` on the panel wrapper is the native way — no window resize listener.' },
      { t: 'tools', ms: 2310, calls: [
        { k: 'read', target: 'src/components/AgentTerminal.tsx', note: '61 lines', input: 'src/components/AgentTerminal.tsx', output: 'useEffect(() => {\n  const term = new Terminal()\n  term.loadAddon(fit)\n  term.open(ref.current!)\n  fit.fit()\n}, [])' },
        { k: 'edit', target: 'src/components/AgentTerminal.tsx', note: '+4', add: 4, diff: ['@@ -22,6 +22,10 @@', '   term.open(ref.current!)', '   fit.fit()', '+  const ro = new ResizeObserver(() => fit.fit())', '+  ro.observe(ref.current!)', '+  return () => ro.disconnect()', '+', ' }, [])'] },
      ]},
    ]},
  { id: 's3', title: 'Read project docs', harness: 'opencode', model: 'opencode/big-pickle', effort: 'medium', isolated: false, live: false, updated: now - 26 * H,
    usage: { input: 31681, output: 2400, cacheRead: 0, cacheWrite: 0, ctx: 31681, ctxMax: 200000 },
    items: [
      { t: 'sys', text: 'Session started · opencode' },
      { t: 'user', md: 'read the files' },
      { t: 'think', secs: 5, md: 'Ambiguous — probably the project docs. Working directory is the opencode work dir, but the workspace root is the app. Read AGENTS.md, README.md and list `_docs/`.' },
      { t: 'tools', ms: 940, calls: [
        { k: 'read', target: '/Users/mdn/works/projects/app-ly/README.md', note: '88 lines', input: 'README.md', output: '# app-ly\nTauri shell for local agent harnesses…' },
        { k: 'list', target: '/Users/mdn/works/projects/app-ly/_docs', note: '6 entries', input: '_docs/', output: 'agents.md\narchitecture.md\nharnesses.md\nreleases.md\nstyle.md\nterminal.md' },
        { k: 'read', target: '/Users/mdn/works/projects/app-ly/app.toml', note: '24 lines', input: 'app.toml', output: '[app]\nname = "app-ly"\n[harness]\ndefault = "opencode"' },
      ]},
      { t: 'asst', md: 'Read the key project files:\n\n1. `README.md` — Tauri shell for local agent harnesses\n2. `_docs/` — six guides, `agents.md` already in context\n3. `app.toml` — default harness is **opencode**\n\nWhat would you like to work on?' },
      { t: 'sys', text: 'Session ended (stopped)' },
    ]},
  { id: 's4', title: 'Tauri updater config', harness: 'claude', model: 'claude-opus-5-5', effort: 'max', isolated: true, live: false, updated: now - 74 * H,
    usage: { input: 98000, output: 12100, cacheRead: 210000, cacheWrite: 18000, ctx: 44200, ctxMax: 200000 },
    items: [
      { t: 'sys', text: 'Session started · Claude Code · isolated' },
      { t: 'user', md: 'What do I need in `tauri.conf.json` to enable the updater?' },
      { t: 'asst', md: '### Updater checklist\n\n- Add the `updater` plugin and its **public key**\n- Set `endpoints` to your release JSON\n- Sign builds with the private key in CI\n\n> Keep the private key out of the repo — use a CI secret.' },
      { t: 'sys', text: 'Session ended (completed)' },
    ]},
];

// One simulated turn: think → grep → read → edit → bash (asks permission) → reply.
async function agent(s, m, rt) {
  const t0 = Date.now();
  const think = rt.push({ t: 'think', st: 'run', secs: 0, md: 'Reading the request and deciding which files to inspect first.' });
  rt.phase('thinking');
  await rt.wait(1400); think.st = 'ok'; think.secs = 1;
  const g = rt.push({ t: 'tools', ms: 0, calls: [] });
  const step = async (call, phase, detail, ms) => { call.st = 'run'; g.calls.push(call); rt.phase(phase, detail); await rt.wait(ms); call.st = 'ok'; };
  await step({ k: 'grep', target: 'TODO  src/', note: '2 matches', input: 'rg -n "TODO" src/', output: 'src/App.tsx:12: // TODO wire session list\nsrc/store/session.ts:7: // TODO persist' }, 'tool', 'grep · TODO src/', 900);
  await step({ k: 'read', target: 'src/App.tsx', note: '58 lines', input: 'src/App.tsx', output: 'export default function App() { … }' }, 'tool', 'read · src/App.tsx', 800);
  await step({ k: 'edit', target: 'src/App.tsx', add: 2, del: 1, diff: ['@@ -10,4 +10,5 @@', '   return (', '-    // TODO wire session list', '+    <SessionList sessions={sessions} />', '+    <ChatPane id={activeId} />', '   )'] }, 'edit', 'src/App.tsx', 1100);
  const ran = await bash(s, rt, g, 'pnpm tsc --noEmit', '✓ no type errors (2.4s)');
  g.ms = Date.now() - t0 - 1400;
  await rt.finish(`*Simulated reply — prototype only.*\n\nI wired the session list into \`App.tsx\`${ran ? ' and the typecheck passes' : '. You denied the typecheck, so it **has not been verified**'}.\n\n\`\`\`ts\nconst session = await harness.start({ model, effort })\n\`\`\``, 4800);
}

// A shell call that needs permission (skipped once the user picked "Allow for this session").
async function bash(s, rt, g, cmd, output) {
  const call = { k: 'bash', st: 'wait', target: cmd, input: cmd, output, note: 'exit 0' };
  g.calls.push(call);
  const decision = await rt.ask({ tool: 'bash', cmd, reason: `${HARNESS[s.harness].label} wants to run a shell command ${s.isolated ? 'inside the isolated workspace' : 'on your machine'}.` });
  if (decision === 'deny') { call.st = 'err'; call.note = 'denied'; call.output = 'Permission denied by user'; rt.paint(); return false; }
  call.st = 'run'; rt.phase('tool', `bash · ${cmd}`);
  await rt.wait(1300); call.st = 'ok'; rt.paint(); return true;
}

const chat = AC.mountChat({ harness: HARNESS, sessions, agent });

// s2 opens mid-turn, blocked on a permission request.
const s2 = sessions.find(s => s.id === 's2');
chat.run(s2, async rt => {
  const g = rt.push({ t: 'tools', ms: 0, calls: [] });
  s2.updated = now - 2 * 60e3;
  const ran = await bash(s2, rt, g, 'pnpm vitest run src/components/AgentTerminal.test.tsx', '✓ AgentTerminal › refits on container resize (41 ms)\n\nTests  1 passed (1)');
  g.ms = 1300;
  await rt.finish(`Added a \`ResizeObserver\` on the terminal container, so \`fit()\` runs on every splitter drag — not only on window resize.${ran ? ' The resize test passes.' : '\n\n> Test run was denied, so the fix is **untested**.'}`, 3100);
});
