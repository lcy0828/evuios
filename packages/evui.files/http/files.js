// 文件这一半：左边是位置，中间是列表，右边是正在看的那一个。
import { get, join, keep, kept, lines, nameOf, now, on, parent, placeOf, post, quote, raw, shown, upload, watch } from './api.js';
import { askName, dialog, drawn, h, icon, isCovered, menu, oops, size, still, toast, when } from './ui.js';
import { kindOf, mode, typeOf } from './kinds.js';
import { list } from './list.js';
import { act, local } from './jobs.js';
import { canLeave, close as closeLook, edit, look, looking } from './look.js';

const root = h('div.desk');
document.getElementById('files').append(root);
const inCar = () => evuios.app.inCar;
const TRASH = 'trash:';
const order = new Intl.Collator('zh-CN', { numeric: true, sensitivity: 'base' });
/** 打开终端、把字填进终端，由 main.js 接上。 */
export const links = { terminal() {}, type() {}, hasTerminal: () => false };

let path = '', from = null, entries = [], view = [];
/** 选中的，按名字。`picking` 时每行前面有圆圈。 */
let picked = new Set(), picking = false;
/** 等着放下的：要复制或移动的 `{ kind, paths, dir }`，或者别处交来的 `{ item, name }`。 */
let held = null;
/** 别的应用在等一个文件，见 `share.request`。 */
let wanted = null;
/** 每个文件夹多大，算过才有。 */
let sizes = null, counting = null;
let finding = null, past = [], ahead = [], loading = 0, opening = 0, missed = false;

// ---------------------------------------------------------------- 骨架

const places = h('nav.places', { 'aria-label': '位置' });
// 路径太长时左边淡出，看得出前面还有。
const crumbs = h('div.crumbs', { onscroll: () => crumbs.classList.toggle('is-cut', crumbs.scrollLeft > 4) });
const find = h('input.evui-input.find', { type: 'search', placeholder: '在这里面找', hidden: true, spellcheck: false, autocomplete: 'off', 'aria-label': '在这个文件夹里找' });
const tool = (i, title, onclick) => h('button.tool', { 'aria-label': title, title, onclick }, icon(i));
const drawer = tool('menu', '位置', () => root.classList.toggle('is-open'));
drawer.classList.add('drawer');
const back = tool('back', '后退', () => goBack());
const search = tool('search', '查找', () => (finding ? stopFinding() : startFinding()));
const add = tool('plus', '新建', () => menu(add, addMenu()));
const more = tool('more', '更多', () => menu(more, folderMenu()));
const note = h('div.note', { hidden: true });
const cols = h('div.cols');
const rows = list((e) => row(e), () => path);
const empty = h('div.empty', { hidden: true });
const bottom = h('div.bottom', { hidden: true });
const browse = h('div.browse.card', h('div.bar', drawer, back, crumbs, find, search, add, more), note, cols, rows.box, empty, bottom);
root.append(places, h('div.shade', { onclick: () => root.classList.remove('is-open') }), browse, look);

// ---------------------------------------------------------------- 位置

const ICONS = { usb: 'usb', disk: 'disk', apps: 'apps', home: 'home', temp: 'temp', log: 'log', system: 'system' };
function drawPlaces() {
  const here = path === TRASH ? null : placeOf(path);
  const one = (i, name, p, { under, bar, on: is, star } = {}) => {
    const b = h(`button.place${is ? '.is-on' : ''}`, { onclick: () => { root.classList.remove('is-open'); go(p); } },
      icon(i), h('span', h('b', name), under && h('small', under), bar != null && h('i.bar-of', h('i', { style: `width:${bar * 100}%` }))));
    if (star) b.oncontextmenu = (e) => { e.preventDefault(); menu({ x: e.clientX, y: e.clientY }, [{ icon: 'close', title: '取消收藏', run: () => toggleStar(p) }]); };
    return b;
  };
  const star = kept.stars.includes(path);
  const drive = (p) => (p.total ? { under: `${p.ro ? '只读 · ' : ''}还剩 ${size(p.free)}`, bar: 1 - p.free / p.total } : {});
  const all = now.places.map((p) => one(ICONS[p.kind], p.name, p.path, { on: !star && here === p, ...(['usb', 'disk'].includes(p.kind) ? drive(p) : {}) }));
  if (!now.places.some((p) => p.kind === 'usb')) all.unshift(h('div.place.is-off', icon('usb'), h('span', h('b', 'U 盘'), h('small', '没有插上'))));
  places.replaceChildren(...all, one('trash', '回收站', TRASH, { on: path === TRASH }),
    ...(kept.stars.length ? [h('h3', '收藏'), ...kept.stars.map((p) => one('star', shown(nameOf(p)), p, { on: p === path, star: true, under: shown(parent(p)) }))] : []));
}
function toggleStar(p) {
  const has = kept.stars.includes(p);
  keep({ stars: has ? kept.stars.filter((s) => s !== p) : [...kept.stars, p] });
  drawPlaces();
  toast(has ? '已取消收藏' : '已收藏，在左边“位置”里');
}

// ---------------------------------------------------------------- 去哪里

