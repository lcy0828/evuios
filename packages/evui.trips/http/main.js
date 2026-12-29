const $ = (id) => document.getElementById(id);
document.documentElement.classList.toggle('in-shell', window.parent !== window);

const el = (tag, props = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) k in e ? (e[k] = v) : e.setAttribute(k, v);
  e.append(...kids.flat().filter((k) => k != null && k !== false));
  return e;
};
const DAY = 86_400_000;
const midnight = (t) => { const d = new Date(t); d.setHours(0, 0, 0, 0); return d; };
const monday = (t) => { const d = midnight(t); d.setDate(d.getDate() - (d.getDay() + 6) % 7); return d; };
const plus = (d, n) => { const x = midnight(d); x.setDate(x.getDate() + n); return x; };
const dayKey = (t) => {
  const d = new Date(t);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
};
const fmtLocal = (t) => {
  const d = new Date(t), p = (n) => String(n).padStart(2, '0');
  return `${dayKey(d)} ${p(d.getHours())}:${p(d.getMinutes())}`;
};
const date = (t) => new Date(t).toLocaleDateString('zh-CN', { month: 'numeric', day: 'numeric' });
const clock = (t) => new Date(t).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
const length = (ms) => { const m = Math.round(ms / 60_000); return m < 60 ? `${m} 分钟` : `${Math.floor(m / 60)} 小时${m % 60 ? ` ${m % 60} 分钟` : ''}`; };
const one = (n) => n.toFixed(1);

let week = monday(Date.now());
let picked = null;
let entries = [];
let battery = 0;

function toast(msg) {
  const t = $('toast');
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { t.hidden = true; }, 4500);
}

/** 月份键按世界时划分，前后各多读一个月，再统一按本地开始日期归入对应自然周，确保周汇总与每日柱状图完全一致。 */
async function load() {
  const { keys } = await evuios.storage.list('log-');
  const month = (t) => `log-${new Date(t).toISOString().slice(0, 7)}`;
  const weekStart = +midnight(week);
  const weekEnd = +plus(week, 7);
  const validDays = new Set([0, 1, 2, 3, 4, 5, 6].map((i) => dayKey(plus(week, i))));
  const need = keys.filter((k) => k >= month(weekStart - 40 * DAY) && k <= month(weekEnd + 2 * DAY));
  const months = await Promise.all(need.map((k) => evuios.storage.get(k)));
  const open = await evuios.storage.get('open');
  entries = [...months.flat(), ...(open ? [{ ...open, now: true }] : [])]
    .filter((e) => e && validDays.has(dayKey(e.start)));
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
  $('next').disabled = +plus(week, 7) > Date.now();
  const km = sum(trips, (e) => e.km);
  // 途中充过电的行程算不出用了多少电。
  const measured = trips.filter((e) => used(e) >= 0 && e.km >= 1);
  const per100 = sum(measured, (e) => e.km) ? sum(measured, used) / sum(measured, (e) => e.km) * 100 : null;
  const lost = sum(parks, (e) => Math.max(0, used(e) ?? 0));
  const stat = (label, value) => el('div', { className: 'evui-card' }, el('span', { className: 'evui-muted' }, label), el('b', { className: 'evui-num' }, value));
  $('stats').replaceChildren(stat('里程', `${one(km)} 公里`), stat('行驶时间', length(sum(trips, (e) => e.end - e.start))),
    stat('每百公里用电', per100 == null ? '—' : energy(per100)), stat('停车掉电', parks.length ? energy(lost) : '—'));

  const weekKeys = [0, 1, 2, 3, 4, 5, 6].map((i) => dayKey(plus(week, i)));
  const days = weekKeys.map((k) => {
    const dayTrips = trips.filter((e) => dayKey(e.start) === k);
    const dayKm = sum(dayTrips, (e) => e.km);
    const dayUsed = sum(dayTrips.filter((e) => used(e) >= 0), used);
    return { km: dayKm, used: dayUsed };
  });
  const most = Math.max(0, ...days.map((d) => d.km));
  $('chart-title').textContent = `每天的里程（公里）与行驶耗电（${battery ? '度' : '%'}），点一天只看当天`;
  $('chart').replaceChildren(...days.map(({ km: n, used: u }, i) => el('button', {
    className: `day ${n > 0 && n === most ? 'most' : ''}`,
    'aria-pressed': String(picked === i),
    'aria-label': `${date(plus(week, i))} ${one(n)} 公里${u > 0 ? `，耗电 ${energy(u)}` : ''}`,
    onclick: () => { picked = picked === i ? null : i; draw(); },
  },
    el('span', { className: 'vals' },
      el('span', { className: `n evui-num${n > 0 ? '' : ' zero'}` }, n > 0 ? one(n) : '0'),
      el('span', { className: 'e evui-num' }, u > 0 ? energy(u) : '')),
    el('span', { className: 'slot' }, n > 0 && el('i', { style: `height:${Math.max(4, n / most * 100)}%` })),
    `周${'一二三四五六日'[i]}`)));

  const shown = entries.filter((e) => picked == null || dayKey(e.start) === weekKeys[picked]).sort((a, b) => b.start - a.start);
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
  const rows = [['类型', '开始', '结束', '里程（公里）', '最高车速', '开始电量%', '结束电量%'],
    ...entries.filter((e) => !e.now).map((e) => [e.kind === 'trip' ? '行驶' : '停车', fmtLocal(e.start), fmtLocal(e.end), e.kind === 'trip' ? one(e.km ?? 0) : '', e.top_speed ? Math.round(e.top_speed) : '', e.soc_start ?? '', e.soc_end ?? ''])];
  const name = `行程 ${dayKey(week)}.csv`;
  await evuios.files.write(name, `\ufeff${rows.map((r) => r.join(',')).join('\r\n')}\r\n`);
  await evuios.share.send({ type: 'text/csv', path: name, title: `行程记录 ${$('week').textContent}` });
  toast('已准备导出文件');
}

const go = (n) => { week = plus(week, n); picked = null; load().catch(failed); };
const failed = (e) => { if (e && e.code !== 'cancelled_by_owner') toast(e.message || '操作失败'); };
$('prev').onclick = () => go(-7);
$('next').onclick = () => go(7);
$('export').onclick = () => save().catch(failed);
evuios.plugin.onMessage((m) => m.changed && load().catch(() => {}));
evuios.settings.onChange(() => load().catch(() => {}));
evuios.on('permission.changed', () => load().catch(() => {}));
setInterval(() => !document.hidden && load().catch(() => {}), 60_000);
load().catch(failed);
