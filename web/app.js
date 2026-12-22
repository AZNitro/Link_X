(() => {
'use strict';

// ── 外觀設定在畫面出現前就套用，避免閃一下 ──
const store = {
  get(k, d) { try { return localStorage.getItem('lx.' + k) ?? d; } catch { return d; } },
  set(k, v) { try { localStorage.setItem('lx.' + k, v); } catch { /* 無痕模式 */ } },
};
const root = document.documentElement;
root.dataset.theme = store.get('theme', 'auto');
root.dataset.size = store.get('size', /OculusBrowser|Quest/i.test(navigator.userAgent) ? '1.3' : '1');

const $ = (id) => document.getElementById(id);

/** 建立元素。文字一律走 textContent，不會被當成 HTML。 */
function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === 'class') node.className = v;
    else if (k === 'text') node.textContent = v;
    else if (k === 'html') node.innerHTML = v; // 只給 md() 的輸出用，它會先跳脫
    else if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else node.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children) if (c != null) node.append(c);
  return node;
}

async function api(method, path, body) {
  const opts = { method, headers: {} };
  if (body !== undefined) {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  let r;
  try {
    r = await fetch(path, opts);
  } catch {
    throw new Error('連不到 Link_X 的伺服器。它還在執行嗎？');
  }
  if (r.status === 401) {
    showLogin();
    throw new Error('請先登入。');
  }
  const data = await r.json().catch(() => null);
  if (!r.ok) throw new Error(data?.error || `伺服器回應 ${r.status}`);
  return data;
}

// ── 時間 ──
const WD = ['週日', '週一', '週二', '週三', '週四', '週五', '週六'];
const pad = (n) => String(n).padStart(2, '0');
const startOfDay = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
function dayOffset(ts) {
  return Math.round((startOfDay(new Date(ts * 1000)) - startOfDay(new Date())) / 86400000);
}
const clock = (ts) => { const d = new Date(ts * 1000); return `${pad(d.getHours())}:${pad(d.getMinutes())}`; };
function dayLabel(ts) {
  const d = new Date(ts * 1000);
  const base = `${d.getMonth() + 1}月${d.getDate()}日 ${WD[d.getDay()]}`;
  const off = dayOffset(ts);
  return off === 0 ? `今天，${base}` : off === -1 ? `昨天，${base}` : base;
}
function when(ts) {
  const off = dayOffset(ts);
  const d = new Date(ts * 1000);
  const day = off === 0 ? '今天' : off === 1 ? '明天' : off === -1 ? '昨天' : `${d.getMonth() + 1}/${d.getDate()}（${WD[d.getDay()]}）`;
  return `${day} ${clock(ts)}`;
}

// ── 精簡的 Markdown：先跳脫，再加標記 ──
const esc = (s) => s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
function inline(s) {
  return esc(s)
    .replace(/`([^`]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
    .replace(/(^|[^*])\*([^*\s][^*]*)\*/g, '$1<em>$2</em>')
    .replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>');
}
function md(src) {
  const lines = String(src).replace(/\r/g, '').split('\n');
  const out = [];
  let para = [];
  const flush = () => { if (para.length) { out.push(`<p>${para.map(inline).join('<br>')}</p>`); para = []; } };
  const take = (re, i) => { const got = []; while (i < lines.length && re.test(lines[i])) got.push(lines[i++].replace(re, '')); return [got, i]; };
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    let m;
    if (/^\s*```/.test(line)) {
      flush();
      const buf = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) buf.push(lines[i++]);
      i++;
      out.push(`<pre><code>${esc(buf.join('\n'))}</code></pre>`);
    } else if (!line.trim()) {
      flush(); i++;
    } else if ((m = /^(#{1,6})\s+(.*)$/.exec(line))) {
      flush();
      const lvl = Math.min(5, m[1].length + 2);
      out.push(`<h${lvl}>${inline(m[2])}</h${lvl}>`);
      i++;
    } else if (/^\s*([-*_])\1{2,}\s*$/.test(line)) {
      flush(); out.push('<hr>'); i++;
    } else if (/^\s*[-*•]\s+/.test(line)) {
      flush();
      let items; [items, i] = take(/^\s*[-*•]\s+/, i);
      out.push(`<ul>${items.map((t) => `<li>${inline(t)}</li>`).join('')}</ul>`);
    } else if (/^\s*\d+[.)]\s+/.test(line)) {
      flush();
      let items; [items, i] = take(/^\s*\d+[.)]\s+/, i);
      out.push(`<ol>${items.map((t) => `<li>${inline(t)}</li>`).join('')}</ol>`);
    } else if (/^\s*>\s?/.test(line)) {
      flush();
      let items; [items, i] = take(/^\s*>\s?/, i);
      out.push(`<blockquote>${items.map(inline).join('<br>')}</blockquote>`);
    } else if (/^\s*\|.*\|\s*$/.test(line)) {
      flush();
      const rows = [];
      while (i < lines.length && /^\s*\|.*\|\s*$/.test(lines[i])) rows.push(lines[i++]);
      const cells = (r) => r.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());
      const body = rows.filter((r) => !/^\s*\|[\s:|-]+\|\s*$/.test(r));
      out.push('<table>' + body.map((r, n) => `<tr>${cells(r).map((c) => (n === 0 ? `<th>${inline(c)}</th>` : `<td>${inline(c)}</td>`)).join('')}</tr>`).join('') + '</table>');
    } else {
      para.push(line); i++;
    }
  }
  flush();
  return out.join('');
}

// ── 狀態 ──
const S = {
  info: null, items: [], more: false,
  approvals: [], fsApprovals: [], tasks: [], reminders: [], goals: [], feed: [],
  conversations: [], convId: Number(store.get('conv', '1')) || 1,
  streaming: false, pendingUser: null, liveText: '', thinking: false, error: null,
  openTasks: new Set(),
};

function toast(text) {
  const t = $('toast');
  t.textContent = text;
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { t.hidden = true; }, 6000);
}
function formError(form, msg) { form.querySelector('.form-error').textContent = msg || ''; }
async function act(fn) {
  try { await fn(); } catch (e) { toast(e.message); }
}

// ── 對話串 ──
const threadBox = () => $('thread');
const nearBottom = () => { const t = threadBox(); return t.scrollHeight - t.scrollTop - t.clientHeight < 140; };
const scrollBottom = () => { const t = threadBox(); t.scrollTop = t.scrollHeight; };

function note(cls, glyph, text, ...extra) {
  return el('div', { class: `note ${cls}` }, el('span', { class: 'glyph', text: glyph, 'aria-hidden': 'true' }), el('span', { text }), ...extra);
}
function smallBtn(label, onclick, kind) {
  const extra = kind === true ? ' btn-primary' : kind === 'quiet' ? ' btn-quiet' : '';
  return el('button', { class: `btn btn-small${extra}`, type: 'button', text: label, onclick });
}
const FS_READ_TOOLS = new Set(['read_file', 'read_text_file', 'read_media_file', 'read_multiple_files', 'list_directory', 'list_directory_with_sizes', 'directory_tree', 'search_files', 'get_file_info']);
const isFsReadApproval = (a) => {
  if (!a || !a.tool || !a.tool.startsWith('mcp__filesystem__')) return false;
  if (!FS_READ_TOOLS.has(a.tool.slice('mcp__filesystem__'.length))) return false;
  try { return Object.keys(JSON.parse(typeof a.args === 'string' ? a.args : '{}')).some((k) => k === 'path' || k === 'paths'); }
  catch { return false; }
};
const decide = (id, decision) => act(async () => {
  const r = await api('POST', `/api/approvals/${id}/${decision}`);
  if (r.status === 'failed') toast(`批准了，但沒做成：${r.result}`);
  await Promise.all([loadApprovals(), loadFsApprovals(), loadThread()]);
});
const doneReminder = (id) => act(async () => { await api('POST', `/api/reminders/${id}/done`); await loadReminders(); renderThread(); });

function renderEvent(ev) {
  switch (ev.type) {
    case 'tool':
      return ev.ok ? note('ok', '✓', ev.summary) : note('bad', '✕', `${ev.summary}。沒做成：${ev.detail || '原因不明'}`);
    case 'approval': {
      const a = S.approvals.find((x) => x.id === ev.approval_id);
      if (a && a.status === 'pending') {
        const acts = [smallBtn('批准', () => decide(a.id, 'approve'), true)];
        if (isFsReadApproval(a)) acts.push(smallBtn('以後都允許這個資料夾', () => decide(a.id, 'approve_always')));
        acts.push(smallBtn('拒絕', () => decide(a.id, 'reject')));
        return el('div', { class: 'note waiting' },
          el('span', {}, el('mark', { text: '等你決定' }), ` ${ev.summary}`),
          el('span', { class: 'acts' }, ...acts));
      }
      return note('', '·', `請你決定：${ev.summary}`);
    }
    case 'decision':
      if (ev.status === 'approved') return note('ok', '✓', `你批准了：${ev.summary}`);
      if (ev.status === 'rejected') return note('', '–', `你拒絕了：${ev.summary}`);
      return note('bad', '✕', `你批准了，但沒做成：${ev.summary}。${ev.result}`);
    case 'error':
      return note('bad', '✕', `沒有接著回答：${ev.message}`);
    case 'task':
      return note(ev.ok ? 'ok' : 'bad', ev.ok ? '✓' : '✕', `${ev.ok ? '任務完成' : '任務失敗'}：${ev.title}`,
        el('span', { class: 'acts' }, smallBtn(ev.ok ? '看結果' : '看原因', () => { S.openTasks.add(ev.task_id); go('tasks'); renderTasks(); })));
    case 'reminder': {
      const r = S.reminders.find((x) => x.id === ev.reminder_id);
      if (r && r.status === 'fired') {
        return el('div', { class: 'note waiting' },
          el('span', {}, el('mark', { text: '提醒' }), ` ${ev.text}`),
          el('span', { class: 'acts' }, smallBtn('完成', () => doneReminder(r.id), true)));
      }
      return note('', '·', `提醒過：${ev.text}`);
    }
    default:
      return note('', '·', ev.summary || '');
  }
}

function renderItem(it) {
  if (it.role === 'user') return el('div', { class: 'msg msg-user' }, el('div', { text: it.content }));
  if (it.role === 'assistant') return el('div', { class: 'msg msg-assistant md', html: md(it.content) });
  return renderEvent(it.event || {});
}

const STARTERS = ['明天早上 9 點提醒我交報告', '我想在三月前讀完一本書，幫我設成目標', '幫我規劃下週的讀書計畫，交給背景任務'];

function renderThread() {
  const box = $('thread-items');
  const pinned = nearBottom();
  box.replaceChildren();
  if (!S.items.length && !S.pendingUser && !S.streaming) {
    box.append(el('div', { class: 'empty' },
      el('strong', { text: '還沒有對話' }),
      '交代一件事、設個提醒，或問個問題。助理做事前需要你同意的，會出現在「任務」。',
      el('div', { class: 'starters' }, ...STARTERS.map((s) => el('button', {
        class: 'btn btn-small', type: 'button', text: s,
        onclick: () => { const i = $('input'); i.value = s; i.focus(); autosize(); },
      })))));
  }
  let last = null;
  for (const it of S.items) {
    const key = startOfDay(new Date(it.created_at * 1000));
    if (key !== last) { box.append(el('h2', { class: 'day', text: dayLabel(it.created_at) })); last = key; }
    box.append(renderItem(it));
  }
  $('load-older').hidden = !S.more;
  if (pinned) scrollBottom();
}

function renderLive() {
  const box = $('thread-live');
  const pinned = nearBottom();
  box.replaceChildren();
  if (S.pendingUser) box.append(el('div', { class: 'msg msg-user msg-pending' }, el('div', { text: S.pendingUser })));
  if (S.liveText) box.append(el('div', { class: 'msg msg-assistant md', html: md(S.liveText) }));
  else if (S.streaming) box.append(el('div', { class: 'thinking', text: S.thinking ? '思考中' : '等模型回應' }));
  if (S.error) box.append(el('div', { class: 'error-line', role: 'alert', text: S.error }));
  if (pinned) scrollBottom();
}

async function loadThread() {
  const limit = Math.min(300, Math.max(80, S.items.length + 10));
  const r = await api('GET', `/api/thread?conversation_id=${S.convId}&limit=${limit}`);
  S.items = r.items; S.more = r.more;
  renderThread();
}
async function loadOlder() {
  if (!S.items.length) return;
  const t = threadBox();
  const before = t.scrollHeight;
  const r = await api('GET', `/api/thread?conversation_id=${S.convId}&limit=80&before=${S.items[0].id}`);
  S.items = [...r.items, ...S.items]; S.more = r.more;
  renderThread();
  t.scrollTop += t.scrollHeight - before; // 留在原本看的位置
}

// ── 對話清單：切換、新建、清除、刪除、改名 ──
async function loadConversations() {
  S.conversations = (await api('GET', '/api/conversations')).items;
  if (!S.conversations.some((c) => c.id === S.convId)) S.convId = S.conversations[0]?.id || 1;
  store.set('conv', String(S.convId));
  const sel = $('conv-select');
  sel.replaceChildren(...S.conversations.map((c) => el('option', {
    value: String(c.id), text: c.count ? `${c.title}（${c.count}）` : c.title, selected: c.id === S.convId,
  })));
}
async function switchConversation(id) {
  if (S.streaming || id === S.convId) return;
  S.convId = id; S.items = []; S.more = false; S.pendingUser = null; S.liveText = '';
  store.set('conv', String(id));
  await Promise.all([loadConversations(), loadThread()]);
  scrollBottom();
}
async function newConversation() {
  if (S.streaming) return;
  const r = await api('POST', '/api/conversations', {});
  S.convId = r.id;
  await Promise.all([loadConversations(), loadThread()]);
  scrollBottom();
  $('input').focus();
}
async function clearConversation() {
  if (S.streaming || !confirm('清除這個對話的全部訊息？這個動作不能復原。')) return;
  await api('POST', `/api/conversations/${S.convId}/clear`, {});
  await Promise.all([loadConversations(), loadThread()]);
}
async function deleteConversation() {
  if (S.streaming || !confirm('刪除這個對話？訊息會一起刪掉，不能復原。')) return;
  await api('DELETE', `/api/conversations/${S.convId}`);
  await Promise.all([loadConversations(), loadThread()]);
}
async function renameConversation() {
  const cur = S.conversations.find((c) => c.id === S.convId);
  const title = prompt('對話標題', cur?.title || '');
  if (title == null || !title.trim()) return;
  await api('PATCH', `/api/conversations/${S.convId}`, { title: title.trim() });
  await loadConversations();
}

function setBusy(b) {
  $('send').disabled = b;
  $('send').textContent = b ? '回覆中' : '送出';
}

async function send(text) {
  if (S.streaming || !text.trim()) return;
  Object.assign(S, { streaming: true, pendingUser: text, liveText: '', thinking: false, error: null });
  let saved = false;
  setBusy(true);
  renderThread(); renderLive(); scrollBottom();

  const onEvent = async (ev) => {
    if (ev.type === 'user') { saved = true; S.pendingUser = null; await loadThread(); }
    else if (ev.type === 'thinking') S.thinking = true;
    else if (ev.type === 'delta') S.liveText += ev.text;
    else if (ev.type === 'error') S.error = ev.message;
    else if (ev.type === 'notice') toast(ev.message);
    else {
      // 一輪結束、工具做完、送出批准請求：已存進資料庫，重新載入就會出現
      S.liveText = ''; S.thinking = false;
      if (ev.type === 'approval') await loadApprovals();
      await loadThread();
    }
    renderLive();
  };

  try {
    const r = await fetch('/api/chat', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ text, conversation_id: S.convId }) });
    if (r.status === 401) { showLogin(); return; }
    if (!r.ok) { const d = await r.json().catch(() => null); throw new Error(d?.error || `伺服器回應 ${r.status}`); }
    const reader = r.body.getReader();
    const dec = new TextDecoder();
    let buf = '';
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      let cut;
      while ((cut = buf.indexOf('\n\n')) >= 0) {
        const frame = buf.slice(0, cut);
        buf = buf.slice(cut + 2);
        for (const line of frame.split('\n')) if (line.startsWith('data:')) await onEvent(JSON.parse(line.slice(5)));
      }
    }
  } catch (e) {
    S.error = e instanceof TypeError ? '和 Link_X 伺服器的連線中斷了。已送出的訊息會保留，重新整理可以看到結果。' : e.message;
  } finally {
    if (!saved) { const i = $('input'); if (!i.value) { i.value = text; autosize(); } } // 沒送成功，把字還給使用者
    Object.assign(S, { streaming: false, pendingUser: null, liveText: '', thinking: false });
    setBusy(false);
    try { await loadThread(); } catch { /* 錯誤已顯示 */ }
    renderLive();
  }
}

// ── 側欄各清單 ──
function empty(text) { return el('p', { class: 'empty', text }); }

function renderFeed() {
  const box = $('feed-list');
  box.replaceChildren();
  if (!S.feed.length) {
    box.append(empty(`還沒有動態。每天 ${S.info?.brief_time || '08:00'} 會有一份摘要，提醒到期和任務完成也會記在這裡。`));
    return;
  }
  let last = null;
  for (const f of S.feed) {
    const key = startOfDay(new Date(f.created_at * 1000));
    if (key !== last) { box.append(el('h3', { class: 'day', text: dayLabel(f.created_at) })); last = key; }
    const body = !f.body ? null : f.kind === 'brief' ? el('div', { class: 'row-body md', html: md(f.body) }) : el('div', { class: 'row-body', text: f.body });
    box.append(el('div', { class: 'row' },
      el('div', { class: 'row-top' }, el('span', { class: 'row-title', text: f.title }), el('span', { class: 'row-meta', text: clock(f.created_at) })),
      body));
  }
}

function renderApprovals() {
  const pending = S.approvals.filter((a) => a.status === 'pending');
  $('approvals-block').hidden = !pending.length;
  $('approvals-list').replaceChildren(...pending.map((a) => {
    const acts = [smallBtn('批准', () => decide(a.id, 'approve'), true)];
    if (isFsReadApproval(a)) acts.push(smallBtn('以後都允許這個資料夾', () => decide(a.id, 'approve_always')));
    acts.push(smallBtn('拒絕', () => decide(a.id, 'reject')));
    return el('div', { class: 'row waiting' },
      el('div', { class: 'row-title', text: a.summary }),
      el('div', { class: 'row-body', text: a.origin === 'brief' ? '助理主動提出的建議' : '你在對話裡要求的，執行前先確認' }),
      el('div', { class: 'row-acts' }, ...acts));
  }));
  setCount('tasks', pending.length);
}

const TASK_STATUS = { queued: '排隊中', running: '執行中', done: '完成', failed: '失敗', cancelled: '已取消' };
function renderTasks() {
  const box = $('tasks-list');
  box.replaceChildren();
  if (!S.tasks.length) { box.append(empty('還沒有背景任務。要花時間的整理或規劃可以交給助理，完成後會通知你。')); return; }
  for (const t of S.tasks) {
    const open = S.openTasks.has(t.id);
    const active = t.status === 'queued' || t.status === 'running';
    const row = el('div', { class: 'row' },
      el('div', { class: 'row-top' },
        el('button', {
          class: 'row-title', type: 'button', text: t.title, 'aria-expanded': String(open),
          onclick: () => { open ? S.openTasks.delete(t.id) : S.openTasks.add(t.id); renderTasks(); },
        }),
        el('span', { class: `status ${t.status}`, text: TASK_STATUS[t.status] || t.status })),
      el('div', { class: 'row-meta', text: when(t.updated_at) }));
    if (open) {
      row.append(el('div', { class: 'row-body', text: t.instructions }));
      if (t.status === 'done') row.append(el('div', { class: 'result md', html: md(t.result) }));
      if (t.status === 'failed') row.append(el('div', { class: 'result form-error', text: t.error }));
      row.append(el('div', { class: 'row-acts' }, active
        ? smallBtn('取消任務', () => act(async () => { await api('POST', `/api/tasks/${t.id}/cancel`); await loadTasks(); }))
        : smallBtn('刪除任務', () => act(async () => { await api('DELETE', `/api/tasks/${t.id}`); await loadTasks(); }))));
    }
    box.append(row);
  }
}

function renderReminders() {
  const box = $('reminders-list');
  const list = S.reminders.filter((r) => r.status !== 'done');
  box.replaceChildren();
  if (!list.length) box.append(empty('沒有提醒。在下面新增，或直接在對話裡說「明天 9 點提醒我…」。'));
  for (const r of list) {
    const fired = r.status === 'fired';
    box.append(el('div', { class: `row${fired ? ' waiting' : ''}` },
      el('div', { class: 'row-top' },
        el('span', { class: 'row-title', text: r.text }),
        el('span', { class: 'row-meta', text: fired ? `時間到了，${when(r.due_at)}` : when(r.due_at) }),
        fired
          ? smallBtn('完成', () => doneReminder(r.id), true)
          : smallBtn('刪除', () => act(async () => { await api('DELETE', `/api/reminders/${r.id}`); await loadReminders(); }), 'quiet'))));
  }
  setCount('plan', list.filter((r) => r.status === 'fired').length);
}

function renderGoals() {
  const box = $('goals-list');
  box.replaceChildren();
  if (!S.goals.length) box.append(empty('還沒有目標。新增一個想長期追蹤的事，助理寫摘要時會幫你盯進度。'));
  for (const g of S.goals) {
    const done = g.status === 'done';
    const out = el('output', { text: `${g.progress}%` });
    const range = el('input', {
      type: 'range', min: '0', max: '100', step: '5', value: String(g.progress), 'aria-label': `「${g.title}」的進度`, disabled: done,
      oninput: (e) => { out.textContent = `${e.target.value}%`; },
      onchange: (e) => act(async () => { await api('PATCH', `/api/goals/${g.id}`, { progress: Number(e.target.value) }); await loadGoals(); }),
    });
    const patch = (body) => act(async () => { await api('PATCH', `/api/goals/${g.id}`, body); await loadGoals(); });
    box.append(el('div', { class: `row${done ? ' goal-done' : ''}` },
      el('div', { class: 'row-top' },
        el('span', { class: 'row-title', text: g.title }),
        el('span', { class: 'row-meta', text: done ? '已完成' : g.target_date ? `預計 ${g.target_date}` : '' })),
      g.note ? el('div', { class: 'row-body', text: g.note }) : null,
      el('div', { class: 'bar' }, range, out),
      el('div', { class: 'row-acts' },
        done ? smallBtn('重新啟用', () => patch({ status: 'active' })) : smallBtn('標記完成', () => patch({ status: 'done', progress: 100 })),
        smallBtn('刪除', () => { if (confirm(`刪除目標「${g.title}」？`)) act(async () => { await api('DELETE', `/api/goals/${g.id}`); await loadGoals(); }); }, 'quiet'))));
  }
}

function setCount(which, n) {
  for (const id of [`count-${which}`, `count-${which}-side`]) {
    $(id).hidden = !n;
    $(id).textContent = n;
  }
  const total = Number($('count-tasks').textContent || 0) * !$('count-tasks').hidden + Number($('count-plan').textContent || 0) * !$('count-plan').hidden;
  document.title = (total ? `(${total}) ` : '') + (S.info?.app_name || 'Link_X');
}

const loadFeed = async () => { S.feed = (await api('GET', '/api/feed')).items; renderFeed(); };
const loadApprovals = async () => { S.approvals = (await api('GET', '/api/approvals')).items; renderApprovals(); };
const loadFsApprovals = async () => { S.fsApprovals = (await api('GET', '/api/fs-approvals')).items; renderFsApprovals(); };
function renderFsApprovals() {
  const box = $('fs-approvals-list');
  if (!box) return;
  if (!S.fsApprovals || !S.fsApprovals.length) {
    box.replaceChildren(el('p', { class: 'hint', text: '還沒有。看資料夾時選「以後都允許這個資料夾」就會出現在這裡。' }));
    return;
  }
  box.replaceChildren(...S.fsApprovals.map((a) => el('div', { class: 'row' },
    el('div', { class: 'row-title', text: a.root }),
    el('div', { class: 'row-acts' }, smallBtn('撤銷', () => act(async () => {
      await api('DELETE', '/api/fs-approvals', { root: a.root });
      await loadFsApprovals();
    }), 'quiet')))));
}
const loadTasks = async () => { S.tasks = (await api('GET', '/api/tasks')).items; renderTasks(); };
const loadReminders = async () => { S.reminders = (await api('GET', '/api/reminders')).items; renderReminders(); };
const loadGoals = async () => { S.goals = (await api('GET', '/api/goals')).items; renderGoals(); };
async function loadInfo() {
  S.info = await api('GET', '/api/state');
  $('model-name').textContent = S.info.model;
  for (const n of document.querySelectorAll('[data-app-name]')) n.textContent = S.info.app_name;
}
async function loadAll() {
  await loadInfo();
  await Promise.all([loadApprovals(), loadFsApprovals(), loadReminders(), loadTasks(), loadGoals(), loadFeed(), loadConversations()]);
  await loadThread(); // 對話串要用到批准和提醒的狀態，所以放最後
}

// ── 即時事件 ──
function connectEvents() {
  const es = new EventSource('/api/events');
  const dot = $('conn-dot');
  let seenHello = false;
  es.onopen = () => { dot.className = 'dot on'; dot.parentElement.title = '已連線，點一下換模型'; };
  es.onerror = () => { dot.className = 'dot off'; dot.parentElement.title = '和 Link_X 伺服器的連線中斷，正在重連'; };
  es.onmessage = (m) => act(async () => {
    const ev = JSON.parse(m.data);
    switch (ev.type) {
      case 'hello': if (seenHello) await loadAll(); seenHello = true; break; // 重新連上時補抓漏掉的更新
      case 'resync': await loadAll(); break;
      case 'thread': if (!S.streaming) await loadThread(); break;
      case 'feed': await loadFeed(); if (ev.kind !== 'reminder') toast(ev.title); break;
      case 'reminders': await loadReminders(); renderThread(); break;
      case 'goals': await loadGoals(); break;
      case 'tasks': await loadTasks(); break;
      case 'approvals': await loadApprovals(); renderThread(); break;
      case 'fs-approvals': await loadFsApprovals(); break;
      case 'conversations': await loadConversations(); break;
      case 'reminder_fired':
        await loadReminders(); renderThread();
        toast(`提醒：${ev.text}`);
        if (window.Notification && Notification.permission === 'granted' && document.hidden) new Notification('提醒', { body: ev.text, icon: '/icon-192.png' });
        break;
    }
  });
}

// ── 介面操作 ──
function go(tab) {
  const app = $('app');
  app.dataset.tab = tab;
  if (tab !== 'chat') { app.dataset.side = tab; store.set('side', tab); }
  if (tab === 'chat') scrollBottom();
}
function autosize() {
  const i = $('input');
  i.style.height = 'auto';
  i.style.height = `${Math.min(i.scrollHeight + 2, window.innerHeight * 0.4)}px`;
}
function localInputValue(d) {
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function showLogin() {
  $('app').hidden = true;
  $('login').hidden = false;
  $('login-token').focus();
}

async function openSettings() {
  const dlg = $('settings');
  $('settings-error').textContent = '';
  $('set-effort').value = S.info.reasoning_effort;
  $('set-brief').value = S.info.brief_time;
  $('set-size').value = root.dataset.size;
  $('set-theme').value = root.dataset.theme;
  $('set-gateway').textContent = `閘道：${S.info.gateway}`;
  $('logout').hidden = !S.info.auth_required;
  $('set-notify').hidden = !window.Notification || Notification.permission === 'granted';
  const sel = $('set-model');
  sel.replaceChildren(el('option', { value: S.info.model, text: S.info.model }));
  dlg.showModal();
  try {
    const { models } = await api('GET', '/api/models');
    const ids = models.map((m) => m.id);
    if (!ids.includes(S.info.model)) ids.unshift(S.info.model);
    sel.replaceChildren(...ids.map((id) => el('option', { value: id, text: id, selected: id === S.info.model })));
  } catch (e) {
    $('settings-error').textContent = `讀不到模型清單：${e.message}`;
  }
}
async function saveSetting(body) {
  try {
    S.info = await api('PUT', '/api/settings', body);
    $('model-name').textContent = S.info.model;
    $('settings-error').textContent = '';
    renderFeed();
  } catch (e) {
    $('settings-error').textContent = e.message;
  }
}

// ── 語音輸入：錄音後交給閘道上的語音辨識模型 ──
let recorder = null;
async function toggleMic() {
  const btn = $('mic');
  if (recorder) { recorder.stop(); return; }
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch {
    toast('拿不到麥克風。請在瀏覽器允許這個頁面使用麥克風。');
    return;
  }
  const type = ['audio/webm;codecs=opus', 'audio/webm', 'audio/mp4'].find((t) => MediaRecorder.isTypeSupported(t)) || '';
  const chunks = [];
  recorder = new MediaRecorder(stream, type ? { mimeType: type } : undefined);
  recorder.ondataavailable = (e) => { if (e.data.size) chunks.push(e.data); };
  recorder.onstop = async () => {
    stream.getTracks().forEach((t) => t.stop());
    const mime = recorder.mimeType || type || 'audio/webm';
    recorder = null;
    btn.classList.remove('recording');
    btn.textContent = '辨識中';
    btn.disabled = true;
    try {
      const r = await fetch('/api/transcribe', { method: 'POST', headers: { 'Content-Type': mime }, body: new Blob(chunks, { type: mime }) });
      const d = await r.json().catch(() => null);
      if (!r.ok) throw new Error(d?.error || `伺服器回應 ${r.status}`);
      const i = $('input');
      i.value = (i.value ? `${i.value} ` : '') + d.text;
      autosize(); i.focus();
    } catch (e) {
      toast(`語音沒有辨識成功：${e.message}`);
    } finally {
      btn.textContent = '語音';
      btn.disabled = false;
    }
  };
  recorder.start();
  btn.classList.add('recording');
  btn.textContent = '停止錄音';
}

async function start() {
  $('login').hidden = true;
  $('app').hidden = false;
  $('app').dataset.side = store.get('side', 'feed');
  await loadAll();
  scrollBottom();
  connectEvents();
  // 一開始就確認閘道連得到，連不到先講，不要等使用者送出才知道
  api('GET', '/api/models').catch((e) => { S.error = e.message; renderLive(); });
}

async function init() {
  // 分頁切換
  for (const b of document.querySelectorAll('[data-go]')) b.addEventListener('click', () => go(b.dataset.go));

  // 對話
  const input = $('input');
  input.addEventListener('input', autosize);
  input.addEventListener('keydown', (e) => {
    // 注音、倉頡選字時的 Enter 不能送出；觸控裝置的 Enter 當換行
    if (e.key !== 'Enter' || e.shiftKey || e.isComposing || e.keyCode === 229) return;
    if (matchMedia('(pointer: coarse)').matches) return;
    e.preventDefault();
    $('composer').requestSubmit();
  });
  $('composer').addEventListener('submit', (e) => {
    e.preventDefault();
    const text = input.value.trim();
    if (!text || S.streaming) return;
    input.value = '';
    autosize();
    send(text);
  });
  $('load-older').addEventListener('click', () => act(loadOlder));
  $('conv-select').addEventListener('change', (e) => act(() => switchConversation(Number(e.target.value))));
  $('conv-new').addEventListener('click', () => act(newConversation));
  $('conv-clear').addEventListener('click', () => act(clearConversation));
  $('conv-delete').addEventListener('click', () => act(deleteConversation));
  $('conv-rename').addEventListener('click', () => act(renameConversation));
  if (window.isSecureContext && navigator.mediaDevices && window.MediaRecorder) {
    $('mic').hidden = false;
    $('mic').addEventListener('click', toggleMic);
  }

  // 動態
  $('brief-now').addEventListener('click', async (e) => {
    const b = e.currentTarget;
    b.disabled = true; b.textContent = '產生中';
    await act(async () => { await api('POST', '/api/brief'); await loadFeed(); });
    b.disabled = false; b.textContent = '現在產生摘要';
  });

  // 任務
  $('task-new-toggle').addEventListener('click', (e) => {
    const f = $('task-form');
    f.hidden = !f.hidden;
    e.currentTarget.setAttribute('aria-expanded', String(!f.hidden));
    e.currentTarget.textContent = f.hidden ? '新增任務' : '收起';
    if (!f.hidden) $('task-title').focus();
  });
  $('task-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const f = e.currentTarget;
    try {
      await api('POST', '/api/tasks', { title: $('task-title').value, instructions: $('task-instructions').value });
      f.reset(); formError(f, '');
      $('task-new-toggle').click();
      await loadTasks();
    } catch (err) { formError(f, err.message); }
  });

  // 提醒與目標
  $('reminder-when').value = localInputValue(new Date(Date.now() + 3600e3));
  $('reminder-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const f = e.currentTarget;
    const due = Math.floor(new Date($('reminder-when').value).getTime() / 1000);
    try {
      if (!Number.isFinite(due)) throw new Error('請選提醒時間');
      await api('POST', '/api/reminders', { text: $('reminder-text').value, due_at: due });
      $('reminder-text').value = ''; formError(f, '');
      await loadReminders();
    } catch (err) { formError(f, err.message); }
  });
  $('goal-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const f = e.currentTarget;
    try {
      await api('POST', '/api/goals', { title: $('goal-title').value, target_date: $('goal-date').value });
      f.reset(); formError(f, '');
      await loadGoals();
    } catch (err) { formError(f, err.message); }
  });

  // 設定
  $('open-settings').addEventListener('click', () => act(openSettings));
  $('model-chip').addEventListener('click', () => act(openSettings));
  $('set-model').addEventListener('change', (e) => saveSetting({ model: e.target.value }));
  $('set-effort').addEventListener('change', (e) => saveSetting({ reasoning_effort: e.target.value }));
  $('set-brief').addEventListener('change', (e) => { if (e.target.value) saveSetting({ brief_time: e.target.value.slice(0, 5) }); });
  $('set-size').addEventListener('change', (e) => { root.dataset.size = e.target.value; store.set('size', e.target.value); });
  $('set-theme').addEventListener('change', (e) => { root.dataset.theme = e.target.value; store.set('theme', e.target.value); });
  $('set-notify').addEventListener('click', async (e) => {
    const p = await Notification.requestPermission();
    if (p === 'granted') e.currentTarget.hidden = true;
    else $('settings-error').textContent = '瀏覽器沒有允許通知。可以到瀏覽器的網站設定裡開啟。';
  });
  $('logout').addEventListener('click', () => act(async () => { await api('POST', '/api/logout'); location.reload(); }));

  // 登入
  $('login').addEventListener('submit', async (e) => {
    e.preventDefault();
    try {
      const r = await fetch('/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ token: $('login-token').value }) });
      const d = await r.json().catch(() => null);
      if (!r.ok) throw new Error(d?.error || '登入失敗');
      $('login-token').value = '';
      $('login-error').textContent = '';
      await start();
    } catch (err) { $('login-error').textContent = err.message; }
  });

  try {
    const s = await fetch('/api/session').then((r) => r.json());
    for (const n of document.querySelectorAll('[data-app-name]')) n.textContent = s.app_name;
    if (s.auth_required && !s.authed) showLogin();
    else await start();
  } catch {
    document.body.prepend(el('p', { class: 'error-line', style: 'padding:1rem', text: '連不到 Link_X 的伺服器。請確認它還在執行，然後重新整理。' }));
  }
}

document.addEventListener('DOMContentLoaded', init);
})();
