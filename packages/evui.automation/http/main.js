// 规则列表、可以直接用的点子和最近执行。
import { DO, IF, WHEN, loadApps, loadCar, loadPlaces, toForm } from './kinds.js';
import { $, button, edit, el } from './form.js';

document.documentElement.classList.toggle('in-shell', window.parent !== window);
if (location.hash === '#edit') {
  try { history.replaceState(null, '', location.pathname + location.search); } catch { /* ignore */ }
}

const x = (kind, v = {}) => ({ kind, v });
const remind = (text) => x('notify', { text });
/** 标题、什么时候、如果、就，和多少秒内只执行一次。 */
export const IDEAS = [
  ['到家停好后电量低，提醒充电', x('parked'), [x('place.home in'), x('soc_lt', { n: 50 })], remind('到家了，电量还有 {{vehicle.soc}}%，记得插上充电枪'), 43200],
  ['到家时打开家里的灯', x('place.home in'), [], x('fetch', { how: 'json', url: '', rows: [['on', 'true']] }), 1800],
  ['离开家时，提醒带东西', x('place.home out'), [], remind('手机、钥匙、证件都带了吗？'), 43200],
  ['停车后电量低，提醒充电', x('parked'), [x('soc_lt', { n: 30 })], remind('电量还有 {{vehicle.soc}}%，记得充电'), 0],
  ['晚上停好 10 分钟后，关上车窗', x('parked_for', { n: 10 }), [x('time', { from: '20:00', to: '06:00' })], x('close'), 1800],
  ['晚上停车后，电量低就打开充电口', x('parked'), [x('soc_lt', { n: 40 }), x('dark')], x('charge'), 43200],
  ['超速提醒', x('speed', { n: 120 }), [], remind('车速超过 120，请注意限速'), 1800],
  ['充到 80% 提醒拔枪', x('soc_high', { n: 80 }), [x('parked')], remind('已充到 80%'), 43200],
  ['开了 2 小时，提醒休息', x('evui.trips/trip_minutes rises_above', { n: 120 }), [], remind('已经开了 2 小时，找个地方休息一下'), 1800],
  ['停车掉电超过 5%，提醒我', x('evui.trips/parked_loss rises_above', { n: 5 }), [], remind('这次停车已经掉电超过 5%，检查一下哨兵和保持唤醒'), 43200],
  ['每半小时把电量发到我的服务器', x('every', { n: 30 }), [], x('fetch', { how: 'json', url: '', rows: [['soc', '{{vehicle.soc}}'], ['time', '{{now.date}} {{now.time}}']] }), 0],
].map(([title, when, ifs, step, gap]) => ({ title, gap, when: [when], ifs, steps: [{ ...step, ifs: [] }] }));
/** 这台车做得到，要用的应用和地方也都有。 */
export const usable = (i) => i.when.every((w) => WHEN[w.kind]) && i.ifs.every((c) => IF[c.kind]) && i.steps.every((s) => DO[s.kind] && !DO[s.kind].absent);

const load = () => Promise.allSettled([loadCar(), loadPlaces(), loadApps()]);
let editing = false;
/** 打开编辑页，关上以后回到列表。`make` 在读到最新的选项以后才用。 */
async function open(make) {
  if (editing) return;
  editing = true;
  try {
    await load();
    await edit(make());
  } finally { editing = false; }
  again();
}

const clock = (at) => new Date(at).toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' });
const part = (title, ...rows) => [el('h2', { className: 'evui-heading' }, title), el('div', { className: 'evui-list' }, rows)];

/** 刚才点的没有做成：哪条规则，为什么。 */
let failed = {};
function item({ rule, text, enabled }, last) {
  const act = (work) => async (e) => {
    e.target.disabled = true;
    failed = {};
    try { await work(e.target); } catch (e) { if (e.code !== 'cancelled_by_owner') failed = { id: rule.id, why: e.message }; }
    refresh(true);
  };
  const run = act(async () => { const { started, reason } = await evuios.automation.run(rule.id); if (!started) failed = { id: rule.id, why: `没有执行：${reason}` }; });
  const said = failed.id === rule.id ? [failed.why, 'bad'] : last && (last.ok === null ? [`正在执行：${last.detail}`, ''] : [`${clock(last.at)} ${last.detail}`, last.ok ? '' : 'bad']);
  return el('div', { className: 'evui-item rule' },
    el('button', { className: 'text evui-grow', onclick: () => open(() => toForm(rule) ?? { id: rule.id, title: rule.title, fixed: text }) },
      el('strong', {}, rule.title), text.split('\n').map((t) => el('div', { className: 'evui-small evui-muted' }, t)), said && el('div', { className: `evui-small said ${said[1]}` }, said[0])),
    enabled && button('执行一次', run, '', { disabled: last?.ok === null }),
    el('input', { type: 'checkbox', className: 'evui-switch', checked: enabled, role: 'switch', 'aria-label': `启用“${rule.title}”`, onchange: act((box) => evuios.automation.enable(rule.id, box.checked)) }));
}

let before;
/** 内容没有变化就不重画，免得正要点的按钮被换掉。 */
async function refresh(always) {
  const [rules, runs] = await Promise.all([evuios.automation.list(), evuios.automation.history()]);
  const ideas = IDEAS.filter((i) => usable(i) && !rules.some((r) => r.rule.title === i.title));
  const now = JSON.stringify([rules, runs, ideas.map((i) => i.title)]);
  if (now === before && !always) return;
  before = now;
  $('rules').replaceChildren(rules.length ? el('div', { className: 'evui-list' }, rules.map((r) => item(r, runs.find((x) => x.id === r.rule.id)))) : el('div', { className: 'evui-card evui-muted' }, '还没有规则。从下面选一条开始，或者自己新建。'));
  $('ideas').replaceChildren(...(ideas.length ? part('可以这样用', ideas.map((i) => el('button', { className: 'evui-item', onclick: () => open(() => i) }, el('span', { className: 'evui-grow' }, i.title), el('span', { className: 'evui-muted' }, '添加')))) : []));
  $('history').replaceChildren(...(runs.length ? part('最近执行', runs.slice(0, 20).map((r) => el('div', { className: 'evui-item' },
    el('div', { className: 'evui-grow' }, r.title, el('div', { className: `evui-small ${r.ok === false ? 'bad' : 'evui-muted'}` }, r.ok === null ? `正在执行：${r.detail}` : r.detail)), el('span', { className: 'evui-tag' }, clock(r.at))))) : []));
}

$('add').onclick = () => open(() => ({ title: '', gap: 0, when: [x('parked')], ifs: [], steps: [{ ...remind(''), ifs: [] }] }));
const online = (f) => {
  $('offline').hidden = f['vehicle.state']?.available !== false;
  // 车做不到的动作不列出来。连不上车时还不知道，照样列着。
  for (const d of Object.values(DO)) if (d.action) d.absent = f[`vehicle.body.${d.action}`]?.reason === 'signal_missing';
  return refresh();
};
/** 权限或地方变了，菜单跟着变。正在编的时候不动它，关上以后再看。 */
const again = () => { if (!editing) load().then(() => refresh()).catch(() => {}); };
$('form').addEventListener('input', (e) => e.target.classList.remove('missing'));
evuios.automation.onChange(() => refresh().catch(() => {}));
evuios.on('permission.changed', again);
evuios.places.onChange(again);
evuios.on('vehicle.availability.changed', online);
Promise.allSettled([load(), evuios.vehicle.features().then(online)]).then(() => refresh()).catch((e) => { $('rules').textContent = e.message; });
