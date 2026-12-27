// 要一会儿的事：开始、进展和结果。关掉页面也会做完，回来接着看。
import { nameOf, now, on, parent, post, shown } from './api.js';
import { h, icon, panel, size, still, toast } from './ui.js';

const pill = document.getElementById('tasks');
const OVER = ['done', 'failed', 'stopped'];
const VERB = { copy: '复制', move: '移动', delete: '删除', trash: '删除', restore: '恢复', zip: '压缩', unpack: '解压', out: '准备' };
/** 打开一个文件夹，和现在开着哪个，由 main.js 接上。 */
export const links = { go() {}, here() {} };

/** 在页面里做的，例如上传：`{ id, title, bytes, all_bytes, state, stop }` */
const own = [];
/** 每一件的快慢：`{ at, bytes, rate }` */
const speed = new Map();
const waiting = new Map();
/** 刚开始的不急着显示，多数一眨眼就做完了。 */
const born = new Map();
let open = null;

const all = () => [...own, ...now.jobs];
const isOver = (j) => OVER.includes(j.state);
const part = (j) => (j.all_bytes > 0 ? j.bytes / j.all_bytes : j.all_items > 0 ? j.items / j.all_items : 0);
const title = (j) => j.title ?? `${VERB[j.kind]}${j.count > 1 ? `“${shown(j.what)}”等 ${j.count} 项` : `“${shown(j.what)}”`}`;

/** 交给后台程序做。`quiet` 不说结果，没有做成就抛出错误。 */
export async function act(order, { quiet } = {}) {
  try {
    const { id } = await post('job', order);
    const j = now.jobs.find((x) => x.id === id && isOver(x)) ?? await new Promise((ok) => waiting.set(id, ok));
    if (quiet) {
      if (j.state === 'stopped') throw new DOMException('', 'AbortError');
      if (j.state === 'failed' || !j.made.length) throw new Error(j.why ?? j.troubles[0]?.why ?? '没有成功');
      forget(j);
    } else say(j);
    return j;
  } catch (e) {
    if (quiet) throw e;
    if (e.name !== 'AbortError') toast(e.message, { bad: true });
  }
}

/** 页面自己做的一件。`run(说做了多少字节, signal)` */
export async function local(name, bytes, run) {
  const stop = new AbortController();
  const j = { id: `p${Date.now()}`, title: name, bytes: 0, all_bytes: bytes, items: 0, all_items: 0, state: 'running', troubles: [], stop: () => stop.abort() };
  own.push(j);
  try {
    return await run((n, whole) => { j.bytes = n; if (whole) j.all_bytes = whole; draw(j); }, stop.signal);
  } finally {
    own.splice(own.indexOf(j), 1);
    draw(j);
  }
}

function say(j) {
  const what = j.count > 1 ? `${j.count} 项` : `“${shown(j.what)}”`;
  const first = j.made[0], place = first && parent(first);
  if (j.state === 'stopped') return toast(j.kind === 'move' && j.made.length ? '已停下。搬完的在新位置，其余的还在原处' : '已停下');
  if (j.state === 'failed') return toast(`${VERB[j.kind]}没有做完：${j.why}`, { bad: true });
  if (j.trouble_count) return toast(`有 ${j.trouble_count} 项没有成功：${j.troubles[0].why}`, { bad: true, action: ['看看', () => show()] });
  forget(j);
  if (j.kind === 'trash') return toast(`${what}已放进回收站`, { action: ['撤销', () => act({ kind: 'restore', paths: j.made })] });
  if (j.kind === 'delete') return toast(`${what}已删除`);
  if (!first) return toast(j.kind === 'copy' || j.kind === 'move' ? '同名的都跳过了，没有别的要放' : '已完成');
  const into = nameOf(j.kind === 'unpack' ? first : place);
  const inside = j.kind === 'unpack' && j.count === 1;
  const look = !inside && links.here() === place ? {} : { action: ['去看看', () => (inside ? links.go(first) : links.go(place, { focus: nameOf(first) }))] };
  if (j.kind === 'zip') return toast(`已压缩成“${shown(nameOf(first))}”`);
  if (j.kind === 'restore') return toast(`${what}已放回原来的地方`, look);
  if (j.kind === 'unpack') return toast(`已解压到“${shown(into)}”`, look);
  toast(`${what}已${VERB[j.kind]}到“${shown(into)}”`, look);
}
const forget = (j) => post('job/forget', { id: j.id }).catch(() => {});

