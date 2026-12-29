// 右边正在看的那一个：图片、视频、声音、文字、压缩包里面有什么。文字在这里改。
import { get, nameOf, post, raw, shown } from './api.js';
import { dialog, drawn, h, icon, menu, oops, size, toast, when } from './ui.js';
import { extension, kindOf } from './kinds.js';

export const look = h('aside.look.card', { hidden: true, 'aria-label': '预览' });
const inCar = () => evuios.app.inCar;
let now = null, editing = null, timer;

export const looking = () => now?.path;
export const canLeave = () => !editing;
export function close() {
  clearInterval(timer);
  now?.stop.abort();
  const was = now;
  now = null;
  look.hidden = true;
  look.replaceChildren();
  if (was) look.onclosed?.();
}

/** `use` 是能对它做的事，见 files.js。 */
look.open = (path, e, use) => {
  clearInterval(timer);
  now?.stop.abort();
  const kind = kindOf(e), me = now = { path, e, use, kind, stop: new AbortController(), text: null };
  const stage = h('div.stage'), more = h('button.tool', { 'aria-label': '更多', onclick: () => menu(more, use.menu()) }, icon('more'));
  me.stage = stage;
  me.tools = h('div.tools');
  me.sub = h('small', [kind.name, e.kind === 'file' && size(e.size), when(e.at)].filter(Boolean).join(' · '));
  look.hidden = false;
  look.replaceChildren(h('div.bar', h('button.tool.shut', { 'aria-label': '关闭', onclick: close }, icon('close')), h('span.title', h('b', shown(e.name)), me.sub), use.choose && h('button.evui-btn.evui-btn-primary', { onclick: use.choose }, '选这个'), me.tools,
    h('button.tool', { 'aria-label': inCar() ? '发到手机或其他应用' : '下载', onclick: use.send, hidden: e.lost || e.kind !== 'file' }, icon(inCar() ? 'phone' : 'download')), more), stage);
  const show = { image, video, audio, packed }[kind.shown];
  if (e.kind === 'link') say('unlink', `它指向 ${shown(e.to)}，那里现在没有东西`);
  else if (e.kind !== 'file') say('system', '这是系统用来通信的，不是普通文件');
  else (show ?? text)(me);
};
/** 文件夹里有变化。正在看的文字可能也变了。 */
look.changed = () => { if (now?.text && !editing) again(now); };

const say = (what, ...lines) => now.stage.replaceChildren(h('div.say', drawn(now.kind.icon), lines.map((l) => (typeof l === 'string' ? h('p', l) : l))));
const add = (me, text) => { if (now === me) me.sub.append(` · ${text}`); };

// ---------------------------------------------------------------- 图片、视频和声音

const address = (me) => raw(me.path, { at: me.e.at });
async function source(me) {
  if (extension(me.e.name) !== 'svg') return address(me);
  // 当成图片来画，里面写的脚本不会运行。
  const b = await (await fetch(address(me), { signal: me.stop.signal })).arrayBuffer();
  const u = URL.createObjectURL(new Blob([b], { type: 'image/svg+xml' }));
  me.stop.signal.addEventListener('abort', () => URL.revokeObjectURL(u));
  return u;
}
const turn = (me, by) => { const go = me.use.near(by); return h(`button.turn.${by < 0 ? 'left' : 'right'}`, { 'aria-label': by < 0 ? '上一个' : '下一个', hidden: !go, onclick: (e) => { e.stopPropagation(); go(); } }, icon(by < 0 ? 'back' : 'next', 30)); };