/** 打开一个文件夹。`focus` 是要指给人看的名字，`how` 是 `back`，或者 `first`：打不开就算了。 */
export async function go(p, options = {}) {
  if (!canLeave()) return false;
  const turn = opening = ++loading;
  const done = await load(p, options, turn);
  if (opening === turn) {
    opening = 0;
    if (!done && missed) again();
    missed = false;
  }
  return done;
}
/** 重新读一遍现在的文件夹。正在打开别的文件夹时不读，免得把那边打断了。 */
export async function again() {
  if (!path || !canLeave()) return false;
  if (opening) { missed = true; return false; }
  return load(path, { how: 'again' }, ++loading);
}
async function load(p, { focus, how }, turn) {
  let got;
  try {
    got = p === TRASH ? await get('trash') : await get('list', { path: p });
  } catch (e) {
    if (turn !== loading) return false;
    // 正在看的文件夹没有了，退到还在的那一层。
    if (how === 'again' && e.code === 'not_found' && p !== '/') return go(parent(p), { how: 'back' });
    if (how !== 'first') oops(e.code === 'not_found' ? new Error(`“${shown(nameOf(p))}”已经不在了`) : e);
    return false;
  }
  const same = how === 'again' && p === path;
  if (same) await still();
  if (turn !== loading) return false;
  if (!same) {
    if (how !== 'back' && path) { past.push({ path, top: rows.top() }); ahead = []; }
    stopFinding(true);
    stopCounting();
    picked = new Set();
    picking = false;
    sizes = null;
    closeLook();
  }
  path = p;
  from = got;
  entries = p === TRASH ? got.kept.map((k) => ({ ...k.entry, name: k.path, title: k.entry.name, was: k.from, deleted: k.at, it: k.it })) : got.entries;
  if (same) picked = new Set([...picked].filter((n) => entries.some((e) => e.name === n)));
  if (!same) keep({ last: p });
  watch(p === TRASH ? [] : [[p, got.mark]]);
  drawAll(same ? undefined : 0);
  if (focus) point(focus);
  return true;
}
export const here = () => (path === TRASH ? now.hello?.home : path);

function point(name) {
  const e = view.find((v) => v.name === name);
  if (!e) return;
  rows.see(e);
  const r = rows.row(e);
  r?.classList.add('is-new');
  setTimeout(() => r?.classList.remove('is-new'), 1600);
}
async function goBack() {
  if (finding) return stopFinding();
  const last = past.pop();
  const to = last?.path ?? parent(path);
  const child = nameOf(path);
  if (!await go(to, { how: 'back' })) return;
  if (last) rows.set(view, last.top); else point(child);
}

// ---------------------------------------------------------------- 画出来

function drawAll(top) {
  drawPlaces();
  drawBar();
  drawRows(top);
  drawBottom();
}

function drawBar() {
  const trash = path === TRASH, place = trash ? null : placeOf(path);
  const crumb = (text, p, last) => h(`button.crumb${last ? '.is-last' : ''}`, { onclick: () => (last ? menu(crumbs.lastChild, hereMenu()) : go(p)) }, text);
  const parts = [];
  if (trash) parts.push(h('b.crumb.is-last', '回收站'));
  else {
    const rest = path.slice(place.path.length).split('/').filter(Boolean);
    parts.push(crumb(place.name, place.path, !rest.length));
    let at = place.path;
    rest.forEach((name, i) => { at = join(at, name); parts.push(h('span.sep', '›'), crumb(shown(name), at, i === rest.length - 1)); });
  }
  crumbs.replaceChildren(...parts);
  crumbs.scrollLeft = 1e6;
  back.disabled = !past.length && (trash || path === '/');
  add.hidden = search.hidden = trash;
  add.disabled = !!from.locked;
  note.hidden = trash ? !entries.length : !from.locked;
  note.replaceChildren(...(trash
    ? [h('span', `放在这里的东西 ${from.days} 天后自动删除`), h('button', { onclick: () => destroy(entries.map((e) => e.name), '要清空回收站吗？', '清空') }, '清空')]
    : [h('span', `只能看，不能改：${from.locked}`)]));
}
const hereMenu = () => [
  { icon: 'copy', title: '复制这个位置', note: shown(path), run: () => copyText(path) },
  { icon: 'go', title: '前往…', run: goTo },
  { icon: 'star', title: kept.stars.includes(path) ? '取消收藏' : '收藏这个文件夹', run: () => toggleStar(path) },
  links.hasTerminal() && { icon: 'terminal', title: '在这里打开终端', run: () => links.terminal(path) },
];
export async function copyText(text) {
  try { await navigator.clipboard.writeText(text); } catch {
    const t = h('textarea', { value: text, style: 'position:fixed;opacity:0' });
    document.body.append(t);
    t.select();
    const ok = document.execCommand('copy');
    t.remove();
    if (!ok) return toast('这里不能复制，请自己选中文字', { bad: true });
  }
  toast('已复制');
}
const goTo = () => askName({
  title: '去哪个文件夹？', value: path === TRASH ? '/' : path, ok: '前往', hint: '从 / 开始写，~ 是主目录',
  check: async (v) => {
    try {
      const i = await get('info', { path: v });
      const p = i.path, dir = i.entry.kind === 'dir';
      await go(dir ? p : parent(p), { focus: dir ? undefined : nameOf(p) });
      if (!dir) show(view.find((e) => e.name === nameOf(p)));
    } catch (e) { return e.message; }
  },
});

