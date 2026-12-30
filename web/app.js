(() => {
'use strict';

// ── 外觀設定在畫面出現前就套用，避免閃一下 ──
const store = {
  get(k, d) { try { return localStorage.getItem('lx.' + k) ?? d; } catch { return d; } },
  set(k, v) { try { localStorage.setItem('lx.' + k, v); } catch { /* 無痕模式 */ } },
};
const root = document.documentElement;
root.dataset.theme = store.get('theme', 'dark');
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
  approvals: [], permissions: [], tasks: [], reminders: [], goals: [], feed: [], memories: [], patrol: { items: [] }, skills: [], google: null, mcp: { items: [], editable: false },
  conversations: [], convId: Number(store.get('conv', '1')) || 1,
  streaming: false, answering: false, pendingUser: null, liveText: '', thinking: false, error: null,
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
// ── 批准視窗：所有要你同意的動作都在這一個地方決定 ──
const laterIds = new Set(); // 按了「稍後再說」的不再自己跳出來，要從清單點「查看」
let shownApproval = 0;
const ORIGIN_TEXT = {
  chat: () => '你在對話裡要求的，執行前先確認。',
  brief: () => '助理主動提出的建議。',
  task: (a) => `背景任務「${a.task_title || ''}」做到一半需要你同意，它正在等。`,
};
/** 顯示指定的請求；沒指定就顯示下一個還沒看過的。沒有東西要決定就關掉視窗。 */
function showApproval(id) {
  const pending = S.approvals.filter((a) => a.status === 'pending');
  const a = id ? pending.find((x) => x.id === id) : pending.find((x) => !laterIds.has(x.id));
  const dlg = $('approval');
  if (!a) { shownApproval = 0; if (dlg.open) dlg.close(); return; }
  shownApproval = a.id; laterIds.delete(a.id);
  const info = a.info || {};
  let args = {};
  try { args = JSON.parse(a.args) || {}; } catch { /* 顯示不了參數，至少還有摘要 */ }
  $('approval-more').hidden = pending.length < 2;
  $('approval-more').textContent = pending.length;
  const handOver = a.tool === 'hand_over'; // 不是要權限，是請使用者去瀏覽器視窗動手
  $('approval-title-text').textContent = handOver ? '需要你接手' : '等你決定';
  $('approval-origin').textContent = handOver ? '到執行 Link_X 的那台電腦，在助理開的 Chrome 視窗裡處理，好了再回來按「處理好了，繼續」。只要過驗證就好，不要登入帳號。' : (ORIGIN_TEXT[a.origin] || ORIGIN_TEXT.chat)(a);
  $('approval-summary').textContent = a.summary;
  $('approval-warning').textContent = info.warning || '';
  // 完整的參數：要寫進檔案的內容、要連的網址，都看得到才按得下去
  $('approval-detail').replaceChildren(...(handOver ? [] : [
    el('div', { class: 'arg-k', text: '工具' }), el('pre', { class: 'arg-v', text: a.tool }),
    // calendar_id 是 Google 的內部編號，日曆名稱已經有了
    ...Object.entries(args).filter(([k]) => k !== 'calendar_id').flatMap(([k, v]) => [
      el('div', { class: 'arg-k', text: k }),
      el('pre', { class: 'arg-v', text: typeof v === 'string' ? v : JSON.stringify(v, null, 2) }),
    ])]));
  $('approval-remember').textContent = info.remember_label ? `「${info.remember_label}」會記下：${info.remember.map(permScope).join('、')}。之後可以在「權限」撤銷。` : '';
  $('approval-acts').replaceChildren(
    smallBtn(handOver ? '處理好了，繼續' : '批准一次', () => decide(a.id, 'approve'), true),
    ...(info.remember_label ? [smallBtn(info.remember_label, () => decide(a.id, 'approve_always'))] : []),
    smallBtn(handOver ? '跳過' : '拒絕', () => decide(a.id, 'reject')));
  if (!dlg.open) {
    dlg.showModal();
    if (handOver && window.Notification && Notification.permission === 'granted' && !document.hasFocus()) new Notification('需要你接手', { body: a.summary, icon: '/icon-192.png' });
  }
}
const decide = (id, decision) => act(async () => {
  for (const b of $('approval-acts').querySelectorAll('button')) b.disabled = true;
  if (decision !== 'reject') $('approval-title-text').textContent = '執行中'; // 開網頁這類動作要等幾秒
  try {
    const r = await api('POST', `/api/approvals/${id}/${decision}`);
    if (r.status === 'failed') toast(`批准了，但沒做成：${r.result}`);
  } finally {
    await Promise.all([loadApprovals(), loadPermissions(), loadThread()]);
  }
});
const REPEAT = { daily: '每天', weekdays: '週一到週五', weekly: '每週', monthly: '每月' };
const doneReminder = (id) => act(async () => { await api('POST', `/api/reminders/${id}/done`); await loadReminders(); renderThread(); });

function renderEvent(ev) {
  switch (ev.type) {
    case 'tool':
      return ev.ok ? note('ok', '✓', ev.summary) : note('bad', '✕', `${ev.summary}。沒做成：${ev.detail || '原因不明'}`);
    case 'approval': {
      const a = S.approvals.find((x) => x.id === ev.approval_id);
      if (a && a.status === 'pending') {
        return el('div', { class: 'note waiting' },
          el('span', {}, el('mark', { text: '等你決定' }), ` ${ev.summary}`),
          el('span', { class: 'acts' }, smallBtn('查看', () => showApproval(a.id), true)));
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
  if (S.error) box.append(el('div', { class: 'error-line', role: 'alert', text: S.error }));
  // 固定的元素，只切換顯示：每次重畫都重建的話，動畫會一直從頭開始
  $('thinking').hidden = !(S.streaming || S.answering);
  const label = S.streaming && !S.thinking && !S.liveText ? '等模型回應' : '思考中';
  if ($('thinking-text').textContent !== label) $('thinking-text').textContent = label;
  if (pinned) scrollBottom();
}

async function loadThread() {
  const limit = Math.min(300, Math.max(80, S.items.length + 10));
  const n = loadThread.n = (loadThread.n || 0) + 1;
  const r = await api('GET', `/api/thread?conversation_id=${S.convId}&limit=${limit}`);
  if (n !== loadThread.n) return; // 有更新的一次在路上，舊的回應不能蓋過它（否則「思考中」會卡住）
  S.items = r.items; S.more = r.more; S.answering = r.answering;
  renderThread(); renderLive();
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
  // 寬螢幕的左欄清單，以及對話上方的標題
  const initial = (title) => [...title.trim()][0] || '·';
  $('conv-list').replaceChildren(el('h2', { text: '對話' }), ...S.conversations.map((c) => el('button', {
    class: 'conv-item', type: 'button', 'aria-current': String(c.id === S.convId),
    onclick: () => act(() => switchConversation(c.id)),
  },
    el('span', { class: 'avatar', text: initial(c.title), 'aria-hidden': 'true' }),
    el('span', {}, el('span', { class: 't', text: c.title }), el('span', { class: 's', text: `${c.count ? `${c.count} 則 · ` : ''}${when(c.updated_at)}` })))));
  const cur = S.conversations.find((c) => c.id === S.convId);
  $('conv-title').textContent = cur?.title || '';
  $('conv-avatar').textContent = initial(cur?.title || '');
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
    box.append(empty(`還沒有動態。每天 ${S.info?.brief_time || '08:00'} 有新的事就會寫一份摘要，提醒到期、任務完成和巡視發現的事也會記在這裡。`));
    return;
  }
  let last = null;
  for (const f of S.feed) {
    const key = startOfDay(new Date(f.created_at * 1000));
    if (key !== last) { box.append(el('h3', { class: 'day', text: dayLabel(f.created_at) })); last = key; }
    const body = !f.body ? null : f.kind === 'brief' || f.kind === 'patrol' ? el('div', { class: 'row-body md', html: md(f.body) }) : el('div', { class: 'row-body', text: f.body });
    box.append(el('div', { class: 'row' },
      el('div', { class: 'row-top' }, el('span', { class: 'row-title', text: f.title }), el('span', { class: 'row-meta', text: clock(f.created_at) })),
      body));
  }
}

function renderApprovals() {
  const pending = S.approvals.filter((a) => a.status === 'pending');
  $('approvals-block').hidden = !pending.length;
  $('approvals-list').replaceChildren(...pending.map((a) => el('div', { class: 'row waiting' },
    el('div', { class: 'row-title', text: a.summary }),
    el('div', { class: 'row-body', text: (ORIGIN_TEXT[a.origin] || ORIGIN_TEXT.chat)(a) }),
    el('div', { class: 'row-acts' }, smallBtn('查看', () => showApproval(a.id), true)))));
  setCount('tasks', pending.length);
  // 正在看的那一筆還沒決定就留著；決定了（或別的分頁決定了）就換下一筆
  showApproval(pending.some((a) => a.id === shownApproval) ? shownApproval : 0);
}

const TASK_STATUS = { queued: '排隊中', running: '執行中', done: '完成', failed: '失敗', cancelled: '已取消' };
function renderTasks() {
  const box = $('tasks-list');
  box.replaceChildren();
  if (!S.tasks.length) { box.append(empty('還沒有背景任務。要花時間的整理或規劃可以交給助理，完成後會通知你。')); return; }
  for (const t of S.tasks) {
    const open = S.openTasks.has(t.id);
    const active = t.status === 'queued' || t.status === 'running';
    // 排在之後才跑的任務：顯示排定的時間；會重複的標出週期
    const later = t.status === 'queued' && t.run_at && t.run_at * 1000 > Date.now();
    const rep = REPEAT[t.repeat] ? `${REPEAT[t.repeat]}重複` : '';
    const row = el('div', { class: 'row' },
      el('div', { class: 'row-top' },
        el('button', {
          class: 'row-title', type: 'button', text: t.title, 'aria-expanded': String(open),
          onclick: () => { open ? S.openTasks.delete(t.id) : S.openTasks.add(t.id); renderTasks(); },
        }),
        el('span', { class: `status ${t.status}`, text: later ? '排定' : TASK_STATUS[t.status] || t.status })),
      el('div', { class: 'row-meta', text: [when(later ? t.run_at : t.updated_at), active ? rep : ''].filter(Boolean).join(' · ') }));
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
        el('span', { class: 'row-meta', text: fired ? `時間到了，${when(r.due_at)}` : [when(r.due_at), REPEAT[r.repeat]].filter(Boolean).join(' · ') }),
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
  for (const id of [`count-${which}`, `count-${which}-side`, `count-${which}-strip`]) {
    $(id).hidden = !n;
    $(id).textContent = n;
  }
  const total = Number($('count-tasks').textContent || 0) * !$('count-tasks').hidden + Number($('count-plan').textContent || 0) * !$('count-plan').hidden;
  document.title = (total ? `(${total}) ` : '') + (S.info?.app_name || 'Link_X');
}

const loadFeed = async () => { S.feed = (await api('GET', '/api/feed')).items; renderFeed(); };
const loadApprovals = async () => { S.approvals = (await api('GET', '/api/approvals')).items; renderApprovals(); };
const loadPermissions = async () => { S.permissions = (await api('GET', '/api/permissions')).items; renderPermissions(); };
const PERM_KINDS = { fs_read: '可以讀取的資料夾', fs_write: '可以寫入的資料夾（也可以讀）', web: '可以連的網站', google: '可以讀的 Google 資料', tool: '不用問就能做的動作' };
const GOOGLE_SERVICES = { calendar: '看行事曆', calendar_add: '新增活動（每次都會先問你）', gmail: '讀學校的信' };
function permScope(p) {
  if (p.kind === 'web') return p.scope === '*' ? '所有網站' : p.scope;
  if (p.kind === 'google') return GOOGLE_SERVICES[p.scope] || p.scope;
  if (p.kind !== 'tool') return p.scope;
  if (p.scope === 'save_note') return '存筆記檔';
  if (p.scope === 'web_search') return '上網搜尋';
  const m = /^mcp__(.+?)__(.+)$/.exec(p.scope);
  return m ? `MCP ${m[1]}::${m[2]}` : p.scope;
}
function renderPermissions() {
  const box = $('perms-list');
  if (!S.permissions.length) { box.replaceChildren(el('p', { class: 'hint', text: '還沒有允許過任何事，現在每個動作都會先問你。' })); return; }
  box.replaceChildren(...Object.entries(PERM_KINDS).flatMap(([kind, title]) => {
    const list = S.permissions.filter((p) => p.kind === kind);
    return !list.length ? [] : [el('h3', { text: title }), ...list.map((p) => el('div', { class: 'row' }, el('div', { class: 'row-top' },
      el('span', { class: 'row-title', text: permScope(p) }),
      smallBtn('撤銷', () => act(async () => { await api('DELETE', `/api/permissions/${p.id}`); await loadPermissions(); }), 'quiet'))))];
  }));
}
const loadMemories = async () => { S.memories = (await api('GET', '/api/memories')).items; renderMemories(); };
function renderMemories() {
  const box = $('memories-list');
  if (!S.memories.length) { box.replaceChildren(el('p', { class: 'hint', text: '還沒有。' })); return; }
  box.replaceChildren(...S.memories.map((m) => el('div', { class: 'row' }, el('div', { class: 'row-top' },
    el('span', { class: 'row-body', style: 'flex:1;margin:0', text: m.text }),
    smallBtn('改', () => editLine('要記住的事', m.text, `/api/memories/${m.id}`, loadMemories), 'quiet'),
    smallBtn('刪除', () => act(async () => { await api('DELETE', `/api/memories/${m.id}`); await loadMemories(); }), 'quiet')))));
}
function editLine(label, old, url, reload) {
  const text = prompt(label, old);
  if (text == null || !text.trim() || text.trim() === old) return;
  act(async () => { await api('PATCH', url, { text: text.trim() }); await reload(); });
}
const loadPatrol = async () => { S.patrol = await api('GET', '/api/patrol'); renderPatrol(); };
function renderPatrol() {
  const p = S.patrol;
  $('rules-list').replaceChildren(...p.items.map((r) => el('div', { class: 'row' }, el('div', { class: 'row-top' },
    el('span', { class: 'row-body', style: 'flex:1;margin:0', text: r.text }),
    smallBtn('改', () => editLine('長期交代', r.text, `/api/rules/${r.id}`, loadPatrol), 'quiet'),
    smallBtn('刪除', () => act(async () => { await api('DELETE', `/api/rules/${r.id}`); await loadPatrol(); }), 'quiet')))));
  $('patrol-hours').value = String(p.hours);
  $('patrol-now').hidden = !p.items.length;
  $('patrol-now').disabled = p.running;
  $('patrol-now').textContent = p.running ? '正在看' : '現在看一次';
  $('patrol-note').textContent = p.running || !p.last_at || !p.note ? '' : `上次 ${when(p.last_at)}：${p.note}`;
}
const loadSkills = async () => { S.skills = (await api('GET', '/api/skills')).items; renderSkills(); };
function renderSkills() {
  const box = $('skills-list');
  if (!S.skills.length) { box.replaceChildren(el('p', { class: 'hint', text: '還沒有。' })); return; }
  box.replaceChildren(...S.skills.map((s) => el('div', { class: 'row' },
    el('div', { class: 'row-top' }, el('span', { class: 'row-title', text: s.name }),
      smallBtn('看／改', () => {
        $('skill-name').value = s.name; $('skill-when').value = s.when_to_use; $('skill-steps').value = s.steps;
        $('skill-details').open = true;
        $('skill-steps').focus();
      }, 'quiet'),
      smallBtn('刪除', () => { if (confirm(`刪除做法「${s.name}」？`)) act(async () => { await api('DELETE', `/api/skills/${s.id}`); await loadSkills(); }); }, 'quiet')),
    el('div', { class: 'row-body', text: s.when_to_use }))));
}
// ── 手機通知（ntfy）──
function renderPush() {
  const { topic, server, details } = S.info.push;
  const host = new URL(server).host;
  $('push-server').textContent = host;
  const set = (action, done) => async () => {
    $('push-error').textContent = '';
    try { S.info = await api('POST', `/api/push/${action}`); renderPush(); if (done) toast(done); } catch (e) { $('push-error').textContent = e.message; }
  };
  if (!topic) { $('push-box').replaceChildren(el('div', { class: 'row-acts' }, smallBtn('開啟手機通知', set('on'), true))); return; }
  const link = (text, href) => el('a', { text, href, target: '_blank', rel: 'noreferrer' });
  const show = el('input', { type: 'checkbox' });
  show.checked = details;
  show.addEventListener('change', async () => {
    $('push-error').textContent = '';
    try { S.info = await api('PUT', '/api/settings', { push_details: show.checked }); } catch (e) { $('push-error').textContent = e.message; }
    show.checked = S.info.push.details;
  });
  $('push-box').replaceChildren(
    el('ol', { class: 'steps' },
      el('li', {}, '手機安裝 ntfy：', link('iPhone', 'https://apps.apple.com/app/ntfy/id1625396347'), '、', link('Android', 'https://play.google.com/store/apps/details?id=io.heckel.ntfy')),
      el('li', {}, '在 ntfy 按「＋」，貼上這個主題（知道它的人就看得到通知，不要給別人）：', el('code', { class: 'topic', text: topic })),
      el('li', {}, '回來按「傳一則測試」')),
    el('label', { class: 'check' }, show, `在通知裡顯示提醒內容和任務名稱（${host} 看得到）`),
    el('div', { class: 'row-acts' },
      smallBtn('傳一則測試', set('test', '已送出，看一下手機'), true),
      smallBtn('複製主題', async () => {
        try { await navigator.clipboard.writeText(topic); toast('已複製'); } catch { getSelection().selectAllChildren($('push-box').querySelector('.topic')); toast('這裡不能自動複製，已幫你選取，請手動複製'); }
      }),
      ...(/Android/.test(navigator.userAgent) ? [el('a', { class: 'btn btn-small link-btn', text: '在 ntfy 開啟', href: `ntfy://${host}/${topic}` })] : []),
      smallBtn('關閉', set('off', '手機通知已關閉'), 'quiet')));
}

const loadGoogle = async () => { S.google = await api('GET', '/api/google'); renderGoogle(); };
function renderGoogle() {
  $('google-box').replaceChildren(...S.google.accounts.map(googleAccount));
}
/** 一個 Google 帳號的那一塊：還沒放憑證檔、可以連接、已連接。錯誤寫在自己那一塊裡。 */
function googleAccount(g) {
  const error = el('p', { class: 'form-error', role: 'alert', text: g.error || '' });
  const head = el('div', { class: 'row-top' }, el('span', { class: 'row-title', text: g.label }), g.connected ? el('span', { class: 'status done', text: '已連接' }) : null);
  const connect = (services) => async () => {
    try {
      const { url } = await api('POST', '/api/google/connect', { account: g.key, services: services() });
      location.href = url;
    } catch (err) { error.textContent = err.message; }
  };
  if (g.connected) {
    const missing = g.offers.filter((s) => !g.services.includes(s));
    return el('div', { class: 'row' }, head,
      el('div', { class: 'row-body', text: `${g.account ? `${g.account}，` : ''}可以：${g.services.map((s) => GOOGLE_SERVICES[s]).join('、') || '沒有'}` }),
      missing.length ? el('p', { class: 'hint', text: `還不能：${missing.map((s) => GOOGLE_SERVICES[s]).join('、')}。要用的話請重新連接，在 Google 的畫面把每一項都勾起來。` }) : null,
      error,
      el('div', { class: 'row-acts' },
        missing.length ? smallBtn('重新連接', connect(() => g.offers), true) : null,
        smallBtn('中斷連接', () => {
          if (confirm(`中斷「${g.label}」的連接？助理就不能用它${g.services.map((s) => GOOGLE_SERVICES[s]).join('、')}了。另一個帳號不受影響。`)) act(async () => {
            const r = await api('DELETE', `/api/google/${g.key}`);
            await Promise.all([loadGoogle(), loadPermissions()]);
            toast(r.revoked ? '已中斷連接' : '這裡的授權已刪除，但沒聯絡上 Google。請到 Google 帳號的「第三方應用程式」再移除一次');
          });
        }, 'quiet')));
  }
  if (!g.ready) return el('div', { class: 'row' }, head, el('p', { class: 'hint', text: g.setup }), error);
  const boxes = g.offers.map((id) => {
    const box = el('input', { type: 'checkbox', value: id });
    box.checked = true;
    return { box, label: el('label', { class: 'check' }, box, GOOGLE_SERVICES[id]) };
  });
  return el('div', { class: 'row' }, head, ...boxes.map((b) => b.label), error,
    el('div', { class: 'row-acts' }, smallBtn(`連接${g.label}`, connect(() => boxes.filter((b) => b.box.checked).map((b) => b.box.value)), true)));
}
const loadMcp = async () => { S.mcp = await api('GET', '/api/mcp'); renderMcp(); };
function renderMcp() {
  const box = $('mcp-list');
  const { items, editable } = S.mcp;
  $('mcp-form').hidden = !editable;
  $('mcp-remote-hint').hidden = editable;
  if (!items.length) { box.replaceChildren(el('p', { class: 'hint', text: '還沒有設定任何 MCP server。' })); return; }
  box.replaceChildren(...items.map((s) => {
    const state = el('span', { class: `status ${s.ok ? 'done' : 'failed'}`, text: s.ok ? `${s.tools} 個工具` : '連不上' });
    const acts = [smallBtn('測試', (e) => act(async () => {
      const b = e.currentTarget;
      b.disabled = true; b.textContent = '測試中';
      try { const r = await api('POST', `/api/mcp/${encodeURIComponent(s.name)}/test`); toast(`${s.name} 連得上，${r.tools} 個工具`); }
      finally { await loadMcp(); }
    }))];
    if (editable) acts.push(smallBtn('移除', () => {
      if (confirm(`移除 MCP server「${s.name}」？它的工具會從助理那裡消失。`)) act(async () => { await api('DELETE', `/api/mcp/${encodeURIComponent(s.name)}`); await loadMcp(); });
    }, 'quiet'));
    return el('div', { class: 'row' },
      el('div', { class: 'row-top' }, el('span', { class: 'row-title', text: s.name }), state),
      el('code', { text: [s.command, ...s.args].join(' ') }),
      s.ok ? null : el('div', { class: 'form-error', text: s.error }),
      el('div', { class: 'row-acts' }, ...acts));
  }));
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
  await Promise.all([loadApprovals(), loadPermissions(), loadReminders(), loadTasks(), loadGoals(), loadFeed(), loadConversations(), loadMemories(), loadPatrol(), loadSkills(), loadGoogle(), loadMcp()]);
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
      case 'tasks': await Promise.all([loadTasks(), loadPatrol()]); break;
      case 'rules': await loadPatrol(); break;
      case 'patrol': await loadPatrol(); break;
      case 'skills': await loadSkills(); break;
      case 'approvals': await loadApprovals(); renderThread(); break;
      case 'permissions': await loadPermissions(); break;
      case 'memories': await loadMemories(); break;
      case 'google': await loadGoogle(); break;
      case 'mcp': await loadMcp(); break;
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
  $('push-error').textContent = '';
  renderPush();
  dlg.showModal();
  act(loadGoogle); // 授權可能在 Google 那邊被撤銷了，打開時重新看一次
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
  // 剛從 Google 登入頁回來：打開設定，讓使用者看到連接的結果
  if (location.search === '?google') {
    history.replaceState(null, '', '/');
    await act(openSettings);
    $('google-box').scrollIntoView({ block: 'center' });
  }
  // 一開始就確認閘道連得到，連不到先講，不要等使用者送出才知道
  api('GET', '/api/models').catch((e) => { S.error = e.message; renderLive(); });
}

async function init() {
  // 分頁切換
  for (const b of document.querySelectorAll('[data-go]')) b.addEventListener('click', () => go(b.dataset.go));

  // 對話
  const input = $('input');
  const warm = () => api('POST', `/api/warm?conversation_id=${S.convId}`).catch(() => {});
  input.addEventListener('focus', warm); // 打字的時候模型先準備，剛用過的話伺服器會略過
  // 頁面有人在看時也保持準備好，不等到點輸入框。每分鐘問一次，要不要真的送由伺服器決定（剛用過就略過）。
  // 切到別的分頁、或 30 分鐘沒動就停。
  let touched = Date.now();
  const keepWarm = () => { if (!document.hidden && Date.now() - touched < 30 * 60e3) warm(); };
  for (const e of ['pointerdown', 'pointermove', 'keydown', 'wheel']) addEventListener(e, () => { touched = Date.now(); }, { passive: true });
  document.addEventListener('visibilitychange', () => { touched = Date.now(); keepWarm(); });
  keepWarm(); setInterval(keepWarm, 60000);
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
  for (const b of document.querySelectorAll('[data-conv-new]')) b.addEventListener('click', () => act(newConversation));

  // 狀態列：時鐘、深淺色開關
  const tick = () => { const d = new Date(); $('strip-clock').textContent = `${pad(d.getHours())}:${pad(d.getMinutes())}`; };
  tick(); setInterval(tick, 20000);
  $('theme-switch').addEventListener('click', () => {
    const next = root.dataset.theme === 'light' ? 'dark' : 'light';
    root.dataset.theme = next; store.set('theme', next);
  });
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
      await api('POST', '/api/tasks', { title: $('task-title').value, instructions: $('task-instructions').value, run_at: $('task-when').value, repeat: $('task-repeat').value });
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
      await api('POST', '/api/reminders', { text: $('reminder-text').value, due_at: due, repeat: $('reminder-repeat').value });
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
  // 批准視窗：按「稍後再說」或 Esc 關掉的，之後不再自己跳出來
  $('approval-later').addEventListener('click', () => $('approval').close());
  $('approval').addEventListener('close', () => { if (shownApproval) laterIds.add(shownApproval); shownApproval = 0; });
  // 權限頁
  $('open-perms').addEventListener('click', () => { $('perm-error').textContent = ''; $('perms').showModal(); });
  const permHint = () => {
    const kind = $('perm-kind').value;
    $('perm-scope').hidden = kind === 'tool';
    $('perm-scope').placeholder = kind === 'web' ? 'example.com（填 * 是所有網站）' : '/home/我/文件';
  };
  $('perm-kind').addEventListener('change', permHint);
  permHint();
  $('perm-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const kind = $('perm-kind').value;
    try {
      await api('POST', '/api/permissions', { kind, scope: kind === 'tool' ? 'save_note' : $('perm-scope').value });
      $('perm-scope').value = ''; $('perm-error').textContent = '';
      await loadPermissions();
    } catch (err) { $('perm-error').textContent = err.message; }
  });
  // 長期交代
  $('rule-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    try {
      await api('POST', '/api/rules', { text: $('rule-text').value });
      $('rule-text').value = ''; $('rule-error').textContent = '';
      await loadPatrol();
    } catch (err) { $('rule-error').textContent = err.message; }
  });
  $('patrol-now').addEventListener('click', () => act(async () => { await api('POST', '/api/patrol'); await loadPatrol(); }));
  $('patrol-hours').addEventListener('change', (e) => act(async () => { await api('PUT', '/api/settings', { patrol_hours: Number(e.target.value) }); }));
  // 做法庫
  $('skill-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const f = e.currentTarget;
    try {
      const r = await api('POST', '/api/skills', { name: $('skill-name').value, when: $('skill-when').value, steps: $('skill-steps').value });
      f.reset(); formError(f, ''); $('skill-details').open = false;
      toast(r.message);
      await loadSkills();
    } catch (err) { formError(f, err.message); }
  });
  $('memory-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    try {
      await api('POST', '/api/memories', { text: $('memory-text').value });
      $('memory-text').value = ''; $('memory-error').textContent = '';
      await loadMemories();
    } catch (err) { $('memory-error').textContent = err.message; }
  });
  $('mcp-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const f = e.currentTarget;
    const btn = f.querySelector('button');
    btn.disabled = true; btn.textContent = '啟動測試中';
    try {
      const args = $('mcp-args').value.split('\n').map((s) => s.trim()).filter(Boolean);
      const r = await api('POST', '/api/mcp', { name: $('mcp-name').value, command: $('mcp-command').value, args });
      f.reset(); formError(f, '');
      toast(`已新增，${r.tools} 個工具`);
      await loadMcp();
    } catch (err) { formError(f, err.message); }
    btn.disabled = false; btn.textContent = '測試並新增';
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