async function image(me) {
  const img = h('img', { alt: '', draggable: false, decoding: 'async' });
  img.onload = () => add(me, `${img.naturalWidth} × ${img.naturalHeight}`);
  img.onerror = () => { if (now === me) say('image', '这张图片打不开，可能坏了，或者车机不认识这种格式'); };
  me.stage.classList.add('is-image');
  me.stage.replaceChildren(h('button.whole', { 'aria-label': '放大看', onclick: () => big(me) }, img), turn(me, -1), turn(me, 1));
  try { img.src = await source(me); } catch (e) { oops(e); }
}
/** 占满整个窗口。点一下在“正好放下”和“原来大小”之间切换。 */
async function big(me) {
  const img = h('img', { alt: '', draggable: false }), box = h('div.big', { tabIndex: -1, role: 'dialog', 'aria-label': '图片' });
  const shut = () => { box.remove(); removeEventListener('keydown', keys, true); };
  const step = (by) => { const go = now.use.near(by); if (!go) return; go(); shut(); big(now); };
  const keys = (e) => { const run = { Escape: shut, ArrowLeft: () => step(-1), ArrowRight: () => step(1) }[e.key]; if (run) { e.preventDefault(); e.stopPropagation(); run(); } };
  addEventListener('keydown', keys, true);
  const pan = h('div.pan', { onclick: (e) => {
    const r = img.getBoundingClientRect(), x = (e.clientX - r.left) / r.width, y = (e.clientY - r.top) / r.height;
    if (pan.classList.toggle('is-real')) pan.scrollTo(img.offsetWidth * x - innerWidth / 2, img.offsetHeight * y - innerHeight / 2);
  } }, img);
  box.append(pan, h('button.turn.left', { 'aria-label': '上一张', hidden: !me.use.near(-1), onclick: () => step(-1) }, icon('back', 34)), h('button.turn.right', { 'aria-label': '下一张', hidden: !me.use.near(1), onclick: () => step(1) }, icon('next', 34)), h('button.turn.shut', { 'aria-label': '关闭', onclick: shut }, icon('close', 30)));
  document.body.append(box);
  img.src = await source(me).catch(() => '');
}
function video(me) {
  const v = h('video', { controls: true, playsInline: true, preload: 'metadata', src: address(me) });
  v.onloadedmetadata = () => add(me, [v.videoWidth ? `${v.videoWidth} × ${v.videoHeight}` : null, clock(v.duration)].filter(Boolean).join(' · '));
  v.onerror = () => { if (now === me) say('video', '这个视频放不出来，可能坏了，或者车机不认识这种格式'); };
  me.stop.signal.addEventListener('abort', () => { v.pause(); v.removeAttribute('src'); v.load(); });
  me.stage.classList.add('is-video');
  me.stage.replaceChildren(v, turn(me, -1), turn(me, 1));
}
function audio(me) {
  const a = h('audio', { controls: true, preload: 'metadata', src: address(me) });
  a.onloadedmetadata = () => add(me, clock(a.duration));
  a.onerror = () => { if (now === me) say('audio', '这个声音放不出来，可能坏了，或者车机不认识这种格式'); };
  a.onended = () => me.use.near(1)?.();
  me.stop.signal.addEventListener('abort', () => { a.pause(); a.removeAttribute('src'); a.load(); });
  me.stage.replaceChildren(h('div.say', drawn('audio'), a), turn(me, -1), turn(me, 1));
}
const clock = (s) => (Number.isFinite(s) ? `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}` : '');

// ---------------------------------------------------------------- 压缩包

async function packed(me) {
  if (!me.use.locked) me.tools.append(h('button.evui-btn', { onclick: me.use.unpack }, '解压到这里'));
  try {
    const { entries, more } = await get('peek', { path: me.path }, me.stop.signal);
    me.stage.replaceChildren(h('div.inside', entries.map((e) => h('div', drawn(kindOf({ ...e, name: nameOf(e.name), mode: 0 }).icon), h('span', shown(e.name)), h('small', e.kind === 'file' && e.size ? size(e.size) : ''))),
      more && h('p.evui-muted', `只列出前 ${entries.length} 个`), !entries.length && h('p.evui-muted', '里面是空的')));
  } catch (e) { if (now === me && e.name !== 'AbortError') say('zip', e.message); }
}

