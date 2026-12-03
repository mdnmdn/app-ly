/* Agent Chat — bridge between the UI (lib.js, AC.mountChat) and window.shell.agent.
 *
 *   boot        isEnabled → harness catalogue (listHarnesses + config) → history() → mountChat
 *   catalogue   configured entries + built-in ids (*-acp hidden unless configured); models and
 *               thinking levels are discovered lazily (listModels / listThinking) when the
 *               new-session dialog picks a harness, cached in memory
 *   sessions    history() entries; live ones replay their transcript at boot and reattach to a
 *               running turn, offline ones replay theirs when first selected
 *   events      one reducer per session turns the ACP-shaped stream (onUpdate, and transcript()
 *               replays, same envelopes) into transcript items; live turns go through `rt`
 *   hooks       start / resume / cancel / stop / deleteSession / send (attachments as base64)
 *   settings    the header's settings popover (settingsFor / onChangeSettings): setConfigOption on
 *               a liveConfig harness, else stop + resume(id, overrides); offline: kept for Resume
 *   links       markdown links open in the system browser (shell.openWindow target "browser")
 *
 * Nothing is persisted here: the backend stores transcripts; the only localStorage entry is the
 * remembered harness + model (as the previous chat did).
 */
(() => {
  'use strict';
  const AC = window.AC, $ = AC.$;
  const agent = window.shell && window.shell.agent;

  // ── constants ──────────────────────────────────────────────────────────
  // Remembered picks (harness + model only, never instructions / isolation / permission mode,
  // so nothing stored can widen the next session). Same `app-ly.chat.*` namespace as lib.js;
  // the previous chat page's key is read once as a fallback and removed after migration.
  const SETTINGS_KEY = 'app-ly.chat.settings';
  const LEGACY_SETTINGS_KEY = '__app-ly__.agent-chat-settings';
  // Harness ids hidden from the picker unless configured; built-in ids ending in -acp too.
  const HIDDEN = new Set(['claude-acp', 'codex-acp']);
  // Fallback for claude when the backend omits permissionModes (an older backend).
  const CLAUDE_PERMISSION_MODES = [
    { id: 'acceptEdits', label: 'Accept edits' },
    { id: 'manual', label: 'Manual' },
    { id: 'plan', label: 'Plan' },
  ];
  const NICE = {
    claude: 'Claude Code', 'claude-code': 'Claude Code', 'claude-code-acp': 'Claude Code (ACP)', 'claude-acp': 'Claude Code (ACP)',
    codex: 'Codex', 'codex-acp': 'Codex (ACP)', opencode: 'opencode', grok: 'Grok', copilot: 'GitHub Copilot',
  };
  const MAX_FILES = 10, MAX_BYTES = 10 * 1024 * 1024; // backend limits per prompt
  const CLIP = 20000, DIFF_MAX_LINES = 400, DIFF_MAX_CELLS = 1e6;
  const CANCEL_OPT = '__cancel__';
  // Permission modes known to answer prompts unattended. The backend refuses a permission answer
  // whose option id names one of these unless [agent] allowedPermissionModes lists it (an ACP
  // adapter's plan-exit "bypassPermissions" option, say), so the card shows it disabled.
  const UNATTENDED_MODES = new Set(['bypasspermissions', 'dontask', 'auto', 'danger-full-access']);
  const MODE_REFUSED = "Not allowed by this app's agent settings ([agent] allowedPermissionModes)";

  // ── small helpers ──────────────────────────────────────────────────────
  const errText = AC.errText;
  const now = () => Date.now();
  const niceName = key => NICE[key] || key;
  const monogram = label => {
    const words = String(label).replace(/\(.*?\)/g, '').split(/[\s_\-/]+/).filter(w => /[A-Za-z0-9]/.test(w));
    const m = words.length >= 2 ? words[0][0] + words[1][0] : String(label).replace(/[^A-Za-z0-9]/g, '').slice(0, 2);
    return (m || '?').toUpperCase();
  };
  const isIsolated = v => v === true || (typeof v === 'string' && v !== '');
  const isoText = v => v === true ? 'isolated' : typeof v === 'string' && v ? `isolated (${v})` : 'not isolated';
  const clip = t => t.length > CLIP ? t.slice(0, CLIP) + `\n… (${t.length - CLIP} more characters)` : t;
  const pretty = v => { if (typeof v === 'string') return v; try { return JSON.stringify(v, null, 2); } catch { return String(v); } };
  const compactJson = v => { try { const t = JSON.stringify(v); return t && t !== '{}' && t !== '[]' && t !== 'null' ? t : ''; } catch { return ''; } };
  // an error for a message that never reached the backend: lib marks it "Not sent" and restores it
  const unsent = e => { const err = e instanceof Error ? e : new Error(errText(e)); err.unsent = true; return err; };
  const deferred = () => { let resolve; const promise = new Promise(r => resolve = r); return { promise, resolve }; };
  const raf = window.requestAnimationFrame ? cb => window.requestAnimationFrame(cb) : cb => setTimeout(cb, 16);

  function loadSettings() {
    try {
      let raw = localStorage.getItem(SETTINGS_KEY);
      const legacy = localStorage.getItem(LEGACY_SETTINGS_KEY);
      if (legacy !== null) {
        if (raw === null) { raw = legacy; localStorage.setItem(SETTINGS_KEY, legacy); }
        localStorage.removeItem(LEGACY_SETTINGS_KEY);
      }
      const v = JSON.parse(raw || '{}') || {};
      return { harness: typeof v.harness === 'string' ? v.harness : '', model: typeof v.model === 'string' ? v.model : '' };
    } catch { return { harness: '', model: '' }; }
  }
  function saveSettings(harness, model) {
    try { localStorage.setItem(SETTINGS_KEY, JSON.stringify({ harness, model: model || null })); } catch {}
  }

  // ── unavailable states ─────────────────────────────────────────────────
  function unavailable(title, text) {
    $('themePop').innerHTML = AC.tpl.themePicker();
    AC.initTheme({ btn: $('themeBtn'), pop: $('themePop') });
    $('newBtn').disabled = true; $('search').disabled = true;
    $('statusInd').hidden = true; $('usage').hidden = true; $('metaLine').disabled = true;
    $('title').textContent = 'Agent Chat'; $('sessCount').textContent = '';
    $('threadInner').style.minHeight = '100%';
    $('threadInner').innerHTML = `<div class="fresh" data-od-id="agent-unavailable"><h2>${AC.esc(title)}</h2><p>${AC.esc(text)}</p></div>`;
  }

  // ── links: system browser, never this window ───────────────────────────
  // Agent windows have no popup handler and a navigation guard that keeps them on the chat page,
  // so a link would either do nothing or be refused. http(s) links go to the system browser.
  function onLink(e) {
    const a = e.target.closest && e.target.closest('a[href]');
    if (!a || (e.type === 'auxclick' && e.button !== 1)) return;
    e.preventDefault();
    const href = a.getAttribute('href') || '';
    if (!/^https?:\/\//i.test(href)) return;
    const open = window.shell && window.shell.openWindow;
    if (open) Promise.resolve(open(href, { target: 'browser' })).catch(err => console.warn('open link:', err));
  }
  document.addEventListener('click', onLink, true);
  document.addEventListener('auxclick', onLink, true);

  // ── harness catalogue ──────────────────────────────────────────────────
  const HARNESS = {};          // key → lib catalogue entry (mutated in place: the dialog holds the reference)
  const META = new Map();      // key / built-in id → raw listHarnesses entry (steer, modes, …), hidden ones too
  const DISC = new Map();      // key → { done, models: [{id,default}], thinking: {models:{…}} }
  let CONFIG = {}, configuredCount = 0, settings = loadSettings();

  function modesOf(key) {
    const e = META.get(key) || {};
    const raw = Array.isArray(e.permissionModes) ? e.permissionModes
      : /claude/i.test(`${key} ${e.id || ''}`) ? CLAUDE_PERMISSION_MODES : [];
    const seen = new Set(), out = [];
    for (const m of raw) {
      const id = typeof m === 'string' ? m : m && m.id;
      if (!id || id === 'default' || seen.has(id)) continue;
      seen.add(id); out.push({ id, label: typeof m === 'string' ? m : m.label || m.name || id });
    }
    return out;
  }
  const modeLabel = (key, id) => !id ? null : (modesOf(key).find(m => m.id === id) || { label: id }).label;
  const capsOf = (key, hid) => META.get(key) || META.get(hid) || null;

  function isoDefault() { return !!(CONFIG.isolate && String(CONFIG.isolate).trim()); }
  function entryFor(key, e, configured, globalIso) {
    const supports = typeof e.supportsIsolation === 'boolean' ? e.supportsIsolation : globalIso;
    const profile = isoDefault() ? String(CONFIG.isolate).trim() : '';
    const label = niceName(key) + (configured ? '' : ' (built-in)');
    const modes = modesOf(key);
    let isolation = true, isolationHint;
    if (supports === false) { isolation = false; isolationHint = 'Not supported by this harness.'; }
    else if (profile && !CONFIG.allowJsIsolationOverride) { isolation = 'forced'; isolationHint = `Required by [agent] isolate = "${profile}".`; }
    return {
      label, mark: monogram(niceName(key)),
      models: [], defaultModel: (settings.harness === key && settings.model) || CONFIG.defaultModel || '',
      modelPlaceholder: 'Harness default',
      efforts: false, // until listThinking reports levels
      isolation, isolationDefault: !!profile, isolationHint,
      permissionModes: modes.length ? [{ id: '', label: 'Default' }, ...modes] : [], defaultPermissionMode: '',
      // steer only when the backend says so; attachments / multiTurn assumed unless reported false
      steer: e.steer === true, supportsResume: e.supportsResume !== false, liveConfig: e.liveConfig === true,
      attachments: e.supportsAttachments !== false, multiTurn: e.multiTurn !== false,
    };
  }

  async function buildCatalogue() {
    const listing = (await agent.listHarnesses()) || {};
    CONFIG = (await agent.config().catch(() => ({}))) || {};
    const harnesses = Array.isArray(listing.harnesses) ? listing.harnesses.filter(h => h && h.name) : [];
    const builtin = (Array.isArray(listing.builtin) ? listing.builtin : [])
      .map(b => typeof b === 'string' ? { id: b } : b || {}).filter(b => b.id);
    const globalIso = typeof listing.supportsIsolation === 'boolean' ? listing.supportsIsolation : undefined;
    const hidden = new Set(HIDDEN);
    builtin.forEach(b => { if (/-acp$/.test(b.id)) hidden.add(b.id); });
    builtin.forEach(b => META.set(b.id, b));
    harnesses.forEach(h => META.set(h.name, h));
    configuredCount = harnesses.length;
    for (const h of harnesses) HARNESS[h.name] = entryFor(h.name, h, true, globalIso);
    for (const b of builtin) if (!HARNESS[b.id] && !hidden.has(b.id)) HARNESS[b.id] = entryFor(b.id, b, false, globalIso);
  }

  // thinking levels for one model: { values, def }
  function levelsFor(key, model) {
    const T = DISC.get(key)?.thinking?.models || {};
    const h = HARNESS[key] || {};
    const pick = T[model] || T[h.defaultModel] || T[Object.keys(T)[0]];
    const values = (pick?.levels || []).map(l => String(l.value)).filter(Boolean);
    return { values, def: values.includes(pick?.defaultLevel) ? pick.defaultLevel : undefined };
  }

  // listModels + listThinking, once per harness (successes cached; a failure falls back to free text)
  function discover(key) {
    let d = DISC.get(key);
    if (d) return d.promise;
    d = { done: false };
    DISC.set(key, d);
    const h = HARNESS[key];
    if (h) h.modelPlaceholder = 'Loading models…';
    d.promise = Promise.allSettled([agent.listModels(key), agent.listThinking(key)]).then(([m, t]) => {
      d.done = true;
      if (!h) return;
      h.modelPlaceholder = 'Harness default';
      if (m.status === 'fulfilled' && Array.isArray(m.value) && m.value.length) {
        const ids = m.value.map(x => x && String(x.id)).filter(Boolean);
        h.models = ids;
        if (!ids.includes(h.defaultModel)) h.defaultModel = (m.value.find(x => x && x.default) || {}).id || ids[0];
      }
      if (t.status === 'fulfilled' && t.value) d.thinking = t.value;
      const L = levelsFor(key, h.defaultModel);
      h.efforts = L.values.length ? L.values : false;
      h.defaultEffort = L.def;
      if (m.status === 'rejected') console.warn(`listModels(${key}):`, m.reason);
      if (t.status === 'rejected') console.warn(`listThinking(${key}):`, t.reason);
    });
    return d.promise;
  }

  // ── new-session dialog integration (lib renders it; the bridge feeds it) ──
  function wireDialog() {
    const dlg = $('dlg');
    const formOf = () => dlg.querySelector('form');
    const role = (form, r) => form.querySelector(`[data-role="${r}"]`);
    const keyOf = form => form.elements.harness && form.elements.harness.value;

    function refreshEffort(form) {
      const key = keyOf(form), box = role(form, 'effortField');
      if (!key || !box) return;
      const prev = form.elements.effort && form.elements.effort.value;
      const L = levelsFor(key, form.elements.model ? form.elements.model.value : '');
      const def = L.values.includes(prev) ? prev : L.def;
      box.innerHTML = AC.tpl.effortField({ efforts: L.values.length ? L.values : false, defaultEffort: def });
      box.hidden = !L.values.length;
      role(form, 'row2').classList.toggle('single', !L.values.length);
    }
    function picked(form) {
      const key = keyOf(form);
      if (!key) return;
      refreshEffort(form);
      const d = DISC.get(key);
      if (d && d.done) return;
      const input = form.elements.model;
      if (input && input.tagName === 'INPUT') input.placeholder = 'Loading models…';
      discover(key).then(() => {
        if (!dlg.open || formOf() !== form || keyOf(form) !== key) return;
        // re-render the per-harness fields, keeping what the user already chose
        const f = form.elements, model = f.model ? f.model.value.trim() : '', mode = f.permissionMode ? f.permissionMode.value : null;
        const iso = f.isolated && !f.isolated.disabled ? f.isolated.checked : null, isoTouched = iso !== null && iso !== !!HARNESS[key].isolationDefault;
        const radio = form.querySelector('input[name="harness"]:checked');
        radio && radio.dispatchEvent(new Event('change', { bubbles: true }));
        if (model && f.model && [...(f.model.options || [])].some(o => o.value === model)) f.model.value = model;
        else if (model && f.model && f.model.tagName === 'INPUT') f.model.value = model;
        if (mode != null && f.permissionMode && [...f.permissionMode.options].some(o => o.value === mode)) f.permissionMode.value = mode;
        if (isoTouched && f.isolated && !f.isolated.disabled) { f.isolated.checked = iso; f.isolated.dispatchEvent(new Event('change', { bubbles: true })); }
        refreshEffort(form);
      });
    }
    function opened() {
      const form = formOf();
      if (!form || form.dataset.bridged) return;
      form.dataset.bridged = '1';
      const keys = Object.keys(HARNESS);
      const hint = text => { const p = document.createElement('p'); p.className = 'dlg-empty'; p.dataset.role = 'harnessHint'; p.style.marginTop = '8px'; p.textContent = text; return p; };
      const grid = form.querySelector('.harness-grid') || form.querySelector('.dlg-empty');
      if (!keys.length) grid?.after(hint('Add [[agent.harnesses]] entries to app.toml or register one with shell.agent.setupHarness().'));
      else if (!configuredCount) grid?.after(hint('No [[agent.harnesses]] configured; built-in harnesses use their default executable.'));
      // preselect the remembered harness (lib checks the first one)
      const cssEsc = v => window.CSS && CSS.escape ? CSS.escape(v) : String(v).replace(/["\\]/g, '\\$&');
      const saved = settings.harness && form.querySelector(`input[name="harness"][value="${cssEsc(settings.harness)}"]`);
      if (saved && !saved.checked) { saved.checked = true; saved.dispatchEvent(new Event('change', { bubbles: true })); }
      else picked(form);
    }
    new MutationObserver(() => { if (dlg.open) opened(); }).observe(dlg, { attributes: true, attributeFilter: ['open'] });
    // runs after lib's own form listener (it re-renders the fields first)
    dlg.addEventListener('change', e => {
      const form = e.target.form; if (!form) return;
      if (e.target.name === 'harness') picked(form);
      if (e.target.name === 'model') refreshEffort(form);
    });
  }

  // ── per-session bridge state ───────────────────────────────────────────
  // Runtime only. rt: the live turn's runtime (null when none); rtWait: resolves when one arrives.
  const B = new Map();
  const newState = (o = {}) => Object.assign({
    loaded: false, loading: null, buf: [], rt: null, rtWait: null,
    think: null, group: null, text: null, plan: null, calls: new Map(), perms: new Map(), anon: 0,
    echo: 0, turnOpen: false, expectStart: false, starts: 0, hid: '',
    // settings: cfg = config options the harness advertised (config_option_update), by kind
    // (model / effort / mode) → { id, options }; pending = resume overrides chosen while offline
    // (pendingPatch: the same as session fields); swallowEnd = session_ended events of our own
    // restart (stop + resume) still to come.
    cfg: {}, pending: null, pendingPatch: null, swallowEnd: 0,
    // turn bookkeeping (live): `started` counts prompts/turns opened, `ended` the turn_ended events
    // seen; `cancelAt` is the ordinal (ended + 1 at the time) of the turn the user stopped, 0 = none.
    // `prompted`: a prompt went to the current process (one-shot harnesses take only one).
    started: 0, ended: 0, cancelAt: 0, prompted: false,
  }, o);
  const stateOf = s => { let st = B.get(s.id); if (!st) B.set(s.id, st = newState({ loaded: true })); return st; };
  const mine = new Set(); // sessions this window started or resumed (stopped on unload)
  let chat = null;

  const usageFrom = u => ({
    input: +u?.input || 0, output: (+u?.output || 0) + (+u?.thinking || 0),
    cacheRead: +u?.cacheRead || 0, cacheWrite: +u?.cacheWrite || 0, ctx: +u?.used || 0, ctxMax: +u?.size || 0,
  });
  function fromHistory(h) {
    const key = h.name || h.harness;
    return {
      id: h.sessionId, title: h.title || 'Untitled session', harness: key, model: h.model || '', effort: h.thinking || null,
      permissionMode: modeLabel(key, h.permissionMode), isolated: isIsolated(h.isolate), live: !!h.live,
      updated: h.updatedAt || h.createdAt || now(), usage: usageFrom(h.usage), items: [],
    };
  }

  // ── repaint + phase ────────────────────────────────────────────────────
  const dirty = new Set(); let frame = 0;
  function paintSoon(s) {
    dirty.add(s);
    frame ||= raf(() => { frame = 0; const l = [...dirty]; dirty.clear(); l.forEach(x => chat.sessions.includes(x) && chat.paint(x)); });
  }
  // The user stopped a turn whose turn_ended has not come yet and nothing newer was sent: that
  // turn's trailing events neither set phases nor reopen a turn.
  const muted = st => !!st.cancelAt && st.started <= st.cancelAt;
  // a turn the backend runs that this window did not send (another window's prompt, a reattach)
  function resetTurns(st) { st.started = st.ended = st.cancelAt = 0; st.turnOpen = false; st.prompted = false; }
  function openTurn(st) { if (!st.turnOpen) { st.turnOpen = true; if (st.started <= st.ended) st.started = st.ended + 1; } }
  function setPhase(s, st, p, d = '') {
    if (!s.run || muted(st)) return;
    if (s.phase === 'waiting' && s.items.some(i => i.t === 'perm' && i.st === 'pending')) return;
    if (s.phase === p && s.detail === d) return;
    chat.phase(s, p, d);
  }

  // ── turn runtime: attach / rt access ───────────────────────────────────
  function setRt(st, rt) { st.rt = rt; if (st.rtWait) { st.rtWait.resolve(rt); st.rtWait = null; } }
  // A turn is running on the backend but the UI has none (reattach, another window's prompt).
  function attach(s, st) {
    if (s.run || !s.live || muted(st)) return;
    st.rtWait ||= deferred();
    chat.run(s, rt => { setRt(st, rt); });
    chat.phase(s, 'active', 'Working…');
  }
  const ensureTurn = (s, st) => { if (!s.run) attach(s, st); };
  function getRt(s, st) {
    if (st.rt) return Promise.resolve(st.rt);
    if (!s.run) attach(s, st);
    if (!s.run) return Promise.reject(new Error('no turn'));
    st.rtWait ||= deferred();
    return st.rtWait.promise;
  }
  function endTurn(s, st) {
    const rt = st.rt; st.rt = null;
    if (rt) rt.end();
    else if (s.run && st.rtWait) st.rtWait.promise.then(r => { if (st.rt === r) st.rt = null; r.end(); });
  }
  // Tag the turn being stopped (the oldest one not ended) so only its own turn_ended is swallowed.
  // No backend turn open (nothing sent yet, already ended) → nothing to wait for.
  function startCancel(st) {
    st.rt = null;
    st.cancelAt = st.turnOpen && st.started > st.ended ? st.ended + 1 : 0;
  }

  // ── tool calls ─────────────────────────────────────────────────────────
  const KIND_K = { read: 'read', edit: 'edit', delete: 'delete', move: 'move', search: 'grep', execute: 'bash', think: 'think', fetch: 'fetch', switch_mode: 'mode' };
  const NAME_K = {
    bash: 'bash', bashoutput: 'bash', shell: 'bash', exec_command: 'bash', local_shell: 'bash', terminal: 'bash',
    read: 'read', notebookread: 'read', ls: 'list', glob: 'list', grep: 'grep', websearch: 'search', web_search: 'search',
    webfetch: 'fetch', web_fetch: 'fetch', write: 'write', edit: 'edit', multiedit: 'edit', notebookedit: 'edit', apply_patch: 'edit',
    task: 'agent', agent: 'agent', todowrite: 'plan', exitplanmode: 'mode',
  };
  const EDIT_K = new Set(['edit', 'write', 'delete', 'move']);
  // Opaque ids (UUIDs, toolu_…, call_…) are never a label.
  function looksLikeId(text, id) {
    const v = String(text || '').trim();
    return !v || (id && v === String(id)) || /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(v)
      || /^(toolu|call|item|fc|tool|exec|req)_[A-Za-z0-9_-]{6,}$/.test(v) || /^[0-9a-f]{16,}$/i.test(v);
  }
  const displayToolName = name => { const m = /^mcp__[^_]+(?:_[^_]+)*?__(.+)$/.exec(name); return m ? m[1] : name; };
  // a command as text: a string, or an argv (codex), unwrapping `bash -lc "<script>"`
  function commandText(c) {
    if (typeof c === 'string') return c;
    if (Array.isArray(c)) {
      const a = c.map(String);
      return a.length === 3 && /(^|\/)(ba|z)?sh$/.test(a[0]) && /^-l?c$/.test(a[1]) ? a[2] : a.join(' ');
    }
    return '';
  }
  // text of ACP content blocks (chunks: one block; tool content: an array of wrappers), diffs excluded
  function contentText(content) {
    if (!content) return '';
    if (!Array.isArray(content)) return typeof content.text === 'string' ? content.text : '';
    const parts = [];
    for (const item of content) {
      if (!item || item.type === 'diff') continue;
      if (item.type === 'terminal') { parts.push(`[terminal ${item.terminalId || ''}]`); continue; }
      const inner = item.content || item;
      if (typeof inner.text === 'string') parts.push(inner.text);
      else if (inner.resource && typeof inner.resource.text === 'string') parts.push(inner.resource.text);
      else if (inner.type) parts.push(`[${inner.type}${inner.uri ? ' ' + inner.uri : ''}]`);
    }
    return parts.filter(p => p && p.trim()).join('\n\n');
  }
  function outputText(raw) {
    if (raw == null || raw === '') return '';
    if (typeof raw === 'object' && !Array.isArray(raw)) {
      const out = ['output', 'stdout', 'formatted_output', 'aggregated_output', 'content', 'text'].map(k => raw[k]).find(v => typeof v === 'string' && v);
      if (out) return raw.stderr && typeof raw.stderr === 'string' ? `${out}\n${raw.stderr}` : out;
    }
    return pretty(raw);
  }

  // Line diff (trimmed common prefix/suffix + LCS on the middle, capped) → unified hunks
  function lineDiff(oldText, newText) {
    const a = oldText ? String(oldText).split('\n') : [], b = newText ? String(newText).split('\n') : [];
    if (!a.length) return { lines: ['@@ new file @@', ...b.map(l => '+' + l)], add: b.length, del: 0 };
    let p = 0; while (p < a.length && p < b.length && a[p] === b[p]) p++;
    let q = 0; while (q < a.length - p && q < b.length - p && a[a.length - 1 - q] === b[b.length - 1 - q]) q++;
    const A = a.slice(p, a.length - q), Bm = b.slice(p, b.length - q), n = A.length, m = Bm.length;
    const ops = [];
    for (let i = 0; i < p; i++) ops.push([' ', a[i]]);
    if (n * m <= DIFF_MAX_CELLS) {
      const W = m + 1, dp = new Uint32Array((n + 1) * W);
      for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--)
        dp[i * W + j] = A[i] === Bm[j] ? dp[(i + 1) * W + j + 1] + 1 : Math.max(dp[(i + 1) * W + j], dp[i * W + j + 1]);
      let i = 0, j = 0;
      while (i < n && j < m) {
        if (A[i] === Bm[j]) { ops.push([' ', A[i]]); i++; j++; }
        else if (dp[(i + 1) * W + j] >= dp[i * W + j + 1]) ops.push(['-', A[i++]]);
        else ops.push(['+', Bm[j++]]);
      }
      while (i < n) ops.push(['-', A[i++]]);
      while (j < m) ops.push(['+', Bm[j++]]);
    } else { A.forEach(l => ops.push(['-', l])); Bm.forEach(l => ops.push(['+', l])); }
    for (let i = a.length - q; i < a.length; i++) ops.push([' ', a[i]]);
    // hunks with 3 lines of context
    const lines = []; let add = 0, del = 0;
    const changed = ops.map(o => o[0] !== ' ');
    let ai = 1, bi = 1, k = 0;
    const pos = ops.map(o => { const r = [ai, bi]; if (o[0] !== '+') ai++; if (o[0] !== '-') bi++; return r; });
    while (k < ops.length) {
      if (!changed[k]) { k++; continue; }
      let start = Math.max(0, k - 3), end = k;
      for (let gap = 0; end < ops.length; end++) { if (changed[end]) gap = 0; else if (++gap > 6) { end -= 3; break; } }
      end = Math.min(end, ops.length);
      // trim trailing context to 3 lines
      let last = end - 1; while (last > k && !changed[last]) last--; end = Math.min(ops.length, last + 4);
      const hunk = ops.slice(start, end), [as, bs] = pos[start];
      const al = hunk.filter(o => o[0] !== '+').length, bl = hunk.filter(o => o[0] !== '-').length;
      lines.push(`@@ -${as},${al} +${bs},${bl} @@`);
      hunk.forEach(([t, l]) => { lines.push(t + l); if (t === '+') add++; if (t === '-') del++; });
      k = end;
    }
    return { lines, add, del };
  }
  function diffOf(content) {
    const diffs = (Array.isArray(content) ? content : []).filter(c => c && c.type === 'diff');
    if (!diffs.length) return null;
    let lines = [], add = 0, del = 0, created = true;
    for (const d of diffs) {
      const r = lineDiff(d.oldText, d.newText);
      if (d.oldText) created = false;
      if (diffs.length > 1) lines.push(`@@ ${d.path || ''} @@`);
      lines.push(...r.lines); add += r.add; del += r.del;
    }
    if (lines.length > DIFF_MAX_LINES) lines = [...lines.slice(0, DIFF_MAX_LINES), `@@ … ${lines.length - DIFF_MAX_LINES} more lines @@`];
    return { lines, add, del, created };
  }

  // merged ACP tool-call state → the lib Call fields
  function describe(c, st) {
    const S = c.state, call = c.call, id = S.toolCallId, kind = S.kind || 'other';
    const input = S.rawInput && typeof S.rawInput === 'object' ? S.rawInput : null;
    const title = typeof S.title === 'string' && !looksLikeId(S.title, id) ? S.title.trim() : '';
    const oneWord = title && !/\s/.test(title);
    const command = input ? commandText(input.command != null ? input.command : input.cmd) : '';
    let k = KIND_K[kind] || '';
    if (S._meta && S._meta.toolKind === 'delegate') k = 'agent';
    if ((!k || kind === 'other') && oneWord) k = NAME_K[title.toLowerCase()] || k || displayToolName(title).slice(0, 24);
    if (k === 'edit' && /^write$/i.test(title)) k = 'write';
    if (!k && command) k = 'bash';
    k ||= 'tool';
    const loc = Array.isArray(S.locations) && S.locations[0] && S.locations[0].path
      ? S.locations[0].path + (S.locations[0].line != null ? ':' + S.locations[0].line : '') : '';
    let key = '';
    if (input) for (const f of ['file_path', 'notebook_path', 'path', 'url', 'pattern', 'query', 'uri']) if (typeof input[f] === 'string' && input[f]) { key = input[f]; break; }
    call.k = k;
    call.target = command || loc || key || (title && !oneWord ? title : '') || (oneWord && displayToolName(title).toLowerCase() !== k ? displayToolName(title) : '')
      || (input ? compactJson(input).slice(0, 200) : '') || kind.replace(/_/g, ' ');
    call.input = clip(command || (input && compactJson(input) ? pretty(input) : '') || call.target);
    const contentOut = contentText(S.content), rawOut = outputText(S.rawOutput);
    call.output = clip(rawOut && rawOut !== contentOut ? (contentOut ? `${contentOut}\n\n${rawOut}` : rawOut) : contentOut);
    const diff = diffOf(S.content);
    if (diff) { call.diff = diff.lines; call.add = diff.add; call.del = diff.del; if (diff.created && k === 'edit') call.k = 'write'; }
    const status = S.status || 'pending';
    if (c.waiting) call.st = 'wait';
    else if (status === 'failed') call.st = 'err';
    else if (status === 'completed') delete call.st;
    else call.st = 'run';
    const exit = S.rawOutput && typeof S.rawOutput === 'object' ? (S.rawOutput.exit_code ?? S.rawOutput.exitCode) : undefined;
    call.note = status === 'failed' ? 'failed' : exit != null ? `exit ${exit}` : '';
    if (!call.output && status === 'failed') call.output = 'Failed';
  }

  // ── the reducer: one ACP-shaped event → items (live: also phase, rt, paint) ──
  const push = (s, it) => { s.items.push(it); return it; };
  function closeThink(st, live) {
    const t = st.think; st.think = null;
    if (t && t.st === 'run') { t.st = 'ok'; if (live && t._t0) t.secs = Math.max(1, Math.round((now() - t._t0) / 1000)); }
  }
  function upsertCall(s, st, u, live) {
    const id = u.toolCallId || `anon-${++st.anon}`;
    let c = st.calls.get(id);
    if (!c) {
      closeThink(st, live);
      if (!st.group || !s.items.includes(st.group)) st.group = push(s, { t: 'tools', ms: null, calls: [] });
      c = { state: { toolCallId: id }, call: { k: 'tool', target: '', st: 'run' }, group: st.group, t0: live ? now() : 0, waiting: false, perm: null };
      if (live && !st.group._t0) st.group._t0 = c.t0;
      st.group.calls.push(c.call); st.calls.set(id, c);
    }
    const prev = c.state.status;
    for (const [k, v] of Object.entries(u)) if (k !== 'sessionUpdate' && v !== undefined) c.state[k] = v;
    const status = c.state.status;
    // a permission card still open while the call moved on (running, finished): answered elsewhere
    // (another window), or, replayed, by the user then. The card collapses and its rt.ask settles.
    if (c.waiting && status !== prev && (status === 'in_progress' || status === 'completed' || status === 'failed')) {
      c.waiting = false;
      const [pst, label] = status === 'failed' ? ['deny', 'Did not run'] : ['allow', 'Allowed'];
      if (c.perm && c.perm.st === 'pending') {
        if (live) chat.settlePerm(s, c.perm, pst, label);
        else { c.perm.st = pst; c.perm.choiceLabel = label; }
      }
      if (live && s.phase === 'waiting' && !s.items.some(i => i.t === 'perm' && i.st === 'pending')) chat.phase(s, 'tool', `${c.call.k} · ${c.call.target}`);
    }
    describe(c, st);
    if (live && (status === 'completed' || status === 'failed') && c.group._t0) c.group.ms = now() - c.group._t0;
    return c;
  }
  function permTitle(s, k) {
    const label = AC.harnessOf(chat.harness, s.harness).label;
    const what = k === 'bash' ? 'run a command' : EDIT_K.has(k) ? (k === 'delete' ? 'delete a file' : k === 'move' ? 'move a file' : 'edit a file')
      : k === 'read' ? 'read a file' : k === 'fetch' ? 'fetch a URL' : k === 'mode' ? 'switch mode' : `use ${k}`;
    return `${label} wants to ${what}`;
  }
  // Modes page JS may pick for this session's harness: [agent] allowedPermissionModes when the app
  // sets it (exactly those), plus the harness's listHarnesses permissionModes (already filtered by
  // the backend to the allowed ones). Lower-cased; the backend compares case-insensitively.
  function allowedModes(s) {
    const e = META.get(s.harness) || {}, out = new Set();
    for (const m of Array.isArray(CONFIG.allowedPermissionModes) ? CONFIG.allowedPermissionModes : []) if (typeof m === 'string') out.add(m.toLowerCase());
    for (const m of Array.isArray(e.permissionModes) ? e.permissionModes : []) {
      const id = typeof m === 'string' ? m : m && m.id;
      if (id) out.add(String(id).toLowerCase());
    }
    return out;
  }
  // The full list of modes a harness knows is not exposed to JS, so only the well-known unattended
  // ids are recognised as modes; an allowed one stays enabled.
  const modeRefused = (allowed, id) => { const l = String(id).trim().toLowerCase(); return UNATTENDED_MODES.has(l) && !allowed.has(l); };
  function permOf(s, c, ev) {
    const allowed = allowedModes(s);
    const options = (Array.isArray(ev.options) ? ev.options : []).filter(o => o && o.optionId != null)
      .map(o => {
        const id = String(o.optionId), opt = { id, label: o.name || id, kind: o.kind || 'allow_once' };
        if (!String(opt.kind).startsWith('reject') && modeRefused(allowed, id)) { opt.disabled = true; opt.hint = MODE_REFUSED; }
        return opt;
      });
    // always a way out: an enabled reject option, else our own Cancel
    if (!options.some(o => String(o.kind).startsWith('reject') && !o.disabled)) options.push({ id: CANCEL_OPT, label: 'Cancel', kind: 'reject_once' });
    const title = typeof c.state.title === 'string' ? c.state.title.trim() : '';
    const cmd = c.call.k === 'bash' ? c.call.input : c.call.target;
    return { tool: c.call.k, cmd, title: permTitle(s, c.call.k), reason: title && /\s/.test(title) && title !== cmd ? title : '', options };
  }
  // attachment note the backend appends to a prompt → file chips
  function splitNote(text) {
    const m = /(?:\n\n)?\[Attached files, saved relative to the working directory: (.*)\]\s*$/s.exec(text || '');
    if (!m) return { md: text || '', files: [] };
    const files = m[1].split(/, (?=attachments\/)/).map(part => {
      const f = /^attachments\/[^/]+\/(.+) \(([^,]*), (\d+) bytes\)$/.exec(part.trim());
      return f ? { name: f[1], type: f[2], size: +f[3] } : { name: part.trim(), size: 0 };
    });
    return { md: text.slice(0, m.index), files };
  }
  const titleFrom = (md, files) => (String(md).replace(/[`*#>]/g, '').trim() || files[0]?.name || 'Untitled').slice(0, 48);

  function reduce(s, st, ev, live) {
    switch (ev.type) {
      case 'session_started': {
        if (ev.model) s.model = ev.model;
        if (ev.mode) s.permissionMode = modeLabel(s.harness, ev.mode);
        if (!live) { st.prompted = false; push(s, { t: 'sys', text: st.starts++ ? 'Session resumed' : `Session started · ${AC.harnessOf(chat ? chat.harness : HARNESS, s.harness).label}` }); break; }
        if (st.expectStart) { st.expectStart = false; break; }
        if (!s.live) {
          resetTurns(st); // a new process
          st.pending = st.pendingPatch = null; // resumed elsewhere, with the stored settings
          s.live = true; push(s, { t: 'sys', text: 'Session resumed (another window)' }); chat.phase(s, 'idle'); chat.render(); }
        break;
      }
      case 'session_update': update(s, st, ev.update || {}, live); break;
      case 'permission_request': {
        closeThink(st, live);
        const c = upsertCall(s, st, ev.toolCall || {}, live);
        const perm = permOf(s, c, ev);
        c.waiting = true; describe(c, st);
        if (!live) { c.perm = push(s, Object.assign({ t: 'perm', st: 'pending' }, perm)); st.perms.set(ev.requestId, { c, perm, ev }); break; }
        openTurn(st);
        ensureTurn(s, st);
        askLive(s, st, c, perm, ev.requestId);
        break;
      }
      case 'usage': {
        const u = s.usage, sp = ev.spend;
        if (sp) { u.input += +sp.input || 0; u.output += (+sp.output || 0) + (+sp.thinking || 0); u.cacheRead += +sp.cacheRead || 0; u.cacheWrite += +sp.cacheWrite || 0; }
        if (!ev.subagent) { if (typeof ev.used === 'number') u.ctx = ev.used; if (ev.size > 0) u.ctxMax = ev.size; }
        break;
      }
      case 'log':
        if (ev.message) { closeThink(st, live); st.group = null; push(s, { t: 'log', level: ev.level === 'error' ? 'error' : 'warn', text: String(ev.message) }); }
        break;
      case 'rate_limit':
        if (ev.status && !/^allowed$/i.test(ev.status)) {
          const pct = ev.fiveHour && ev.fiveHour.utilizationPct != null ? ` · 5h window ${Math.round(ev.fiveHour.utilizationPct)}%` : '';
          st.group = null; push(s, { t: 'log', level: 'warn', text: `Rate limit: ${ev.status}${pct}` });
        }
        break;
      case 'compacted': closeThink(st, live); st.group = null; push(s, { t: 'sys', text: 'Context compacted' }); break;
      case 'turn_ended': turnEnded(s, st, ev, live); break;
      case 'session_ended':
        if (!live) break;
        // the stop of our own settings restart: the resume follows, the session stays live
        if (st.swallowEnd > 0 && ev.reason === 'stopped') { st.swallowEnd--; break; }
        sessionEnded(s, st, ev);
        break;
    }
    if (live) paintSoon(s);
  }

  function update(s, st, u, live) {
    switch (u.sessionUpdate) {
      case 'user_message_chunk': {
        if (live && st.echo > 0) { st.echo--; break; } // our own prompt: already in the thread
        const text = contentText(u.content);
        if (!text) break;
        closeThink(st, live); st.group = null; st.text = null; st.plan = null;
        // a prompt is a new turn (queued behind a running one, if any)
        st.turnOpen = true; st.started = Math.max(st.started, st.ended) + 1; st.prompted = true;
        const { md, files } = splitNote(text);
        push(s, { t: 'user', md, files });
        if (s.title === 'Untitled session') s.title = titleFrom(md, files);
        if (live) ensureTurn(s, st);
        break;
      }
      case 'agent_thought_chunk': {
        const text = contentText(u.content);
        if (!text) break;
        openTurn(st);
        if (live) ensureTurn(s, st);
        if (!st.think) { st.group = null; st.text = null; st.think = push(s, { t: 'think', st: 'run', md: '', secs: null, _t0: live ? now() : 0 }); }
        st.think.md += text;
        if (live) setPhase(s, st, 'thinking');
        break;
      }
      case 'agent_message_chunk': {
        const text = contentText(u.content);
        if (!text) break;
        openTurn(st);
        if (live) ensureTurn(s, st);
        closeThink(st, live);
        if (!st.text || s.items[s.items.length - 1] !== st.text) { st.text = push(s, { t: 'asst', md: '' }); st.group = null; }
        st.text.md += text;
        if (live) setPhase(s, st, 'active');
        break;
      }
      case 'tool_call':
      case 'tool_call_update': {
        const running = !u.status || u.status === 'pending' || u.status === 'in_progress';
        if (u.sessionUpdate === 'tool_call' || running) openTurn(st);
        if (live && running) ensureTurn(s, st);
        const c = upsertCall(s, st, u, live);
        if (live && c.call.st === 'run') setPhase(s, st, EDIT_K.has(c.call.k) ? 'edit' : 'tool', `${c.call.k} · ${c.call.target}`);
        break;
      }
      case 'plan': { // never opens a turn on its own (a plan may follow turn_ended)
        closeThink(st, live);
        const entries = (Array.isArray(u.entries) ? u.entries : []).map(e => ({ content: e && e.content, status: e && e.status, priority: e && e.priority }));
        if (st.plan && s.items.includes(st.plan)) st.plan.entries = entries; // ACP plans are full replacements
        else { st.group = null; st.plan = push(s, { t: 'plan', entries }); }
        break;
      }
      case 'current_mode_update': if (u.currentModeId) s.permissionMode = modeLabel(s.harness, u.currentModeId); break;
      case 'config_option_update':
        for (const o of Array.isArray(u.configOptions) ? u.configOptions : []) {
          if (!o || typeof o.currentValue !== 'string') continue;
          let kind = null;
          if (o.id === 'model' || o.category === 'model') { kind = 'model'; s.model = o.currentValue; }
          else if (o.id === 'mode' || o.category === 'mode') { kind = 'mode'; s.permissionMode = modeLabel(s.harness, o.currentValue); }
          else if (o.category === 'thought_level' || /^(thinking|thought|effort|reasoning)/i.test(o.id)) { kind = 'effort'; s.effort = o.currentValue; }
          // remembered for the settings popover: the id to set and the values the harness offers
          if (kind && o.id) st.cfg[kind] = { id: String(o.id), options: (Array.isArray(o.options) ? o.options : []).filter(c => c && c.value != null).map(c => ({ value: String(c.value), label: c.name ? String(c.name) : String(c.value) })) };
        }
        break;
      case 'session_info_update': if (u.title) s.title = String(u.title); break; // the harness's title wins
      // usage_update: legacy duplicate of the `usage` event, ignored
    }
  }

  function askLive(s, st, c, perm, requestId) {
    getRt(s, st).then(rt => {
      if (!c.waiting) return null; // settled before the card showed (answered in another window)
      const p = rt.ask(perm), last = s.items[s.items.length - 1];
      if (last && last.t === 'perm' && last.st === 'pending') c.perm = last;
      return p;
    }).then(id => {
      c.waiting = false; describe(c, st); paintSoon(s);
      if (id == null) return; // settled from outside (answered elsewhere, turn over): nothing to answer
      const card = c.perm;
      agent.answerPermission(s.id, requestId, id === CANCEL_OPT ? null : id).catch(e => {
        const msg = errText(e);
        push(s, { t: 'log', level: 'error', text: `Answering the permission request failed · ${msg}` });
        // Refused while the request is still pending (a disallowed mode, an option not offered):
        // re-open the card without the refused option so the user can pick another. A request
        // that is gone (answered elsewhere, turn over) or a refused cancel is only logged.
        if (id !== CANCEL_OPT && !/no pending permission request/i.test(msg) && s.live !== false) {
          const at = card ? s.items.indexOf(card) : -1;
          if (at >= 0) s.items.splice(at, 1); // drop the stale "allowed" receipt
          c.perm = null;
          const again = Object.assign({}, perm, { options: perm.options.map(o => o.id === id
            ? Object.assign({}, o, { disabled: true, hint: `Refused · ${msg}` }) : o) });
          if (!again.options.some(o => String(o.kind).startsWith('reject') && !o.disabled)) again.options.push({ id: CANCEL_OPT, label: 'Cancel', kind: 'reject_once' });
          c.waiting = true; describe(c, st);
          askLive(s, st, c, again, requestId);
        }
        paintSoon(s);
      });
    }, () => {
      // turn stopped (or never attached): cancel the request so the harness is not left waiting
      c.waiting = false; describe(c, st); paintSoon(s);
      agent.answerPermission(s.id, requestId, null).catch(() => {});
    });
  }

  function settleOpen(s, st, how, live) {
    for (const c of st.calls.values()) {
      if (c.call.st !== 'run' && c.call.st !== 'wait') continue;
      c.waiting = false;
      if (how === 'done') { delete c.call.st; }
      else { c.call.st = 'err'; c.call.note = how; if (!c.call.output || c.call.output === c.call.input) c.call.output = how === 'cancelled' ? 'Cancelled' : 'Interrupted'; }
    }
    // live cards go through lib so their rt.ask settles (with null: nothing left to answer)
    for (const it of s.items) if (it.t === 'perm' && it.st === 'pending') { if (live) chat.settlePerm(s, it, 'cancel'); else it.st = 'cancel'; }
  }
  function turnEnded(s, st, ev, live) {
    let userStop = false;
    if (live) {
      st.ended++;
      if (st.started < st.ended) st.started = st.ended; // a turn we never saw open
      const target = st.cancelAt;
      if (target && st.ended >= target) st.cancelAt = 0;
      // the end of the turn the user stopped: lib already closed it and said "Turn cancelled"
      userStop = target === st.ended;
      // ...and a newer prompt is already running: its turn, items and phase stay as they are.
      // Only a `cancelled` end is taken for the stopped turn then; any other end is treated as the
      // running turn's (at worst that turn ends early in the UI and its next event reattaches it,
      // rather than its real end being swallowed and the UI left busy).
      if (userStop && st.started > st.ended) {
        if (ev.stopReason === 'cancelled') return;
        userStop = false;
      }
    }
    closeThink(st, live);
    const cancelled = ev.stopReason === 'cancelled';
    settleOpen(s, st, cancelled ? 'cancelled' : 'done', live);
    if (ev.error) push(s, { t: 'log', level: 'error', text: `Turn failed · ${ev.error}` });
    else if (ev.stopReason === 'max_tokens') push(s, { t: 'log', level: 'warn', text: 'Stopped: output token limit reached' });
    else if (ev.stopReason === 'max_turn_requests') push(s, { t: 'log', level: 'warn', text: 'Stopped: turn request limit reached' });
    else if (ev.stopReason === 'refusal') push(s, { t: 'log', level: 'warn', text: 'The agent refused to continue' });
    if (cancelled && !userStop) push(s, { t: 'sys', text: 'Turn cancelled' });
    // still open if another prompt is queued behind this turn on the backend
    st.turnOpen = live && st.started > st.ended; st.group = null; st.text = null; st.calls.clear(); st.perms.clear();
    if (live && !userStop && s.run) endTurn(s, st);
  }
  function sessionEnded(s, st, ev) {
    closeThink(st, true);
    settleOpen(s, st, 'interrupted', true);
    resetTurns(st); st.calls.clear(); st.perms.clear();
    mine.delete(s.id);
    const wasLive = s.live, caps = capsOf(s.harness, st.hid);
    // draft, attachments and queue stay: they show again (and can be sent) after a resume
    s.live = false; s.editQ = null;
    if (wasLive) {
      push(s, { t: 'sys', text: `Session ended (${ev.reason || 'unknown'})` });
      if (caps && caps.multiTurn === false) push(s, { t: 'sys', text: `${AC.harnessOf(chat.harness, s.harness).label} runs one turn per process · Resume to continue` });
      const n = s.queue.length;
      if (n) push(s, { t: 'sys', text: `${n} queued message${n > 1 ? 's' : ''} kept · Resume to send ${n > 1 ? 'them' : 'it'}` });
    }
    const done = () => { chat.phase(s, 'offline'); chat.render(); };
    if (s.run) { const rt = st.rt; st.rt = null; if (rt) { rt.end(); done(); } else if (st.rtWait) st.rtWait.promise.then(r => { r.end(); done(); }); else { chat.stopTurn(s); done(); } }
    else done();
  }

  // ── transcript replay ──────────────────────────────────────────────────
  // overlap between the transcript tail and events buffered while it loaded (recorded before emitted)
  function dropOverlap(tr, buf) {
    if (!buf.length || !tr.length) return buf;
    const T = tr.slice(-Math.min(tr.length, 500)).map(e => JSON.stringify(e)), U = buf.slice(0, 500).map(e => JSON.stringify(e));
    for (let k = Math.min(T.length, U.length); k > 0; k--) {
      let same = true;
      for (let i = 0; i < k && same; i++) same = T[T.length - k + i] === U[i];
      if (same) return buf.slice(k);
    }
    return buf;
  }
  function finishReplay(s, st) {
    const open = s.live && st.turnOpen;
    st.started = open ? 1 : 0; st.ended = 0; st.cancelAt = 0; // live counting starts here
    // replayed permission cards: resolve from the call's later status, else cancelled (§10) —
    // except the newest one of a turn still running, which is asked again
    let reask = null;
    for (const [reqId, p] of st.perms) {
      if (p.perm && p.c.perm && p.c.perm.st !== 'pending') continue;
      const status = p.c.state.status;
      if (status === 'in_progress') { p.c.perm.st = 'allow'; p.c.perm.choiceLabel = 'Allowed'; p.c.waiting = false; describe(p.c, st); }
      else if (open) { if (reask) { reask.c.perm.st = 'cancel'; } reask = Object.assign({ reqId }, p); }
      else p.c.perm.st = 'cancel';
    }
    if (!open) {
      closeThink(st, false);
      settleOpen(s, st, s.live ? 'done' : 'interrupted', false);
      st.turnOpen = false; st.group = null; st.text = null; st.calls.clear(); st.perms.clear();
      return;
    }
    // a turn is running on the backend: reattach
    attach(s, st);
    const last = s.items[s.items.length - 1], runCall = [...st.calls.values()].reverse().find(c => c.call.st === 'run');
    if (last && last.t === 'think' && last.st === 'run') chat.phase(s, 'thinking');
    else if (runCall) chat.phase(s, EDIT_K.has(runCall.call.k) ? 'edit' : 'tool', `${runCall.call.k} · ${runCall.call.target}`);
    else chat.phase(s, 'active', 'Working…');
    if (reask) {
      s.items.splice(s.items.indexOf(reask.c.perm), 1);
      reask.c.perm = null;
      st.perms.delete(reask.reqId);
      askLive(s, st, reask.c, reask.perm, reask.reqId);
    }
  }
  function load(s) {
    const st = stateOf(s);
    if (st.loaded) return Promise.resolve();
    if (st.loading) return st.loading;
    let evs = [];
    st.loading = agent.transcript(s.id).then(list => {
      evs = (Array.isArray(list) ? list : []).map(x => x && x.event).filter(Boolean);
      const keepTitle = s.title;
      s.items.length = 0;
      Object.assign(s.usage, { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }); // summed again from the events
      st.starts = 0;
      for (const ev of evs) reduce(s, st, ev, false);
      if (keepTitle !== 'Untitled session') s.title = keepTitle;
      if (st.pendingPatch) Object.assign(s, st.pendingPatch); // settings chosen while offline win over the replay
      finishReplay(s, st);
    }).catch(e => {
      s.items.push({ t: 'log', level: 'error', text: `Could not load the transcript · ${errText(e)}` });
    }).then(() => {
      st.loaded = true; st.loading = null;
      const buf = dropOverlap(evs, st.buf); st.buf = [];
      chat.render();
      for (const ev of buf) reduce(s, st, ev, true);
    });
    return st.loading;
  }

  // ── event routing ──────────────────────────────────────────────────────
  const orphans = new Map(); let pendingStarts = 0, adoptTimer = 0, booting = true;
  const bootBuf = [];
  const find = id => chat && chat.sessions.find(s => s.id === id);
  function onEvent(id, ev) {
    if (!id || !ev) return;
    if (booting) { bootBuf.push([id, ev]); return; }
    const s = find(id), st = s && B.get(id);
    if (!s || !st) { orphan(id, ev); return; }
    if (!st.loaded) { st.buf.push(ev); load(s); return; }
    reduce(s, st, ev, true);
  }
  function orphan(id, ev) {
    if (!orphans.has(id)) orphans.set(id, []);
    orphans.get(id).push(ev);
    if (!pendingStarts) orphanCheck();
  }
  function orphanCheck() { clearTimeout(adoptTimer); adoptTimer = setTimeout(adopt, 300); }
  function flushOrphans(id) {
    const evs = orphans.get(id); orphans.delete(id);
    (evs || []).forEach(ev => onEvent(id, ev));
  }
  // a session this window did not start (an app page, another chat window): list it and replay
  async function adopt() {
    if (pendingStarts) { adoptTimer = setTimeout(adopt, 300); return; }
    const ids = [...orphans.keys()];
    if (!ids.length) return;
    let hist = [];
    try { hist = await agent.history(); } catch (e) { console.warn('history:', e); }
    for (const id of ids) {
      const evs = orphans.get(id); orphans.delete(id);
      if (find(id)) { (evs || []).forEach(ev => onEvent(id, ev)); continue; }
      const h = (hist || []).find(x => x.sessionId === id);
      if (!h) continue;
      const s = chat.addSession(fromHistory(h));
      const st = newState({ hid: h.harness || '' });
      B.set(id, st);
      st.buf = evs || [];
      load(s);
    }
  }

  // ── attachments ────────────────────────────────────────────────────────
  const readB64 = file => new Promise((res, rej) => {
    const r = new FileReader();
    r.onload = () => { const v = String(r.result || ''); res(v.slice(v.indexOf(',') + 1)); };
    r.onerror = () => rej(r.error || new Error(`could not read ${file.name}`));
    r.readAsDataURL(file);
  });
  async function payload(m) {
    const files = (m.files || []).filter(f => f && f.file);
    if (!files.length) return m.md;
    if (files.length > MAX_FILES) throw new Error(`at most ${MAX_FILES} files per message`);
    const total = files.reduce((a, f) => a + (f.size || 0), 0);
    if (total > MAX_BYTES) throw new Error(`attachments exceed ${MAX_BYTES / 1048576} MB per message`);
    return { text: m.md, files: await Promise.all(files.map(async f => ({ name: f.name, mime: f.type || 'application/octet-stream', data: await readB64(f.file) }))) };
  }

  // ── hooks ──────────────────────────────────────────────────────────────
  function isoRequest(key, isolated) {
    const h = HARNESS[key];
    if (!h || h.isolation === false || h.isolation === 'forced') return null;
    return isolated === !!h.isolationDefault ? null : !!isolated; // untouched: the [agent] isolate default applies
  }
  function patchFromInfo(key, info, fields = {}) {
    return {
      model: info.model || fields.model || '', effort: info.thinking || fields.effort || null,
      permissionMode: modeLabel(key, info.permissionMode || fields.permissionMode),
      isolated: isIsolated(info.isolate),
    };
  }
  // ── session settings (the header popover) ──────────────────────────────
  // Three ways a change applies, by session state and harness capability:
  //   live + liveConfig      setConfigOption(id, model | thinking | mode) on the running process
  //   live, no liveConfig    stop the process (history kept) and resume(id, overrides): a restart
  //   offline                kept as pending overrides and passed to resume(id, …) on Resume
  // Live changes are idle-only (the popover disables its selects while a turn runs): a restart
  // would cut the turn short, and keeping one rule for both live paths keeps it predictable.
  const capWord = v => String(v).charAt(0).toUpperCase() + String(v).slice(1);
  function settingsFor(s) {
    const st = stateOf(s), key = s.harness, caps = capsOf(key, st.hid) || {}, label = AC.harnessOf(chat.harness, key).label;
    if (HARNESS[key] && !(DISC.get(key) && DISC.get(key).done)) discover(key).then(() => chat && chat.refreshSettings());
    const liveCfg = s.live && caps.liveConfig === true, canResume = caps.supportsResume !== false;
    const opt = (value, l) => ({ value, label: l || value });
    // the current value always shows; a blank one ("harness default") cannot be set back live
    const withCur = (list, cur, l) => list.some(o => o.value === cur) ? list : [Object.assign(opt(cur, l), !cur && liveCfg ? { disabled: true } : {}), ...list];
    const adv = st.cfg || {};
    const model = s.model || '';
    const models = withCur(adv.model && adv.model.options.length ? adv.model.options : ((HARNESS[key] || {}).models || []).map(m => opt(m)), model, model || 'Harness default');
    const effort = s.effort || '';
    let efforts = adv.effort && adv.effort.options.length ? adv.effort.options : levelsFor(key, model).values.map(v => opt(v, capWord(v)));
    if (efforts.length) efforts = withCur(efforts, effort, effort ? capWord(effort) : 'Default');
    // permission modes: page JS may pick only what [agent] allows (same rule as the permission card)
    const allowed = allowedModes(s), known = modesOf(key);
    const modeId = (known.find(m => m.id === s.permissionMode || m.label === s.permissionMode) || { id: s.permissionMode || '' }).id;
    let modes = (adv.mode && adv.mode.options.length ? adv.mode.options : known.map(m => opt(m.id, m.label)))
      .filter(o => o.value !== '' && o.value !== 'default' || liveCfg)
      .map(o => o.value && !allowed.has(o.value.toLowerCase()) ? Object.assign({}, o, { disabled: true, hint: MODE_REFUSED }) : o);
    if (modes.length && !liveCfg) modes = [opt('', 'Default'), ...modes]; // no mode sent: the harness default
    if (modes.length) modes = withCur(modes, modeId, modeId || 'Default');
    let note, locked = false;
    if (!s.live) { note = canResume ? 'Applied when you resume the session.' : `${label} cannot resume, so its settings cannot change.`; locked = !canResume; }
    else if (liveCfg) note = 'Applied to the running session, from the next turn.';
    else if (canResume) note = 'A change restarts the harness process; the conversation continues.';
    else { note = `${label} cannot change its settings once started.`; locked = true; }
    return {
      model: { options: models, value: model },
      effort: efforts.length ? { options: efforts, value: effort } : null,
      mode: modes.length ? { options: modes, value: modeId } : null,
      note, busyNote: 'Available when the current turn ends.', locked,
    };
  }
  // live harness without liveConfig: stop the process (the stored session stays) and resume it
  // with the overrides. The stop's session_ended is swallowed; resume drops the replayed history.
  async function restart(s, st, req) {
    if (st.loading) await st.loading;
    const wasMine = mine.has(s.id);
    st.swallowEnd++;
    chat.phase(s, 'active', 'Restarting the harness to apply the settings…');
    try { await agent.stop(s.id); }
    catch (e) { st.swallowEnd = Math.max(0, st.swallowEnd - 1); chat.phase(s, 'idle'); throw e; }
    st.expectStart = true;
    resetTurns(st);
    let info;
    try { info = await agent.resume(s.id, req); }
    catch (e) {
      // the process is gone: the session is offline now, Resume restarts it with its stored settings
      st.expectStart = false; mine.delete(s.id);
      s.live = false; s.editQ = null;
      push(s, { t: 'sys', text: `Session stopped to apply the settings; restarting failed · ${errText(e)}` });
      chat.phase(s, 'offline'); chat.render();
      throw e;
    } finally {
      setTimeout(() => { st.swallowEnd = 0; }, 5000); // a late stop event still finds the counter
    }
    if (wasMine) mine.add(s.id);
    push(s, { t: 'sys', text: 'Settings applied · harness restarted' });
    chat.phase(s, 'idle');
    return patchFromInfo(s.harness, info);
  }

  const hooks = {
    settingsFor,
    // one field per call: { model } | { effort } | { permissionMode } (ids; '' = harness default)
    async onChangeSettings(s, ch) {
      const st = stateOf(s), key = s.harness, caps = capsOf(key, st.hid) || {}, label = AC.harnessOf(chat.harness, key).label;
      const req = {}, patch = {};
      if ('model' in ch) { req.model = ch.model || ''; patch.model = ch.model || ''; }
      if ('effort' in ch) { req.thinking = ch.effort || ''; patch.effort = ch.effort || null; }
      if ('permissionMode' in ch) { req.permissionMode = ch.permissionMode || ''; patch.permissionMode = modeLabel(key, ch.permissionMode); }
      if (!s.live) {
        if (caps.supportsResume === false) throw new Error(`${label} cannot resume sessions`);
        st.pending = Object.assign(st.pending || {}, req);
        st.pendingPatch = Object.assign(st.pendingPatch || {}, patch);
        return patch;
      }
      if (s.run || s.phase !== 'idle') throw new Error('wait for the current turn to finish');
      if (caps.liveConfig === true) {
        const ID = { model: 'model', thinking: 'thinking', permissionMode: 'mode' }, KIND = { model: 'model', thinking: 'effort', permissionMode: 'mode' };
        for (const k of Object.keys(req)) {
          if (!req[k]) throw new Error('the harness default cannot be restored mid-session');
          await agent.setConfigOption(s.id, (st.cfg[KIND[k]] || {}).id || ID[k], req[k]);
        }
        return patch;
      }
      if (caps.supportsResume === false) throw new Error(`${label} cannot change its settings once started`);
      return restart(s, st, req);
    },
    async onCreateSession(fields) {
      const key = fields.harness, req = { harness: key, model: fields.model || null, instructions: fields.instructions || null };
      if (fields.permissionMode) req.permissionMode = fields.permissionMode;
      if (fields.effort) req.thinking = fields.effort;
      const iso = isoRequest(key, fields.isolated);
      if (iso !== null) req.isolate = iso;
      pendingStarts++;
      let info;
      try { info = await agent.start(req); }
      catch (e) { pendingStarts--; if (orphans.size) orphanCheck(); throw e; }
      settings = { harness: key, model: fields.model || '' };
      saveSettings(key, fields.model);
      if (HARNESS[key] && fields.model) HARNESS[key].defaultModel = fields.model;
      B.set(info.sessionId, newState({ loaded: true, expectStart: true }));
      mine.add(info.sessionId);
      // events that came before start() answered: replay them once lib has added the session
      setTimeout(() => { pendingStarts--; flushOrphans(info.sessionId); if (orphans.size) orphanCheck(); }, 0);
      const label = AC.harnessOf(HARNESS, key).label;
      return Object.assign({ id: info.sessionId, items: [{ t: 'sys', text: `Session started · ${label} · ${isoText(info.isolate)}` }] }, patchFromInfo(key, info, fields));
    },
    async onResume(s) {
      const st = stateOf(s), caps = capsOf(s.harness, st.hid);
      if (caps && caps.supportsResume === false) throw new Error(`${AC.harnessOf(chat.harness, s.harness).label} cannot resume sessions`);
      if (st.loading) await st.loading;
      st.expectStart = true;
      resetTurns(st);
      try {
        // settings changed while offline (the popover) go along as overrides
        const info = await agent.resume(s.id, st.pending || undefined);
        st.pending = st.pendingPatch = null;
        mine.add(s.id);
        return patchFromInfo(s.harness, info);
      } catch (e) { st.expectStart = false; throw e; }
    },
    async onDelete(s) {
      await agent.deleteSession(s.id);
      B.delete(s.id); mine.delete(s.id);
    },
    onStopTurn(s) { startCancel(stateOf(s)); return agent.cancel(s.id); },
    onStopSession(s) { startCancel(stateOf(s)); mine.delete(s.id); return agent.stop(s.id); },
    async onSteer(s, m) {
      const st = stateOf(s), caps = capsOf(s.harness, st.hid);
      if (!(caps && caps.steer === true)) throw unsent(new Error('this harness cannot take a message mid-turn; it stays queued'));
      let body;
      try { body = await payload(m); } catch (e) { throw unsent(e); }
      closeThink(st, true); st.group = null; st.text = null;
      st.echo++;
      try { await agent.send(s.id, body); } catch (e) { st.echo--; throw unsent(e); }
    },
    // The harness persists allow_always rules itself (scoped to what it offered). The UI's own
    // per-tool shortcut would auto-allow every later request of that tool kind, so drop it.
    onAllowAlways(s, tool) { delete s.allow[tool]; },
    // lib keeps the raw File on each attachment (`file`); bytes are read at send time
    onAttach() {},
  };
  // Errors before the prompt reached the backend are `unsent`: lib restores the message.
  async function runTurn(s, m, rt) {
    const st = stateOf(s), caps = capsOf(s.harness, st.hid), wasPrompted = st.prompted;
    const drop = () => { if (st.rt === rt) st.rt = null; };
    setRt(st, rt);
    if (caps && caps.multiTurn === false && st.prompted) {
      drop();
      throw unsent(new Error(`${AC.harnessOf(chat.harness, s.harness).label} takes one prompt per run; resume the session to continue`));
    }
    closeThink(st, true); st.group = null; st.text = null; st.plan = null;
    let body;
    try { body = await payload(m); } catch (e) { drop(); throw unsent(e); }
    if (rt.cancelled) return;
    // a new prompt: a new turn (this also lifts the mute of an earlier stopped turn)
    st.echo++; st.started++; st.turnOpen = true; st.prompted = true;
    try { await agent.send(s.id, body); }
    catch (e) {
      st.echo--; st.started--; st.turnOpen = st.started > st.ended; st.prompted = wasPrompted; drop();
      throw unsent(e);
    }
    // the turn stays busy until turn_ended → rt.end()
  }

  // ── boot ───────────────────────────────────────────────────────────────
  async function boot() {
    if (!agent) { unavailable('Agent chat unavailable', 'window.shell.agent is not available in this window.'); return; }
    if (!(await agent.isEnabled())) { unavailable('Agent hosting is not enabled', 'Add an [agent] table to app.toml.'); return; }
    agent.onUpdate(({ sessionId, event }) => onEvent(sessionId, event));

    try { await buildCatalogue(); } catch (e) { console.error('listHarnesses:', e); }
    let hist = [];
    try { hist = await agent.history(); }
    catch (e) {
      console.warn('history() failed, falling back to listSessions():', e);
      hist = (await agent.listSessions().catch(() => [])).map(x => ({ sessionId: x.sessionId, name: x.name || x.harness, harness: x.harness, model: x.model, permissionMode: x.permissionMode, isolate: x.isolate, live: true }));
    }
    const sessions = (Array.isArray(hist) ? hist : []).filter(h => h && h.sessionId).map(h => {
      B.set(h.sessionId, newState({ hid: h.harness || '' }));
      return fromHistory(h);
    });

    chat = AC.mountChat(Object.assign({ harness: HARNESS, sessions, agent: runTurn, maxFiles: MAX_FILES, maxBytes: MAX_BYTES }, hooks));
    wireDialog();

    // replay live sessions now (reattach); offline ones when they are first shown
    const ensureShown = () => { const s = chat.active; if (s && !stateOf(s).loaded) load(s); };
    new MutationObserver(ensureShown).observe($('threadInner'), { attributes: true, attributeFilter: ['data-sid'] });
    chat.sessions.filter(s => s.live).forEach(s => load(s));
    ensureShown();

    booting = false;
    bootBuf.splice(0).forEach(([id, ev]) => onEvent(id, ev));
    if (!chat.sessions.length && Object.keys(HARNESS).length) $('newBtn').click();
  }

  // Like the previous chat: closing (or reloading) the window stops the sessions it started or
  // resumed. Sessions of other windows it merely shows are left running.
  window.addEventListener('beforeunload', () => {
    for (const id of mine) agent.stop(id).catch(() => {});
  });

  boot().catch(e => {
    console.error('agent chat boot failed:', e);
    if (!chat) unavailable('Agent chat failed to start', errText(e));
  });
})();
