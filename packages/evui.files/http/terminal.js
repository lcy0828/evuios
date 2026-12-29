// 终端这一半。会话在后台程序里，关掉页面也不会断，车机和手机能同时看同一个。
import { keep, kept, nameOf, now, on, openTerm, post, shown } from './api.js';
import { copyText } from './files.js';
import { askName, dialog, h, icon, menu, oops, panel, toast } from './ui.js';
import { board, strip } from './keys.js';

const root = document.getElementById('term');
const inCar = () => evuios.app.inCar;
const touch = matchMedia('(pointer: coarse)').matches;
const device = () => (inCar() ? 'car' : innerWidth < 700 ? 'phone' : 'desk');
const SIZES = [11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28];
const font = () => kept.font[device()] ?? { car: 18, phone: 12, desk: 14 }[device()];

/** 在这个页面上打开过的，按编号。 */
const open = new Map();
let current = null, started = false, shownNow = false;

const tabs = h('div.tabs', { role: 'tablist' });
const plus = h('button.tool', { 'aria-label': '新开一个终端', title: '新开一个终端', onclick: () => create() }, icon('plus'));
const often = h('button.evui-btn.often', { onclick: () => commands() }, icon('book', 22), h('span', '常用命令'));
const more = h('button.tool', { 'aria-label': '更多', onclick: () => menu(more, moreMenu()) }, icon('more'));
const screens = h('div.screens'), none = h('div.empty', { hidden: true });
root.append(h('div.shell.card', h('div.bar', tabs, plus, h('span.grow'), often, more), screens, none));

// ---------------------------------------------------------------- 键盘

/** 按住或点亮的修饰键，键盘和手机自带的键盘都用。 */
const held = { ctrl: 0, alt: 0, shift: 0 };
const press = (text) => { const t = open.get(current); if (t) { t.term.input(withKeys(text)); if (inCar()) t.term.scrollToBottom(); } };
function withKeys(text) {
  let out = text;
  if (held.ctrl && text.length === 1) { const c = text.toUpperCase().charCodeAt(0); if (c >= 63 && c <= 95) out = String.fromCharCode(c === 63 ? 127 : c & 31); else if (text === ' ') out = '\0'; }
  if (held.alt) out = `\x1b${out}`;
  for (const k of ['ctrl', 'alt']) if (held[k] === 1) held[k] = 0;
  keys?.draw();
  bar?.draw();
  return out;
}
/** 方向键这类，写法随正在运行的程序变。 */
function special(name) {
  const t = open.get(current);
  if (!t) return;
  const app = t.term.modes.applicationCursorKeysMode, mod = 1 + (held.shift ? 1 : 0) + (held.alt ? 2 : 0) + (held.ctrl ? 4 : 0);
  const arrow = { up: 'A', down: 'B', right: 'C', left: 'D', home: 'H', end: 'F' }[name], page = { pgup: 5, pgdn: 6, del: 3 }[name];
  for (const k of ['ctrl', 'alt', 'shift']) if (held[k] === 1) held[k] = 0;
  keys?.draw();
  bar?.draw();
  t.term.input(arrow ? (mod > 1 ? `\x1b[1;${mod}${arrow}` : `\x1b${app ? 'O' : '['}${arrow}`) : `\x1b[${page}${mod > 1 ? `;${mod}` : ''}~`);
}
let keys, bar;
const kbLabel = h('span', '收起键盘');
const kbToggle = h('button.evui-btn.kb-toggle', { hidden: true, onclick: () => showKeyboard(!kept.keyboard) }, icon('keys', 20), kbLabel);
often.before(kbToggle);