// ---------------------------------------------------------------- 文字

const isLog = (me) => me.kind.log || me.path.startsWith('/var/log/');
async function text(me, end = isLog(me)) {
  try {
    const t = await get('text', { path: me.path, from: end ? 'end' : 'start' }, me.stop.signal);
    if (now !== me) return;
    me.text = t;
    if (t.text === null) return bytes(me, t);
    const pre = h('pre.text.evui-text', t.text || h('span.evui-muted', '里面没有内容'));
    const part = !t.whole && h('div.part', h('span', t.end ? `太长了，只显示最后 ${size(new Blob([t.text]).size)}` : `太长了，只显示开头 ${size(new Blob([t.text]).size)}`), h('button', { onclick: () => text(me, !t.end) }, t.end ? '看开头' : '看最后'));
    me.stage.replaceChildren(...[part, pre].filter(Boolean));
    if (t.end || isLog(me)) pre.scrollTop = pre.scrollHeight;
    me.tools.replaceChildren(t.whole && !me.use.locked ? h('button.evui-btn', { onclick: edit }, '编辑') : '');
    if (isLog(me)) follow(me);
  } catch (e) { if (now === me && e.name !== 'AbortError') say('text', e.message); }
}
/** 日志一直在写。停在最后时跟着往下走。 */
function follow(me) {
  clearInterval(timer);
  timer = setInterval(() => { if (!document.hidden && !editing) again(me); }, 2000);
}
async function again(me) {
  if (me.reading) return;
  me.reading = true;
  try {
    const { entry: e } = await get('info', { path: me.path }, me.stop.signal);
    if (now !== me || (e.at === me.e.at && e.size === me.e.size)) return;
    me.e = { ...me.e, at: e.at, size: e.size };
    const pre = me.stage.querySelector('pre');
    if (!pre || String(getSelection())) return;
    const atEnd = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 40;
    const t = await get('text', { path: me.path, from: me.text.end ? 'end' : 'start' }, me.stop.signal);
    if (now !== me || t.text === null) return;
    me.text = t;
    pre.textContent = t.text;
    if (atEnd) pre.scrollTop = pre.scrollHeight;
    me.sub.textContent = [me.kind.name, size(e.size), when(e.at)].join(' · ');
  } catch (e) {
    if (e.code === 'not_found' && now === me) close();
  } finally { me.reading = false; }
}
function bytes(me, t) {
  me.stage.replaceChildren(h('div.say.is-small', drawn(me.kind.icon), h('p', t.what || '这个文件不是文字，也不是能直接打开的图片或视频'), h('p.evui-muted', '下面是它最前面的内容')), h('pre.text.evui-text.is-bytes', t.bytes));
}

// ---------------------------------------------------------------- 改文字

