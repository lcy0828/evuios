// 小零件：建元素、图标、菜单、弹窗和提示。

/** `h('button.primary', { onclick }, '文字', 子元素)` */
export function h(tag, props, ...kids) {
  const [name, ...classes] = tag.split('.');
  const e = document.createElement(name || 'div');
  if (classes.length) e.className = classes.join(' ');
  if (props?.nodeType || typeof props !== 'object' || Array.isArray(props)) kids.unshift(props);
  else for (const [k, v] of Object.entries(props ?? {})) {
    if (k.startsWith('data-') || k.startsWith('aria-') || k === 'role') { if (v != null) e.setAttribute(k, v); }
    else if (k === 'style') e.style.cssText = v;
    else if (v !== undefined) e[k] = v;
  }
  e.append(...kids.flat(9).filter((k) => k != null && k !== false && k !== undefined));
  return e;
}

// ---------------------------------------------------------------- 手指

let pressed = null, lift, after, limit;
/** 手指按着时不能换掉下面的东西，换了这一下就点空了。等手指离开、点的事也做完。 */
export const still = () => pressed ?? Promise.resolve();
const left = () => { clearTimeout(after); clearTimeout(limit); pressed = null; lift(); };
addEventListener('pointerdown', (e) => {
  // 打字和这个没有关系。
  if (e.target.closest?.('#keys, .screen')) return;
  clearTimeout(after);
  if (pressed) return;
  pressed = new Promise((ok) => { lift = ok; });
  limit = setTimeout(left, 1500);
}, true);
for (const e of ['pointerup', 'pointercancel']) addEventListener(e, () => { if (pressed) { clearTimeout(after); after = setTimeout(left, 80); } }, true);

// ---------------------------------------------------------------- 图标

