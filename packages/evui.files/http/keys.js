// 终端用的键盘：车机上是整套，手机上只有一排自带键盘没有的键。
import { h, icon } from './ui.js';

const HOLD = 380, AGAIN = 45;
const NAMES = { ctrl: 'Ctrl', alt: 'Alt', shift: 'Shift' };
/** 每个键：`[字, 按住 Shift 的字]`，或者 `{ t, w }` 加上做什么。宽度合起来每行 15。 */
const pair = (s) => [...s].map((c, i, a) => (i % 2 ? null : [c, a[i + 1]])).filter(Boolean);
const ROWS = [
  [...pair('`~1!2@3#4$5%6^7&8*9(0)-_=+'), { key: 'back', w: 2, send: '\x7f', again: true }],
  [{ t: 'Tab', w: 1.5, send: '\t' }, ...[...'qwertyuiop'], ...pair('[{]}'), { ...{ pair: ['\\', '|'] }, w: 1.5 }],
  [{ hold: 'ctrl', w: 1.75 }, ...[...'asdfghjkl'], ...pair(';:\'"'), { t: '回车', w: 2.25, send: '\r', main: true }],
  [{ hold: 'shift', w: 2.25 }, ...[...'zxcvbnm'], ...pair(',<.>/?'), { key: 'up', special: 'up', again: true }, { hold: 'shift', w: 1.75 }],
  [{ t: 'Esc', w: 1.5, send: '\x1b' }, { hold: 'alt', w: 1.5 }, { t: '', w: 6, send: ' ', again: true, label: '空格' }, { pair: ['|', '|'] }, { pair: ['~', '~'] }, { key: 'left', special: 'left', again: true }, { key: 'down', special: 'down', again: true }, { key: 'right', special: 'right', again: true }, { key: 'hide', w: 1 }],
];
const QUICK = [['停下', 'Ctrl C', '\x03'], ['结束输入', 'Ctrl D', '\x04'], ['清屏', 'Ctrl L', '\x0c'], ['找用过的命令', 'Ctrl R', '\x12'], ['到行首', 'Ctrl A', '\x01'], ['到行尾', 'Ctrl E', '\x05'], ['删掉整行', 'Ctrl U', '\x15'], ['放到后台', 'Ctrl Z', '\x1a']];
const ARROWS = { up: 'M12 19V6M6 11.500l6-6 6 6', down: 'M12 5v13M6 12.500l6 6 6-6', left: 'M19 12H6M11.500 6l-6 6 6 6', right: 'M5 12h13M12.500 6l6 6-6 6', back: 'M9 6h10a1.500 1.500 0 0 1 1.500 1.500v9A1.500 1.500 0 0 1 19 18H9l-6-6zM11.500 9.500l5 5M16.500 9.500l-5 5', hide: 'M4 5.500h16a1.500 1.500 0 0 1 1.500 1.500v6a1.500 1.500 0 0 1-1.500 1.500H4A1.500 1.500 0 0 1 2.500 13V7A1.500 1.500 0 0 1 4 5.500zM8 11.500h8M9 18l3 3 3-3' };
const sign = (name) => { const i = icon('plus', 24); i.firstChild.setAttribute('d', ARROWS[name]); return i; };

/** 按下就算，不等松手；按住会重复。 */
function pressable(e, down, again) {
  let first, next;
  const stop = () => { clearTimeout(first); clearInterval(next); e.classList.remove('is-down'); };
  e.addEventListener('pointerdown', (v) => {
    if (v.button) return;
    v.preventDefault();
    e.setPointerCapture(v.pointerId);
    e.classList.add('is-down');
    down();
    if (again) first = setTimeout(() => { next = setInterval(down, AGAIN); }, HOLD);
  });
  for (const w of ['pointerup', 'pointercancel', 'lostpointercapture']) e.addEventListener(w, stop);
  e.addEventListener('contextmenu', (v) => v.preventDefault());
  return e;
}