export function edit() {
  const me = now, t = me?.text;
  if (!t || t.text === null || !t.whole || editing) return;
  const start = t.text.replaceAll('\r\n', '\n');
  let saved = start, mark = t.mark, encoding = t.encoding, lines = 0;
  const undoStack = [{ value: start, sel: 0 }];
  let undoIdx = 0;

  const area = h('textarea', { value: start, spellcheck: false, autocomplete: 'off', 'aria-label': '内容' });
  area.setAttribute('autocapitalize', 'off');
  const nums = h('pre.nums'), state = h('small');
  const save = h('button.evui-btn.evui-btn-primary', { onclick: () => write() }, '保存');
  const wrap = h('button.tool', { 'aria-label': '自动换行', title: '自动换行', onclick: () => { box.classList.toggle('is-wrapped'); } }, icon('wrap'));

  // 编辑器内联查找栏（支持 Ctrl+F 与触控栏按钮）
  const findInput = h('input.evui-input', { type: 'search', placeholder: '查找内容…', spellcheck: false, autocomplete: 'off', 'aria-label': '在文件中查找' });
  const findCount = h('span.find-count');
  let matches = [], matchIdx = -1, lastFindQuery = '', jumpedQuery = '';
  function scrollToMatch(s, e) {
    const beforeLines = area.value.slice(0, s).split('\n').length - 1;
    const lineH = parseFloat(getComputedStyle(area).lineHeight) || 26;
    area.scrollTop = Math.max(0, beforeLines * lineH - area.clientHeight / 3);
    nums.style.transform = `translateY(${-area.scrollTop}px)`;
    if (document.activeElement !== findInput) area.setSelectionRange(s, e);
  }
  function updateMatches(jump = false) {
    const q = findInput.value;
    const queryChanged = q !== lastFindQuery;
    lastFindQuery = q;
    if (queryChanged) jumpedQuery = '';
    matches = [];
    if (q) {
      const hay = area.value.toLowerCase(), needle = q.toLowerCase();
      let pos = 0;
      while (pos <= hay.length - needle.length) {
        const idx = hay.indexOf(needle, pos);
        if (idx < 0) break;
        matches.push([idx, idx + needle.length]);
        pos = idx + Math.max(1, needle.length);
      }
    }
    if (!matches.length) {
      matchIdx = -1;
      findCount.textContent = q ? '无匹配' : '';
      return;
    }
    if (queryChanged || jump || matchIdx < 0 || matchIdx >= matches.length) {
      const cur = area.selectionStart || 0;
      const next = matches.findIndex(([s]) => s >= cur);
      matchIdx = next >= 0 ? next : 0;
    }
    findCount.textContent = `${matchIdx + 1} / ${matches.length}`;
    if (jump) selectMatch(matchIdx);
  }
  function selectMatch(idx, { keepFindFocus = false } = {}) {
    if (!matches.length) return;
    matchIdx = (idx + matches.length) % matches.length;
    jumpedQuery = findInput.value;
    const [s, e] = matches[matchIdx];
    findCount.textContent = `${matchIdx + 1} / ${matches.length}`;
    scrollToMatch(s, e);
    if (keepFindFocus && document.activeElement !== findInput) {
      findInput.focus({ preventScroll: true });
    }
  }
  function toggleFind(force) {
    const open = force ?? findBar.hidden;
    findBar.hidden = !open;
    findKeyBtn.classList.toggle('is-on', open);
    if (open) {
      const sel = area.value.slice(area.selectionStart, area.selectionEnd);
      if (sel && !sel.includes('\n')) findInput.value = sel;
      updateMatches(false);
      findInput.focus();
      findInput.select();
    } else {
      area.focus({ preventScroll: true });
      if (matchIdx >= 0 && matches[matchIdx]) {
        const [s, e] = matches[matchIdx];
        area.setSelectionRange(s, e);
      }
    }
  }
  findInput.oninput = () => updateMatches(false);
  findInput.onkeydown = (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      const firstJump = jumpedQuery !== findInput.value && matchIdx >= 0;
      const nextIdx = firstJump ? (e.shiftKey ? matchIdx - 1 : matchIdx) : matchIdx + (e.shiftKey ? -1 : 1);
      selectMatch(nextIdx, { keepFindFocus: true });
    } else if (e.key === 'Escape') {
      e.preventDefault();
      toggleFind(false);
    }
  };
  const findBar = h('div.editor-find', { hidden: true },
    findInput,
    findCount,
    h('button.evui-btn', { type: 'button', onclick: () => selectMatch(matchIdx - 1) }, '上一个'),
    h('button.evui-btn', { type: 'button', onclick: () => selectMatch(matchIdx + 1) }, '下一个'),
    h('button.tool', { type: 'button', 'aria-label': '关闭查找', onclick: () => toggleFind(false) }, icon('close', 20)));

  function pushUndo() {
    const cur = undoStack[undoIdx];
    if (cur && cur.value === area.value) return;
    undoStack.splice(undoIdx + 1);
    undoStack.push({ value: area.value, sel: area.selectionStart });
    if (undoStack.length > 150) undoStack.shift();
    undoIdx = undoStack.length - 1;
  }
  function doUndo() {
    if (undoIdx > 0) {
      undoIdx -= 1;
      const snap = undoStack[undoIdx];
      area.value = snap.value;
      area.focus();
      area.setSelectionRange(snap.sel, snap.sel);
      draw(false);
    } else {
      toast('已经是最早的内容');
    }
  }
  function insertText(str) {
    area.focus();
    const s = area.selectionStart ?? area.value.length;
    const e = area.selectionEnd ?? s;
    area.setRangeText(str, s, e, 'end');
    draw(true);
  }
  function moveCaret(dir) {
    area.focus();
    const val = area.value;
    let pos = area.selectionEnd ?? 0;
    if (dir === 'left') pos = Math.max(0, (area.selectionStart ?? 0) - 1);
    else if (dir === 'right') pos = Math.min(val.length, pos + 1);
    else if (dir === 'home') {
      const nl = val.lastIndexOf('\n', Math.max(0, (area.selectionStart ?? 0) - 1));
      pos = nl + 1;
    } else if (dir === 'end') {
      const nl = val.indexOf('\n', pos);
      pos = nl < 0 ? val.length : nl;
    } else if (dir === 'up' || dir === 'down') {
      const curStart = area.selectionStart ?? 0;
      const lineStart = val.lastIndexOf('\n', Math.max(0, curStart - 1)) + 1;
      const col = curStart - lineStart;
      if (dir === 'up') {
        if (lineStart === 0) pos = 0;
        else {
          const prevEnd = lineStart - 1;
          const prevStart = val.lastIndexOf('\n', Math.max(0, prevEnd - 1)) + 1;
          pos = Math.min(prevEnd, prevStart + col);
        }
      } else {
        const curEnd = val.indexOf('\n', curStart);
        if (curEnd < 0) pos = val.length;
        else {
          const nextStart = curEnd + 1;
          const nextEnd = val.indexOf('\n', nextStart);
          pos = Math.min(nextEnd < 0 ? val.length : nextEnd, nextStart + col);
        }
      }
    }
    area.setSelectionRange(pos, pos);
  }

  function stripKey(label, action, { repeat = false, title = label } = {}) {
    const b = h('button', { type: 'button', tabIndex: -1, title, 'aria-label': title }, label);
    let t1, t2;
    const clear = () => { clearTimeout(t1); clearInterval(t2); };
    b.addEventListener('pointerdown', (e) => {
      if (e.button) return;
      e.preventDefault();
      b.setPointerCapture(e.pointerId);
      action();
      if (repeat) t1 = setTimeout(() => { t2 = setInterval(action, 55); }, 360);
    });
    for (const ev of ['pointerup', 'pointercancel', 'lostpointercapture']) b.addEventListener(ev, clear);
    return b;
  }

  const findKeyBtn = stripKey('Ctrl+F', () => toggleFind(), { title: '查找 (Ctrl+F)' });
  const keyStrip = h('div.editor-strip', { role: 'toolbar', 'aria-label': '编辑快捷按键' },
    stripKey('Tab', () => insertText('\t'), { repeat: true, title: '插入制表符 Tab' }),
    stripKey('Esc', () => { if (!findBar.hidden) toggleFind(false); else leave(); }, { title: '退出或关闭查找 Esc' }),
    stripKey('Ctrl+S', () => { if (isNew()) write(); else toast('内容尚未修改'); }, { title: '保存 (Ctrl+S)' }),
    findKeyBtn,
    stripKey('Ctrl+Z', () => doUndo(), { repeat: true, title: '撤销 (Ctrl+Z)' }),
    stripKey('←', () => moveCaret('left'), { repeat: true, title: '光标左移' }),
    stripKey('↓', () => moveCaret('down'), { repeat: true, title: '光标下移' }),
    stripKey('↑', () => moveCaret('up'), { repeat: true, title: '光标上移' }),
    stripKey('→', () => moveCaret('right'), { repeat: true, title: '光标右移' }),
    stripKey('Home', () => moveCaret('home'), { title: '行首' }),
    stripKey('End', () => moveCaret('end'), { title: '行尾' }));

  const box = editing = h('div.editor.card',
    h('div.bar', h('button.evui-btn', { onclick: () => leave() }, '完成'), h('span.title', h('b', shown(me.e.name)), state), wrap, save),
    keyStrip,
    findBar,
    h('div.paper', nums, area));

  const isNew = () => area.value !== saved;
  const draw = (recordUndo = true) => {
    if (recordUndo) pushUndo();
    save.disabled = !isNew();
    state.textContent = isNew() ? '改过了，还没有保存' : encoding === 'UTF-8' ? '' : encoding;
    state.classList.toggle('is-new', isNew());
    const n = area.value.split('\n').length;
    if (n !== lines) { lines = n; nums.textContent = Array.from({ length: n }, (_, i) => i + 1).join('\n'); }
    if (!findBar.hidden) updateMatches(false);
  };
  area.oninput = () => draw(true);
  area.onscroll = () => { nums.style.transform = `translateY(${-area.scrollTop}px)`; };
  area.onkeydown = (e) => {
    if (e.key === 'Tab' && !e.shiftKey) { e.preventDefault(); insertText('\t'); }
    else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') { e.preventDefault(); if (isNew()) write(); }
    else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'f') { e.preventDefault(); toggleFind(true); }
    else if ((e.metaKey || e.ctrlKey) && !e.shiftKey && e.key.toLowerCase() === 'z') { e.preventDefault(); doUndo(); }
    else if (e.key === 'Escape') { e.preventDefault(); if (!findBar.hidden) toggleFind(false); else leave(); }
  };
  async function write(more = {}) {
    const value = area.value, before = saved;
    try {
      ({ mark } = await post('save', { path: me.path, text: value, encoding, crlf: t.crlf, mark, ...more }));
      saved = value;
      toast('已保存', before === value ? {} : { action: ['改回去', () => back(before)] });
      draw();
      return true;
    } catch (e) {
      if (e.code === 'encoding') {
        if (await dialog({ title: `${encoding} 写不出里面的字`, body: h('p.evui-muted', '这个文件原来用的是比较老的编码。改存成 UTF-8 就能写，只是很老的软件可能打不开。'), buttons: [['取消'], ['存成 UTF-8', true, 'primary']] })) {
          encoding = 'UTF-8';
          return write(more);
        }
      } else if (e.code === 'changed') {
        const how = await dialog({ title: '这个文件被改过了', body: h('p.evui-muted', '你打开以后，别的程序也改了它。'), buttons: [['取消'], ['看看新的', 'new'], ['用我的替换', 'mine', 'primary']] });
        if (how === 'mine') return write({ mark: null });
        if (how === 'new') { shut(); text(me); }
      } else oops(e);
      return false;
    }
  }
  async function back(old) {
    if (editing === box) { area.value = old; draw(); return write(); }
    try {
      await post('save', { path: me.path, text: old, encoding, crlf: t.crlf, mark });
      toast('已改回去');
      if (now === me) text(me);
    } catch (e) { oops(e); }
  }
  async function leave() {
    if (isNew()) {
      const how = await dialog({ title: '要保存吗？', body: h('p.evui-muted', '改过的内容还没有保存。'), buttons: [['接着改'], ['不保存', 'no'], ['保存', 'yes', 'primary']] });
      if (!how || (how === 'yes' && !await write())) return;
    }
    shut();
    if (now === me) text(me);
    me.use.changed();
  }
  function shut() { box.remove(); editing = null; }
  document.getElementById('files').append(box);
  draw();
  if (!inCar()) area.focus();
  area.setSelectionRange(0, 0);
}
addEventListener('beforeunload', (e) => { if (editing) e.preventDefault(); });
