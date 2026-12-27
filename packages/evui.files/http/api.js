// 和后台程序说话。页面自己碰不到车上的文件，都由它来做。
import { still } from './ui.js';

const base = new URL('api/', document.baseURI);
const url = (path, query = {}) => {
  const u = new URL(path, base);
  for (const [k, v] of Object.entries(query)) u.searchParams.set(k, v);
  return u;
};

export class Oops extends Error {
  constructor(status, e) { super(e?.message ?? '车机没有回应，请稍后再试'); Object.assign(this, { status, code: e?.code ?? 'offline' }); }
}
async function ask(u, init) {
  let r;
  try { r = await fetch(u, init); } catch (e) { throw e.name === 'AbortError' ? e : new Oops(0); }
  if (r.ok) return r;
  throw new Oops(r.status, (await r.json().catch(() => null))?.error);
}
export const get = async (path, query, signal) => (await ask(url(path, query), { signal })).json();
export const post = async (path, body = {}) => (await ask(url(path), { method: 'POST', body: JSON.stringify(body) })).json();
/** 一行一个 JSON，边做边来。停下就把 `signal` 中止。 */
export async function* lines(path, query, signal) {
  const from = (await ask(url(path, query), { signal })).body.pipeThrough(new TextDecoderStream()).getReader();
  let rest = '';
  try {
    for (;;) {
      const { done, value } = await from.read();
      if (done) return;
      const all = (rest + value).split('\n');
      rest = all.pop();
      for (const l of all) yield JSON.parse(l);
    }
  } finally { from.cancel().catch(() => {}); }
}
/** 可以直接放进 `<img>`、`<video>` 的地址。`at` 变了就不用以前存的。 */
export const raw = (path, more) => url('raw', { path, ...more }).href;

/** 上传一个文件。 */
export function upload(file, { dir, name = file.name, clash }, onProgress, signal) {
  return new Promise((ok, no) => {
    const x = new XMLHttpRequest();
    x.open('POST', url('upload', { dir, name, clash }));
    x.upload.onprogress = (e) => onProgress(e.loaded);
    x.onload = () => {
      const v = JSON.parse(x.responseText || 'null');
      if (x.status === 200) ok(v.path); else no(new Oops(x.status, v?.error));
    };
    x.onerror = () => no(new Oops(0));
    x.onabort = () => no(new DOMException('', 'AbortError'));
    signal?.addEventListener('abort', () => x.abort());
    x.send(file);
  });
}

const socket = (path, query) => {
  const u = url(path, query);
  u.protocol = u.protocol.replace('http', 'ws');
  return new WebSocket(u);
};
export function openTerm(id, cols, rows) {
  const s = socket('term', { id, cols, rows });
  s.binaryType = 'arraybuffer';
  return s;
}

// ---------------------------------------------------------------- 不用问就会来的

/** 后台程序说过的最新情况。`lost`：断开有一会儿了，页面上已经说了出来。 */
export const now = { hello: null, places: [], jobs: [], terms: [], on: false, lost: false };
const heard = new Map();
/** 听 `places`、`jobs`、`job`、`terms`、`changed`、`on`、`lost`。 */
export function on(what, fn) {
  if (!heard.has(what)) heard.set(what, new Set());
  heard.get(what).add(fn);
  return () => heard.get(what).delete(fn);
}
const say = (what, v) => heard.get(what)?.forEach((fn) => fn(v));

let live, watched = [], tries = 0, losing;
const tellWatched = () => { if (live?.readyState === 1) live.send(JSON.stringify({ watch: watched })); };
/**
 * 正在看的文件夹，一个是 `[路径, 读到的 mark]`，有变化时收到 `changed`。
 * 每读一遍都要说：读完到现在变过的也会收到，删掉又重新建的也接着看。
 */