const LINES = {
  back: 'M15 5l-7 7 7 7', next: 'M9 5l7 7-7 7', up: 'M12 19V6M6 11.500l6-6 6 6', down: 'M7 10l5 5 5-5', close: 'M6 6l12 12M18 6L6 18', check: 'M5 12.500l4.500 4.500L19 7.500', plus: 'M12 5v14M5 12h14',
  search: 'M11 18.500a7.500 7.500 0 1 0 0-15 7.500 7.500 0 0 0 0 15zM16.500 16.500L21 21', menu: 'M4 7h16M4 12h16M4 17h16', refresh: 'M19.500 8A8 8 0 1 0 20 13M20 4v4.500h-4.500',
  folder: 'M3.500 7.500a2 2 0 0 1 2-2h3.700a2 2 0 0 1 1.500.7l1.100 1.300h6.700a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z', newfolder: 'M3.500 7.500a2 2 0 0 1 2-2h3.700a2 2 0 0 1 1.500.7l1.100 1.300h6.700a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2zM12 10.800v5M9.500 13.300h5',
  file: 'M7 3.500h6.500L18.500 8.500V18.500a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2zM13.500 3.500v5h5', newfile: 'M7 3.500h6.500L18.500 8.500V18.500a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2zM13.500 3.500v5h5M12 12v5M9.500 14.500h5',
  copy: 'M9 9.500a1.500 1.500 0 0 1 1.500-1.500h8A1.500 1.500 0 0 1 20 9.500v9a1.500 1.500 0 0 1-1.500 1.500h-8A1.500 1.500 0 0 1 9 18.500zM15.500 8V5.500A1.500 1.500 0 0 0 14 4H5.500A1.500 1.500 0 0 0 4 5.500V14a1.500 1.500 0 0 0 1.500 1.500H9',
  move: 'M3.500 17V7.500a2 2 0 0 1 2-2h3.700a2 2 0 0 1 1.500.7l1.100 1.300h6.700a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2zM8.500 13.300h7M13 10.800l2.500 2.500-2.500 2.500', rename: 'M4 20h4L19 9a2.100 2.100 0 0 0-3-3L5 17zM14.500 7.500l3 3', trash: 'M4.500 7h15M9.500 7V4.500h5V7M6.500 7l.8 11.600A1.500 1.500 0 0 0 8.800 20h6.400a1.500 1.500 0 0 0 1.500-1.400L17.500 7M10 11v5M14 11v5',
  zip: 'M6 3.500h12a1.500 1.500 0 0 1 1.500 1.500v14a1.500 1.500 0 0 1-1.500 1.500H6A1.500 1.500 0 0 1 4.500 19V5A1.500 1.500 0 0 1 6 3.500zM12 3.500v2M12 8v2M12 12.500v1.500M10.700 14h2.600v3.500h-2.600z', info: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 11v5.500M12 7.600v.1', star: 'M12 3.800l2.500 5.200 5.700.8-4.100 4 1 5.700-5.100-2.700-5.100 2.700 1-5.700-4.100-4 5.700-.8z',
  phone: 'M8 3h8a1.500 1.500 0 0 1 1.500 1.500v15A1.500 1.500 0 0 1 16 21H8a1.500 1.500 0 0 1-1.500-1.500v-15A1.500 1.500 0 0 1 8 3zM10.500 18h3', download: 'M12 4v11M7 10.500l5 5 5-5M5 20h14', upload: 'M12 16V5M7 9.500l5-5 5 5M5 20h14', terminal: 'M5 7l5 5-5 5M12.500 17.500H19', edit: 'M4 20h4L19 9a2.100 2.100 0 0 0-3-3L5 17z',
  sort: 'M7 5v14M4 16l3 3 3-3M13 7h7M13 12h5M13 17h3', eye: 'M2.500 12S6 5.500 12 5.500 21.500 12 21.500 12 18 18.500 12 18.500 2.500 12 2.500 12zM12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z', chart: 'M12 3.500a8.500 8.500 0 1 0 8.500 8.500H12z M15.500 3.800a8.500 8.500 0 0 1 4.700 4.700h-4.700z', select: 'M4 6.500l1.500 1.500L8 5M4 12.500L5.500 14 8 11M4 18.500L5.500 20 8 17M12 7h8M12 13h8M12 19h8', go: 'M5 12h13M12.500 6l6 6-6 6',
  usb: 'M8 9V4h8v5M6.500 9h11v8.500a3 3 0 0 1-3 3h-5a3 3 0 0 1-3-3zM10.500 6.300v.1M13.500 6.300v.1', disk: 'M4 14.500l2.300-8.200A1.800 1.800 0 0 1 8 5h8a1.800 1.800 0 0 1 1.700 1.300L20 14.500M4 14.500h16V18a1.500 1.500 0 0 1-1.500 1.500h-13A1.500 1.500 0 0 1 4 18zM16.500 17v.1M13.500 17v.1', apps: 'M5 5h5.500v5.500H5zM13.500 5H19v5.500h-5.500zM5 13.500h5.500V19H5zM13.500 13.500H19V19h-5.500z', home: 'M4 11.500L12 4.500l8 7M6.500 10v8.500a1 1 0 0 0 1 1h9a1 1 0 0 0 1-1V10',
  temp: 'M12 20.500a8.500 8.500 0 1 0 0-17 8.500 8.500 0 0 0 0 17zM12 7.500V12l3 2', log: 'M5 6h14M5 10.500h14M5 15h9M5 19.500h6', system: 'M7 7h10v10H7zM10 3.500V7M14 3.500V7M10 17v3.500M14 17v3.500M3.500 10H7M3.500 14H7M17 10h3.500M17 14h3.500', keys: 'M4 6.500h16a1.500 1.500 0 0 1 1.500 1.500v8a1.500 1.500 0 0 1-1.500 1.500H4A1.500 1.500 0 0 1 2.500 16V8A1.500 1.500 0 0 1 4 6.500zM6.500 10.200v.1M10 10.200v.1M14 10.200v.1M17.500 10.200v.1M8 14h8',
  play: 'M8 5.500v13l10.500-6.500z', stop: 'M7 7h10v10H7z', text: 'M5 6.500V5h14v1.500M12 5v14M9 19h6', book: 'M5 4.500h11a2 2 0 0 1 2 2v13H7a2 2 0 0 1-2-2zM5 17.500a2 2 0 0 1 2-2h11M9 8.500h5', broom: 'M14 4l-3 8M7 12h9l1.500 8H5.500zM9 20v-3M13 20v-3', back2: 'M9 6L4 11l5 5M4 11h10a5.500 5.500 0 0 1 0 11h-2', link: 'M10 14a4 4 0 0 0 5.700 0l3-3A4 4 0 0 0 13 5.300l-1 1M14 10a4 4 0 0 0-5.700 0l-3 3A4 4 0 0 0 11 18.700l1-1', wrap: 'M4 6h16M4 12h13a3 3 0 0 1 0 6h-4M15 15.500L12.500 18l2.500 2.500M4 18h5', big: 'M9 4H4v5M15 4h5v5M9 20H4v-5M15 20h5v-5',
};
export function icon(name, size = 24) {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  s.setAttribute('viewBox', '0 0 24 24');
  s.setAttribute('width', size);
  s.setAttribute('height', size);
  s.setAttribute('class', 'i');
  s.innerHTML = name === 'more' ? '<circle cx="12" cy="5.500" r="1.900" fill="currentColor" stroke="none"/><circle cx="12" cy="12" r="1.900" fill="currentColor" stroke="none"/><circle cx="12" cy="18.500" r="1.900" fill="currentColor" stroke="none"/>' : `<path d="${LINES[name]}"/>`;
  return s;
}