/** 车机上是紧凑键盘，随时可收起以腾出全部终端高度或使用系统输入法粘贴；手机上是一排自带键盘没有的键。 */
function setKeyboard() {
  const wanted = shownNow && current != null;
  if (inCar()) {
    const box = document.getElementById('keys');
    keys ??= board(box, { held, press, special, hide: () => showKeyboard(false), phone: () => longInput() });
    const visible = wanted && Boolean(kept.keyboard);
    box.hidden = !visible;
    kbToggle.hidden = !wanted;
    kbToggle.classList.toggle('is-active', visible);
    kbLabel.textContent = visible ? '收起键盘' : '键盘';
    kbToggle.setAttribute('aria-pressed', String(visible));
  } else if (touch) {
    bar ??= strip({ held, press, special, raise: () => open.get(current)?.focus() });
    // 放在上面：手机的键盘弹出来会盖住底部。
    if (!bar.box.isConnected) screens.before(bar.box);
    bar.box.hidden = !wanted;
  }
}
function showKeyboard(yes) {
  keep({ keyboard: yes });
  setKeyboard();
  requestAnimationFrame(() => open.get(current)?.fit());
}

// ---------------------------------------------------------------- 样子

function theme() {
  const css = getComputedStyle(document.documentElement), v = (n) => css.getPropertyValue(n).trim(), light = css.colorScheme === 'light';
  const colors = light
    ? { background: '#ffffff', foreground: '#1f2733', selectionBackground: '#b6d4fe', black: '#2b3240', red: '#c62828', green: '#1b7f3b', yellow: '#9a6700', blue: '#1d5fd1', magenta: '#9333ca', cyan: '#0b7285', white: '#6b7686', brightBlack: '#6b7686', brightRed: '#d93a3a', brightGreen: '#23924a', brightYellow: '#b07800', brightBlue: '#2f73e6', brightMagenta: '#a94be0', brightCyan: '#15899f', brightWhite: '#3a4352' }
    : { background: '#0e1116', foreground: '#dfe5ee', selectionBackground: '#2f5b99', black: '#3b4252', red: '#ff6b6b', green: '#5fd38d', yellow: '#f2c55c', blue: '#6cabff', magenta: '#cf9bff', cyan: '#5ccfe6', white: '#c9d1dd', brightBlack: '#7b879a', brightRed: '#ff8f8f', brightGreen: '#86e5aa', brightYellow: '#ffd987', brightBlue: '#93c2ff', brightMagenta: '#deb9ff', brightCyan: '#8be0f0', brightWhite: '#ffffff' };
  root.style.setProperty('--screen', colors.background);
  return { ...colors, cursor: v('--evui-primary') || colors.foreground, cursorAccent: colors.background };
}
evuios.on('theme.changed', () => setTimeout(() => open.forEach((t) => { t.term.options.theme = theme(); }), 80));

let library;
const script = (src) => new Promise((ok, no) => document.head.append(h('script', { src, onload: ok, onerror: () => no(new Error('终端的显示程序没有加载出来')) })));
const loadLibrary = () => (library ??= (async () => {
  await script('vendor/xterm.js');
  await Promise.all([script('vendor/addon-fit.js'), script('vendor/addon-unicode11.js'), document.fonts.load('16px "JetBrains Mono"'), document.fonts.load('bold 16px "JetBrains Mono"')]);
})().catch((e) => { library = null; throw e; }));

// ---------------------------------------------------------------- 一个会话