const sizeOf = (e) => (e.kind === 'dir' ? sizes?.get(e.name)?.size ?? -1 : e.size);
function arrange() {
  const seen = kept.hidden || path === TRASH ? entries : entries.filter((e) => !e.name.startsWith('.'));
  if (path === TRASH) return seen;
  const by = { name: () => 0, size: (a, b) => sizeOf(a) - sizeOf(b), at: (a, b) => a.at - b.at }[kept.sort];
  const turn = kept.down ? -1 : 1;
  const top = (e) => (e.kind === 'dir' && !(kept.sort === 'size' && sizes) ? 0 : 1);
  return [...seen].sort((a, b) => top(a) - top(b) || turn * by(a, b) || (kept.sort === 'name' ? turn : 1) * order.compare(a.name, b.name));
}

function drawRows(top) {
  if (finding) return;
  view = arrange();
  cols.hidden = path === TRASH && !view.length;
  const col = (key, title) => h(`button.${key}`, {
    onclick: () => { keep(kept.sort === key ? { down: !kept.down } : { sort: key, down: key !== 'name' }); drawRows(0); },
    'aria-sort': kept.sort === key ? (kept.down ? 'descending' : 'ascending') : 'none',
  }, title, kept.sort === key && h(`i.arrow${kept.down ? '.is-down' : ''}`, icon('up', 16)));
  cols.replaceChildren(...(path === TRASH ? [h('span.name', '名称'), h('span.size', '大小'), h('span.at', '删除时间')] : [col('name', '名称'), col('size', '大小'), col('at', '修改时间')]), h('span.end'));
  cols.classList.toggle('is-picking', picking);
  rows.box.classList.toggle('is-two', path === TRASH);
  rows.set(view, top);
  const hidden = entries.length - view.length;
  empty.hidden = view.length > 0;
  rows.box.hidden = !view.length;
  empty.replaceChildren(...(path === TRASH ? [icon('trash', 52), h('p', '回收站是空的')] : [icon('folder', 52), h('p', hidden ? `这里只有 ${hidden} 个隐藏的文件` : '这个文件夹是空的'),
    hidden ? h('button.evui-btn', { onclick: () => { keep({ hidden: true }); drawRows(0); } }, '显示出来') : !from.locked && inCar() && h('button.evui-btn', { onclick: receive }, icon('phone'), '从手机放进来')].filter(Boolean)));
}

/** 回收站里的 `name` 是它在回收站的位置，`title` 才是名字。 */
const kindIn = (e) => kindOf(e.title ? { ...e, name: e.title } : e);
function row(e) {
  const kind = kindIn(e), on = picked.has(e.name), trash = path === TRASH;
  const many = sizes?.get(e.name);
  const weight = e.kind === 'dir' ? (many ? `${size(many.size)}${many.sure ? '' : '…'}` : counting ? '…' : '') : e.kind === 'file' ? size(e.size) : '';
  const time = when(trash ? e.deleted : e.at);
  const where = trash ? `原来在 ${shown(e.was)}` : finding && e.in !== path ? shown(e.in.slice(path === '/' ? 1 : path.length + 1)) : '';
  const r = h(`div.row${on ? '.is-picked' : ''}${looking() === full(e) ? '.is-on' : ''}${e.name.startsWith('.') || (wanted && e.kind !== 'dir' && !fits(e)) ? '.is-hidden' : ''}`, { role: 'button', tabIndex: -1 },
    picking && h('i.pick', icon('check', 18)), drawn(kind.icon, e.to != null),
    h('span.name', h('b', shown(e.title ?? e.name)), h('small', where && h('span.where', where), h('span.sum', [weight, time].filter(Boolean).join(' · ')))),
    h('span.size', weight), h('span.at', time),
    h('button.more', { 'aria-label': '更多', tabIndex: -1, onclick: (v) => { v.stopPropagation(); menu(v.currentTarget, itemMenu(e)); } }, icon('more')));
  touch(r, e);
  return r;
}
const full = (e) => (path === TRASH ? e.name : finding ? join(e.in, e.name) : join(path, e.name));