const page = (color, glyph) => `<path d="M9 3h12.500L30 11.500V30a3 3 0 0 1-3 3H9a3 3 0 0 1-3-3V6a3 3 0 0 1 3-3z" fill="${color}"/><path d="M21.500 3L30 11.500h-6a2.500 2.500 0 0 1-2.500-2.500z" fill="#fff" fill-opacity=".45"/>${glyph}`;
const line = 'fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"';
const DRAWN = {
  dir: '<path d="M3 9.500A3.500 3.500 0 0 1 6.500 6h7a3 3 0 0 1 2.300 1.100l1.900 2.300h11.800A3.500 3.500 0 0 1 33 12.900v14.600a3.500 3.500 0 0 1-3.500 3.500h-23A3.500 3.500 0 0 1 3 27.500z" fill="#e8962e"/><path d="M3 15.500A2.500 2.500 0 0 1 5.500 13h25a2.500 2.500 0 0 1 2.500 2.500v12a3.500 3.500 0 0 1-3.500 3.500h-23A3.500 3.500 0 0 1 3 27.500z" fill="#fbbd52"/>',
  image: page('#1f9d72', `<circle cx="13" cy="17" r="2" fill="#fff"/><path d="M9.500 27l5.500-6 3.500 3.500 3-3.500 5 6z" fill="#fff"/>`),
  video: page('#7a5af0', '<path d="M14.500 16.500v10l8.500-5z" fill="#fff"/>'),
  audio: page('#e0457f', `<path d="M15 26V17.500l8-1.800v8.300" ${line}/><circle cx="13" cy="26" r="2.300" fill="#fff"/><circle cx="21" cy="24.200" r="2.300" fill="#fff"/>`),
  text: page('#71809a', `<path d="M11.500 17h13M11.500 21.500h13M11.500 26h8" ${line}/>`),
  code: page('#3178d4', `<path d="M14.500 17.500L10.500 21.500l4 4M21.500 17.500l4 4-4 4" ${line}/>`),
  zip: page('#a8713a', '<path d="M16.500 12h3v2.500h-3zM16.500 17h3v2.500h-3z" fill="#fff"/><path d="M15.500 21.500h5V27a1.500 1.500 0 0 1-1.500 1.500h-2a1.500 1.500 0 0 1-1.500-1.500z" fill="#fff"/>'),
  program: page('#3d4657', `<path d="M11.500 17.500l4 4-4 4M18.500 26h6" ${line}/>`),
  other: page('#93a0b3', ''),
};
/** 列表里的彩色图标。`link` 是链接，右下角多一个箭头。 */
export function drawn(kind, link) {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  s.setAttribute('viewBox', '0 0 36 36');
  s.setAttribute('class', 'd');
  s.innerHTML = (DRAWN[kind] ?? DRAWN.other) + (link ? '<circle cx="28" cy="28" r="7.500" fill="#fff"/><path d="M25 31l6-6M26.500 25H31v4.500" fill="none" stroke="#334155" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>' : '');
  return s;
}

// ---------------------------------------------------------------- 文字

export function size(n) {
  let unit = 0;
  while (n >= 1000 && unit < 4) { n /= 1024; unit++; }
  return `${n.toFixed(unit && n < 100 ? 1 : 0)} ${['B', 'KB', 'MB', 'GB', 'TB'][unit]}`;
}
const two = (n) => String(n).padStart(2, '0');
export function when(ms, long) {
  const d = new Date(ms), now = new Date(), clock = `${two(d.getHours())}:${two(d.getMinutes())}`;
  if (long) return `${d.getFullYear()} 年 ${d.getMonth() + 1} 月 ${d.getDate()} 日 ${clock}:${two(d.getSeconds())}`;
  const days = Math.round((new Date(now).setHours(0, 0, 0, 0) - new Date(ms).setHours(0, 0, 0, 0)) / 864e5);
  if (days === 0) return `今天 ${clock}`;
  if (days === 1) return `昨天 ${clock}`;
  if (d.getFullYear() === now.getFullYear()) return `${d.getMonth() + 1} 月 ${d.getDate()} 日 ${clock}`;
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
}

// ---------------------------------------------------------------- 浮在上面的

const narrow = () => innerWidth <= 700;
/** 打开着的，最上面的在最后。按 Esc 关掉它。 */
const over = [];
addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' || !over.length) return;
  e.preventDefault();
  e.stopPropagation();
  over.at(-1)();
}, true);
export const isCovered = () => over.length > 0;

export function cover(kind, box, closed) {
  const veil = h(`div.veil.${kind}`, { onpointerdown: (e) => { if (e.target === veil) { e.preventDefault(); close(); } }, oncontextmenu: (e) => { if (e.target === veil) { e.preventDefault(); close(); } } }, box);
  const before = document.activeElement;
  function close(v) {
    if (!veil.isConnected) return;
    over.splice(over.indexOf(close), 1);
    veil.remove();
    if (before?.isConnected && before !== document.body) before.focus({ preventScroll: true });
    closed?.(v);
  }
  over.push(close);
  document.body.append(veil);
  return close;
}

