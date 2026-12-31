// 从这里开始：看文件、看终端，还是并排；和后台程序断开时怎么办。
import { begin, keep, kept, loadKept, now, on } from './api.js';
import { h } from './ui.js';
import * as files from './files.js';
import * as jobs from './jobs.js';
import * as terminal from './terminal.js';

const $ = (id) => document.getElementById(id);
const main = $('main'), wide = matchMedia('(min-width: 900px)');
let mode = 'files';

/** 切换和左边的工具条在同一排。左边窄到放不下时，切换单独占一排。 */
const fit = () => document.body.classList.toggle('is-tight', main.clientWidth * (mode === 'both' ? kept.split : 1) < 700);
addEventListener('resize', fit);

function setMode(m, { quiet } = {}) {
  mode = m === 'both' && !wide.matches ? 'files' : m;
  main.dataset.mode = mode;
  fit();
  for (const b of $('modes').children) b.setAttribute('aria-selected', String(b.dataset.mode === mode));
  if (!quiet) keep({ mode: m });
  if (now.on) terminal.appear(mode !== 'files');
}
$('modes').onclick = (e) => { const m = e.target.closest('button')?.dataset.mode; if (m) setMode(m); };
wide.onchange = () => setMode(kept.mode ?? 'files', { quiet: true });

// 两边之间的线可以拖。
const split = $('split');
const place = () => { main.style.setProperty('--left', `${kept.split * 100}%`); fit(); };
split.onpointerdown = (e) => {
  split.setPointerCapture(e.pointerId);
  const r = main.getBoundingClientRect();
  split.onpointermove = (v) => { kept.split = Math.min(0.72, Math.max(0.28, (v.clientX - r.left) / r.width)); if (Math.abs(kept.split - 0.5) < 0.02) kept.split = 0.5; place(); };
  split.onpointerup = split.onpointercancel = () => { split.onpointermove = null; keep({ split: kept.split }); };
};
split.ondblclick = () => { keep({ split: 0.5 }); place(); };

// 两边互相帮忙。
Object.assign(files.links, {
  hasTerminal: () => true,
  terminal: (dir, run) => { if (mode === 'files') setMode(wide.matches ? 'both' : 'term', { quiet: true }); terminal.create(dir, run); },
  type: (text) => { if (mode === 'files') setMode(wide.matches ? 'both' : 'term', { quiet: true }); terminal.type(text); },
});
Object.assign(terminal.links, { files: (dir) => { if (mode === 'term') setMode(wide.matches ? 'both' : 'files', { quiet: true }); files.go(dir); }, dir: files.here });
jobs.links.here = () => (mode === 'term' ? null : files.here());
jobs.links.go = (p, more) => { if (mode === 'term') setMode('files'); return files.go(p, more); };

// ---------------------------------------------------------------- 连上，断开

const stop = $('stop');
function say(title, text, ...buttons) {
  // 隔一会儿就会来看一次，没有变就不重画，免得正好在点。
  if (!stop.hidden && stop.dataset.said === title + text) return;
  stop.dataset.said = title + text;
  stop.hidden = false;
  $('offline').hidden = true;
  stop.replaceChildren(h('div.say.evui-card', h('h1', title), text && h('p', text), buttons.length > 0 && h('div.buttons', buttons)));
}
let waiting;
/** 没有连上：是没有同意，还是没有运行。 */
async function why() {
  const s = await evuios.native.status().catch(() => null);
  if (now.on) return;
  const start = (text) => h('button.evui-btn.evui-btn-primary', { onclick: async (e) => { e.target.disabled = true; try { await evuios.native.control('start'); } catch (x) { if (x.code !== 'cancelled_by_owner') say('没有启动', x.message, start('再试一次')); } e.target.disabled = false; look(1500); } }, text);
  const { root } = await evuios.permissions.status().catch(() => ({}));
  if (now.on) return;
  if (s?.waiting) say('需要最高权限', '允许后才能浏览车机与 U 盘文件、使用终端。', start('去允许'));
  // 选了不允许以后，系统不会再问。
  else if (root === 'deny') say('没有最高权限', '要用的话，点右上角的「应用设置」，把「最高权限」改成「始终允许」。');
  else if (s && !s.running) {
    const cleanReason = !s.reason || /异常退出\s*[（(]\d+[）)]/.test(s.reason)
      ? '文件和终端后台服务当前未在运行，点击下方按钮可重新启动。'
      : s.reason;
    say('文件和终端服务未启动', cleanReason, start('启动服务'));
  }
  // 已经看得到东西时，只在上面说一句“断开了”。
  else if (s && (!stop.hidden || !files.here())) say('正在启动…', '正在拉起文件与终端后台服务…');
  look(2500);
}
function look(ms) { clearTimeout(waiting); waiting = setTimeout(why, ms); }
/** 是别的应用叫来的：交来一样东西要存，或者要从这里选一个。 */
async function others() {
  const [item, request] = await Promise.all([evuios.share.receive(), evuios.share.request()].map((x) => x.catch(() => null)));
  if (item) files.take(item);
  if (request) files.want(request);
  if (item || request) mode = 'files';
}
on('lost', () => { $('offline').hidden = !stop.hidden; look(1300); });
on('on', async (yes) => {
  clearTimeout(waiting);
  if (!yes) return;
  $('offline').hidden = true;
  stop.hidden = true;
  if (files.here()) files.again();
  else {
    const first = now.places.find((p) => p.kind === 'usb') ?? now.places.find((p) => p.kind === 'disk') ?? now.places[0];
    if (!kept.last || kept.last === 'trash:' || !await files.go(kept.last, { how: 'first' })) await files.go(first.path);
    await others();
  }
  setMode(mode, { quiet: true });
});

await loadKept();
if (kept.keyboard === undefined) kept.keyboard = true;
place();
setMode(kept.mode ?? 'files', { quiet: true });
begin();
look(1200);