class Screen {
  constructor(id) {
    this.id = id;
    /** 还没接上时打的字，和等着接上的。 */
    this.early = [];
    this.waiting = [];
    this.box = h('div.screen');
    screens.append(this.box);
    this.term = new Terminal({
      fontFamily: '"JetBrains Mono", "DejaVu Sans Mono", Menlo, "PingFang SC", "Noto Sans CJK SC", monospace', fontSize: font(), lineHeight: 1.18, theme: theme(),
      cursorBlink: true, scrollback: 5000, allowProposedApi: true, macOptionIsMeta: true, minimumContrastRatio: 4.5, drawBoldTextInBrightColors: false,
    });
    this.fitter = new FitAddon.FitAddon();
    this.term.loadAddon(this.fitter);
    this.term.loadAddon(new Unicode11Addon.Unicode11Addon());
    this.term.unicode.activeVersion = '11';
    this.term.open(this.box);
    // 手机上不会一打开就弹出键盘，也要先看得见光标。
    this.term._core.coreService.isCursorInitialized = true;
    if (inCar()) {
      // 用自带的键盘，不要弹出车机的。接了实体键盘照样能用。
      this.term.textarea.readOnly = true;
      this.term.textarea.inputMode = 'none';
    }
    this.term.attachCustomKeyEventHandler((e) => this.key(e));
    this.term._core.coreService.onUserInput(() => { this.typed = true; });
    this.term.onData((d) => { const { typed } = this; this.typed = false; this.said(d, typed); });
    this.term.onBinary((d) => this.send(Uint8Array.from(d, (c) => c.charCodeAt(0))));
    this.box.addEventListener('pointerdown', () => this.lead());
    this.watch = new ResizeObserver(() => { clearTimeout(this.later); this.later = setTimeout(() => this.fit(), 60); });
    this.watch.observe(this.box);
    scrollByTouch(this);
    this.connect();
  }
  size() { const d = this.box.offsetWidth ? this.fitter.proposeDimensions() : null; return d && d.cols > 1 ? [d.cols, d.rows] : null; }
  connect() {
    const [cols, rows] = this.asked = this.size() ?? [this.term.cols, this.term.rows];
    const s = this.socket = openTerm(this.id, cols, rows);
    this.live = false;
    s.onopen = () => this.early.splice(0).forEach((b) => s.send(b));
    s.onmessage = ({ data }) => {
      if (typeof data !== 'string') {
        const b = new Uint8Array(data), turn = this.turn;
        this.term.write(b, () => { if (turn === this.turn) this.drew(b.length); });
        return;
      }
      const m = JSON.parse(data);
      if (m.again !== undefined) { this.turn = {}; this.seen = this.told = 0; this.live = false; this.term.reset(); }
      if (m.size) this.resize(m.size, m.yours);
      if (m.live) { const turn = this.turn; this.term.write('', () => { if (turn === this.turn) { this.live = true; this.waiting.splice(0).forEach((ok) => ok()); } }); }
      if ('exit' in m) this.gone = true;
    };
    s.onclose = () => setTimeout(() => this.back(), 600);
  }
  /** 断了再连。和后台程序也断着时先不连，连上以后会再来问。 */
  back() { if (!this.closed && !this.gone && this.socket.readyState > 1 && now.on && now.terms.some((t) => t.id === this.id)) this.connect(); }
  /** 告诉后台程序已经画到哪里，它才接着发。 */
  drew(n) {
    this.seen += n;
    const tell = () => { this.due = null; this.told = this.seen; this.say({ seen: this.seen }); };
    if (this.seen - this.told > 64 * 1024) { clearTimeout(this.due); tell(); } else this.due ??= setTimeout(tell, 60);
  }
  say(v) { if (this.socket.readyState === 1) this.socket.send(JSON.stringify(v)); }
  /** 人打的。正在接上时先存着，接上就补发，一个也不少。断开久了就不要了，过很久才突然执行更糟。 */
  send(b) {
    const all = typeof b === 'string' ? new TextEncoder().encode(b) : b;
    if (this.socket.readyState === 1) this.socket.send(all); else if (!now.lost) this.early.push(all);
  }
  /** 不是人打的，就是终端自己在回答程序。以前写过的那些不用再答一遍。 */
  said(d, typed) {
    if (!typed) { if (this.live) this.say({ answer: d }); return; }
    this.lead();
    // 手机自带的键盘打的字，也听上面那一排的 Ctrl 和 Alt。
    this.send(!inCar() && (held.ctrl || held.alt) && d.length === 1 ? withKeys(d) : d);
  }
  key(e) {
    if (e.type !== 'keydown') return true;
    const cmd = e.metaKey || (e.ctrlKey && e.shiftKey);
    if (cmd && e.code === 'KeyC' && this.term.hasSelection()) { copyText(this.term.getSelection()); e.preventDefault(); return false; }
    if (cmd && e.code === 'KeyV') return false;
    if (cmd && e.code === 'KeyT') { create(); e.preventDefault(); return false; }
    return true;
  }
  /** 大小跟着窗口走。后台程序会回一句现在是多大、是不是这块屏幕定的。 */
  fit() {
    const want = this.size();
    if (!want || this.foreign || String(want) === String(this.asked)) return;
    this.asked = want;
    this.term.resize(...want);
    this.say({ size: want });
  }
  resize([c, r], yours) {
    this.foreign = !yours;
    this.box.classList.toggle('is-foreign', !yours);
    if (yours) return this.fit();
    this.asked = null;
    this.term.resize(c, r);
  }
  /** 几块屏幕同时看的时候，大小以最后在用的那块为准。 */
  lead() {
    if (!this.foreign) return;
    this.foreign = false;
    this.fit();
  }
  focus() { this.term.focus(); }
  text() {
    const b = this.term.buffer.active, all = [];
    for (let i = 0; i < b.length; i++) {
      const l = b.getLine(i), t = l.translateToString(!b.getLine(i + 1)?.isWrapped);
      if (l.isWrapped && all.length) all[all.length - 1] += t; else all.push(t);
    }
    return all.join('\n').trimEnd();
  }
  close() {
    this.closed = true;
    this.watch.disconnect();
    this.socket.close();
    this.term.dispose();
    this.box.remove();
  }
}

