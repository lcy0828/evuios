const $ = (id) => document.getElementById(id);
const el = (tag, props = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) k in e ? (e[k] = v) : e.setAttribute(k, v);
  e.append(...kids.flat().filter((k) => k != null && k !== false));
  return e;
};
const DAY = 86_400_000;
const midnight = (t) => new Date(new Date(t).setHours(0, 0, 0, 0));
const monday = (t) => { const d = midnight(t); d.setDate(d.getDate() - (d.getDay() + 6) % 7); return d; };
const plus = (d, n) => { const x = new Date(d); x.setDate(x.getDate() + n); return x; };
const date = (t) => new Date(t).toLocaleDateString('zh-CN', { month: 'numeric', day: 'numeric' });
const clock = (t) => new Date(t).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
const length = (ms) => { const m = Math.round(ms / 60_000); return m < 60 ? `${m} 分钟` : `${Math.floor(m / 60)} 小时${m % 60 ? ` ${m % 60} 分钟` : ''}`; };
const one = (n) => n.toFixed(1);

let week = monday(Date.now());
let picked = null;
let entries = [];
let battery = 0;

/** 月份键按世界时划分，前后各多读一个月再按本地时间筛选。 */
async function load() {
  const { keys } = await evuios.storage.list('log-');
  const month = (t) => `log-${new Date(t).toISOString().slice(0, 7)}`;
  const need = keys.filter((k) => k >= month(week - 40 * DAY) && k <= month(+plus(week, 8)));
  const months = await Promise.all(need.map((k) => evuios.storage.get(k)));
  const open = await evuios.storage.get('open');
  entries = [...months.flat(), ...(open ? [{ ...open, now: true }] : [])].filter((e) => e && e.start < plus(week, 7) && e.end >= week);
  battery = Number((await evuios.settings.get()).battery) || 0;
  $('refused').hidden = (await evuios.permissions.status())['vehicle.state'] !== 'deny';
  draw();
}

/** 用掉的电量百分比。读不到时为 null，不当成 0。 */
const used = (e) => (e.soc_start == null || e.soc_end == null ? null : e.soc_start - e.soc_end);
const energy = (pct) => (battery ? `${one(pct * battery / 100)} 度` : `${one(pct)}%`);

function draw() {
  const trips = entries.filter((e) => e.kind === 'trip');
  const parks = entries.filter((e) => e.kind === 'park');
  const sum = (list, f) => list.reduce((n, e) => n + (f(e) ?? 0), 0);
  $('week').textContent = `${date(week)} – ${date(plus(week, 6))}`;
  $('next').disabled = plus(week, 7) > Date.now();
  const km = sum(trips, (e) => e.km);
  // 途中充过电的行程算不出用了多少电。
  const measured = trips.filter((e) => used(e) >= 0 && e.km >= 1);
  const per100 = sum(measured, (e) => e.km) ? sum(measured, used) / sum(measured, (e) => e.km) * 100 : null;
  const lost = sum(parks, (e) => Math.max(0, used(e) ?? 0));
  const stat = (label, value) => el('div', { className: 'evui-card' }, el('span', { className: 'evui-muted' }, label), el('b', { className: 'evui-num' }, value));
  $('stats').replaceChildren(stat('里程', `${one(km)} 公里`), stat('行驶时间', length(sum(trips, (e) => e.end - e.start))),
    stat('每百公里用电', per100 == null ? '—' : energy(per100)), stat('停车掉电', parks.length ? energy(lost) : '—'));

  const days = [0, 1, 2, 3, 4, 5, 6].map((i) => sum(trips.filter((e) => +midnight(e.start) === +plus(week, i)), (e) => e.km));
  const most = Math.max(...days);
  $('chart-title').textContent = '每天的里程（公里），点一天只看当天';
  $('chart').replaceChildren(...days.map((n, i) => el('button', {
    className: `day ${n && n === most ? 'most' : ''}`, 'aria-pressed': String(picked === i), 'aria-label': `${date(plus(week, i))} ${one(n)} 公里`, onclick: () => { picked = picked === i ? null : i; draw(); },
  }, el('span', { className: 'n evui-num' }, one(n)), el('span', { className: 'slot' }, n > 0 && el('i', { style: `height:${Math.max(2, n / most * 100)}%` })), `周${'一二三四五六日'[i]}`)));

  const shown = entries.filter((e) => picked == null || +midnight(e.start) === +plus(week, picked)).sort((a, b) => b.start - a.start);
  $('list').replaceChildren(shown.length ? el('div', { className: 'evui-list' }, shown.map((e) => {
    const u = used(e);
    const trip = e.kind === 'trip';
    const what = trip ? `${one(e.km ?? 0)} 公里` : u < 0 ? '停车充电' : '停车';
    const detail = trip ? `${length(e.end - e.start)}，最高 ${Math.round(e.top_speed ?? 0)} km/h` : length(e.end - e.start);
    const power = u == null ? '电量未知' : u < 0 ? `充入 ${energy(-u)}` : `${trip ? '用电' : '掉电'} ${energy(u)}`;
    return el('div', { className: 'evui-item' }, el('div', { className: 'evui-grow' }, el('strong', { className: 'evui-num' }, what), el('div', { className: 'evui-small evui-muted evui-num' }, `${date(e.start)} ${clock(e.start)}–${e.now ? '现在' : clock(e.end)} · ${detail}`)),
      el('span', { className: `evui-num ${trip ? '' : 'evui-muted'}` }, power));
  })) : el('div', { className: 'evui-empty evui-card' }, '这段时间没有记录。'));
}

/** 整个本周导出成表格，Excel 可以直接打开。交给手机还是别的应用由车主选。 */
async function save() {
  const pad = (t) => new Date(t - new Date(t).getTimezoneOffset() * 60_000).toISOString().slice(0, 16).replace('T', ' ');
  const rows = [['类型', '开始', '结束', '里程（公里）', '最高车速', '开始电量%', '结束电量%'],
    ...entries.filter((e) => !e.now).map((e) => [e.kind === 'trip' ? '行驶' : '停车', pad(e.start), pad(e.end), e.kind === 'trip' ? one(e.km ?? 0) : '', e.top_speed ? Math.round(e.top_speed) : '', e.soc_start ?? '', e.soc_end ?? ''])];
  const name = `行程 ${pad(+week).slice(0, 10)}.csv`;
  await evuios.files.write(name, `\ufeff${rows.map((r) => r.join(',')).join('\r\n')}\r\n`);
  await evuios.share.send({ type: 'text/csv', path: name, title: `行程记录 ${$('week').textContent}` });
}

const go = (n) => { week = plus(week, n); picked = null; load(); };
const failed = (e) => e.code !== 'cancelled_by_owner' && alert(e.message);
$('prev').onclick = () => go(-7);
$('next').onclick = () => go(7);
$('export').onclick = () => save().catch(failed);
evuios.plugin.onMessage((m) => m.changed && load());
evuios.settings.onChange(load);
evuios.on('permission.changed', load);
setInterval(() => !document.hidden && load().catch(() => {}), 60_000);
load().catch(failed);