/** 点一下只管下一个键，连点两下一直亮着；用一只手指按住也行。 */
function holdKey(e, name, held, redraw) {
  let last = 0, used = false, was = 0;
  e.addEventListener('pointerdown', (v) => {
    v.preventDefault();
    e.setPointerCapture(v.pointerId);
    const t = performance.now();
    was = held[name];
    held[name] = was === 1 && t - last < 420 ? 2 : was ? 0 : 1;
    last = t;
    used = false;
    if (held[name] === 1) { held[name] = 3; }
    redraw();
  });
  const up = () => { if (held[name] === 3) held[name] = used || performance.now() - last > 600 ? 0 : 1; redraw(); };
  e.addEventListener('pointerup', up);
  e.addEventListener('pointercancel', up);
  e.addEventListener('contextmenu', (v) => v.preventDefault());
  return () => { used = true; };
}

export function board(box, { held, press, special, hide, phone }) {
  const caps = [], used = [];
  const draw = () => {
    const up = held.shift > 0;
    for (const c of caps) c(up);
  };
  const tap = (text) => { used.forEach((f) => f()); press(text); if (held.shift === 1) held.shift = 0; draw(); };
  function key(k) {
    const two = Array.isArray(k) ? k : k.pair ?? (typeof k === 'string' ? [k, k.toUpperCase()] : null);
    const e = h('button.key', { type: 'button', tabIndex: -1, style: `--w:${k.w ?? 1}`, 'aria-label': k.label ?? k.t ?? k.key ?? NAMES[k.hold] ?? two?.[0] });
    if (two) {
      const letter = typeof k === 'string', main = h('b'), small = h('small', letter || two[0] === two[1] ? '' : two[1]);
      e.append(main, small);
      caps.push((up) => { main.textContent = two[up ? 1 : 0]; small.hidden = up; });
      return pressable(e, () => tap(two[held.shift ? 1 : 0]), true);
    }
    e.classList.add('is-side');
    if (k.hold) {
      e.append(h('b', NAMES[k.hold]));
      caps.push(() => { e.classList.toggle('is-held', held[k.hold] > 0); e.classList.toggle('is-locked', held[k.hold] === 2); });
      used.push(holdKey(e, k.hold, held, draw));
      return e;
    }
    if (k.main) e.classList.add('is-main');
    if (k.send === ' ') e.classList.remove('is-side');
    e.append(k.key ? sign(k.key) : h('b', k.t));
    if (k.key === 'hide') { e.onclick = hide; return e; }
    return pressable(e, () => (k.special ? (used.forEach((f) => f()), special(k.special)) : tap(k.send)), k.again);
  }
  const quick = h('div.quick',
    QUICK.map(([title, k, send]) => pressable(h('button', { type: 'button', tabIndex: -1 }, h('b', title), h('small', k)), () => press(send))),
    pressable(h('button', { type: 'button', tabIndex: -1 }, h('b', '往上翻')), () => special('pgup'), true),
    pressable(h('button', { type: 'button', tabIndex: -1 }, h('b', '往下翻')), () => special('pgdn'), true),
    h('button', { type: 'button', tabIndex: -1, onclick: phone }, h('b', '中文和长内容')),
    h('button.hide-kb', { type: 'button', tabIndex: -1, 'aria-label': '收起键盘', onclick: hide }, sign('hide'), h('b', '收起键盘')));
  box.replaceChildren(h('div.board', quick, ROWS.map((r) => h('div.keyrow', r.map(key)))));
  draw();
  return { draw };
}

export function strip({ held, press, special, raise }) {
  const draws = [];
  const draw = () => draws.forEach((f) => f());
  const one = (t, run, again) => pressable(h('button', { type: 'button', tabIndex: -1 }, t), run, again);
  const hold = (name) => { const e = h('button', { type: 'button', tabIndex: -1 }, NAMES[name]); draws.push(() => { e.classList.toggle('is-held', held[name] > 0); e.classList.toggle('is-locked', held[name] === 2); }); holdKey(e, name, held, draw); return e; };
  const box = h('div.strip', h('button', { type: 'button', tabIndex: -1, 'aria-label': '打开手机的键盘', onclick: raise }, icon('keys', 22)), one('Esc', () => press('\x1b')), one('Tab', () => press('\t')), hold('ctrl'), hold('alt'), ...['left', 'down', 'up', 'right'].map((a) => one(sign(a), () => special(a), true)), ...['/', '|', '-', '~', '^C'].map((c) => one(c, () => press(c === '^C' ? '\x03' : c), c !== '^C')));
  return { box, draw };
}