/** 用手指滚动。全屏的程序自己管滚动，换成它认识的按键。 */
function scrollByTouch(s) {
  let y = null, rest = 0;
  s.box.addEventListener('touchstart', (e) => { y = e.touches.length === 1 ? e.touches[0].clientY : null; rest = 0; }, { passive: true, capture: true });
  s.box.addEventListener('touchmove', (e) => {
    if (y === null || s.term.buffer.active.type !== 'alternate') return;
    const tall = s.box.clientHeight / s.term.rows;
    rest += y - e.touches[0].clientY;
    y = e.touches[0].clientY;
    const n = Math.trunc(rest / tall);
    rest -= n * tall;
    if (n) s.term.input((s.term.modes.applicationCursorKeysMode ? '\x1bO' : '\x1b[').concat(n > 0 ? 'B' : 'A').repeat(Math.abs(n)));
    e.preventDefault();
    e.stopPropagation();
  }, { passive: false, capture: true });
}

// ---------------------------------------------------------------- 会话之间

function drawTabs() {
  tabs.replaceChildren(...now.terms.map((t) => h(`button.tab${t.id === current ? '.is-on' : ''}`, { role: 'tab', 'aria-selected': String(t.id === current), onclick: () => (t.id === current ? tabMenu(t) : show(t.id)) },
    h(`i.dot${t.busy ? '.is-busy' : ''}`), h('span', t.busy ?? (t.cwd === now.hello?.home ? '~' : shown(nameOf(t.cwd || '终端')))),
    t.id === current && h('i.x', { role: 'button', 'aria-label': '结束这个终端', onclick: (e) => { e.stopPropagation(); end(t); } }, icon('close', 18)))));
  tabs.querySelector('.is-on')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  none.hidden = now.terms.length > 0;
  screens.hidden = !now.terms.length;
  if (!now.terms.length) none.replaceChildren(icon('terminal', 52), h('p', '没有打开着的终端'), h('button.evui-btn.evui-btn-primary', { onclick: () => create() }, '新开一个'));
}
const tabMenu = (t) => menu(tabs.querySelector('.is-on'), [{ title: shown(t.cwd) }, { icon: 'folder', title: '在“文件”里打开这个文件夹', run: () => links.files(t.cwd) }, { icon: 'plus', title: '在这里再开一个', run: () => create(t.cwd) }, '-', { icon: 'close', title: '结束', danger: true, run: () => end(t) }]);
/** 由 main.js 接上。 */
export const links = { files() {}, dir: () => undefined };