/** `at` 是元素或者 `{x, y}`。`items` 里的 `'-'` 是分隔线，空的跳过，`{ title }` 没有 `run` 的是小标题。 */
export function menu(at, items) {
  const box = h('div.menu', { role: 'menu' });
  const close = cover('for-menu', box);
  let item = false, line = false;
  for (const i of items) {
    if (!i) continue;
    if (i === '-') { line = item; continue; }
    if (line) box.append(h('hr'));
    line = false;
    item = !!i.run;
    if (!item) box.append(h('div.heading', i.title));
    else box.append(h(`button${i.danger ? '.danger' : ''}`, { role: 'menuitem', disabled: !!i.off, onclick: () => { close(); i.run(); } },
      i.icon && icon(i.icon), h('span', i.title, i.note && h('small', i.note)), i.on && icon('check', 22)));
  }
  put(box, at);
}

/** 自己排版的一块，放在 `at` 旁边，手机上从下面出来。返回关掉它的函数。 */
export function panel(at, box, closed) {
  box.classList.add('menu', 'panel');
  const close = cover('for-menu', box, closed);
  put(box, at);
  return close;
}

function put(box, at) {
  if (narrow()) return box.classList.add('sheet');
  const r = at.getBoundingClientRect?.() ?? { left: at.x, right: at.x, top: at.y, bottom: at.y };
  const { offsetWidth: w, offsetHeight: tall } = box;
  const left = r.left + w > innerWidth - 12 ? Math.max(12, r.right - w) : r.left;
  const below = innerHeight - r.bottom - 12, above = r.top - 12;
  const down = tall <= below || below >= above;
  box.style.maxHeight = `${down ? below : above}px`;
  box.style.left = `${left}px`;
  box.style[down ? 'top' : 'bottom'] = `${down ? r.bottom + 6 : innerHeight - r.top + 6}px`;
}

/**
 * 弹窗。`buttons` 是 `[文字, 值, 样子]`，返回点了哪个的值，点外面返回 undefined。
 * `check(值)` 返回一句话时不关，并把这句话显示出来。
 */
export function dialog({ title, body = [], buttons, check, wide }) {
  return new Promise((done) => {
    const bad = h('p.bad', { hidden: true });
    const row = h('div.buttons', buttons.map(([text, value, look]) => h(`button.evui-btn${look ? `.evui-btn-${look}` : ''}`, {
      type: 'button',
      onclick: async (e) => {
        const all = row.querySelectorAll('button');
        all.forEach((b) => { b.disabled = true; });
        const why = value !== undefined && check ? await check(value) : null;
        all.forEach((b) => { b.disabled = false; });
        bad.hidden = !why;
        if (why) bad.textContent = why; else close(value);
      },
    }, text)));
    const box = h(`form.dialog${wide ? '.wide' : ''}`, { role: 'dialog', 'aria-label': title, onsubmit: (e) => { e.preventDefault(); row.querySelector('.evui-btn-primary, .evui-btn-danger')?.click(); } }, h('h2', title), body, bad, row);
    const close = cover('for-dialog', box, done);
    box.querySelector('[data-first]')?.focus();
  });
}

/** 问一个名字。`check` 做完要做的事，没有做成就返回原因。`stem` 只选中扩展名前面的部分。 */
export async function askName({ title, value = '', ok = '好', check, stem, hint }) {
  const input = h('input.evui-input', { value, 'data-first': '', autocomplete: 'off', spellcheck: false, 'aria-label': title });
  const answer = dialog({ title, body: [input, hint && h('p.evui-muted', hint)], buttons: [['取消'], [ok, true, 'primary']], check: () => check(input.value) });
  const dot = stem ? value.lastIndexOf('.') : -1;
  input.setSelectionRange(0, dot > 0 ? dot : value.length);
  return answer;
}

let told;
/** 屏幕下方的一句话。`action` 是 `[文字, 做什么]`。 */
export function toast(text, { action, bad, long } = {}) {
  told?.remove();
  const t = told = h(`div.toast${bad ? '.is-bad' : ''}`, { role: 'status' }, h('span', text), action && h('button', { onclick: () => { t.remove(); action[1](); } }, action[0]));
  document.body.append(t);
  setTimeout(() => { t.classList.add('gone'); setTimeout(() => t.remove(), 250); }, long || action || bad ? 7000 : 2600);
}
export const oops = (e) => { if (e && e.name !== 'AbortError' && e.code !== 'cancelled_by_owner') toast(e.message, { bad: true }); };