/** 点一下打开，长按进入多选；鼠标可以用 Ctrl、Shift 和右键。 */
function touch(r, e) {
  let timer, held_at, long = false;
  const stop = () => clearTimeout(timer);
  r.onpointerdown = (v) => {
    long = false;
    if (v.pointerType === 'mouse' || finding) return;
    held_at = [v.clientX, v.clientY];
    timer = setTimeout(() => { long = true; pick(e, true); }, 480);
  };
  r.onpointermove = (v) => { if (held_at && Math.hypot(v.clientX - held_at[0], v.clientY - held_at[1]) > 12) stop(); };
  r.onpointerup = r.onpointercancel = r.onpointerleave = stop;
  r.oncontextmenu = (v) => {
    v.preventDefault();
    if (v.pointerType === 'mouse' || v.pointerType === undefined) menu({ x: v.clientX, y: v.clientY }, picked.has(e.name) && picked.size > 1 ? manyMenu() : itemMenu(e));
  };
  r.onclick = (v) => {
    if (long) return;
    if (v.shiftKey && !finding) return pickTo(e);
    if ((v.metaKey || v.ctrlKey) && !finding) return pick(e, !picked.has(e.name));
    if (picking) return pick(e, !picked.has(e.name));
    if (path === TRASH) return menu(r.querySelector('.more'), itemMenu(e));
    if (finding) return found(e);
    if (e.kind === 'dir') go(full(e)); else show(e);
  };
}
function show(e) {
  if (!e || !canLeave()) return;
  const files = view.filter((v) => kindOf(v).shown === kindOf(e).shown);
  look.open(full(e), e, {
    menu: () => itemMenu(e, true),
    send: () => send([full(e)]),
    unpack: () => act({ kind: 'unpack', paths: [full(e)], to: path }),
    choose: wanted && fits(e) && (() => give(full(e))),
    locked: from.locked,
    near: (by) => { const n = files[files.indexOf(e) + by]; return n && (() => { show(n); rows.see(n); }); },
    changed: again,
  });
  rows.again();
}
look.onclosed = () => rows.again();

// ---------------------------------------------------------------- 选中几个

let lastPicked;
function pick(e, yes) {
  if (yes) picked.add(e.name); else picked.delete(e.name);
  lastPicked = e;
  setPicking(picked.size > 0 || picking);
}
function pickTo(e) {
  const a = Math.max(0, view.indexOf(lastPicked)), b = view.indexOf(e);
  view.slice(Math.min(a, b), Math.max(a, b) + 1).forEach((v) => picked.add(v.name));
  setPicking(true);
}
function setPicking(yes) {
  picking = yes;
  if (!yes) picked = new Set();
  cols.classList.toggle('is-picking', yes);
  rows.again();
  drawBottom();
}
const chosen = () => view.filter((e) => picked.has(e.name));

function drawBottom() {
  const act1 = (i, title, run, more) => h(`button.do${more ?? ''}`, { onclick: run, disabled: !picked.size }, icon(i), h('span', title));
  bottom.hidden = !picking && !held;
  if (picking) {
    const all = chosen(), sum = all.reduce((n, e) => n + Math.max(0, sizeOf(e)), 0), paths = all.map(full);
    const every = view.length > 0 && picked.size === view.length;
    bottom.replaceChildren(
      h('button.tool', { 'aria-label': '不选了', onclick: () => setPicking(false) }, icon('close')),
      h('span.count', h('b', picked.size ? [h('span.roomy', '已选 '), `${picked.size} 项`] : '点一下选中'), sum > 0 && h('small', size(sum))),
      h('button.do', { onclick: () => { picked = new Set(every ? [] : view.map((e) => e.name)); setPicking(true); } }, icon('select'), h('span', every ? '全不选' : '全选')),
      h('span.grow'),
      ...(path === TRASH ? [act1('back2', '恢复', () => { act({ kind: 'restore', paths }); setPicking(false); }), act1('trash', '彻底删除', () => destroy(paths), '.danger')] : [
        act1('copy', '复制', () => hold('copy', paths)), !from.locked && act1('move', '移动', () => hold('move', paths)),
        act1(inCar() ? 'phone' : 'download', inCar() ? '发送' : '下载', () => { send(paths); setPicking(false); }),
        !from.locked && act1('trash', '删除', () => remove(paths), '.danger'),
        picked.size > 0 && h('button.do', { onclick: (e) => menu(e.currentTarget, manyMenu(true)) }, icon('more'), h('span', '更多'))].filter(Boolean)));
  } else if (held) {
    const same = held.dir === path, verb = { copy: '复制', move: '移动' }[held.kind] ?? '存下', what = held.paths?.length > 1 ? `${held.paths.length} 项` : `“${shown(held.name ?? nameOf(held.paths[0]))}”`;
    const why = path === TRASH ? '先打开要放的文件夹' : from.locked ? '这里只能看，不能放' : same && held.kind === 'move' ? '打开要放的文件夹，再点右边' : null;
    bottom.replaceChildren(icon({ copy: 'copy', move: 'move' }[held.kind] ?? 'download'), h('span.count', h('b', `${verb}${held.paths?.length > 1 ? ' ' : ''}${what}`), h('small', why ?? (same ? '放在这里会多出一份' : '放到现在打开的这个文件夹'))), h('span.grow'),
      h('button.evui-btn', { onclick: () => { held = null; drawBottom(); } }, '取消'),
      h('button.evui-btn.evui-btn-primary', { disabled: !!why, onclick: put }, '放到这里'));
  }
}
function hold(kind, paths) {
  held = { kind, paths, dir: path };
  setPicking(false);
}
/** 有同名的先问。返回怎么办，取消时为 null。 */
async function clash(names, to) {
  const { clash: all, folders } = await post('clash', { names, to });
  if (!all.length) return 'both';
  return await dialog({
    title: all.length > 1 ? `有 ${all.length} 个同名的` : `已经有“${shown(all[0])}”了`,
    body: h('p.evui-muted', all.length > 1 ? `“${shown(all[0])}”等，在要放的文件夹里已经有了。` : '在要放的文件夹里，已经有一个叫这个名字的。', folders && '文件夹选“替换”时会合并，只换掉里面同名的文件。'),
    buttons: [['取消'], [all.length < names.length ? '跳过同名的' : '跳过', 'skip'], ['替换', 'replace'], ['都留着', 'both', 'primary']],
  }) ?? null;
}
async function put() {
  const was = held, { kind, paths, dir, item } = was, to = path;
  try {
    if (item) {
      held = null;
      drawBottom();
      // 没存下来的还给人，换个地方再放。
      return await store(item, to).catch((e) => { held ??= was; drawBottom(); throw e; });
    }
    const how = dir === to ? 'both' : await clash(paths.map(nameOf), to);
    if (!how) return;
    held = null;
    drawBottom();
    act({ kind, paths, to, clash: how });
  } catch (e) { oops(e); }
}