async function show(id) {
  await loadLibrary();
  current = id;
  if (!open.has(id)) open.set(id, new Screen(id));
  open.forEach((t, i) => { t.box.hidden = i !== id; });
  drawTabs();
  setKeyboard();
  const t = open.get(id);
  t.fit();
  if (!touch || inCar()) t.focus();
  return t;
}
export async function create(cwd = links.dir(), run) {
  try {
    await loadLibrary();
    const { id } = await post('term/new', { cwd, run });
    if (!now.terms.some((t) => t.id === id)) now.terms = [...now.terms, { id, cwd: cwd ?? '', busy: null }];
    await show(id);
  } catch (e) { oops(e); }
}
async function end(t) {
  const { busy } = now.terms.find((x) => x.id === t.id) ?? {};
  if (busy && !await dialog({ title: `“${busy}”还在运行`, body: h('p.evui-muted', '结束这个终端，它也会一起停下。'), buttons: [['取消'], ['结束', true, 'danger']] })) return;
  post('term/close', { id: t.id }).catch(oops);
}

on('terms', () => {
  for (const [id, t] of open) if (now.terms.some((x) => x.id === id)) t.back(); else { t.close(); open.delete(id); }
  if (started && !now.terms.some((t) => t.id === current)) {
    current = null;
    const next = now.terms.at(-1);
    if (next && shownNow) return void show(next.id);
  }
  drawTabs();
  setKeyboard();
});

// 车机没有声音的时候，终端的连接自己也发现不了。
on('on', (yes) => { if (!yes) open.forEach((t) => t.socket.close()); });
on('lost', () => open.forEach((t) => { t.early = []; t.waiting = []; }));

/** 切到终端这一半时。有开着的就看最后一个，也许是在别的屏幕上开的；第一次来，一个也没有就开一个。 */
export async function appear(yes) {
  shownNow = yes;
  const last = now.terms.at(-1);
  if (yes && now.on && current == null && (last || !started)) {
    started = true;
    try { await (last ? show(last.id) : create()); } catch (e) { oops(e); }
  } else if (yes && current != null) { const t = open.get(current); t?.fit(); if (!touch || inCar()) t?.focus(); }
  setKeyboard();
}
/** 填进正在看的终端，不回车。 */
export async function type(text) {
  if (now.lost) return oops(new Error('和车机断开了，连上以后再试'));
  if (current == null) await create();
  const t = open.get(current);
  if (!t) return;
  if (!t.live) await new Promise((ok) => t.waiting.push(ok));
  t.term.paste(text);
  t.focus();
  return t;
}
async function run(command) {
  if (current == null || now.terms.find((t) => t.id === current)?.busy) return create(undefined, command);
  (await type(command))?.term.input('\r');
}

// ---------------------------------------------------------------- 常用命令

