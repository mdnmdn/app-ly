/* Agent Chat — component library (shared by chat.html and storyboard.html)
 *
 *   AC.*            pure helpers + HTML renderers for every component
 *   AC.tpl.*        markup templates (theme picker, dialogs, composer, …)
 *   AC.initTheme()  theme + accent picker (themes are discovered from style.css)
 *   AC.bindMenu()   generic ⋮ dropdown behaviour
 *   AC.bindThread() copy / expand-all / permission clicks inside a thread
 *   AC.mountChat()  full chat controller; the agent itself is injected (see demo.js)
 */
(() => {
  const AC = window.AC = {};

  // ── utils ──────────────────────────────────────────────────────────────
  // ponytail: storage can throw in sandboxed iframes; fall back to memory
  const store = AC.store = { get: k => { try { return localStorage.getItem(k) } catch { return null } }, set: (k, v) => { try { localStorage.setItem(k, v) } catch {} } };
  const $ = AC.$ = id => document.getElementById(id);
  const esc = AC.esc = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const fmt = AC.fmt = n => n >= 1e6 ? (n / 1e6).toFixed(n >= 1e7 ? 1 : 2) + 'M' : n >= 1e3 ? (n / 1e3).toFixed(1) + 'k' : String(n);
  const ago = AC.ago = t => { const m = Math.round((Date.now() - t) / 60e3); return m < 1 ? 'now' : m < 60 ? m + 'm' : m < 1440 ? Math.round(m / 60) + 'h' : Math.round(m / 1440) + 'd'; };
  const icon = AC.icon = (id, cls = 'ic', style = '') => `<svg class="${cls}" style="${style}"><use href="#i-${id}"/></svg>`;
  const effortLabel = AC.effortLabel = e => e === 'off' ? 'no thinking' : e + ' effort';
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
  };
  document.body.insertAdjacentHTML('afterbegin', `<svg width="0" height="0" style="position:absolute" aria-hidden="true">${Object.entries(SPRITE).map(([k, v]) => `<symbol id="i-${k}" viewBox="0 0 16 16">${v}</symbol>`).join('')}</svg>`);

  // ── markdown ──────────────────────────────────────────────────────────
  // ponytail: tiny markdown subset (fences, headings, lists, quotes, tables, inline) — swap for marked/markdown-it in the real app
  function inline(s) {
    const codes = [];
    s = esc(s).replace(/`([^`]+)`/g, (_, c) => `\u0000${codes.push(c) - 1}\u0000`);
    s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>').replace(/(^|[^*])\*([^*\s][^*]*)\*/g, '$1<em>$2</em>')
         .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noopener">$1</a>');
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
  const isBusy = AC.isBusy = s => !!s && !['idle', 'offline'].includes(s.phase);
  AC.statusIndHtml = (id = '') => `<button class="status-ind" ${id ? `id="${id}"` : ''} type="button" aria-describedby="${id || 'st'}Tip" data-od-id="agent-status"><span class="sdot"></span><span class="status-tip" role="tooltip" id="${id || 'st'}Tip"></span></button>`;
  AC.paintStatus = (el, phase, detail = '') => {
    const [label, desc] = PHASE[phase];
    el.dataset.phase = phase;
    el.classList.toggle('busy', ['thinking', 'tool', 'edit', 'active'].includes(phase));
    el.setAttribute('aria-label', `Agent status: ${label}`);
    el.querySelector('.status-tip').innerHTML = `<b>${label}</b><span>${esc(detail || desc)}</span>`;
  };

  // ── header pieces ─────────────────────────────────────────────────────
  AC.metaHtml = (s, h) => `<span class="meta-item harness">${esc(h.label)}</span><span class="sep model-sep">/</span><span class="meta-item">${esc(s.model)}</span><span class="sep">·</span><span class="meta-item">${effortLabel(s.effort)}</span>`
    + (s.isolated ? `<span class="meta-item lock" title="Isolated session" aria-label="Isolated session">${icon('lock')}</span>` : '');
  const ring = AC.ring = (size, parts, ctxPct) => {
    const r = (size - 4) / 2, c = 2 * Math.PI * r, cx = size / 2;
    let body = `<circle class="track" cx="${cx}" cy="${cx}" r="${r}"/>`;
    if (parts) { let off = 0; parts.forEach(([cls, p]) => { body += `<circle class="${cls}" cx="${cx}" cy="${cx}" r="${r}" stroke-dasharray="${p * c} ${c}" stroke-dashoffset="${-off * c}"/>`; off += p; }); }
    else { const lvl = ctxPct > .95 ? 'crit' : ctxPct > .8 ? 'warn' : ''; body += `<circle class="ctx ${lvl}" cx="${cx}" cy="${cx}" r="${r}" stroke-linecap="round" stroke-dasharray="${Math.max(ctxPct * c, 0.01)} ${c}"/>`; }
    return `<svg class="ring" width="${size}" height="${size}" aria-hidden="true">${body}</svg>`;
  };
  AC.usageHtml = u => {
    const total = u.input + u.output + u.cacheRead + u.cacheWrite, pct = u.ctx / u.ctxMax;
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
    <button class="sess" data-id="${s.id}" aria-current="${!!current}" data-od-id="session-${s.id}">
      <span class="mark">${h.mark}</span>
      <span style="min-width:0"><span class="sess-title">${esc(s.title)}</span><span class="sess-meta">${esc(s.model)} · ${s.effort}</span></span>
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
  const fileChip = AC.fileChip = (f, i) => `<span class="file-chip ${sizeCls(f.size)}" title="${esc(f.name)} · ${kb(f.size)}${sizeCls(f.size) ? ' · large file' : ''}">${f.url ? `<img src="${f.url}" alt="">` : icon('file', 'ic fic')}<span class="fname">${esc(f.name)}</span><span class="fsize">${kb(f.size)}</span>${i != null ? `<button type="button" data-rm="${i}" aria-label="Remove ${esc(f.name)}">${icon('x', 'ic', 'width:12px;height:12px')}</button>` : ''}</span>`;
  const PERM_DONE = { allow: ['check', 'st-ok', 'Allowed once'], always: ['check', 'st-ok', 'Allowed for this session'], deny: ['x', 'st-err', 'Denied'], cancel: ['x', 'st-err', 'Cancelled'] };
  AC.renderItem = (it, idx) => {
    if (it.t === 'sys') return `<div class="sys">${esc(it.text)}</div>`;
    if (it.t === 'user') return `<div class="msg-user md" data-od-id="msg-${idx}">${it.files?.length ? `<div class="msg-files">${it.files.map(f => fileChip(f)).join('')}</div>` : ''}${md(it.md)}</div>${it.steer ? `<div class="msg-tag">${icon('pull', 'ic', 'width:12px;height:12px')}Pulled into the running turn</div>` : ''}`;
    if (it.t === 'asst') return `<div class="msg-asst md" data-od-id="msg-${idx}">${md(it.md)}</div>`;
    if (it.t === 'perm') {
      if (it.st !== 'pending') { const [ic, cls, label] = PERM_DONE[it.st]; return `<div class="perm-done" data-od-id="permission-${idx}"><span class="st ${cls}">${icon(ic, 'ic', 'width:14px;height:14px')}</span>${label}<code>${esc(it.tool)}</code><span class="perm-done-cmd">${esc(it.cmd)}</span></div>`; }
      return `<div class="perm" role="group" aria-label="Permission request" data-od-id="permission-${idx}">
        <div class="perm-head"><span class="perm-icon">${icon('shield')}</span><div><div class="perm-title">Allow <code>${esc(it.tool)}</code> to run this command?</div><div class="perm-sub">${esc(it.reason)}</div></div></div>
        <pre class="perm-cmd">${esc(it.cmd)}</pre>
        <div class="perm-actions">
          <button class="btn btn-primary" data-perm="allow" data-od-id="perm-allow">Allow once</button>
          <button class="btn btn-secondary" data-perm="always" data-od-id="perm-always">Allow for this session</button>
          <button class="btn btn-ghost" data-perm="deny" data-od-id="perm-deny">Deny</button>
        </div></div>`;
    }
    if (it.t === 'think') {
      const run = it.st === 'run';
      return `<details class="think" data-od-id="thinking-${idx}"><summary>${icon('chev', 'ic chev', 'width:14px;height:14px')}<span class="think-label ${run ? 'shimmer' : ''}">${run ? 'Thinking' : `Thought for ${it.secs}s`}</span><span class="think-preview">${run ? '' : esc(it.md.replace(/[`*#>]/g, ''))}</span></summary><div class="think-body md">${md(it.md)}</div></details>`;
    }
    if (it.t === 'tools') {
      const counts = {}; it.calls.forEach(c => counts[c.k] = (counts[c.k] || 0) + 1);
      const running = it.calls.some(c => c.st === 'run' || c.st === 'wait'), waiting = it.calls.some(c => c.st === 'wait');
      const add = it.calls.reduce((a, c) => a + (c.add || 0), 0), del = it.calls.reduce((a, c) => a + (c.del || 0), 0);
      const kinds = Object.keys(counts).sort((a, b) => KIND_ORDER.indexOf(a) - KIND_ORDER.indexOf(b)).map(k => `<span class="kind">${k} <b class="num">${counts[k]}</b></span>`).join('<span class="kind">·</span>');
      return `<details class="tgroup" data-od-id="tool-group-${idx}" ${running || it.open ? 'open' : ''}>
        <summary>${icon('chev', 'ic chev', 'width:14px;height:14px')}<span class="tg-title">${it.calls.length} tool call${it.calls.length > 1 ? 's' : ''}</span><span class="tg-kinds">${kinds}</span>
          <span class="tg-right num">${add || del ? `<span>${add ? `<span class="add">+${add}</span>` : ''} ${del ? `<span class="del">−${del}</span>` : ''}</span>` : ''}${running ? '' : `<span>${(it.ms / 1000).toFixed(1)}s</span>`}${statusIcon(waiting ? 'wait' : running ? 'run' : it.calls.some(c => c.st === 'err') ? 'err' : 'ok')}</span></summary>
        <div class="tg-body">${it.calls.length > 1 ? '<div class="tg-tools"><button type="button" data-expand-all>Expand all</button></div>' : ''}
          ${it.calls.map((c, j) => `<details class="call" data-od-id="tool-call-${idx}-${j}" ${c.open ? 'open' : ''}><summary>${icon('chev', 'ic chev', 'width:12px;height:12px')}<span class="call-kind">${c.k}</span><span class="call-target" title="${esc(c.target)}">${esc(c.target)}</span><span class="call-note num">${noteHtml(c)}</span>${statusIcon(c.st || 'ok')}</summary><div class="call-body">${callBody(c)}</div></details>`).join('')}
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
    fresh: (s, h) => `<div class="fresh" data-od-id="empty-session"><div class="mark">${h.mark}</div><h2>Ready when you are</h2><p>${esc(h.label)} · ${esc(s.model)} · ${effortLabel(s.effort)}${s.isolated ? ' · isolated' : ''}</p></div>`,
    noSessions: () => `<div class="fresh" data-od-id="no-sessions"><h2>No sessions yet</h2><p style="margin-bottom:16px">Start one to pick a harness, model and effort.</p><button class="btn btn-primary" data-new-session>${icon('plus')}Start a session</button></div>`,
    ended: () => `<div class="ended" data-od-id="resume-bar"><p><strong>This session is offline.</strong> Resume it to continue with the same history and context.</p><button class="btn btn-primary" data-resume data-od-id="resume-btn">${icon('resume')}Resume</button></div>`,
    composer: tall => `
      <div class="composer ${tall ? 'tall' : ''}">
        <div class="queue" data-role="queue" data-od-id="message-queue"></div>
        <div class="attach-list" data-role="attach" data-od-id="attachments"></div>
        <textarea data-role="input" rows="1" placeholder="Message..." aria-label="Message"></textarea>
        <div class="composer-bar">
          <button class="icon-btn" data-role="attachBtn" type="button" aria-label="Attach files" title="Attach files (or drop them here)" data-od-id="attach-btn">${icon('clip')}</button>
          <span class="hint" data-role="hint"></span>
          <button class="icon-btn" data-role="tallBtn" type="button" aria-label="${tall ? 'Collapse' : 'Expand'} editor" title="${tall ? 'Collapse' : 'Expand'} editor">${icon(tall ? 'collapse' : 'expand')}</button>
          <button class="btn btn-secondary queue-btn" data-role="queueBtn" type="button" title="Queue — sent when the agent finishes" data-od-id="queue-btn">${icon('queue')}<span>Queue</span></button>
          <button class="btn btn-primary send" data-role="sendBtn" type="button" data-od-id="send-btn"></button>
        </div>
      </div>`,
    queue: (q, busy, editQ, editVal) => !q.length ? '' : `<div class="q-head"><span>Queued · ${q.length}</span><span>Sends when the agent finishes</span></div>` + q.map((m, i) => editQ === i ? `
      <div class="q-item editing" data-od-id="queued-${i}"><span class="q-idx num">${i + 1}</span><textarea class="q-edit" rows="1" aria-label="Edit queued message ${i + 1}">${esc(editVal)}</textarea>
        <button type="button" class="q-btn" data-q-save="${i}">${icon('check', 'ic', 'width:14px;height:14px')}<span class="q-lbl">Save</span></button>
        <button type="button" class="icon-btn q-x" data-q-cancel aria-label="Cancel edit" title="Cancel (Esc)">${icon('x', 'ic', 'width:14px;height:14px')}</button></div>` : `
      <div class="q-item" data-od-id="queued-${i}"><span class="q-idx num">${i + 1}</span><span class="q-text" title="Double-click to edit">${esc(m.md.replace(/[`*#>]/g, '') || m.files.map(f => f.name).join(', '))}${m.files.length && m.md ? `<span class="q-files"> + ${m.files.length} file${m.files.length > 1 ? 's' : ''}</span>` : ''}</span>
        <button type="button" class="icon-btn q-x" data-q-editbtn="${i}" aria-label="Edit queued message" title="Edit">${icon('pencil', 'ic', 'width:14px;height:14px')}</button>
        <button type="button" class="q-btn" data-q-now="${i}" title="${busy ? 'Pull into the running turn now' : 'Send now'}">${icon('pull', 'ic', 'width:14px;height:14px')}<span class="q-lbl">Send now</span></button>
        <button type="button" class="icon-btn q-x" data-q-del="${i}" aria-label="Delete queued message" title="Delete">${icon('trash', 'ic', 'width:14px;height:14px')}</button></div>`).join(''),
    sessionMenu: () => `
      <button class="icon-btn" data-role="moreBtn" aria-haspopup="menu" aria-expanded="false" aria-label="Session actions" title="Session actions" data-od-id="session-menu-btn">${icon('dots')}</button>
      <div class="menu" data-role="menu" role="menu" aria-label="Session actions" hidden data-od-id="session-menu">
        <button class="menu-item" role="menuitem" data-action="stop" data-od-id="menu-stop-session">${icon('power')}Stop session</button>
        <div class="menu-sep" role="separator"></div>
        <button class="menu-item danger" role="menuitem" data-action="delete" data-od-id="menu-delete-session">${icon('trash')}Delete session…</button>
      </div>`,
    dropZone: () => `<div class="drop-zone" aria-hidden="true"><div>${icon('upload', 'ic', 'width:22px;height:22px;margin:0 auto')}<strong>Drop files to attach</strong><span>They'll be sent with your next message</span></div></div>`,
    newSessionForm: (harness, iso = 'iso' + (++uid)) => `
      <form method="dialog" data-role="newForm">
        <div class="dlg-head"><h2>New session</h2><p>Each session runs in its own thread and keeps its own context.</p></div>
        <div class="dlg-body">
          <div>
            <div class="field-label">Harness</div>
            <div class="harness-grid" role="radiogroup" aria-label="Harness">${Object.entries(harness).map(([k, h], i) => `<label class="h-opt" data-od-id="harness-${k}"><input type="radio" name="harness" value="${k}" ${i === 0 ? 'checked' : ''}><span class="h-card"><span class="mark">${h.mark}</span>${h.label}</span></label>`).join('')}</div>
          </div>
          <div class="row2">
            <div><label class="field-label">Model<div class="select" style="margin-top:6px"><select name="model" data-od-id="model-select">${Object.values(harness)[0].models.map(m => `<option>${m}</option>`).join('')}</select></div></label></div>
            <div><label class="field-label">Thinking effort<div class="select" style="margin-top:6px"><select name="effort" data-od-id="effort-select">
              <option value="off">Off</option><option value="low">Low</option><option value="medium" selected>Medium</option><option value="high">High</option><option value="max">Max</option>
            </select></div></label></div>
          </div>
          <div class="switch-row" data-od-id="isolated-toggle">
            <div>
              <div class="field-label" style="margin:0">
                <label for="${iso}">Isolated session</label>
                <span class="tip"><button type="button" class="tip-btn" aria-label="About isolated sessions">${icon('info', 'ic', 'width:14px;height:14px')}</button><span class="tip-body" role="tooltip">[Placeholder — your copy explaining isolated sessions goes here.]</span></span>
              </div>
              <div class="sub" data-role="isoSub">Using the config default.</div>
            </div>
            <span class="switch"><input type="checkbox" name="isolated" id="${iso}" role="switch" /><span></span></span>
          </div>
          <div>
            <label class="field-label">Instructions <span class="opt">· optional</span></label>
            <textarea class="textarea" name="instr" aria-label="Instructions" placeholder="Sent as the session's initial system prompt"></textarea>
          </div>
        </div>
        <div class="dlg-foot">
          <button class="btn btn-ghost" value="cancel" formnovalidate>Cancel</button>
          <button class="btn btn-primary" value="start" data-od-id="start-session-btn">Start session</button>
        </div>
      </form>`,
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
      store.set('ac.theme', theme); store.set('ac.accent', accent);
      list.querySelectorAll('.theme-opt').forEach(b => b.setAttribute('aria-checked', b.dataset.value === theme));
      accs.querySelectorAll('.acc').forEach(b => b.setAttribute('aria-checked', b.dataset.value === accent));
    };
    list.innerHTML = THEMES.map(t => `<button type="button" class="theme-opt" role="radio" data-value="${t}" data-od-id="theme-${t}"><span class="swatch" data-theme="${t}"><i></i><b></b></span><span class="tl"></span>${icon('check')}</button>`).join('');
    list.querySelectorAll('.swatch').forEach(sw => sw.nextElementSibling.textContent = label(sw));
    accs.innerHTML = ACCENTS.map(a => `<button type="button" class="acc" role="radio" data-value="${a}" data-accent="${a}" aria-label="${a} accent" title="${a}" data-od-id="accent-${a}"></button>`).join('');
    list.onclick = e => { const b = e.target.closest('.theme-opt'); if (b) apply(b.dataset.value); };
    accs.onclick = e => { const b = e.target.closest('.acc'); if (b) apply(undefined, b.dataset.value); };
    const pick = (saved, l, fb) => l.includes(saved) ? saved : fb;
    apply(pick(store.get('ac.theme'), THEMES, 'dark'), pick(store.get('ac.accent'), ACCENTS, 'blue'));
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
  AC.bindNewSessionForm = (form, harness) => {
    const fill = () => { form.elements.model.innerHTML = harness[form.elements.harness.value].models.map(m => `<option>${m}</option>`).join(''); };
    form.addEventListener('change', e => {
      if (e.target.name === 'harness') fill();
      if (e.target.name === 'isolated') form.querySelector('[data-role="isoSub"]').textContent = e.target.checked ? 'Runs in its own sandboxed workspace.' : 'Using the config default.';
    });
    return { reset: () => { form.reset(); fill(); form.querySelector('[data-role="isoSub"]').textContent = 'Using the config default.'; } };
  };

  // ════════════════════════════════════════════════════════════════════
  // mountChat — the full chat screen. Expects chat.html's shell ids.
  //   cfg.harness   { key: { label, mark, models[] } }
  //   cfg.sessions  [ { id, title, harness, model, effort, isolated, live, updated, usage, items[] } ]
  //   cfg.agent     async (session, message, rt) => …   scripts one agent turn using rt (see below)
  // rt (turn runtime): wait(ms) · push(item) · phase(p, detail) · paint() · ask(perm) → 'allow'|'always'|'deny'
  //                    finish(replyMarkdown, tokenCost)
  // ════════════════════════════════════════════════════════════════════
  AC.mountChat = cfg => {
    const { harness: HARNESS, sessions } = cfg;
    const CANCEL = Symbol('cancel');
    let activeId = store.get('ac.active') || sessions[0]?.id, tall = false;
    const active = () => sessions.find(s => s.id === activeId);
    const initSession = s => Object.assign(s, { phase: s.live ? 'idle' : 'offline', detail: '', draft: '', files: [], queue: [], allow: {}, run: null, editQ: null, editVal: '', hist: null, histStash: '' });
    sessions.forEach(initSession);
    const wrap = $('composerWrap'), q = sel => wrap.querySelector(`[data-role="${sel}"]`);

    // dialogs + chrome from shared templates
    $('themePop').innerHTML = AC.tpl.themePicker();
    $('headActions').innerHTML = AC.tpl.sessionMenu();
    $('main').insertAdjacentHTML('beforeend', AC.tpl.dropZone());
    document.body.insertAdjacentHTML('beforeend', `<dialog id="dlg" data-od-id="new-session-dialog">${AC.tpl.newSessionForm(HARNESS)}</dialog><dialog id="delDlg" data-od-id="delete-session-dialog" style="width:min(400px, calc(100vw - 32px))">${AC.tpl.deleteForm('')}</dialog>`);
    AC.initTheme({ btn: $('themeBtn'), pop: $('themePop') });

    function setPhase(s, phase, detail = '') {
      const changed = s.phase !== phase; s.phase = phase; s.detail = detail;
      if (s.id !== activeId) return;
      renderHead();
      if (changed) $('announce').textContent = phase === 'waiting' ? 'Agent needs permission to run a command.' : `Agent ${PHASE[phase][0].toLowerCase()}.`;
    }

    // ── render ──
    function renderRail() {
      const qs = $('search').value.trim().toLowerCase();
      const list = sessions.filter(s => !qs || (s.title + s.harness + s.model).toLowerCase().includes(qs)).sort((a, b) => b.updated - a.updated);
      const groups = [['Active', list.filter(s => s.live)], ['Recent', list.filter(s => !s.live)]];
      $('sessions').innerHTML = list.length ? groups.filter(g => g[1].length).map(([label, ss]) => `<div class="group-label">${label}</div>` + ss.map(s => AC.sessionRow(s, HARNESS[s.harness], s.id === activeId)).join('')).join('') : `<div class="empty-search">No sessions match “${esc(qs)}”.</div>`;
      $('sessCount').textContent = `${sessions.length} sessions`;
    }
    function renderHead() {
      const s = active(); if (!s) return;
      AC.paintStatus($('statusInd'), s.phase, s.detail);
      $('title').textContent = s.title;
      $('metaLine').innerHTML = AC.metaHtml(s, HARNESS[s.harness]);
      $('headActions').querySelector('[data-action="stop"]').disabled = !s.live;
      $('usage').innerHTML = AC.usageHtml(s.usage);
    }
    function renderThread() {
      const s = active(), el = $('threadInner'), sc = $('thread');
      const stick = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120 || el.dataset.sid !== s.id;
      const open = el.dataset.sid === s.id ? new Set([...el.querySelectorAll('details[open]')].map(d => d.dataset.odId)) : new Set();
      el.dataset.sid = s.id;
      if (!s.items.some(i => i.t !== 'sys')) { el.innerHTML = AC.tpl.fresh(s, HARNESS[s.harness]); el.style.minHeight = '100%'; }
      else {
        el.style.minHeight = '';
        el.innerHTML = s.items.map(AC.renderItem).join('');
        el.querySelectorAll('details').forEach(d => { if (open.has(d.dataset.odId)) d.open = true; });
      }
      if (stick) sc.scrollTop = sc.scrollHeight;
    }
    function renderComposer() {
      const s = active(), key = `${s.id}:${s.live}:${tall}`;
      if (wrap.dataset.key === key) return syncComposer();
      wrap.dataset.key = key;
      if (!s.live) { wrap.innerHTML = AC.tpl.ended(); return; }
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
      const busy = isBusy(s), has = !!(s.draft.trim() || s.files.length), send = q('sendBtn'), qb = q('queueBtn');
      send.innerHTML = icon(busy ? 'stop' : 'send');
      send.setAttribute('aria-label', busy ? 'Stop current turn' : 'Send');
      send.title = busy ? 'Stop current turn' : 'Send';
      send.disabled = !busy && !has;
      send.classList.toggle('btn-primary', !busy); send.classList.toggle('btn-secondary', busy);
      qb.disabled = !has; qb.hidden = !busy;
      q('hint').textContent = `${busy ? '↵ queue' : '↵ send'} · ⇧↵ newline · ↑↓ history`;
      const editing = document.activeElement?.classList.contains('q-edit');
      q('attach').innerHTML = s.files.map(fileChip).join('');
      q('queue').innerHTML = AC.tpl.queue(s.queue, busy, s.editQ, s.editVal);
      const qe = q('queue').querySelector('.q-edit');
      if (qe) { qe.style.height = qe.scrollHeight + 'px'; if (editing || s.editFocus) { s.editFocus = false; qe.focus(); qe.setSelectionRange(qe.value.length, qe.value.length); } }
    }
    function takeDraft(s) { const m = { md: s.draft.trim(), files: s.files }; s.draft = ''; s.hist = null; s.files = []; const ta = q('input'); if (ta && s.id === activeId) { ta.value = ''; grow(); } return m; }
    function enqueue(s) { if (!s.draft.trim() && !s.files.length) return; s.queue.push(takeDraft(s)); syncComposer(); }
    function sendDraft(s) { if (!s.draft.trim() && !s.files.length) return; send(s, takeDraft(s)); }
    function pullNow(s, i) {
      const [m] = s.queue.splice(i, 1);
      if (isBusy(s)) { s.items.push({ t: 'user', md: m.md, files: m.files, steer: true }); paint(s); }
      else send(s, m);
    }
    function startEdit(s, i) { if (s.editQ != null) endEdit(s, false); s.editQ = i; s.editVal = s.queue[i].md; s.editFocus = true; syncComposer(); }
    function endEdit(s, save) {
      const i = s.editQ; s.editQ = null;
      if (save && s.queue[i]) { const v = s.editVal.trim(); if (v || s.queue[i].files.length) s.queue[i].md = v; else s.queue.splice(i, 1); }
      syncComposer(); if (active() === s) q('input')?.focus();
    }
    function addFiles(fl) {
      const s = active(); if (!s?.live) return;
      // ponytail: object URLs are never revoked; fine for a prototype session
      s.files.push(...[...fl].map(f => ({ name: f.name, size: f.size, url: f.type.startsWith('image/') ? URL.createObjectURL(f) : '' })));
      syncComposer(); q('input')?.focus();
    }
    function paint(s) { renderRail(); if (s.id === activeId) { renderHead(); renderThread(); renderComposer(); } }
    function renderAll() {
      if (!active() && sessions.length) activeId = [...sessions].sort((a, b) => b.updated - a.updated)[0].id;
      renderRail();
      const s = active();
      $('headActions').hidden = $('usage').hidden = $('statusInd').hidden = !s;
      if (!s) {
        $('title').textContent = 'No sessions'; $('metaLine').innerHTML = ''; wrap.innerHTML = ''; wrap.dataset.key = '';
        $('threadInner').dataset.sid = ''; $('threadInner').style.minHeight = '100%';
        $('threadInner').innerHTML = AC.tpl.noSessions();
        return;
      }
      renderHead(); renderThread(); renderComposer(); store.set('ac.active', activeId);
    }

    // ── turn runtime (the agent script talks to the UI only through rt) ──
    function run(s, script) {
      const tok = s.run = {};
      const rt = {
        wait: ms => new Promise((res, rej) => { const t = setTimeout(res, ms); tok.abort = () => { clearTimeout(t); rej(CANCEL); }; }),
        push: it => { s.items.push(it); paint(s); return it; },
        phase: (p, d) => { setPhase(s, p, d); paint(s); },
        paint: () => paint(s),
        ask: perm => {
          if (s.allow[perm.tool]) return Promise.resolve('always');
          perm = Object.assign({ t: 'perm', st: 'pending' }, perm);
          s.items.push(perm); setPhase(s, 'waiting'); paint(s);
          return new Promise((res, rej) => {
            s.permResolve = d => { s.permResolve = null; perm.st = d; if (d === 'always') s.allow[perm.tool] = true; res(d); };
            tok.abort = () => { s.permResolve = null; rej(CANCEL); };
          });
        },
        finish: async (reply, cost = 0) => {
          rt.phase('active'); await rt.wait(900);
          s.items.push({ t: 'asst', md: reply });
          s.usage.input += cost; s.usage.output += Math.round(cost / 6); s.usage.ctx = Math.min(s.usage.ctx + cost, s.usage.ctxMax);
          s.run = null; s.updated = Date.now(); setPhase(s, 'idle'); paint(s);
          const next = s.queue.findIndex((_, k) => k !== s.editQ);
          if (next >= 0) { const [m] = s.queue.splice(next, 1); if (s.editQ > next) s.editQ--; syncComposer(); send(s, m); }
        },
      };
      return Promise.resolve().then(() => script(rt)).catch(e => { if (e !== CANCEL) throw e; });
    }
    function send(s, m) {
      s.updated = Date.now();
      if (s.title === 'Untitled session') s.title = (m.md.replace(/[`*#>]/g, '') || m.files[0]?.name || 'Untitled').slice(0, 48);
      s.items.push({ t: 'user', md: m.md, files: m.files });
      return run(s, rt => cfg.agent(s, m, rt));
    }
    function stopTurn(s) {
      if (!s.run) return;
      s.run.abort?.(); s.run = null;
      s.items.forEach(i => {
        if (i.t === 'think' && i.st === 'run') i.st = 'ok';
        if (i.t === 'perm' && i.st === 'pending') i.st = 'cancel';
        i.calls?.forEach(c => { if (c.st === 'run' || c.st === 'wait') { c.st = 'err'; c.note = 'cancelled'; c.output = 'Cancelled by user'; } });
      });
      s.items.push({ t: 'sys', text: 'Turn cancelled' }); setPhase(s, s.live ? 'idle' : 'offline'); paint(s);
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
    AC.bindThread($('threadInner'), d => active()?.permResolve?.(d));
    $('threadInner').addEventListener('click', e => { if (e.target.closest('[data-new-session]')) openNew(); });

    $('fileInput').addEventListener('change', e => { addFiles(e.target.files); e.target.value = ''; });
    wrap.addEventListener('click', e => {
      const s = active();
      if (e.target.closest('[data-resume]')) { s.live = true; s.updated = Date.now(); s.items.push({ t: 'sys', text: 'Session resumed' }); setPhase(s, 'idle'); renderAll(); q('input').focus(); return; }
      const b = e.target.closest('[data-rm],[data-q-now],[data-q-del],[data-q-editbtn],[data-q-save],[data-q-cancel]'); if (!b) return;
      if (b.dataset.rm != null) { s.files.splice(+b.dataset.rm, 1); syncComposer(); }
      else if (b.dataset.qNow != null) { if (s.editQ != null) endEdit(s, false); pullNow(s, +b.dataset.qNow); }
      else if (b.dataset.qEditbtn != null) startEdit(s, +b.dataset.qEditbtn);
      else if (b.dataset.qSave != null) endEdit(s, true);
      else if (b.dataset.qCancel != null) endEdit(s, false);
      else { const i = +b.dataset.qDel; if (s.editQ != null) endEdit(s, false); s.queue.splice(i, 1); syncComposer(); }
    });
    wrap.addEventListener('dblclick', e => { const t = e.target.closest('.q-text'); if (t) startEdit(active(), [...t.closest('.queue').querySelectorAll('.q-item')].indexOf(t.closest('.q-item'))); });
    wrap.addEventListener('input', e => { if (e.target.classList.contains('q-edit')) { active().editVal = e.target.value; e.target.style.height = 'auto'; e.target.style.height = e.target.scrollHeight + 'px'; } });
    wrap.addEventListener('keydown', e => {
      if (!e.target.classList.contains('q-edit')) return;
      if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); endEdit(active(), true); }
      if (e.key === 'Escape') { e.preventDefault(); endEdit(active(), false); }
    });
    const main = $('main');
    main.addEventListener('dragover', e => { if (!e.dataTransfer.types.includes('Files') || !active()?.live) return; e.preventDefault(); main.classList.add('dropping'); });
    main.addEventListener('dragleave', e => { if (!main.contains(e.relatedTarget)) main.classList.remove('dropping'); });
    main.addEventListener('drop', e => { e.preventDefault(); main.classList.remove('dropping'); addFiles(e.dataTransfer.files); });

    // session menu: stop / delete
    const delDlg = $('delDlg');
    AC.bindMenu($('headActions').querySelector('[data-role="moreBtn"]'), $('headActions').querySelector('[data-role="menu"]'), action => {
      const s = active(); if (!s) return;
      if (action === 'stop' && s.live) {
        stopTurn(s);
        s.live = false; s.draft = ''; s.files = []; s.queue = [];
        s.items.push({ t: 'sys', text: 'Session stopped' }); setPhase(s, 'offline'); renderAll();
      }
      if (action === 'delete') { delDlg.querySelector('[data-role="delText"]').textContent = `“${s.title}” and its history will be removed. This can't be undone.`; delDlg.showModal(); }
    });
    delDlg.addEventListener('close', () => {
      if (delDlg.returnValue !== 'delete') return;
      const s = active(); stopTurn(s);
      sessions.splice(sessions.indexOf(s), 1); activeId = null; renderAll();
    });

    // new session dialog
    const dlg = $('dlg'), form = dlg.querySelector('form'), newForm = AC.bindNewSessionForm(form, HARNESS);
    function openNew() { closeRail(); newForm.reset(); dlg.showModal(); }
    $('newBtn').onclick = openNew;
    document.addEventListener('keydown', e => { if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'n') { e.preventDefault(); openNew(); } });
    dlg.addEventListener('close', () => {
      if (dlg.returnValue !== 'start') return;
      const f = form.elements, h = f.harness.value;
      const s = initSession({ id: 's' + Date.now(), title: 'Untitled session', harness: h, model: f.model.value, effort: f.effort.value, isolated: f.isolated.checked, live: true, updated: Date.now(),
        usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, ctx: 0, ctxMax: 200000 },
        items: [{ t: 'sys', text: `Session started · ${HARNESS[h].label} · ${f.isolated.checked ? 'isolated' : 'not isolated'}` }] });
      sessions.push(s); activeId = s.id; renderAll(); q('input').focus();
    });

    if (!active()) activeId = sessions[0]?.id;
    renderAll();
    return { sessions, run, send, render: renderAll, get active() { return active(); } };
  };
})();