// ---------------------------------------------------------------- 菜单

const addMenu = () => [
  { icon: 'newfolder', title: '新建文件夹', run: () => create(true) },
  { icon: 'newfile', title: '新建文件', run: () => create(false) },
  '-',
  inCar() ? { icon: 'phone', title: '从手机放进来', note: '用手机扫码选照片或文件', run: receive } : { icon: 'upload', title: '上传文件', run: choose },
];
const folderMenu = () => (path === TRASH ? [{ icon: 'select', title: '选择', off: !view.length, run: () => setPicking(true) }, { icon: 'trash', title: '清空回收站', danger: true, off: !view.length, run: () => destroy(entries.map((e) => e.name), '要清空回收站吗？', '清空') }] : [
  { icon: 'select', title: '选择', off: !view.length, run: () => setPicking(true) },
  links.hasTerminal() && { icon: 'terminal', title: '在这里打开终端', run: () => links.terminal(path) },
  { icon: 'star', title: kept.stars.includes(path) ? '取消收藏' : '收藏这个文件夹', run: () => toggleStar(path) },
  { icon: 'go', title: '前往…', run: goTo },
  '-',
  { title: '排列' },
  ...[['name', '按名称'], ['at', '按修改时间'], ['size', '按大小']].map(([k, title]) => ({ icon: k === 'name' ? 'text' : k === 'at' ? 'temp' : 'chart', title, note: kept.sort === k ? (kept.down ? { name: 'Z 到 A', at: '新的在前', size: '大的在前' } : { name: 'A 到 Z', at: '旧的在前', size: '小的在前' })[k] : null, on: kept.sort === k, run: () => { keep(kept.sort === k ? { down: !kept.down } : { sort: k, down: k !== 'name' }); drawRows(0); } })),
  '-',
  counting ? { icon: 'stop', title: '不算了', run: stopCounting } : { icon: 'chart', title: '算一下每个文件夹多大', run: count },
  { icon: 'eye', title: '显示隐藏的文件', on: kept.hidden, run: () => { keep({ hidden: !kept.hidden }); drawRows(); } },
]);

function itemMenu(e, open) {
  const p = full(e), kind = kindOf(e), dir = e.kind === 'dir', locked = from.locked;
  if (path === TRASH) return [{ title: shown(e.title) }, { icon: 'back2', title: '恢复', note: `放回 ${shown(e.was)}`, run: () => act({ kind: 'restore', paths: [p] }) }, { icon: 'trash', title: '彻底删除', danger: true, run: () => destroy([p]) }];
  return [
    !open && { title: shown(e.name) },
    finding && { icon: 'folder', title: '打开所在的文件夹', run: () => found(e, true) },
    kind.runs && links.hasTerminal() && { icon: 'play', title: '在终端里运行', run: () => links.terminal(parent(p), /\.(ba)?sh$/.test(p) ? `bash ${quote(`./${e.name}`)}` : quote(`./${e.name}`)) },
    { icon: inCar() ? 'phone' : 'download', title: inCar() ? '发到手机或其他应用' : dir ? '压缩后下载' : '下载', off: e.lost, run: () => send([p]) },
    '-',
    { icon: 'copy', title: '复制到…', run: () => hold('copy', [p]) },
    !locked && { icon: 'move', title: '移动到…', run: () => hold('move', [p]) },
    !locked && { icon: 'rename', title: '改名', run: () => rename(e) },
    kind.shown === 'packed' && !locked ? { icon: 'zip', title: '解压到这里', run: () => act({ kind: 'unpack', paths: [p], to: parent(p) }) } : !locked && { icon: 'zip', title: '压缩成 zip', run: () => act({ kind: 'zip', paths: [p], to: parent(p) }) },
    '-',
    dir && links.hasTerminal() && { icon: 'terminal', title: '在里面打开终端', run: () => links.terminal(p) },
    links.hasTerminal() && { icon: 'keys', title: '把路径填进终端', run: () => links.type(`${quote(p)} `) },
    dir && { icon: 'star', title: kept.stars.includes(p) ? '取消收藏' : '收藏', run: () => toggleStar(p) },
    { icon: 'info', title: '详细信息', run: () => details(p) },
    '-',
    !locked && { icon: 'trash', title: '删除', danger: true, run: () => remove([p]) },
  ];
}
const manyMenu = (rest) => {
  const paths = chosen().map(full);
  const all = [
    !rest && { icon: 'copy', title: '复制到…', run: () => hold('copy', paths) },
    !rest && !from.locked && { icon: 'move', title: '移动到…', run: () => hold('move', paths) },
    !rest && { icon: inCar() ? 'phone' : 'download', title: inCar() ? '发到手机' : '下载', run: () => send(paths) },
    !from.locked && { icon: 'zip', title: '压缩成一个 zip', run: () => { act({ kind: 'zip', paths, to: path }); setPicking(false); } },
    links.hasTerminal() && { icon: 'keys', title: '把路径填进终端', run: () => links.type(`${paths.map(quote).join(' ')} `) },
    !from.locked && { icon: 'trash', title: '直接删除，不放进回收站', danger: true, run: () => destroy(paths) },
  ];
  return [{ title: `已选 ${paths.length} 项` }, ...all];
};