const READY = [
  ['系统是什么版本', 'cat /etc/customer-version /etc/os-release 2>/dev/null; uname -a'],
  ['开机多久了，忙不忙', 'uptime'],
  ['内存还剩多少', 'free -h'],
  ['各个磁盘还剩多少', 'df -h'],
  ['哪些程序最占处理器', 'top'],
  ['哪些程序最占内存', 'ps -eo pid,pmem,rss,comm --sort=-rss | head -20'],
  ['网络地址', 'ip -br addr || ifconfig'],
  ['哪些端口有程序在等', 'ss -tlnp || netstat -tlnp'],
  ['插着的 USB 设备和磁盘', 'lsblk -o NAME,SIZE,FSTYPE,LABEL,MOUNTPOINT; lsusb'],
  ['系统内核最近说了什么', 'dmesg | tail -60'],
  ['一直看着系统日志', 'tail -n 50 -f /var/log/syslog'],
];
function commands() {
  const box = h('div.commands');
  const close = panel(often, box);
  const go = (fn, c) => { close(); fn(c); };
  const row = ([title, c], i) => h('div.command', h('button.fill', { onclick: () => go(type, c) }, h('b', title || c), title && h('code', c)),
    i !== undefined && h('button.tool', { 'aria-label': '改或删', onclick: () => { close(); own(i); } }, icon('edit', 20)), h('button.tool.run', { 'aria-label': '运行', onclick: () => go(run, c) }, icon('play', 22)));
  box.append(h('div.heading', '点一下填进终端，点右边的三角直接运行'), ...kept.commands.map(row), kept.commands.length ? h('hr') : '', ...READY.map((c) => row(c)),
    h('hr'), h('button', { onclick: () => { close(); own(); } }, icon('plus'), h('span', '添加自己的命令')));
}
async function own(i) {
  const [was, wasTitle] = i === undefined ? ['', ''] : [kept.commands[i][1], kept.commands[i][0]];
  const command = h('textarea.evui-input.mono', { value: was, rows: 3, placeholder: '命令', spellcheck: false, 'aria-label': '命令' }), title = h('input.evui-input', { value: wasTitle, placeholder: '叫什么，可以不写', 'aria-label': '名字' });
  const how = await dialog({
    title: i === undefined ? '添加常用命令' : '改这个命令', body: [command, title, inCar() && h('button.evui-btn', { type: 'button', onclick: () => fromPhone(command) }, icon('phone', 22), '从手机输入')],
    buttons: [i !== undefined && ['删除', 'drop'], ['取消'], ['保存', 'save', 'primary']].filter(Boolean), check: (v) => (v === 'save' && !command.value.trim() ? '请写上命令' : null),
  });
  if (!how) return;
  const all = [...kept.commands], one = [title.value.trim(), command.value.trim()];
  if (how === 'drop') all.splice(i, 1); else if (i === undefined) all.unshift(one); else all[i] = one;
  keep({ commands: all });
  toast(how === 'drop' ? '已删除' : '已保存');
}
async function fromPhone(into) {
  try {
    const item = await evuios.share.ask({ types: ['text/plain', 'evuios/link'], title: '要输入的内容' });
    const text = item.file ? await (await fetch(item.file.url)).text() : typeof item.data === 'string' ? item.data : item.data?.url ?? '';
    into.value += text;
    into.focus();
  } catch (e) { oops(e); }
}
/** 中文和很长的内容，用车机自己的键盘或手机打。 */
async function longInput() {
  const area = h('textarea.evui-input.mono', { rows: 5, placeholder: '中文、网址、很长的命令', spellcheck: false, 'data-first': '', 'aria-label': '要输入的内容' });
  const yes = await dialog({ title: '输入一段内容', body: [area, inCar() && h('button.evui-btn', { type: 'button', onclick: () => fromPhone(area) }, icon('phone', 22), '从手机输入')], buttons: [['取消'], ['填进终端', true, 'primary']] });
  if (yes && area.value) type(area.value);
}

function moreMenu() {
  const t = open.get(current), at = SIZES.indexOf(font());
  const set = (n) => { keep({ font: { ...kept.font, [device()]: n } }); open.forEach((o) => { o.term.options.fontSize = n; o.foreign = false; o.fit(); }); };
  return [
    { icon: 'copy', title: '复制里面的内容', off: !t, run: () => copyFrom(t) },
    { icon: 'text', title: '输入一段内容', note: '中文、网址、很长的命令', off: !t, run: longInput },
    { icon: 'broom', title: '清屏', off: !t, run: () => { t.term.clear(); t.term.input('\x0c'); } },
    '-',
    { icon: 'plus', title: '字大一点', off: at === SIZES.length - 1, note: `现在是 ${font()}`, run: () => set(SIZES[at + 1]) },
    { icon: 'sort', title: '字小一点', off: at === 0, run: () => set(SIZES[at - 1]) },
    '-',
    { icon: 'close', title: '结束这个终端', danger: true, off: !t, run: () => end({ id: current }) },
  ];
}
function copyFrom(t) {
  const picked = t.term.getSelection();
  if (picked) return copyText(picked);
  const all = t.text(), pre = h('pre.text.evui-text', all);
  dialog({ title: '终端里的内容', wide: true, body: [pre], buttons: [['关闭'], ['全部复制', true, 'primary']] }).then((yes) => { if (yes) copyText(all); });
  pre.scrollTop = pre.scrollHeight;
}