export function watch(folders) {
  watched = folders;
  tellWatched();
}
function hear(m) {
  if (m.job) {
    const at = now.jobs.findIndex((j) => j.id === m.job.id);
    if (at < 0) now.jobs.push(m.job); else now.jobs[at] = m.job;
    say('job', m.job);
    return;
  }
  for (const k of ['hello', 'places', 'jobs', 'terms']) if (m[k]) now[k] = m[k];
  if (m.hello && !now.on) { clearTimeout(losing); losing = null; now.on = true; now.lost = false; tries = 0; say('on', true); }
  for (const [k, v] of Object.entries(m)) say(k, v);
}
/** 后台程序隔几秒总会出一声。这么久没有声音，就是车机睡着了或者没电了，浏览器自己要过很久才发现。 */
const SILENT = 12000;
/** 断开有一会儿了才说出来，闪一下就好的不打扰人。 */
const fade = () => { if (now.hello) losing ??= setTimeout(() => { now.lost = true; say('lost'); }, 1200); };
function connect() {
  const s = live = socket('live');
  let last = Date.now();
  const over = () => {
    clearInterval(ear);
    if (live !== s) return;
    live = null;
    const was = now.on;
    now.on = false;
    if (away) return;
    if (was) say('on', false);
    fade();
    setTimeout(() => { if (!live && !away) connect(); }, Math.min(300 * 1.7 ** tries++, 5000));
  };
  const ear = setInterval(() => { if (Date.now() - last > SILENT) { s.close(); over(); } }, 3000);
  s.onopen = tellWatched;
  s.onmessage = ({ data }) => { last = Date.now(); still().then(() => { if (live === s && s.readyState === 1) hear(JSON.parse(data)); }); };
  s.onclose = over;
}
// 切到别的应用后就不听了：后台程序不用一直报告，也知道没有人在看，做完了会提醒一声。
let away = false, leaving;
function look() {
  clearTimeout(leaving);
  if (document.hidden) leaving = setTimeout(() => { away = true; live?.close(); }, 3000);
  else if (away) { away = false; fade(); connect(); }
}
export function begin() {
  document.addEventListener('visibilitychange', look);
  connect();
  look();
}

// ---------------------------------------------------------------- 记住的

/** 界面上的选择，存在 EvuiOS 里，车机和手机上打开是一样的。 */
export const kept = { sort: 'name', down: false, hidden: false, stars: [], font: {}, commands: [], split: 0.5 };
export async function loadKept() { Object.assign(kept, await evuios.storage.get('kept').catch(() => null)); }
let saving, changed;
/** 马上存，改完就离开也不会丢；紧跟着的几次合在一起存。 */
export function keep(change) {
  Object.assign(kept, change);
  changed = true;
  saving ??= save();
}
function save() {
  changed = false;
  evuios.storage.set('kept', kept).catch(() => {});
  return setTimeout(() => { saving = changed ? save() : null; }, 400);
}

// ---------------------------------------------------------------- 路径

export const join = (dir, name) => (dir === '/' ? `/${name}` : `${dir}/${name}`);
export const parent = (p) => p.slice(0, p.lastIndexOf('/')) || '/';
export const nameOf = (p) => p.slice(p.lastIndexOf('/') + 1) || '/';
/** 不属于任何编码的字节在这里是私用区的字，显示成 �。 */
export const shown = (s) => s.replace(/[\u{10FF80}-\u{10FFFF}]/gu, '\uFFFD');
export const placeOf = (p) => now.places.filter((x) => p === x.path || x.path === '/' || p.startsWith(`${x.path}/`)).sort((a, b) => b.path.length - a.path.length)[0];
/** 放进命令里的写法。 */
export function quote(s) {
  if (/^[\w@%+=:,./-]+$/.test(s)) return s;
  if (!/[\u{10FF80}-\u{10FFFF}\n]/u.test(s)) return `'${s.replaceAll("'", "'\\''")}'`;
  const one = (c) => { const b = c.codePointAt(0) - 0x10FF00; return c === '\n' ? '\\n' : b >= 0x80 && b <= 0xFF ? `\\x${b.toString(16)}` : /['\\]/.test(c) ? `\\${c}` : c; };
  return `$'${[...s].map(one).join('')}'`;
}