// ---------------------------------------------------------------- 做事

const create = (folder) => askName({
  title: folder ? '新文件夹叫什么？' : '新文件叫什么？', value: folder ? '' : '新文件.txt', stem: true, ok: '新建',
  check: async (name) => {
    try {
      const { path: p } = await post('new', { dir: path, name, folder });
      await again();
      point(nameOf(p));
      if (!folder) { show(view.find((e) => e.name === nameOf(p))); edit(); }
    } catch (e) { return e.code === 'exists' ? '已经有同名的了' : e.message; }
  },
});
const rename = (e) => askName({
  title: '改名', value: e.name, stem: e.kind !== 'dir', ok: '改名',
  check: async (name) => {
    if (name.trim() === e.name) return;
    try {
      const { path: p } = await post('rename', { path: full(e), name });
      if (looking() === full(e)) closeLook();
      if (kept.stars.includes(full(e))) keep({ stars: kept.stars.map((s) => (s === full(e) ? p : s)) });
      if (finding) return void stopFinding();
      await again();
      point(nameOf(p));
    } catch (x) { return x.message; }
  },
});
async function remove(paths) {
  if (looking() && paths.includes(looking()) && !canLeave()) return;
  if (!from.trash) return destroy(paths);
  setPicking(false);
  act({ kind: 'trash', paths });
}
async function destroy(paths, title, ok = '彻底删除') {
  const what = paths.length > 1 ? `这 ${paths.length} 项` : `“${shown(path === TRASH ? entries.find((e) => e.name === paths[0])?.title ?? '' : nameOf(paths[0]))}”`;
  const yes = await dialog({ title: title ?? `要彻底删除${what}吗？`, body: h('p.evui-muted', path !== TRASH && !from.trash ? '这个位置没有回收站，删掉就找不回来了。' : title ? `里面有 ${paths.length} 项，删掉就找不回来了。` : '删掉就找不回来了。'), buttons: [['取消'], [ok, true, 'danger']] });
  if (!yes) return;
  setPicking(false);
  act({ kind: 'delete', paths });
}

