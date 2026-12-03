/* Agent Chat — component library for app-ly's built-in chat
 * (served at shell://localhost/__app-ly__/agent-chat/lib.js; design reference in _design/).
 *
 *   AC.*            pure helpers + HTML renderers for every component
 *   AC.tpl.*        markup templates (theme picker, dialogs, composer, …)
 *   AC.initTheme()  theme + accent picker (themes are discovered from style.css)
 *   AC.bindMenu()   generic ⋮ dropdown behaviour
 *   AC.bindThread() copy / expand-all / permission clicks inside a thread
 *   AC.mountChat()  full chat controller; the backend is injected through cfg callbacks
 *
 * Self-contained: no network, no external resources (the page runs under a
 * strict CSP). Only UI preferences go to localStorage, under `app-ly.chat.*`
 * (the shell origin's storage is shared with app pages) — never transcripts.
 */
(() => {
  const AC = window.AC = {};

  // ── utils ──────────────────────────────────────────────────────────────
  // ponytail: storage can throw in sandboxed iframes; fall back to memory
  const KEY = AC.KEY = 'app-ly.chat.';
  const store = AC.store = { get: k => { try { return localStorage.getItem(KEY + k) } catch { return null } }, set: (k, v) => { try { localStorage.setItem(KEY + k, v) } catch {} } };
  const $ = AC.$ = id => document.getElementById(id);
  const esc = AC.esc = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const fmt = AC.fmt = n => n >= 1e6 ? (n / 1e6).toFixed(n >= 1e7 ? 1 : 2) + 'M' : n >= 1e3 ? (n / 1e3).toFixed(1) + 'k' : String(n);
  const ago = AC.ago = t => { const m = Math.round((Date.now() - t) / 60e3); return m < 1 ? 'now' : m < 60 ? m + 'm' : m < 1440 ? Math.round(m / 60) + 'h' : Math.round(m / 1440) + 'd'; };
  const icon = AC.icon = (id, cls = 'ic', style = '') => `<svg class="${cls}" style="${style}"><use href="#i-${id}"/></svg>`;
  const effortLabel = AC.effortLabel = e => !e ? '' : e === 'off' ? 'no thinking' : e + ' effort';
  const errText = AC.errText = e => String(e?.message || e || 'unknown error');
  // a harness catalogue entry, with a fallback for sessions whose harness the catalogue no longer lists
  const markOf = label => (String(label).replace(/[^A-Za-z0-9]/g, '').slice(0, 2) || '?').toUpperCase();
  const hOf = AC.harnessOf = (cat, key) => cat?.[key] || { label: key || 'Agent', mark: markOf(key || 'Agent'), models: [] };
  const EFFORTS = AC.EFFORTS = ['off', 'low', 'medium', 'high', 'max'];
  const cap = s => String(s).charAt(0).toUpperCase() + String(s).slice(1);
  // permission modes may be strings or { id, label }
  const modeOf = m => typeof m === 'string' ? { id: m, label: m } : { id: m.id, label: m.label || m.name || m.id };
  // effort choices: absent → the default five; false or [] → field hidden (harness has no effort knob)
  const effortsOf = AC.effortsOf = h => h?.efforts === false ? [] : Array.isArray(h?.efforts) ? h.efforts : EFFORTS;
  // isolation: true/absent → user toggle; false → unsupported (disabled); 'forced' → required by config (on, disabled)
  const isoState = AC.isoState = (h, checked) => {
    if (h?.isolation === false) return { checked: false, disabled: true, sub: h.isolationHint || 'Not supported by this harness.' };
    if (h?.isolation === 'forced') return { checked: true, disabled: true, sub: h.isolationHint || 'Required by the app configuration.' };
    const on = checked ?? !!h?.isolationDefault;
    return { checked: on, disabled: false, sub: on ? 'Runs inside an isol8 sandbox.' : 'Using the config default.' };
  };
  const kb = AC.kb = n => n < 1024 ? n + ' B' : n < 1048576 ? Math.round(n / 1024) + ' KB' : (n / 1048576).toFixed(1) + ' MB';
  // ponytail: thresholds hardcoded; move to config if they need tuning per harness
  const sizeCls = AC.sizeCls = n => n > 350 * 1024 ? 'size-crit' : n > 200 * 1024 ? 'size-warn' : '';

  // ── icon sprite (injected once so pages don't repeat it) ──────────────
  const SPRITE = {
    plus: '<path d="M8 3v10M3 8h10"/>', search: '<circle cx="7" cy="7" r="4.5"/><path d="m10.5 10.5 3 3"/>', chev: '<path d="m6 4 4 4-4 4"/>',
    send: '<path d="M8 13V3M3.5 7.5 8 3l4.5 4.5"/>', stop: '<rect x="4.5" y="4.5" width="7" height="7" rx="1.2"/>',
    expand: '<path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5 9 7M2.5 13.5 7 9"/>', collapse: '<path d="M13 7H9V3M3 9h4v4M9 7l4.5-4.5M7 9l-4.5 4.5"/>',
    info: '<circle cx="8" cy="8" r="6"/><path d="M8 7.5V11M8 5h0"/>', check: '<path d="m3.5 8.5 3 3 6-7"/>', x: '<path d="m4 4 8 8M12 4l-8 8"/>',
    palette: '<path d="M8 2a6 6 0 0 0 0 12c1 0 1.4-.7 1-1.5-.5-1 .2-2 1.2-2H12a2 2 0 0 0 2-2A6 6 0 0 0 8 2Z"/><circle cx="5" cy="7" r=".8"/><circle cx="7.5" cy="4.8" r=".8"/><circle cx="10.5" cy="5.5" r=".8"/>',
    menu: '<path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11"/>',
    clip: '<path d="m13 7.5-5.3 5.3a3.2 3.2 0 0 1-4.5-4.5L8.8 2.7a2.1 2.1 0 0 1 3 3L6.3 11.2a1.1 1.1 0 0 1-1.5-1.5L9.8 4.7"/>',
    trash: '<path d="M2.5 4.5h11M6.5 4.5V3h3v1.5M4 4.5l.7 9h6.6l.7-9M6.8 7v4M9.2 7v4"/>', power: '<path d="M8 2v6M4.5 4.3a5 5 0 1 0 7 0"/>',
    file: '<path d="M9 2H4.5v12h7V4.5zM9 2v2.5h2.5"/>', lock: '<rect x="3.5" y="7" width="9" height="6.5" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2"/>',
    upload: '<path d="M8 10.5V2.5M4.5 6 8 2.5 11.5 6M2.5 10.5v3h11v-3"/>', shield: '<path d="M8 1.8 3 3.8v4c0 3 2.2 5.3 5 6.4 2.8-1.1 5-3.4 5-6.4v-4z"/><path d="m6 8 1.5 1.5L10.5 6.5"/>',
    queue: '<path d="M2.5 4h8M2.5 8h6M2.5 12h4M12 8.5v5M9.5 11h5"/>', pull: '<path d="M8 13.5V6M4.5 9.5 8 6l3.5 3.5M3 2.5h10"/>',
    clock: '<circle cx="8" cy="8" r="5.5"/><path d="M8 5v3l2 1.5"/>',
    dots: '<circle cx="8" cy="3.5" r="1.1" fill="currentColor" stroke="none"/><circle cx="8" cy="8" r="1.1" fill="currentColor" stroke="none"/><circle cx="8" cy="12.5" r="1.1" fill="currentColor" stroke="none"/>',
    pencil: '<path d="M10.5 2.5l3 3-8 8H2.5v-3z"/><path d="m9 4 3 3"/>', resume: '<path d="M5 3.5v9l7-4.5z"/>',
    list: '<path d="M6 4h7.5M6 8h7.5M6 12h7.5M2.5 4h0M2.5 8h0M2.5 12h0"/>', warn: '<path d="M8 2.5 14 13H2z"/><path d="M8 6.5V9.5M8 11.5h0"/>',
  };
  // inline sprite: no external resource, so it works under the embedded CSP
  const injectSprite = () => { if (!document.getElementById('ac-sprite')) document.body.insertAdjacentHTML('afterbegin', `<svg id="ac-sprite" width="0" height="0" style="position:absolute" aria-hidden="true">${Object.entries(SPRITE).map(([k, v]) => `<symbol id="i-${k}" viewBox="0 0 16 16">${v}</symbol>`).join('')}</svg>`); };
  if (document.body) injectSprite(); else document.addEventListener('DOMContentLoaded', injectSprite);

  // ── markdown ──────────────────────────────────────────────────────────
  // ponytail: tiny markdown subset (fences, headings, lists, quotes, tables, inline) — swap for marked/markdown-it in the real app
  function inline(s) {
    const codes = [];
    s = esc(s).replace(/`([^`]+)`/g, (_, c) => `\u0000${codes.push(c) - 1}\u0000`);
    s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>').replace(/(^|[^*])\*([^*\s][^*]*)\*/g, '$1<em>$2</em>')
         // no target=_blank: agent windows have no popup handler. The page decides how a link
         // opens (the built-in chat hands http(s) links to the system browser, see bridge.js).
         .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" rel="noopener noreferrer" data-ext-link>$1</a>');
    return s.replace(/\u0000(\d+)\u0000/g, (_, i) => `<code>${codes[i]}</code>`);
  }
  const md = AC.md = src => {
    const L = src.split('\n'), out = [];
    for (let i = 0; i < L.length;) {
      const l = L[i];
      if (/^```/.test(l)) {
        const lang = l.slice(3).trim(), buf = [];
        while (++i < L.length && !/^```/.test(L[i])) buf.push(L[i]);
        i++;
        out.push(`<div class="code"><div class="code-head"><span>${esc(lang || 'text')}</span><button type="button" data-copy>Copy</button></div><pre><code>${esc(buf.join('\n'))}</code></pre></div>`);
      } else if (/^#{1,3} /.test(l)) { const n = l.match(/^#+/)[0].length; out.push(`<h${n}>${inline(l.slice(n + 1))}</h${n}>`); i++; }
      else if (/^(-{3,}|\*{3,})$/.test(l.trim())) { out.push('<hr>'); i++; }
      else if (/^\s*[-*] /.test(l) || /^\s*\d+\. /.test(l)) {
        const ol = /^\s*\d+\. /.test(l), items = [];
        while (i < L.length && (ol ? /^\s*\d+\. / : /^\s*[-*] /).test(L[i])) items.push(`<li>${inline(L[i++].replace(/^\s*([-*]|\d+\.) /, ''))}</li>`);
        out.push(ol ? `<ol>${items.join('')}</ol>` : `<ul>${items.join('')}</ul>`);
      } else if (/^> ?/.test(l)) { const b = []; while (i < L.length && /^> ?/.test(L[i])) b.push(L[i++].replace(/^> ?/, '')); out.push(`<blockquote>${md(b.join('\n'))}</blockquote>`); }
      else if (/^\|/.test(l) && /^\|[\s:|-]+\|$/.test((L[i + 1] || '').trim())) {
        const row = r => r.trim().replace(/^\||\|$/g, '').split('|').map(c => inline(c.trim()));
        const head = row(l); i += 2; const rows = [];
        while (i < L.length && /^\|/.test(L[i])) rows.push(row(L[i++]));
        out.push(`<table><thead><tr>${head.map(c => `<th>${c}</th>`).join('')}</tr></thead><tbody>${rows.map(r => `<tr>${r.map(c => `<td>${c}</td>`).join('')}</tr>`).join('')}</tbody></table>`);
      } else if (!l.trim()) i++;
      else { const p = []; while (i < L.length && L[i].trim() && !/^(```|#{1,3} |\s*[-*] |\s*\d+\. |> ?|\|)/.test(L[i])) p.push(L[i++]); out.push(`<p>${inline(p.join(' '))}</p>`); }
    }
    return out.join('');
  };

  // ── agent status ──────────────────────────────────────────────────────
  const PHASE = AC.PHASE = {
    offline:  ['Offline', 'Session stopped. Resume it to continue.'],
    idle:     ['Idle', 'Ready for your next message.'],
    thinking: ['Thinking', 'Reasoning before acting.'],
    tool:     ['Running tool', ''],
    edit:     ['Editing', ''],
    waiting:  ['Needs permission', 'Approve or deny the request in the thread.'],
    active:   ['Responding', 'Writing the answer.'],
  };
  const isBusy = AC.isBusy = s => !!s && (!!s.run || !['idle', 'offline'].includes(s.phase));
  AC.statusIndHtml = (id = '') => `<button class="status-ind" ${id ? `id="${id}"` : ''} type="button" aria-describedby="${id || 'st'}Tip" data-od-id="agent-status"><span class="sdot"></span><span class="status-tip" role="tooltip" id="${id || 'st'}Tip"></span></button>`;
  AC.paintStatus = (el, phase, detail = '') => {
    const [label, desc] = PHASE[phase] || [phase, ''];
    el.dataset.phase = phase;
    el.classList.toggle('busy', ['thinking', 'tool', 'edit', 'active'].includes(phase));
    el.setAttribute('aria-label', `Agent status: ${label}`);
    el.querySelector('.status-tip').innerHTML = `<b>${label}</b><span>${esc(detail || desc)}</span>`;
  };

  // ── header pieces ─────────────────────────────────────────────────────
  AC.metaHtml = (s, h) => `<span class="meta-item harness">${esc(h.label)}</span><span class="sep model-sep">/</span><span class="meta-item">${esc(s.model || 'default model')}</span>`
    + (s.effort ? `<span class="sep">·</span><span class="meta-item">${esc(effortLabel(s.effort))}</span>` : '')
    + (s.permissionMode ? `<span class="sep">·</span><span class="meta-item" title="Permission mode">${esc(s.permissionMode)}</span>` : '')
    + (s.isolated ? `<span class="meta-item lock" title="Isolated session" aria-label="Isolated session">${icon('lock')}</span>` : '')
    + icon('chev', 'ic meta-chev');
  const ring = AC.ring = (size, parts, ctxPct) => {
    const r = (size - 4) / 2, c = 2 * Math.PI * r, cx = size / 2;
    let body = `<circle class="track" cx="${cx}" cy="${cx}" r="${r}"/>`;
    if (parts) { let off = 0; parts.forEach(([cls, p]) => { body += `<circle class="${cls}" cx="${cx}" cy="${cx}" r="${r}" stroke-dasharray="${p * c} ${c}" stroke-dashoffset="${-off * c}"/>`; off += p; }); }
    else { const lvl = ctxPct > .95 ? 'crit' : ctxPct > .8 ? 'warn' : ''; body += `<circle class="ctx ${lvl}" cx="${cx}" cy="${cx}" r="${r}" stroke-linecap="round" stroke-dasharray="${Math.max(ctxPct * c, 0.01)} ${c}"/>`; }
    return `<svg class="ring" width="${size}" height="${size}" aria-hidden="true">${body}</svg>`;
  };
  AC.usageHtml = u => {
    u = Object.assign({ input: 0, output: 0, cacheRead: 0, cacheWrite: 0, ctx: 0, ctxMax: 0 }, u);
    const total = u.input + u.output + u.cacheRead + u.cacheWrite, pct = u.ctxMax ? u.ctx / u.ctxMax : 0;
    const inP = total ? (u.input + u.cacheRead + u.cacheWrite) / total : 0;
    return `
    <button class="usage-btn" aria-label="Token usage: ${fmt(total)} total, ${fmt(u.ctx)} of ${fmt(u.ctxMax)} context">
      ${ring(20, total ? [['seg-in', inP], ['seg-out', 1 - inP]] : [])}${ring(20, null, pct)}
    </button>
    <div class="usage-pop" role="tooltip">
      <p class="pop-title">Context window</p>
      <div class="kv"><span>${Math.round(pct * 100)}% used</span><span class="num">${u.ctx.toLocaleString()} / ${u.ctxMax.toLocaleString()}</span></div>
      <div class="bar"><span class="${pct > .95 ? 'crit' : pct > .8 ? 'warn' : ''}" style="width:${Math.min(pct * 100, 100)}%"></span></div>
      <div class="pop-sep"></div>
      <p class="pop-title">Session total</p>
      <div class="kv"><span><i class="dot" style="background:var(--accent)"></i>Input</span><span class="num">${u.input.toLocaleString()}</span></div>
      <div class="kv"><span><i class="dot" style="background:var(--accent);opacity:.5"></i>Cache read</span><span class="num">${u.cacheRead.toLocaleString()}</span></div>
      <div class="kv"><span><i class="dot" style="background:var(--accent);opacity:.5"></i>Cache write</span><span class="num">${u.cacheWrite.toLocaleString()}</span></div>
      <div class="kv"><span><i class="dot" style="background:color-mix(in srgb, var(--accent) 45%, var(--surface))"></i>Output</span><span class="num">${u.output.toLocaleString()}</span></div>
      <div class="pop-sep"></div>
      <div class="kv"><span>Total</span><span class="num"><b>${total.toLocaleString()}</b></span></div>
    </div>`;
  };

  // ── session list ──────────────────────────────────────────────────────
  AC.sessionRow = (s, h, current) => `
    <button class="sess" data-id="${esc(s.id)}" aria-current="${!!current}" data-od-id="session-${esc(s.id)}">
      <span class="mark">${esc(h.mark)}</span>
      <span style="min-width:0"><span class="sess-title">${esc(s.title)}</span><span class="sess-meta">${esc(s.model || 'default model')}${s.effort ? ` · ${esc(s.effort)}` : ''}</span></span>
      <span class="sess-time num">${ago(s.updated)}</span>
    </button>`;

  // ── thread items ──────────────────────────────────────────────────────
  const KIND_ORDER = ['read', 'list', 'grep', 'edit', 'write', 'bash'];
  const statusIcon = AC.statusIcon = st => {
    if (st === 'run') return '<span class="st"><span class="spin"></span></span>';
    if (st === 'wait') return `<span class="st st-wait" title="Awaiting permission">${icon('clock', 'ic', 'width:14px;height:14px')}</span>`;
    if (st === 'err') return `<span class="st st-err">${icon('x', 'ic', 'width:14px;height:14px')}</span>`;
    return `<span class="st st-ok">${icon('check', 'ic', 'width:14px;height:14px')}</span>`;
  };
  const callBody = c => {
    if (c.st === 'run' || c.st === 'wait') return `<div class="io"><div class="io-label">${c.st === 'wait' ? 'Awaiting permission' : 'Running'}</div><pre>${esc(c.input || c.target)}</pre></div>`;
    if (c.diff) return `<div class="diff">${c.diff.map(d => `<div class="${d.startsWith('@@') ? 'd-hunk' : d[0] === '+' ? 'd-add' : d[0] === '-' ? 'd-del' : ''}">${esc(d)}</div>`).join('')}</div>`;
    return `<div class="io"><div class="io-label">Input</div><pre>${esc(c.input)}</pre></div><div class="io"><div class="io-label">Output</div><pre>${esc(c.output)}</pre></div>`;
  };
  const noteHtml = c => {
    if (c.st === 'run') return 'running…';
    if (c.st === 'wait') return 'awaiting permission';
    if (c.add || c.del) return `${c.add ? `<span class="add">+${c.add}</span>` : ''} ${c.del ? `<span class="del">−${c.del}</span>` : ''}`;
    return esc(c.note || '');
  };
  const fileChip = AC.fileChip = (f, i) => `<span class="file-chip ${sizeCls(f.size)}" title="${esc(f.name)} · ${kb(f.size)}${sizeCls(f.size) ? ' · large file' : ''}">${f.url ? `<img src="${esc(f.url)}" alt="">` : icon('file', 'ic fic')}<span class="fname">${esc(f.name)}</span><span class="fsize">${kb(f.size)}</span>${i != null ? `<button type="button" data-rm="${i}" aria-label="Remove ${esc(f.name)}">${icon('x', 'ic', 'width:12px;height:12px')}</button>` : ''}</span>`;
  const PERM_DONE = { allow: ['check', 'st-ok', 'Allowed once'], always: ['check', 'st-ok', 'Allowed for this session'], deny: ['x', 'st-err', 'Denied'], cancel: ['x', 'st-err', 'Cancelled'] };
  // Permission options: the default three resolve 'allow' | 'always' | 'deny'; a harness may
  // supply its own [{ id, label, kind }] (ACP kinds allow_once / allow_always / reject_once / reject_always).
  // An option with disabled: true (and an optional hint) renders inert and cannot be chosen.
  const PERM_DEFAULT = AC.PERM_DEFAULT = [
    { id: 'allow', label: 'Allow once', kind: 'allow_once' },
    { id: 'always', label: 'Allow for this session', kind: 'allow_always' },
    { id: 'deny', label: 'Deny', kind: 'reject_once' },
  ];
  const permOptions = AC.permOptions = it => it.options?.length ? it.options : PERM_DEFAULT;
  const permSt = AC.permSt = kind => kind === 'allow_always' ? 'always' : String(kind || '').startsWith('reject') ? 'deny' : 'allow';
  const PERM_BTN = { allow_once: 'btn-primary', allow_always: 'btn-secondary' };
  const PLAN_MARK = {
    completed: `<span class="st st-ok">${icon('check', 'ic', 'width:14px;height:14px')}</span>`,
    in_progress: '<span class="st"><span class="plan-dot run"></span></span>',
    pending: '<span class="st"><span class="plan-dot"></span></span>',
  };
  AC.renderItem = (it, idx) => {
    if (it.t === 'sys') return `<div class="sys">${esc(it.text)}</div>`;
    if (it.t === 'user') return `<div class="msg-user md${it.failed ? ' failed' : ''}" data-od-id="msg-${idx}">${it.files?.length ? `<div class="msg-files">${it.files.map(f => fileChip(f)).join('')}</div>` : ''}${md(it.md || '')}</div>${
      it.failed ? `<div class="msg-tag failed">${icon('x', 'ic', 'width:12px;height:12px')}Not sent · ${esc(it.failed)} · restored to the composer</div>`
      : it.steer ? `<div class="msg-tag">${icon('pull', 'ic', 'width:12px;height:12px')}Pulled into the running turn</div>` : ''}`;
    if (it.t === 'asst') return `<div class="msg-asst md" data-od-id="msg-${idx}">${md(it.md || '')}</div>`;
    if (it.t === 'perm') {
      if (it.st !== 'pending') {
        const [ic, cls, label] = PERM_DONE[it.st] || PERM_DONE.cancel;
        return `<div class="perm-done" data-od-id="permission-${idx}"><span class="st ${cls}">${icon(ic, 'ic', 'width:14px;height:14px')}</span>${esc(it.st !== 'cancel' && it.choiceLabel || label)}<code>${esc(it.tool)}</code><span class="perm-done-cmd">${esc(it.cmd || '')}</span></div>`;
      }
      return `<div class="perm" role="group" aria-label="Permission request" data-od-id="permission-${idx}" data-perm-idx="${idx}">
        <div class="perm-head"><span class="perm-icon">${icon('shield')}</span><div><div class="perm-title">${it.title ? esc(it.title) : `Allow <code>${esc(it.tool)}</code> to run this command?`}</div>${it.reason ? `<div class="perm-sub">${esc(it.reason)}</div>` : ''}</div></div>
        ${it.cmd ? `<pre class="perm-cmd">${esc(it.cmd)}</pre>` : '<div style="height:12px"></div>'}
        <div class="perm-actions">
          ${permOptions(it).map(o => o.disabled
            // a refused option stays visible but inert; the span carries the tooltip (disabled buttons may not)
            ? `<span title="${esc(o.hint || 'Not available')}"><button class="btn ${PERM_BTN[o.kind] || 'btn-ghost'}" disabled aria-disabled="true" style="opacity:.45;cursor:not-allowed;pointer-events:none" data-od-id="perm-${esc(o.id)}">${esc(o.label || o.id)}</button></span>`
            : `<button class="btn ${PERM_BTN[o.kind] || 'btn-ghost'}" data-perm="${esc(o.id)}" data-od-id="perm-${esc(o.id)}">${esc(o.label || o.id)}</button>`).join('')}
        </div></div>`;
    }
    if (it.t === 'plan') {
      const E = it.entries || [], done = E.filter(e => e.status === 'completed').length;
      return `<div class="plan" role="group" aria-label="Plan" data-od-id="plan-${idx}">
        <div class="plan-head">${icon('list', 'ic', 'width:14px;height:14px')}<span class="plan-title">Plan</span><span class="plan-count num">${done}/${E.length}</span></div>
        <ol class="plan-list">${E.map(e => `<li class="plan-entry" data-status="${esc(e.status || 'pending')}">${PLAN_MARK[e.status] || PLAN_MARK.pending}<span>${esc(e.content || '')}</span></li>`).join('')}</ol></div>`;
    }
    if (it.t === 'log') {
      const err = it.level === 'error';
      return `<div class="log-row" data-level="${err ? 'error' : 'warn'}" data-od-id="log-${idx}"><span class="sr-only">${err ? 'Error' : 'Warning'}: </span>${icon(err ? 'x' : 'warn', 'ic', 'width:13px;height:13px')}<span class="log-text">${esc(it.text || '')}</span></div>`;
    }
    if (it.t === 'think') {
      const run = it.st === 'run';
      return `<details class="think" data-od-id="thinking-${idx}"><summary>${icon('chev', 'ic chev', 'width:14px;height:14px')}<span class="think-label ${run ? 'shimmer' : ''}">${run ? 'Thinking' : (it.secs != null ? `Thought for ${it.secs}s` : 'Thought')}</span><span class="think-preview">${run ? '' : esc((it.md || '').replace(/[`*#>]/g, ''))}</span></summary><div class="think-body md">${md(it.md || '')}</div></details>`;
    }
    if (it.t === 'tools') {
      const counts = {}; it.calls.forEach(c => counts[c.k] = (counts[c.k] || 0) + 1);
      const running = it.calls.some(c => c.st === 'run' || c.st === 'wait'), waiting = it.calls.some(c => c.st === 'wait');
      const add = it.calls.reduce((a, c) => a + (c.add || 0), 0), del = it.calls.reduce((a, c) => a + (c.del || 0), 0);
      const kinds = Object.keys(counts).sort((a, b) => KIND_ORDER.indexOf(a) - KIND_ORDER.indexOf(b)).map(k => `<span class="kind">${esc(k)} <b class="num">${counts[k]}</b></span>`).join('<span class="kind">·</span>');
      return `<details class="tgroup" data-od-id="tool-group-${idx}" ${running || it.open ? 'open' : ''}>
        <summary>${icon('chev', 'ic chev', 'width:14px;height:14px')}<span class="tg-title">${it.calls.length} tool call${it.calls.length > 1 ? 's' : ''}</span><span class="tg-kinds">${kinds}</span>
          <span class="tg-right num">${add || del ? `<span>${add ? `<span class="add">+${add}</span>` : ''} ${del ? `<span class="del">−${del}</span>` : ''}</span>` : ''}${running || it.ms == null ? '' : `<span>${(it.ms / 1000).toFixed(1)}s</span>`}${statusIcon(waiting ? 'wait' : running ? 'run' : it.calls.some(c => c.st === 'err') ? 'err' : 'ok')}</span></summary>
        <div class="tg-body">${it.calls.length > 1 ? '<div class="tg-tools"><button type="button" data-expand-all>Expand all</button></div>' : ''}
          ${it.calls.map((c, j) => `<details class="call" data-od-id="tool-call-${idx}-${j}" ${c.open ? 'open' : ''}><summary>${icon('chev', 'ic chev', 'width:12px;height:12px')}<span class="call-kind">${esc(c.k)}</span><span class="call-target" title="${esc(c.target)}">${esc(c.target)}</span><span class="call-note num">${noteHtml(c)}</span>${statusIcon(c.st || 'ok')}</summary><div class="call-body">${callBody(c)}</div></details>`).join('')}
        </div></details>`;
    }
    return '';
  };

  // ── templates ─────────────────────────────────────────────────────────
  let uid = 0;
  AC.tpl = {
    themePicker: () => `
      <p class="pop-title">Theme</p><div id="themeList" role="radiogroup" aria-label="Theme"></div>
      <div class="pop-sep" style="margin:6px 0"></div>
      <p class="pop-title">Accent</p><div class="accents" id="accentList" role="radiogroup" aria-label="Accent"></div>`,
    fresh: (s, h) => `<div class="fresh" data-od-id="empty-session"><div class="mark">${esc(h.mark)}</div><h2>Ready when you are</h2><p>${[h.label, s.model || 'default model', effortLabel(s.effort), s.permissionMode, s.isolated && 'isolated'].filter(Boolean).map(esc).join(' · ')}</p></div>`,
    noSessions: () => `<div class="fresh" data-od-id="no-sessions"><h2>No sessions yet</h2><p style="margin-bottom:16px">Start one to pick a harness, model and effort.</p><button class="btn btn-primary" data-new-session>${icon('plus')}Start a session</button></div>`,
    ended: (busy = false) => `<div class="ended" data-od-id="resume-bar"><p><strong>This session is offline.</strong> Resume it to continue with the same history and context.</p><button class="btn btn-primary" data-resume data-od-id="resume-btn" ${busy ? 'disabled' : ''}>${icon('resume')}${busy ? 'Resuming…' : 'Resume'}</button></div>`,
    composer: tall => `
      <div class="composer ${tall ? 'tall' : ''}">
        <div class="queue" data-role="queue" data-od-id="message-queue"></div>
        <div class="attach-list" data-role="attach" data-od-id="attachments"></div>
        <p class="composer-err" data-role="err" role="alert" hidden></p>
        <textarea data-role="input" rows="1" placeholder="Message..." aria-label="Message"></textarea>
        <div class="composer-bar">
          <button class="icon-btn" data-role="attachBtn" type="button" aria-label="Attach files" title="Attach files (or drop them here)" data-od-id="attach-btn">${icon('clip')}</button>
          <span class="hint" data-role="hint"></span>
          <button class="icon-btn" data-role="tallBtn" type="button" aria-label="${tall ? 'Collapse' : 'Expand'} editor" title="${tall ? 'Collapse' : 'Expand'} editor">${icon(tall ? 'collapse' : 'expand')}</button>
          <button class="btn btn-secondary queue-btn" data-role="queueBtn" type="button" title="Queue — sent when the agent finishes" data-od-id="queue-btn">${icon('queue')}<span>Queue</span></button>
          <button class="btn btn-primary send" data-role="sendBtn" type="button" data-od-id="send-btn"></button>
        </div>
      </div>`,
    // canSteer false: no "Send now" while busy (the harness cannot take a message mid-turn)
    queue: (q, busy, editQ, editVal, canSteer = true) => !q.length ? '' : `<div class="q-head"><span>Queued · ${q.length}</span><span>Sends when the agent finishes</span></div>` + q.map((m, i) => editQ === i ? `
      <div class="q-item editing" data-od-id="queued-${i}"><span class="q-idx num">${i + 1}</span><textarea class="q-edit" rows="1" aria-label="Edit queued message ${i + 1}">${esc(editVal)}</textarea>
        <button type="button" class="q-btn" data-q-save="${i}">${icon('check', 'ic', 'width:14px;height:14px')}<span class="q-lbl">Save</span></button>
        <button type="button" class="icon-btn q-x" data-q-cancel aria-label="Cancel edit" title="Cancel (Esc)">${icon('x', 'ic', 'width:14px;height:14px')}</button></div>` : `
      <div class="q-item" data-od-id="queued-${i}"><span class="q-idx num">${i + 1}</span><span class="q-text" title="Double-click to edit">${esc(m.md.replace(/[`*#>]/g, '') || m.files.map(f => f.name).join(', '))}${m.files.length && m.md ? `<span class="q-files"> + ${m.files.length} file${m.files.length > 1 ? 's' : ''}</span>` : ''}</span>
        <button type="button" class="icon-btn q-x" data-q-editbtn="${i}" aria-label="Edit queued message" title="Edit">${icon('pencil', 'ic', 'width:14px;height:14px')}</button>
        ${busy && !canSteer ? '' : `<button type="button" class="q-btn" data-q-now="${i}" title="${busy ? 'Pull into the running turn now' : 'Send now'}">${icon('pull', 'ic', 'width:14px;height:14px')}<span class="q-lbl">Send now</span></button>`}
        <button type="button" class="icon-btn q-x" data-q-del="${i}" aria-label="Delete queued message" title="Delete">${icon('trash', 'ic', 'width:14px;height:14px')}</button></div>`).join(''),
    sessionMenu: () => `
      <button class="icon-btn" data-role="moreBtn" aria-haspopup="menu" aria-expanded="false" aria-label="Session actions" title="Session actions" data-od-id="session-menu-btn">${icon('dots')}</button>
      <div class="menu" data-role="menu" role="menu" aria-label="Session actions" hidden data-od-id="session-menu">
        <button class="menu-item" role="menuitem" data-action="stop" data-od-id="menu-stop-session">${icon('power')}Stop session</button>
        <div class="menu-sep" role="separator"></div>
        <button class="menu-item danger" role="menuitem" data-action="delete" data-od-id="menu-delete-session">${icon('trash')}Delete session…</button>
      </div>`,
    dropZone: () => `<div class="drop-zone" aria-hidden="true"><div>${icon('upload', 'ic', 'width:22px;height:22px;margin:0 auto')}<strong>Drop files to attach</strong><span>They'll be sent with your next message</span></div></div>`,
    // New-session form, data-driven from the harness catalogue (see mountChat). The per-harness
    // fields (model, effort, permission mode, isolation) are re-rendered by bindNewSessionForm.
    modelField: h => h?.models?.length
      ? `<label class="field-label">Model<div class="select" style="margin-top:6px"><select name="model" data-od-id="model-select">${h.models.map(m => `<option ${m === h.defaultModel ? 'selected' : ''}>${esc(m)}</option>`).join('')}</select></div></label>`
      : `<label class="field-label">Model<div class="select-free" style="margin-top:6px"><input class="input" name="model" value="${esc(h?.defaultModel || '')}" placeholder="${esc(h?.modelPlaceholder || 'Harness default')}" autocomplete="off" spellcheck="false" data-od-id="model-input"></div></label>`,
    effortField: h => { const E = effortsOf(h), def = E.includes(h?.defaultEffort) ? h.defaultEffort : E.includes('medium') ? 'medium' : E[0];
      return !E.length ? '' : `<label class="field-label">Thinking effort<div class="select" style="margin-top:6px"><select name="effort" data-od-id="effort-select">${E.map(e => `<option value="${esc(e)}" ${e === def ? 'selected' : ''}>${esc(cap(e))}</option>`).join('')}</select></div></label>`; },
    modeField: h => { const M = (h?.permissionModes || []).map(modeOf);
      return !M.length ? '' : `<label class="field-label">Permission mode<div class="select" style="margin-top:6px"><select name="permissionMode" data-od-id="permission-mode-select">${M.map(m => `<option value="${esc(m.id)}" ${m.id === h.defaultPermissionMode ? 'selected' : ''}>${esc(m.label)}</option>`).join('')}</select></div></label>`; },
    newSessionForm: (harness, iso = 'iso' + (++uid)) => {
      const keys = Object.keys(harness || {}), first = harness?.[keys[0]];
      return `
      <form method="dialog" data-role="newForm">
        <div class="dlg-head"><h2>New session</h2><p>Each session runs in its own thread and keeps its own context.</p></div>
        <div class="dlg-body">
          <div>
            <div class="field-label">Harness</div>
            ${keys.length ? `<div class="harness-grid" role="radiogroup" aria-label="Harness">${keys.map((k, i) => { const h = harness[k]; return `<label class="h-opt" data-od-id="harness-${esc(k)}"><input type="radio" name="harness" value="${esc(k)}" ${i === 0 ? 'checked' : ''}><span class="h-card"><span class="mark">${esc(h.mark || markOf(h.label || k))}</span>${esc(h.label || k)}</span></label>`; }).join('')}</div>`
              : '<p class="dlg-empty">No harness is available.</p>'}
          </div>
          <div class="row2 ${effortsOf(first).length ? '' : 'single'}" data-role="row2">
            <div data-role="modelField">${AC.tpl.modelField(first)}</div>
            <div data-role="effortField" ${effortsOf(first).length ? '' : 'hidden'}>${AC.tpl.effortField(first)}</div>
          </div>
          <div data-role="modeField" ${first?.permissionModes?.length ? '' : 'hidden'}>${AC.tpl.modeField(first)}</div>
          <div class="switch-row" data-od-id="isolated-toggle">
            <div>
              <div class="field-label" style="margin:0">
                <label for="${iso}">Isolated session</label>
                <span class="tip"><button type="button" class="tip-btn" aria-label="About isolated sessions">${icon('info', 'ic', 'width:14px;height:14px')}</button><span class="tip-body" role="tooltip">Run the harness inside an isol8 sandbox profile.</span></span>
              </div>
              <div class="sub" data-role="isoSub">${esc(isoState(first).sub)}</div>
            </div>
            <span class="switch"><input type="checkbox" name="isolated" id="${iso}" role="switch" ${isoState(first).checked ? 'checked' : ''} ${isoState(first).disabled ? 'disabled' : ''} /><span></span></span>
          </div>
          <div>
            <label class="field-label">Instructions <span class="opt">· optional</span></label>
            <textarea class="textarea" name="instr" aria-label="Instructions" placeholder="Sent as the session's initial system prompt"></textarea>
          </div>
          <p class="dlg-error" data-role="error" role="alert" hidden></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn btn-ghost" data-role="cancel">Cancel</button>
          <button class="btn btn-primary" value="start" data-role="start" data-od-id="start-session-btn" ${keys.length ? '' : 'disabled'}>Start session</button>
        </div>
      </form>`;
    },
    // Session settings popover (opened from the header meta line). spec = { model?, effort?, mode?, note?, busyNote?, locked? },
    // each field { options: [{ value, label, disabled?, hint? }], value } or null; a field with fewer than two options is hidden.
    settingsPop: spec => {
      const field = (name, label, f) => !f || (f.options || []).length < 2 ? '' : `<label class="set-field"><span>${label}</span><span class="select"><select name="${name}" data-od-id="settings-${name}">${f.options.map(o =>
        `<option value="${esc(o.value)}" ${o.value === f.value ? 'selected' : ''} ${o.disabled ? 'disabled' : ''} ${o.hint ? `title="${esc(o.hint)}"` : ''}>${esc(o.label ?? o.value)}${o.disabled && o.hint ? ' · not allowed' : ''}</option>`).join('')}</select></span></label>`;
      const body = field('model', 'Model', spec.model) + field('effort', 'Effort', spec.effort) + field('permissionMode', 'Permission mode', spec.mode);
      const hints = [spec.model, spec.effort, spec.mode].flatMap(f => f?.options || []).filter(o => o.disabled && o.hint).map(o => o.hint);
      return `<p class="pop-title">Session settings</p>${body || '<p class="set-note">This harness offers nothing to change here.</p>'}
        ${hints.length ? `<p class="set-note" style="margin-top:4px">${esc([...new Set(hints)].join(' · '))}</p>` : ''}
        <div class="pop-sep"></div><p class="set-note" data-role="setNote"></p><p class="set-err" data-role="setErr" role="alert" hidden></p>`;
    },
    deleteForm: title => `
      <form method="dialog">
        <div class="dlg-head"><h2>Delete this session?</h2><p data-role="delText">“${esc(title)}” and its history will be removed. This can't be undone.</p></div>
        <div class="dlg-foot"><button class="btn btn-ghost" value="cancel">Cancel</button><button class="btn btn-danger" value="delete" data-od-id="confirm-delete-btn">Delete session</button></div>
      </form>`,
  };

  // ── behaviours: theme picker ──────────────────────────────────────────
  // themes + accents are discovered from the CSS ([data-theme="…"] / [data-accent="…"] rules) — add one there, it shows up here
  const FALLBACK = { theme: ['light', 'dark', 'dim', 'midnight', 'mist', 'contrast'], accent: ['blue', 'indigo', 'violet', 'pink', 'red', 'orange', 'green', 'teal'] };
  const discover = attr => {
    const found = [...new Set([...document.styleSheets].flatMap(sh => { try { return [...sh.cssRules] } catch { return [] } })
      .flatMap(r => [...(r.selectorText || '').matchAll(new RegExp(`\\[data-${attr}="([\\w-]+)"\\]`, 'g'))].map(m => m[1])))];
    return found.length ? found : FALLBACK[attr]; // ponytail: file:// blocks cssRules in some browsers; fallback list mirrors style.css
  };
  AC.initTheme = ({ btn, pop }) => {
    const root = document.documentElement, THEMES = discover('theme'), ACCENTS = discover('accent');
    const list = pop.querySelector('#themeList'), accs = pop.querySelector('#accentList');
    const label = el => getComputedStyle(el).getPropertyValue('--label').trim().replace(/^["']|["']$/g, '') || el.dataset.theme[0].toUpperCase() + el.dataset.theme.slice(1);
    const apply = (theme = root.dataset.theme, accent = root.dataset.accent) => {
      root.dataset.theme = theme; root.dataset.accent = accent;
      store.set('theme', theme); store.set('accent', accent);
      list.querySelectorAll('.theme-opt').forEach(b => b.setAttribute('aria-checked', b.dataset.value === theme));
      accs.querySelectorAll('.acc').forEach(b => b.setAttribute('aria-checked', b.dataset.value === accent));
    };
    list.innerHTML = THEMES.map(t => `<button type="button" class="theme-opt" role="radio" data-value="${t}" data-od-id="theme-${t}"><span class="swatch" data-theme="${t}"><i></i><b></b></span><span class="tl"></span>${icon('check')}</button>`).join('');
    list.querySelectorAll('.swatch').forEach(sw => sw.nextElementSibling.textContent = label(sw));
    accs.innerHTML = ACCENTS.map(a => `<button type="button" class="acc" role="radio" data-value="${a}" data-accent="${a}" aria-label="${a} accent" title="${a}" data-od-id="accent-${a}"></button>`).join('');
    list.onclick = e => { const b = e.target.closest('.theme-opt'); if (b) apply(b.dataset.value); };
    accs.onclick = e => { const b = e.target.closest('.acc'); if (b) apply(undefined, b.dataset.value); };
    const pick = (saved, l, fb) => l.includes(saved) ? saved : fb;
    apply(pick(store.get('theme'), THEMES, 'dark'), pick(store.get('accent'), ACCENTS, 'blue'));
    const toggle = open => { pop.hidden = !open; btn.setAttribute('aria-expanded', open); };
    btn.onclick = e => { e.stopPropagation(); toggle(pop.hidden); };
    document.addEventListener('click', e => { if (!pop.contains(e.target)) toggle(false); });
    document.addEventListener('keydown', e => { if (e.key === 'Escape' && !pop.hidden) { toggle(false); btn.focus(); } });
    return { apply };
  };

  // ── behaviours: dropdown menu (click, outside-click, Esc, ↑↓) ─────────
  AC.bindMenu = (btn, menu, onAction) => {
    const toggle = open => { menu.hidden = !open; btn.setAttribute('aria-expanded', open); if (open) menu.querySelector('.menu-item:not(:disabled)')?.focus(); };
    btn.onclick = e => { e.stopPropagation(); toggle(menu.hidden); };
    document.addEventListener('click', e => { if (!menu.contains(e.target)) toggle(false); });
    menu.addEventListener('keydown', e => {
      const items = [...menu.querySelectorAll('.menu-item:not(:disabled)')], i = items.indexOf(document.activeElement);
      if (e.key === 'Escape') { toggle(false); btn.focus(); }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); items[(i + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length]?.focus(); }
    });
    menu.addEventListener('click', e => { const b = e.target.closest('[data-action]'); if (b && !b.disabled) { toggle(false); onAction?.(b.dataset.action); } });
    return { toggle };
  };

  // ── behaviours: thread (copy code, expand all, permission buttons) ────
  AC.bindThread = (el, onPerm) => el.addEventListener('click', e => {
    const cp = e.target.closest('[data-copy]');
    if (cp) { navigator.clipboard?.writeText(cp.closest('.code').querySelector('code').textContent); cp.textContent = 'Copied'; setTimeout(() => cp.textContent = 'Copy', 1200); }
    const ex = e.target.closest('[data-expand-all]');
    if (ex) { const calls = [...ex.closest('.tg-body').querySelectorAll('.call')], open = !calls.every(c => c.open); calls.forEach(c => c.open = open); ex.textContent = open ? 'Collapse all' : 'Expand all'; }
    const pb = e.target.closest('[data-perm]');
    if (pb) onPerm?.(pb.dataset.perm, pb);
  });

  // ── behaviours: new-session form (harness → models, isolated hint) ────
  // Re-renders the per-harness fields when the harness changes. `fields()` reads the form as the
  // payload mountChat hands to cfg.onCreateSession.
  AC.bindNewSessionForm = (form, harness) => {
    const role = r => form.querySelector(`[data-role="${r}"]`);
    const cur = () => harness[form.elements.harness?.value];
    const setIso = (h, checked) => {
      const st = isoState(h, checked), box = form.elements.isolated;
      box.checked = st.checked; box.disabled = st.disabled; role('isoSub').textContent = st.sub;
    };
    const fill = () => {
      const h = cur(), hasEffort = effortsOf(h).length > 0;
      role('modelField').innerHTML = AC.tpl.modelField(h);
      role('effortField').innerHTML = AC.tpl.effortField(h); role('effortField').hidden = !hasEffort;
      role('row2').classList.toggle('single', !hasEffort);
      role('modeField').innerHTML = AC.tpl.modeField(h); role('modeField').hidden = !h?.permissionModes?.length;
      setIso(h);
    };
    const error = msg => { const el = role('error'); el.textContent = msg || ''; el.hidden = !msg; };
    form.addEventListener('change', e => {
      if (e.target.name === 'harness') { fill(); error(''); }
      if (e.target.name === 'isolated') setIso(cur(), e.target.checked);
    });
    role('cancel')?.addEventListener('click', () => form.closest('dialog')?.close('cancel'));
    const fields = () => {
      const f = form.elements;
      return { harness: f.harness?.value, model: f.model?.value.trim() || '', effort: f.effort?.value || null, isolated: !!f.isolated?.checked,
        permissionMode: f.permissionMode?.value || null, instructions: f.instr.value.trim() };
    };
    const busy = on => { form.querySelectorAll('.dlg-foot .btn').forEach(b => b.disabled = on || (b.dataset.role === 'start' && !Object.keys(harness).length)); role('start').textContent = on ? 'Starting…' : 'Start session'; };
    return { reset: () => { form.reset(); fill(); error(''); busy(false); }, fields, error, busy };
  };

  // ════════════════════════════════════════════════════════════════════
  // mountChat — the full chat screen. Expects the page shell ids (#app, #sessions, #thread, …).
  //
  //   cfg.harness   catalogue { key: Harness }; swap at runtime with chat.setHarness(cat)
  //                 Harness = { label, mark?, models?: string[], defaultModel?, modelPlaceholder?,
  //                             efforts?: string[] | false, defaultEffort?,
  //                             isolation?: true | false | 'forced', isolationDefault?, isolationHint?,
  //                             permissionModes?: (string | { id, label })[], defaultPermissionMode?,
  //                             steer?: true = "Send now" into a running turn (absent/false = queue only),
  //                             attachments?: false = no attach button / drop,
  //                             multiTurn?: false = one turn per process (the queue is not drained) }
  //   cfg.maxFiles / cfg.maxBytes   optional per-message attachment limits, checked before a message
  //                 is sent or queued (Send/Queue disabled with an error line while over)
  //   cfg.sessions  [ { id: string, title, harness, model, effort, permissionMode?, isolated, live, updated, usage, items[], allow? } ]
  //   cfg.agent     async (session, message, rt) => …   drives one turn through rt (see run())
  //
  //   Optional backend hooks (sync or async). Errors become a `sys` item in the session:
  //     onCreateSession(fields) → session patch | id   awaited; reject = error shown in the dialog, nothing created
  //                    fields = { harness, model, effort, isolated, permissionMode, instructions }
  //     onResume(session) → session patch?            awaited; reject = stays offline
  //     onChangeSettings(session, { model?, effort?, permissionMode? }) → session patch?
  //                    awaited; from the session settings popover (header meta line), one field per call.
  //                    Success: the session's fields take the new values (then the patch), header repaints.
  //                    Reject = error shown in the popover, the select reverts. Without the hook the change is local.
  //     settingsFor(session) → { model?, effort?, mode?, note?, busyNote?, locked?, idleOnly? }   sync, optional:
  //                    the popover's fields ({ options: [{ value, label, disabled?, hint? }], value } | null; fewer
  //                    than two options = hidden), a note under them, the note while busy (selects disabled while
  //                    busy unless idleOnly === false), locked = all disabled. Default: from the catalogue entry.
  //     onDelete(session)                              awaited; reject = session kept
  //     onStopTurn(session) · onStopSession(session) · onSteer(session, message)
  //     onAllowAlways(session, tool) · onAttach(session, files) · onSessionChange(session)   not awaited
  //   message = { md, files: [{ name, size, type, url, file: File }] }
  //   cfg.agent may throw an error with `unsent: true` (nothing reached the backend): the user item
  //   is marked "Not sent" and the message goes back into the composer (draft + files).
  // ════════════════════════════════════════════════════════════════════
  const CANCEL = AC.CANCEL = Symbol('cancel');
  AC.mountChat = cfg => {
    let HARNESS = cfg.harness || {};
    const { sessions } = cfg;
    let activeId = store.get('active') || sessions[0]?.id, tall = false, creating = false, newForm = null;
    const active = () => sessions.find(s => s.id === activeId);
    const hk = key => hOf(HARNESS, key);
    // runtime-only fields (never persist): phase, detail, draft, files, queue, run, editQ, editVal, editFocus, hist, histStash, resuming, applying
    const initSession = s => Object.assign(s, {
      items: s.items || [], title: s.title || 'Untitled session', updated: s.updated || Date.now(),
      usage: Object.assign({ input: 0, output: 0, cacheRead: 0, cacheWrite: 0, ctx: 0, ctxMax: 0 }, s.usage),
      phase: s.live ? 'idle' : 'offline', detail: '', draft: '', files: [], queue: [], allow: s.allow || {}, run: null,
      editQ: null, editVal: '', hist: null, histStash: '', resuming: false, applying: false });
    sessions.forEach(initSession);
    const wrap = $('composerWrap'), q = sel => wrap.querySelector(`[data-role="${sel}"]`);
    const pending = new Map(); // pending permission item → answer(optionId)

    // dialogs + chrome from shared templates
    $('themePop').innerHTML = AC.tpl.themePicker();
    $('headActions').innerHTML = AC.tpl.sessionMenu();
    $('main').insertAdjacentHTML('beforeend', AC.tpl.dropZone());
    document.body.insertAdjacentHTML('beforeend', `<dialog id="dlg" data-od-id="new-session-dialog"></dialog><dialog id="delDlg" data-od-id="delete-session-dialog" style="width:min(400px, calc(100vw - 32px))">${AC.tpl.deleteForm('')}</dialog>`);
    AC.initTheme({ btn: $('themeBtn'), pop: $('themePop') });

    // ── backend hooks ──
    const sysErr = (s, what, e) => { console.error(what, e); if (!sessions.includes(s)) return; s.items.push({ t: 'sys', text: `${what} · ${errText(e)}` }); paint(s); };
    async function hook(name, s, what, ...args) {
      if (typeof cfg[name] !== 'function') return { ok: true };
      try { return { ok: true, value: await cfg[name](...args) }; }
      catch (e) { if (s) sysErr(s, what, e); else console.error(what || name, e); return { ok: false, error: e }; }
    }
    const fire = (...a) => { hook(...a); };
    const dirty = new Map();
    function changed(s) {
      if (typeof cfg.onSessionChange !== 'function' || dirty.has(s)) return;
      dirty.set(s, setTimeout(() => { dirty.delete(s); if (sessions.includes(s)) hook('onSessionChange', null, 'Saving the session failed', s); }, 300));
    }

    function setPhase(s, phase, detail = '') {
      const changed = s.phase !== phase; s.phase = phase; s.detail = detail;
      if (s.id !== activeId) return;
      renderHead();
      if (changed) $('announce').textContent = phase === 'waiting' ? 'Agent needs permission to run a command.' : `Agent ${(PHASE[phase]?.[0] || phase).toLowerCase()}.`;
    }

    // ── render ──
    function renderRail() {
      const qs = $('search').value.trim().toLowerCase();
      const list = sessions.filter(s => !qs || (s.title + ' ' + s.harness + ' ' + (s.model || '')).toLowerCase().includes(qs)).sort((a, b) => b.updated - a.updated);
      const groups = [['Active', list.filter(s => s.live)], ['Recent', list.filter(s => !s.live)]];
      $('sessions').innerHTML = list.length ? groups.filter(g => g[1].length).map(([label, ss]) => `<div class="group-label">${label}</div>` + ss.map(s => AC.sessionRow(s, hk(s.harness), s.id === activeId)).join('')).join('') : `<div class="empty-search">No sessions match “${esc(qs)}”.</div>`;
      $('sessCount').textContent = `${sessions.length} session${sessions.length === 1 ? '' : 's'}`;
    }
    function renderHead() {
      const s = active(); if (!s) return;
      AC.paintStatus($('statusInd'), s.phase, s.detail);
      $('title').textContent = s.title;
      $('metaLine').innerHTML = AC.metaHtml(s, hk(s.harness));
      $('headActions').querySelector('[data-action="stop"]').disabled = !s.live;
      $('usage').innerHTML = AC.usageHtml(s.usage);
      renderSettings();
    }

    // ── session settings popover (model / effort / permission mode) ──
    // Click to open (it holds controls). Repaints only rebuild it when its option lists change and
    // no select has focus; otherwise they just sync values, disabled state and the note, so an
    // open select survives the per-frame repaints of a streaming turn.
    const metaBtn = $('metaLine');
    if (!$('settingsPop')) metaBtn.insertAdjacentHTML('afterend', '<div class="settings-pop" id="settingsPop" role="dialog" aria-label="Session settings" hidden></div>');
    const setPop = $('settingsPop');
    let setSid = null, setSig = '', setErr = '', setFocus = null;
    function defaultSettings(s) {
      const h = hk(s.harness), opt = v => ({ value: v, label: v });
      const withCur = (list, cur, label) => list.some(o => o.value === cur) ? list : [{ value: cur, label }, ...list];
      const modes = (h.permissionModes || []).map(modeOf).map(m => ({ value: m.id, label: m.label }));
      const mode = (modes.find(m => m.value === s.permissionMode || m.label === s.permissionMode) || { value: s.permissionMode || '' }).value;
      return {
        model: h.models?.length ? { options: withCur(h.models.map(opt), s.model || '', s.model || 'Harness default'), value: s.model || '' } : null,
        effort: effortsOf(h).length ? { options: withCur(effortsOf(h).map(e => ({ value: e, label: cap(e) })), s.effort || '', s.effort || 'Default'), value: s.effort || '' } : null,
        mode: modes.length ? { options: withCur(modes, mode, mode || 'Default'), value: mode } : null,
      };
    }
    function settingsSpec(s) {
      try { return (typeof cfg.settingsFor === 'function' ? cfg.settingsFor(s) : defaultSettings(s)) || {}; }
      catch (e) { console.error('settingsFor', e); return {}; }
    }
    function renderSettings(force) {
      const s = active();
      if (!s || setPop.hidden) return;
      const spec = settingsSpec(s), sig = JSON.stringify([s.id, spec.model?.options, spec.effort?.options, spec.mode?.options, spec.model?.value, spec.effort?.value, spec.mode?.value]);
      const focused = setPop.contains(document.activeElement) && document.activeElement.tagName === 'SELECT' ? document.activeElement.name : null;
      if (force || (sig !== setSig && !focused)) {
        setSig = sig;
        setPop.innerHTML = AC.tpl.settingsPop(spec);
        const again = force && setFocus || focused;
        if (again) setPop.querySelector(`select[name="${again}"]`)?.focus();
      }
      const busy = isBusy(s) && spec.idleOnly !== false, lock = s.applying || busy || !!spec.locked;
      const want = { model: spec.model?.value, effort: spec.effort?.value, permissionMode: spec.mode?.value };
      setPop.querySelectorAll('select').forEach(x => {
        if (x.disabled !== lock) x.disabled = lock;
        // follow outside changes (a config_option_update) unless the user is on this select
        if (x !== document.activeElement && want[x.name] != null && x.value !== want[x.name] && [...x.options].some(o => o.value === want[x.name])) x.value = want[x.name];
      });
      const note = s.applying ? 'Applying…' : busy ? (spec.busyNote || 'Available when the current turn ends.') : (spec.note || '');
      const n = setPop.querySelector('[data-role="setNote"]'), er = setPop.querySelector('[data-role="setErr"]');
      if (n && n.textContent !== note) n.textContent = note;
      if (er && er.textContent !== setErr) { er.textContent = setErr; er.hidden = !setErr; }
    }
    function toggleSettings(open) {
      if (open && !active()) return;
      if (!open && setPop.hidden) return;
      setPop.hidden = !open; metaBtn.setAttribute('aria-expanded', open);
      setSig = ''; setErr = ''; setFocus = null; setSid = open ? activeId : null;
      if (open) { renderSettings(true); setPop.querySelector('select:not(:disabled)')?.focus(); }
    }
    async function applySetting(s, key, value) {
      if (!s || s.applying) return;
      s.applying = true; setErr = ''; setFocus = key; renderSettings();
      const r = await hook('onChangeSettings', null, 'Changing session settings failed', s, { [key]: value });
      s.applying = false;
      if (!sessions.includes(s)) return;
      if (r.ok) {
        s[key] = key === 'model' ? value : value || null;
        if (r.value && typeof r.value === 'object') Object.assign(s, r.value);
      } else if (s.id === activeId && !setPop.hidden) setErr = `Could not apply · ${errText(r.error)}`;
      else s.items.push({ t: 'sys', text: `Changing session settings failed · ${errText(r.error)}` });
      paint(s);
      if (s.id === activeId) renderSettings(true); // rebuilt from the session: a failed change reverts its select
      setFocus = null;
    }
    metaBtn.onclick = e => { e.stopPropagation(); toggleSettings(setPop.hidden); };
    setPop.addEventListener('change', e => { if (e.target.tagName === 'SELECT') applySetting(active(), e.target.name, e.target.value); });
    document.addEventListener('click', e => { if (!setPop.hidden && !setPop.contains(e.target) && !metaBtn.contains(e.target)) toggleSettings(false); });
    document.addEventListener('keydown', e => { if (e.key === 'Escape' && !setPop.hidden) { toggleSettings(false); metaBtn.focus(); } });
    function renderThread() {
      const s = active(), el = $('threadInner'), sc = $('thread');
      const stick = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120 || el.dataset.sid !== s.id;
      const open = el.dataset.sid === s.id ? new Set([...el.querySelectorAll('details[open]')].map(d => d.dataset.odId)) : new Set();
      el.dataset.sid = s.id;
      if (!s.items.some(i => i.t !== 'sys')) { el.innerHTML = AC.tpl.fresh(s, hk(s.harness)); el.style.minHeight = '100%'; }
      else {
        el.style.minHeight = '';
        el.innerHTML = s.items.map(AC.renderItem).join('');
        el.querySelectorAll('details').forEach(d => { if (open.has(d.dataset.odId)) d.open = true; });
      }
      if (stick) sc.scrollTop = sc.scrollHeight;
    }
    function renderComposer() {
      const s = active(), key = `${s.id}:${s.live}:${tall}:${s.resuming}`;
      if (wrap.dataset.key === key) return syncComposer();
      wrap.dataset.key = key;
      if (!s.live) { wrap.innerHTML = AC.tpl.ended(s.resuming); return; }
      wrap.innerHTML = AC.tpl.composer(tall);
      const ta = q('input');
      ta.value = s.draft;
      ta.addEventListener('input', () => { s.draft = ta.value; grow(); syncComposer(); });
      ta.addEventListener('keydown', e => {
        if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); isBusy(s) ? enqueue(s) : sendDraft(s); return; }
        if ((e.key === 'ArrowUp' || e.key === 'ArrowDown') && !e.shiftKey && !e.altKey && !e.metaKey && !e.ctrlKey && !e.isComposing) recall(s, ta, e);
      });
      q('tallBtn').onclick = () => { tall = !tall; renderComposer(); q('input').focus(); };
      q('attachBtn').onclick = () => $('fileInput').click();
      q('attachBtn').hidden = !canAttach(s);
      q('queueBtn').onclick = () => { enqueue(s); ta.focus(); };
      q('sendBtn').onclick = () => isBusy(s) ? stopTurn(s) : sendDraft(s);
      grow(); syncComposer();
    }
    // ↑ / ↓ walk this session's sent messages (shell-style); only on the first / last line so multi-line editing still works
    function recall(s, ta, e) {
      const h = s.items.filter(i => i.t === 'user' && i.md).map(i => i.md), up = e.key === 'ArrowUp';
      if (up ? ta.value.slice(0, ta.selectionStart).includes('\n') : ta.value.slice(ta.selectionEnd).includes('\n')) return;
      if (up) {
        if (!h.length || s.hist === 0) return;
        if (s.hist == null) { s.hist = h.length; s.histStash = ta.value; }
        s.hist--; setDraft(s, ta, h[s.hist]);
      } else {
        if (s.hist == null) return;
        s.hist++;
        if (s.hist >= h.length) { s.hist = null; setDraft(s, ta, s.histStash); } else setDraft(s, ta, h[s.hist]);
      }
      e.preventDefault();
    }
    function setDraft(s, ta, v) { ta.value = s.draft = v; grow(); syncComposer(); ta.setSelectionRange(v.length, v.length); }
    function grow() { const ta = q('input'); if (ta && !tall) { ta.style.height = 'auto'; ta.style.height = ta.scrollHeight + 'px'; } }
    function syncComposer() {
      const s = active(); if (!s?.live || !q('input')) return;
      const busy = isBusy(s), over = limitErr(s.files), has = !!(s.draft.trim() || s.files.length) && !over, send = q('sendBtn'), qb = q('queueBtn');
      send.innerHTML = icon(busy ? 'stop' : 'send');
      send.setAttribute('aria-label', busy ? 'Stop current turn' : 'Send');
      send.title = busy ? 'Stop current turn' : 'Send';
      send.disabled = !busy && !has;
      send.classList.toggle('btn-primary', !busy); send.classList.toggle('btn-secondary', busy);
      qb.disabled = !has; qb.hidden = !busy;
      const err = q('err'), msg = over ? `Cannot send: ${over}. Remove some attachments.` : '';
      if (err.textContent !== msg) { err.textContent = msg; err.hidden = !msg; }
      q('hint').textContent = `${busy ? '↵ queue' : '↵ send'} · ⇧↵ newline · ↑↓ history`;
      const editing = document.activeElement?.classList.contains('q-edit');
      q('attach').innerHTML = s.files.map(fileChip).join('');
      q('queue').innerHTML = AC.tpl.queue(s.queue, busy, s.editQ, s.editVal, canSteer(s));
      const qe = q('queue').querySelector('.q-edit');
      if (qe) { qe.style.height = qe.scrollHeight + 'px'; if (editing || s.editFocus) { s.editFocus = false; qe.focus(); qe.setSelectionRange(qe.value.length, qe.value.length); } }
    }
    function takeDraft(s) { const m = { md: s.draft.trim(), files: s.files }; s.draft = ''; s.hist = null; s.files = []; const ta = q('input'); if (ta && s.id === activeId) { ta.value = ''; grow(); } return m; }
    const sendable = s => (s.draft.trim() || s.files.length) && !limitErr(s.files);
    function enqueue(s) { if (!sendable(s)) return; s.queue.push(takeDraft(s)); syncComposer(); }
    function sendDraft(s) { if (!sendable(s)) return; send(s, takeDraft(s)); }
    // only a harness entry with `steer: true` takes "Send now" into a running turn; anything else
    // (steer false or absent, or a harness missing from the catalogue) queues while busy
    const canSteer = s => hk(s.harness).steer === true;
    const canAttach = s => hk(s.harness).attachments !== false;
    // cfg.maxFiles / cfg.maxBytes: the backend's per-message limits, checked before anything is sent
    function limitErr(files) {
      if (!files?.length) return '';
      if (cfg.maxFiles && files.length > cfg.maxFiles) return `at most ${cfg.maxFiles} files per message (${files.length} attached)`;
      const total = files.reduce((a, f) => a + (f.size || 0), 0);
      if (cfg.maxBytes && total > cfg.maxBytes) return `attachments are limited to ${kb(cfg.maxBytes)} per message (${kb(total)} attached)`;
      return '';
    }
    // object URLs (image thumbnails) are revoked once no draft, queue entry or transcript item shows them
    const fileRefs = s => [...s.files, ...s.queue.flatMap(m => m.files || []), ...s.items.flatMap(i => i.files || [])];
    function release(s, files) {
      const used = new Set(fileRefs(s).map(f => f.url));
      for (const f of files || []) if (f?.url?.startsWith('blob:') && !used.has(f.url)) { URL.revokeObjectURL(f.url); used.add(f.url); }
    }
    function pullNow(s, i) {
      if (isBusy(s) && !canSteer(s)) return;
      const [m] = s.queue.splice(i, 1);
      if (isBusy(s)) {
        const it = { t: 'user', md: m.md, files: m.files, steer: true };
        s.items.push(it); paint(s);
        hook('onSteer', null, 'Steer failed', s, m).then(r => {
          if (r.ok || !sessions.includes(s)) return;
          if (r.error?.unsent) { it.failed = errText(r.error); delete it.steer; s.queue.splice(Math.min(i, s.queue.length), 0, m); }
          else s.items.push({ t: 'sys', text: `Steer failed · ${errText(r.error)}` });
          paint(s);
        });
      }
      else send(s, m);
    }
    function startEdit(s, i) { if (s.editQ != null) endEdit(s, false); s.editQ = i; s.editVal = s.queue[i].md; s.editFocus = true; syncComposer(); }
    function endEdit(s, save) {
      const i = s.editQ; s.editQ = null;
      if (save && s.queue[i]) { const v = s.editVal.trim(); if (v || s.queue[i].files.length) s.queue[i].md = v; else release(s, s.queue.splice(i, 1)[0].files); }
      syncComposer(); if (active() === s) q('input')?.focus();
    }
    function addFiles(fl) {
      const s = active(); if (!s?.live || !canAttach(s)) return;
      // raw File kept on each entry (`file`) so the bridge can read the bytes
      const added = [...fl].map(f => ({ name: f.name, size: f.size, type: f.type, url: f.type.startsWith('image/') ? URL.createObjectURL(f) : '', file: f }));
      if (!added.length) return;
      s.files.push(...added);
      syncComposer(); q('input')?.focus();
      fire('onAttach', s, 'Attach failed', s, added);
    }
    function paint(s) { renderRail(); if (s.id === activeId) { renderHead(); renderThread(); renderComposer(); } changed(s); }
    // coalesce token-stream repaints to one per frame
    const soon = new Set(); let raf = 0;
    function paintSoon(s) { soon.add(s); raf ||= requestAnimationFrame(() => { raf = 0; const l = [...soon]; soon.clear(); l.forEach(x => sessions.includes(x) && paint(x)); }); }
    function renderAll() {
      sessions.forEach(s => s.queue || initSession(s));
      if (!active() && sessions.length) activeId = [...sessions].sort((a, b) => b.updated - a.updated)[0].id;
      renderRail();
      const s = active();
      $('headActions').hidden = $('usage').hidden = $('statusInd').hidden = !s;
      metaBtn.disabled = !s;
      if (setSid !== activeId || !s) toggleSettings(false);
      if (!s) {
        $('title').textContent = 'No sessions'; $('metaLine').innerHTML = ''; wrap.innerHTML = ''; wrap.dataset.key = '';
        $('threadInner').dataset.sid = ''; $('threadInner').style.minHeight = '100%';
        $('threadInner').innerHTML = AC.tpl.noSessions();
        return;
      }
      renderHead(); renderThread(); renderComposer(); store.set('active', activeId);
    }

    // ── turn runtime (the agent bridge talks to the UI only through rt) ──
    // rt.push(item) → item · rt.phase(name, detail?) · rt.paint() · rt.wait(ms)
    // rt.text(delta) → asst item (creates or extends the streaming answer) · rt.ask(perm) → option id
    // rt.end() ends the turn (idle + next queued message) · rt.finish(md, cost?) = append answer + end
    // rt.signal (AbortSignal) / rt.cancelled: the user stopped the turn; later rt calls are ignored
    // A turn stays busy until rt.end()/rt.finish(), even after the agent function returns.
    // onFail(e) → true when it handled a failed turn itself (no "Turn failed" item)
    function run(s, script, onFail) {
      const ctrl = new AbortController(), sig = ctrl.signal, tok = s.run = { abort: () => ctrl.abort(), text: null };
      const live = () => s.run === tok && !sig.aborted;
      const rt = {
        signal: sig,
        get cancelled() { return sig.aborted; },
        wait: ms => new Promise((res, rej) => {
          if (sig.aborted) return rej(CANCEL);
          const t = setTimeout(res, ms); sig.addEventListener('abort', () => { clearTimeout(t); rej(CANCEL); }, { once: true });
        }),
        push: it => { if (live()) { s.items.push(it); paint(s); } return it; },
        phase: (p, d) => { if (live()) { setPhase(s, p, d); paint(s); } },
        paint: () => paint(s),
        text: delta => {
          if (!live()) return null;
          if (!tok.text || s.items[s.items.length - 1] !== tok.text) s.items.push(tok.text = { t: 'asst', md: '' });
          tok.text.md += delta;
          if (s.phase !== 'active') setPhase(s, 'active');
          paintSoon(s); return tok.text;
        },
        ask: perm => ask(s, perm, sig),
        end: () => {
          if (!live()) return;
          s.run = null; s.updated = Date.now(); setPhase(s, 'idle'); paint(s);
          drain(s);
        },
        // cost: prototype arithmetic for demos; real bridges pass 0 and set s.usage from usage events
        finish: async (reply, cost = 0) => {
          if (!live()) return;
          if (reply) s.items.push({ t: 'asst', md: reply });
          s.usage.input += cost; s.usage.output += Math.round(cost / 6); s.usage.ctx = Math.min(s.usage.ctx + cost, s.usage.ctxMax || Infinity);
          rt.end();
        },
      };
      return Promise.resolve().then(() => script(rt)).catch(e => {
        if (e === CANCEL || sig.aborted) return;
        if (!e?.unsent) console.error(e); // unsent: shown on the message, not a bug
        if (s.run !== tok) return;
        s.run = null;
        if (!onFail?.(e)) s.items.push({ t: 'sys', text: `Turn failed · ${errText(e)}` });
        setPhase(s, s.live ? 'idle' : 'offline'); paint(s);
      });
    }
    // Permission card. perm = { tool, cmd?, reason?, title?, options?: [{ id, label, kind }] }.
    // Resolves with the chosen option id ('allow' | 'always' | 'deny' for the default options).
    // A tool the user allowed for this session resolves at once with the allow_always option, when offered.
    // Settled from outside (chat.settlePerm: answered in another window, turn over) it resolves with null.
    function ask(s, perm, sig) {
      if (sig?.aborted) return Promise.reject(CANCEL);
      const opts = permOptions(perm);
      const always = s.allow[perm.tool] && opts.find(o => o.kind === 'allow_always' && !o.disabled);
      if (always) return Promise.resolve(always.id);
      const it = Object.assign({ t: 'perm', st: 'pending' }, perm), [prev, prevDetail] = [s.phase, s.detail];
      s.items.push(it); setPhase(s, 'waiting'); paint(s);
      return new Promise((res, rej) => {
        // id: the chosen option; or null + ext = { st, label } when settled from outside
        pending.set(it, (id, ext) => {
          const o = id == null ? null : opts.find(x => x.id === id && !x.disabled);
          if ((!o && !ext) || it.st !== 'pending') return;
          pending.delete(it);
          if (o) {
            it.st = permSt(o.kind); it.choice = o.id;
            if (perm.options?.length) it.choiceLabel = o.label || o.id;
            if (o.kind === 'allow_always' && it.tool) { s.allow[it.tool] = true; fire('onAllowAlways', s, 'Saving the allow-list failed', s, it.tool); }
          } else { it.st = ext.st || 'cancel'; if (ext.label) it.choiceLabel = ext.label; }
          if (s.run && s.phase === 'waiting' && !s.items.some(i => i.t === 'perm' && i.st === 'pending'))
            setPhase(s, ['idle', 'offline', 'waiting'].includes(prev) ? 'tool' : prev, prevDetail);
          paint(s); res(o ? o.id : null);
        });
        sig?.addEventListener('abort', () => { if (it.st === 'pending') it.st = 'cancel'; pending.delete(it); rej(CANCEL); }, { once: true });
      });
    }
    function drain(s) {
      if (hk(s.harness).multiTurn === false) return; // one turn per process: the queue waits for a resume
      const next = s.queue.findIndex((_, k) => k !== s.editQ);
      if (next >= 0) { const [m] = s.queue.splice(next, 1); if (s.editQ > next) s.editQ--; syncComposer(); send(s, m); }
    }
    // put an unsent message back into the composer (before whatever was typed since)
    function restore(s, m) {
      s.draft = [m.md, s.draft.trim() ? s.draft : ''].filter(Boolean).join('\n\n');
      s.files = [...(m.files || []), ...s.files]; s.hist = null;
      const ta = q('input');
      if (ta && s.id === activeId) { ta.value = s.draft; grow(); }
    }
    function send(s, m) {
      if (!s.live) return Promise.resolve();
      s.updated = Date.now();
      if (s.title === 'Untitled session') s.title = (m.md.replace(/[`*#>]/g, '') || m.files[0]?.name || 'Untitled').slice(0, 48);
      const it = { t: 'user', md: m.md, files: m.files };
      s.items.push(it);
      const notSent = e => { it.failed = errText(e); restore(s, m); return true; };
      const over = limitErr(m.files);
      if (over) { notSent(over); paint(s); return Promise.resolve(); }
      const p = run(s, rt => cfg.agent(s, m, rt), e => e?.unsent ? notSent(e) : false);
      if (s.run && s.phase === 'idle') setPhase(s, 'active', 'Starting the turn…');
      paint(s);
      return p;
    }
    function stopTurn(s, quiet) {
      if (!s.run) return;
      s.run.abort(); s.run = null;
      s.items.forEach(i => {
        if (i.t === 'think' && i.st === 'run') i.st = 'ok';
        if (i.t === 'perm' && i.st === 'pending') i.st = 'cancel';
        i.calls?.forEach(c => { if (c.st === 'run' || c.st === 'wait') { c.st = 'err'; c.note = 'cancelled'; c.output = 'Cancelled by user'; } });
      });
      s.items.push({ t: 'sys', text: 'Turn cancelled' }); setPhase(s, s.live ? 'idle' : 'offline'); paint(s);
      if (!quiet) fire('onStopTurn', s, 'Stop failed', s);
    }
    async function resume(s) {
      if (s.resuming || s.live) return;
      s.resuming = true; paint(s);
      const oldId = s.id, r = await hook('onResume', s, 'Resume failed', s);
      s.resuming = false;
      if (!r.ok || !sessions.includes(s)) { paint(s); return; }
      if (r.value && typeof r.value === 'object') Object.assign(s, r.value);
      if (activeId === oldId) activeId = s.id;
      s.live = true; s.updated = Date.now(); s.items.push({ t: 'sys', text: 'Session resumed' }); setPhase(s, 'idle'); renderAll(); changed(s);
      if (s.id === activeId) q('input')?.focus();
    }

    // ── events ──
    const closeRail = () => $('app').classList.remove('rail-open');
    $('sessions').addEventListener('click', e => {
      const b = e.target.closest('.sess'); if (!b) return;
      closeRail(); if (b.dataset.id === activeId) return;
      activeId = b.dataset.id; renderAll();
    });
    $('search').addEventListener('input', renderRail);
    $('menuBtn').onclick = () => $('app').classList.toggle('rail-open');
    $('scrim').onclick = closeRail;
    AC.bindThread($('threadInner'), (id, btn) => {
      const s = active(), card = btn.closest('[data-perm-idx]');
      if (s && card) pending.get(s.items[+card.dataset.permIdx])?.(id);
    });
    $('threadInner').addEventListener('click', e => { if (e.target.closest('[data-new-session]')) openNew(); });

    $('fileInput').addEventListener('change', e => { addFiles(e.target.files); e.target.value = ''; });
    wrap.addEventListener('click', e => {
      const s = active();
      if (e.target.closest('[data-resume]')) { resume(s); return; }
      const b = e.target.closest('[data-rm],[data-q-now],[data-q-del],[data-q-editbtn],[data-q-save],[data-q-cancel]'); if (!b) return;
      if (b.dataset.rm != null) { release(s, s.files.splice(+b.dataset.rm, 1)); syncComposer(); }
      else if (b.dataset.qNow != null) { if (s.editQ != null) endEdit(s, false); pullNow(s, +b.dataset.qNow); }
      else if (b.dataset.qEditbtn != null) startEdit(s, +b.dataset.qEditbtn);
      else if (b.dataset.qSave != null) endEdit(s, true);
      else if (b.dataset.qCancel != null) endEdit(s, false);
      else { const i = +b.dataset.qDel; if (s.editQ != null) endEdit(s, false); release(s, s.queue.splice(i, 1).flatMap(m => m.files || [])); syncComposer(); }
    });
    wrap.addEventListener('dblclick', e => { const t = e.target.closest('.q-text'); if (t) startEdit(active(), [...t.closest('.queue').querySelectorAll('.q-item')].indexOf(t.closest('.q-item'))); });
    wrap.addEventListener('input', e => { if (e.target.classList.contains('q-edit')) { active().editVal = e.target.value; e.target.style.height = 'auto'; e.target.style.height = e.target.scrollHeight + 'px'; } });
    wrap.addEventListener('keydown', e => {
      if (!e.target.classList.contains('q-edit')) return;
      if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); endEdit(active(), true); }
      if (e.key === 'Escape') { e.preventDefault(); endEdit(active(), false); }
    });
    const main = $('main');
    main.addEventListener('dragover', e => { if (!e.dataTransfer.types.includes('Files') || !active()?.live || !canAttach(active())) return; e.preventDefault(); main.classList.add('dropping'); });
    main.addEventListener('dragleave', e => { if (!main.contains(e.relatedTarget)) main.classList.remove('dropping'); });
    main.addEventListener('drop', e => { e.preventDefault(); main.classList.remove('dropping'); addFiles(e.dataTransfer.files); });

    // session menu: stop / delete
    const delDlg = $('delDlg');
    AC.bindMenu($('headActions').querySelector('[data-role="moreBtn"]'), $('headActions').querySelector('[data-role="menu"]'), action => {
      const s = active(); if (!s) return;
      if (action === 'stop' && s.live) {
        stopTurn(s, true);
        const dropped = [...s.files, ...s.queue.flatMap(m => m.files || [])];
        s.live = false; s.draft = ''; s.files = []; s.queue = []; s.editQ = null;
        release(s, dropped);
        s.items.push({ t: 'sys', text: 'Session stopped' }); setPhase(s, 'offline'); renderAll(); changed(s);
        fire('onStopSession', s, 'Stop failed', s);
      }
      if (action === 'delete') { delDlg.querySelector('[data-role="delText"]').textContent = `“${s.title}” and its history will be removed. This can't be undone.`; delDlg.returnValue = ''; delDlg.showModal(); }
    });
    delDlg.addEventListener('close', async () => {
      if (delDlg.returnValue !== 'delete') return;
      const s = active(); if (!s) return;
      const r = await hook('onDelete', s, 'Delete failed', s);
      if (!r.ok || !sessions.includes(s)) return;
      stopTurn(s, true);
      const all = fileRefs(s);
      s.files = []; s.queue = [];
      sessions.splice(sessions.indexOf(s), 1); if (activeId === s.id) activeId = null; renderAll();
      all.forEach(f => f?.url?.startsWith('blob:') && URL.revokeObjectURL(f.url));
    });

    // new session dialog (rebuilt on open, so it always reflects the current catalogue)
    const dlg = $('dlg');
    function openNew() {
      if (dlg.open) return;
      closeRail();
      dlg.innerHTML = AC.tpl.newSessionForm(HARNESS);
      const form = dlg.querySelector('form');
      newForm = AC.bindNewSessionForm(form, HARNESS);
      form.addEventListener('submit', create);
      dlg.returnValue = ''; dlg.showModal();
    }
    async function create(e) {
      e.preventDefault();
      if (creating) return;
      const fields = newForm.fields(); if (!fields.harness) return;
      creating = true; newForm.error(''); newForm.busy(true);
      const r = await hook('onCreateSession', null, 'Create session failed', fields);
      creating = false; newForm.busy(false);
      if (!r.ok) { newForm.error(`Could not start the session · ${errText(r.error)}`); return; }
      const v = r.value, h = hk(fields.harness);
      const s = Object.assign({ id: 's' + Date.now(), title: 'Untitled session', harness: fields.harness, model: fields.model, effort: fields.effort,
        permissionMode: fields.permissionMode, isolated: fields.isolated, live: true, updated: Date.now(),
        items: [{ t: 'sys', text: `Session started · ${h.label} · ${fields.isolated ? 'isolated' : 'not isolated'}` }] },
        typeof v === 'string' ? { id: v } : v && typeof v === 'object' ? v : {});
      const known = sessions.find(x => x.id === s.id);
      if (!known) sessions.push(initSession(s));
      activeId = s.id; dlg.close('start'); renderAll(); changed(known || s); q('input')?.focus();
    }
    dlg.addEventListener('cancel', e => { if (creating) e.preventDefault(); });
    $('newBtn').onclick = openNew;
    document.addEventListener('keydown', e => { if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'n') { e.preventDefault(); openNew(); } });

    if (!active()) activeId = sessions[0]?.id;
    renderAll();
    return {
      sessions, run, send, render: renderAll, get active() { return active(); },
      get harness() { return HARNESS; },
      setHarness: cat => { HARNESS = cat || {}; renderAll(); },
      // re-read cfg.settingsFor for the open settings popover (e.g. model discovery finished)
      refreshSettings: () => renderSettings(),
      addSession: s => { const known = sessions.find(x => x.id === s.id); if (known) return known; sessions.push(initSession(s)); renderAll(); return s; },
      select: id => { if (sessions.some(s => s.id === id)) { activeId = id; renderAll(); } },
      phase: (s, p, d) => { setPhase(s, p, d); paint(s); },
      paint: s => paint(s),
      stopTurn: s => stopTurn(s, true),
      // settle a pending permission card from outside (answered elsewhere, turn over): its rt.ask
      // promise resolves with null. st: 'allow' | 'always' | 'deny' | 'cancel'
      settlePerm: (s, it, st, label) => {
        if (!it || it.st !== 'pending') return;
        const done = pending.get(it);
        if (done) done(null, { st, label });
        else { it.st = st || 'cancel'; if (label) it.choiceLabel = label; paint(s); }
      },
    };
  };
})();