function rate(j) {
  const t = performance.now(), was = speed.get(j.id);
  if (!was) return void speed.set(j.id, { at: t, bytes: j.bytes, rate: 0 });
  if (t - was.at < 700) return;
  const r = (j.bytes - was.bytes) / (t - was.at) * 1000;
  speed.set(j.id, { at: t, bytes: j.bytes, rate: was.rate ? was.rate * 0.6 + r * 0.4 : r });
}
function detail(j) {
  if (j.state === 'counting') return '正在数有多少';
  if (j.state === 'saving') return '正在写进磁盘，先不要拔掉';
  if (j.state === 'done') return j.trouble_count ? `做完了，有 ${j.trouble_count} 项没有成功` : '已完成';
  if (j.state === 'failed') return j.why;
  if (j.state === 'stopped') return '已停下';
  if (!j.all_bytes) return j.all_items ? `${j.items} / ${j.all_items} 项` : '';
  const r = speed.get(j.id)?.rate ?? 0, left = r > 0 ? (j.all_bytes - j.bytes) / r : 0;
  const time = left > 90 ? `还要 ${Math.round(left / 60)} 分钟` : left > 1 ? `还要 ${Math.ceil(left)} 秒` : '';
  return [`${size(j.bytes)} / ${size(j.all_bytes)}`, r > 1024 && `每秒 ${size(r)}`, time].filter(Boolean).join(' · ');
}

let due = false;
function draw(j) {
  if (j) { rate(j); if (!born.has(j.id)) { born.set(j.id, performance.now()); setTimeout(() => draw(), 500); } }
  if (due) return;
  due = true;
  still().then(() => requestAnimationFrame(() => {
    due = false;
    const busy = all().filter((x) => !isOver(x) && performance.now() - (born.get(x.id) ?? 0) > 450), left = now.jobs.filter((x) => isOver(x) && (x.trouble_count || x.state === 'failed'));
    pill.hidden = !busy.length && !left.length;
    if (busy.length) {
      const p = busy.reduce((n, x) => n + part(x), 0) / busy.length;
      pill.replaceChildren(h('i.ring', { style: `--p:${p}` }), h('span', busy.length > 1 ? `${busy.length} 件事 ` : `${busy[0].title?.split(' ')[0] ?? VERB[busy[0].kind]} `, h('b.evui-num', `${Math.floor(p * 100)}%`)));
    } else if (left.length) pill.replaceChildren(icon('info', 20), h('span', '有没做成的'));
    if (open) fill();
  }));
}
function fill() {
  const list = all().filter((j) => !isOver(j) || j.trouble_count || j.state === 'failed').reverse();
  if (!list.length) return open.close();
  open.box.replaceChildren(h('div.heading', '正在做的事'), ...list.map((j) => h('div.job',
    h('div', h('b', title(j)), h('small', detail(j)), !isOver(j) && h('i.bar-of', h('i', { style: `width:${part(j) * 100}%` })),
      j.troubles.length > 0 && h('ul', j.troubles.map((t) => h('li', h('b', shown(t.name)), ` ${t.why}`)), j.trouble_count > j.troubles.length && h('li', `还有 ${j.trouble_count - j.troubles.length} 项`))),
    h('button.tool', { 'aria-label': isOver(j) ? '知道了' : '停下', onclick: () => (isOver(j) ? forget(j) : j.stop ? j.stop() : post('job/stop', { id: j.id }).catch(() => {})) }, icon(isOver(j) ? 'close' : 'stop')))));
}
export function show() {
  const box = h('div.jobs');
  open = { box, close: null };
  open.close = panel(pill, box, () => { open = null; });
  fill();
}
pill.onclick = show;

const settle = (j) => { if (isOver(j)) { waiting.get(j.id)?.(j); waiting.delete(j.id); } };
on('job', (j) => { settle(j); draw(j); });
on('jobs', (l) => { l.forEach(settle); draw(); });