/** 发到手机，或者在远程打开时下载。 */
async function send(paths) {
  const one = paths.length === 1 ? (finding ? null : view.find((e) => full(e) === paths[0])) : null;
  if (!inCar() && one?.kind === 'file') return void h('a', { href: raw(paths[0], { as: 'download' }), download: nameOf(paths[0]) }).click();
  try {
    if (!inCar()) {
      const { made } = await act({ kind: 'out', paths: paths.length > 1 ? paths : [paths[0]] }, { quiet: true });
      for (const p of made) { h('a', { href: raw(p, { as: 'download' }), download: nameOf(p) }).click(); await new Promise((r) => setTimeout(r, 600)); }
      return;
    }
    const { made } = await act({ kind: 'out', paths }, { quiet: true });
    const own = made.map((p) => p.slice(`${now.hello.data}/files/`.length));
    if (own.length === 1) return void await evuios.share.send({ type: typeOf(own[0]), title: shown(nameOf(own[0])).slice(0, 60), path: own[0] });
    const { qr_svg } = await evuios.files.share(own, `车上的 ${own.length} 个文件`);
    dialog({ title: '用手机扫码保存', body: [h('div.qr', { innerHTML: qr_svg }), h('p.evui-muted', '手机要和车连同一个网络。20 分钟内有效。')], buttons: [['好', true, 'primary']] });
  } catch (e) { oops(e); }
}
async function receive() {
  const to = path;
  try {
    const item = await evuios.share.ask({ types: ['image/*', 'video/*', 'audio/*', 'text/*', 'application/*'], title: '要放到车上的文件' });
    if (item) await store(item, to);
  } catch (e) { oops(e); }
}
const nameFor = (item) => (item.file ? item.file.name || item.title || '收到的文件' : `${(item.title || '收到的文字').slice(0, 40)}.txt`).replaceAll('/', '-');
/** 把手机或别的应用交来的东西放进 `to`。 */
async function store(item, to) {
  const name = nameFor(item);
  if (!item.file) {
    await upload(new File([typeof item.data === 'string' ? item.data : JSON.stringify(item.data, null, 2)], name), { dir: to }, () => {});
    again();
    return toast(`已存成“${name}”`);
  }
  const save = `cache/in/${Date.now()}/${name}`;
  await local(`接收 ${name}`, item.file.size ?? 0, (say, signal) => evuios.share.save(item, save, { onProgress: say, signal }));
  await act({ kind: 'move', paths: [`${now.hello.data}/files/${save}`], to, clash: 'both' });
}
/** 别的应用交来一样东西，等车主选放在哪里。 */
export function take(item) {
  held = { item, name: nameFor(item) };
  drawBottom();
}
/** 别的应用在等一个文件。选好以后系统会关掉这个页面。 */
export function want(request) {
  wanted = request;
  rows.again();
}
const fits = (e) => e.kind === 'file' && wanted.types.some((t) => t === '*/*' || t === typeOf(e.name) || (t.endsWith('/*') && typeOf(e.name).startsWith(t.slice(0, -1))));
async function give(p) {
  try {
    const { made: [one] } = await act({ kind: 'out', paths: [p] }, { quiet: true });
    await wanted.answer({ type: typeOf(one), title: shown(nameOf(one)).slice(0, 60), path: one.slice(`${now.hello.data}/files/`.length) });
  } catch (e) { oops(e); }
}
const choose = () => { const i = h('input', { type: 'file', multiple: true, onchange: () => uploadAll([...i.files]) }); i.click(); };
async function uploadAll(files) {
  if (!files.length || path === TRASH) return;
  if (from.locked) return toast(`这里放不进去：${from.locked}`, { bad: true });
  const dir = path;
  try {
    const how = await clash(files.map((f) => f.name), dir);
    if (!how) return;
    const all = files.reduce((n, f) => n + f.size, 0);
    // 传到一半才知道放不下，前面的就白传了。
    if (how !== 'skip' && from.free != null && all > from.free) throw new Error(`空间不够：要 ${size(all)}，只剩 ${size(from.free)}`);
    let before = 0;
    await local(files.length > 1 ? `上传 ${files.length} 个文件` : `上传 ${files[0].name}`, all, async (say, signal) => {
      for (const f of files) { await upload(f, { dir, clash: how }, (n) => say(before + n), signal); before += f.size; }
    });
    toast('已上传');
  } catch (e) { oops(e); }
  if (dir === path) again();
}
root.addEventListener('dragover', (e) => { if (e.dataTransfer.types.includes('Files') && path !== TRASH) { e.preventDefault(); browse.classList.add('is-over'); } });
root.addEventListener('dragleave', (e) => { if (!root.contains(e.relatedTarget)) browse.classList.remove('is-over'); });
root.addEventListener('drop', (e) => { e.preventDefault(); browse.classList.remove('is-over'); uploadAll([...e.dataTransfer.files]); });

/** 详细信息，也在这里改权限。 */
async function details(p) {
  try {
    const i = await get('info', { path: p }), e = i.entry;
    const line = (k, v) => v && h('tr', h('th', k), h('td.evui-text', v));
    const owner = `${i.users[e.uid] ?? e.uid}，组 ${i.groups[e.gid] ?? e.gid}`;
    let to = e.mode;
    const sum = h('code');
    const draw = () => { sum.textContent = `${mode(to)}（${to.toString(8).padStart(3, '0')}）`; };
    draw();
    const box = (bit, title) => h('input.evui-switch', { type: 'checkbox', checked: !!(to & bit), disabled: !!i.locked, 'aria-label': title, onchange: (v) => { to = v.target.checked ? to | bit : to & ~bit; draw(); } });
    const grid = h('table.modes-of', h('tr', h('th'), h('th', '能看'), h('th', '能改'), h('th', e.kind === 'dir' ? '能进入' : '能运行')), [['主人', 6], ['同组', 3], ['其他', 0]].map(([who, s]) => h('tr', h('th', who), [4, 2, 1].map((b) => h('td', box(b << s, who))))));
    const yes = await dialog({
      title: shown(e.name), wide: true,
      body: [h('table.facts', line('种类', kindOf(e).name), line('大小', e.kind === 'file' && (e.size < 1000 ? `${e.size} 字节` : `${size(e.size)}（${e.size.toLocaleString()} 字节）`)), line('修改时间', when(e.at, true)), line('位置', shown(p)), line('指向', e.to != null && shown(e.to)), line('主人', owner), h('tr', h('th', '权限'), h('td', sum))), !e.lost && grid],
      buttons: i.locked || e.lost ? [['好', undefined, 'primary']] : [['取消'], ['保存权限', true, 'primary']],
      check: async () => { if (to !== e.mode) { try { await post('mode', { paths: [p], mode: to }); } catch (x) { return x.message; } } },
    });
    if (yes && to !== e.mode) { toast('已保存'); again(); }
  } catch (e) { oops(e); }
}

// ---------------------------------------------------------------- 找，和算大小

function startFinding() {
  finding = { stop: new AbortController(), all: [] };
  crumbs.hidden = true;
  find.hidden = false;
  find.value = '';
  find.focus();
  search.replaceChildren(icon('close'));
  add.hidden = true;
}
function stopFinding(quiet) {
  if (!finding) return;
  finding.stop.abort();
  finding = null;
  crumbs.hidden = false;
  crumbs.scrollLeft = 1e6;
  find.hidden = true;
  search.replaceChildren(icon('search'));
  if (!quiet) drawAll(0);
}
let typing;
find.oninput = () => { clearTimeout(typing); typing = setTimeout(startSearch, 280); };
find.onkeydown = (e) => { if (e.key === 'Enter') { clearTimeout(typing); startSearch(); } if (e.key === 'Escape') stopFinding(); };
async function startSearch() {
  finding.stop.abort();
  const q = find.value.trim();
  if (!q) { const f = finding; finding = null; drawRows(0); finding = f; note.hidden = !from.locked; return; }
  const mine = finding = { stop: new AbortController(), all: [] };
  let due = 0;
  const draw = (end) => {
    clearTimeout(due);
    due = 0;
    if (finding !== mine) return;
    view = mine.all;
    cols.hidden = true;
    rows.box.hidden = !view.length;
    empty.hidden = view.length > 0;
    empty.replaceChildren(icon('search', 52), h('p', end ? `没有找到“${q}”` : '正在找…'));
    rows.box.classList.add('is-two');
    rows.set(view);
    note.hidden = !!end && !view.length;
    note.replaceChildren(h('span', end ? `找到 ${view.length} 个${end.more ? '，太多了，只列出这些' : ''}` : `正在找，已经有 ${view.length} 个`));
  };
  rows.box.scrollTop = 0;
  draw();
  try {
    for await (const m of lines('search', { path, q }, mine.stop.signal)) {
      if (m.found) mine.all.push({ ...m.found, in: m.in });
      if (m.done) await still(), draw(m); else due ||= setTimeout(() => still().then(draw), 120);
    }
  } catch (e) { clearTimeout(due); if (finding === mine) oops(e); }
}
async function found(e, folder) {
  const dir = e.kind === 'dir' && !folder;
  await go(dir ? join(e.in, e.name) : e.in, { focus: dir ? undefined : e.name });
  if (!dir && !folder) show(view.find((v) => v.name === e.name));
}

async function count() {
  counting = new AbortController();
  const mine = counting;
  sizes = new Map();
  keep({ sort: 'size', down: true });
  let due;
  const draw = () => { due = 0; if (counting === mine || !counting) drawRows(); };
  draw();
  try {
    for await (const m of lines('sizes', { path }, mine.signal)) {
      if (m.name) sizes?.set(m.name, m);
      due ||= setTimeout(() => still().then(draw), 200);
    }
    if (counting === mine) counting = null;
  } catch (e) { oops(e); }
  clearTimeout(due);
  if (!counting) drawRows();
}
function stopCounting() {
  if (!counting) return;
  counting.abort();
  counting = null;
  if (path) drawRows();
}

// ---------------------------------------------------------------- 会变的

let soon;
on('changed', (p) => { if (p === path && !finding) { clearTimeout(soon); soon = setTimeout(() => { again(); look.changed(); }, 60); } });
on('job', (j) => { if (['done', 'failed', 'stopped'].includes(j.state)) { if (path === TRASH || !document.hidden) { clearTimeout(soon); soon = setTimeout(() => { if (!finding) again(); }, 60); } } });
on('places', () => {
  if (!path) return;
  // 正在看的 U 盘被拔掉了。
  if (path !== TRASH && !now.places.some((p) => p.kind === 'usb' && path.startsWith(p.path)) && /^\/(mnt|media|run\/media)\//.test(path)) return again();
  drawPlaces();
});

/** 电脑上的快捷键。 */
addEventListener('keydown', (e) => {
  if (isCovered() || !path || !root.offsetWidth || /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement?.tagName) || document.activeElement?.closest?.('#term')) return;
  const cmd = e.metaKey || e.ctrlKey, cur = view.find((v) => full(v) === looking()), names = picked.size ? chosen() : cur ? [cur] : [];
  const run = {
    Escape: () => (picking ? setPicking(false) : held ? (held = null, drawBottom()) : closeLook()), Backspace: () => goBack(), F2: () => names.length === 1 && !from.locked && rename(names[0]),
    Delete: () => names.length && !from.locked && remove(names.map(full)),
    ArrowDown: () => step(1), ArrowUp: () => step(-1), Enter: () => cur && (cur.kind === 'dir' ? go(full(cur)) : show(cur)),
    ...(cmd ? { a: () => { view.forEach((v) => picked.add(v.name)); setPicking(true); }, c: () => names.length && !String(getSelection()) && hold('copy', names.map(full)), x: () => names.length && !from.locked && hold('move', names.map(full)), v: () => held && !from.locked && put(), f: startFinding } : {}),
  }[e.key];
  if (run) { e.preventDefault(); run(); }
});
function step(by) {
  const files = view.filter((v) => v.kind !== 'dir');
  const at = files.findIndex((v) => full(v) === looking());
  const n = files[at < 0 ? 0 : at + by];
  if (n) { show(n); rows.see(n); }
}
