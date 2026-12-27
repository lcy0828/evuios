// 规则里的每一种写法：菜单里叫什么，要填什么，怎样写成规则，怎样从规则读回来。
// 规则本身的格式见开发指南的“自动化”。

const [CAR, TIME, PLACE, NET, APPS] = ['车', '时间', '常去的地方', '网络', '其他应用'];
export const DAYS = { mon: '一', tue: '二', wed: '三', thu: '四', fri: '五', sat: '六', sun: '日' };

/** 不用填内容的。 */
const fixed = (group, label, rule) => ({ group, label, write: () => rule });
/** 填一个数的。`times`：界面上的一个单位在规则里是多少，例如一分钟是 60 秒。 */
const amount = (group, label, unit, preset, key, rest, times = 1, limits = {}) => ({
  group, label, fields: () => [{ key: 'n', type: 'number', unit, preset, ...limits }],
  write: ({ n }) => ({ ...rest, [key]: times === 1 ? n : Math.round(n * times) }), read: (r) => ({ n: r[key] / times }),
});
const PERCENT = { min: 0, max: 100 };

export const WHEN = {
  parked: fixed(CAR, '停稳并挂入 P 挡', { signal: 'vehicle.parked', becomes: true }),
  parked_for: amount(CAR, '停稳满', '分钟', 10, 'for_s', { signal: 'vehicle.parked', becomes: true }, 60, { min: 1 }),
  leaving: fixed(CAR, '挂入 D 挡', { signal: 'vehicle.gear', becomes: 'drive' }),
  soc_low: amount(CAR, '电量降到', '% 以下', 20, 'falls_below', { signal: 'vehicle.soc' }, 1, PERCENT),
  soc_high: amount(CAR, '电量升到', '% 以上', 80, 'rises_above', { signal: 'vehicle.soc' }, 1, PERCENT),
  speed: amount(CAR, '车速超过', 'km/h', 120, 'rises_above', { signal: 'vehicle.speed' }, 1, { min: 0 }),
  screen_on: fixed(CAR, '屏幕亮起', { signal: 'vehicle.display_on', becomes: true }),
  screen_off: fixed(CAR, '屏幕关上', { signal: 'vehicle.display_on', becomes: false }),
  dark: fixed(CAR, '天黑了', { signal: 'vehicle.day_mode', becomes: false }),
  light: fixed(CAR, '天亮了', { signal: 'vehicle.day_mode', becomes: true }),
  daily: {
    group: TIME, label: '到时间', fields: () => [{ key: 'at', type: 'time', preset: '07:30' }, { key: 'days', type: 'days', preset: [], optional: true }, { type: 'word', text: '不选星期就是每天' }],
    // 到时间时车多半在休眠，一小时内醒来都算数。
    write: ({ at, days }) => ({ daily: at, ...(days.length && { days }), catch_up_s: 3600 }), read: (r) => ({ at: r.daily, days: r.days ?? [] }),
  },
  every: amount(TIME, '每隔', '分钟', 30, 'every_s', {}, 60, { min: 1 }),
};

export const IF = {
  soc_lt: amount(CAR, '电量低于', '%', 30, 'lt', { signal: 'vehicle.soc' }, 1, PERCENT),
  soc_gt: amount(CAR, '电量高于', '%', 60, 'gt', { signal: 'vehicle.soc' }, 1, PERCENT),
  parked: fixed(CAR, '已停稳', { signal: 'vehicle.parked', eq: true }),
  moving: fixed(CAR, '还没停稳', { signal: 'vehicle.parked', eq: false }),
  screen_on: fixed(CAR, '屏幕亮着', { signal: 'vehicle.display_on', eq: true }),
  screen_off: fixed(CAR, '屏幕关着', { signal: 'vehicle.display_on', eq: false }),
  dark: fixed(CAR, '天黑时', { signal: 'vehicle.day_mode', eq: false }),
  light: fixed(CAR, '天亮时', { signal: 'vehicle.day_mode', eq: true }),
  time: {
    group: TIME, label: '时间在', fields: () => [{ key: 'from', type: 'time', preset: '22:00' }, { type: 'word', text: '到' }, { key: 'to', type: 'time', preset: '06:00' }],
    write: ({ from, to }) => ({ after: from, before: to }), read: (r) => ({ from: r.after, to: r.before }),
  },
  days: { group: TIME, label: '是星期', fields: () => [{ key: 'days', type: 'days', preset: ['mon', 'tue', 'wed', 'thu', 'fri'] }], write: ({ days }) => ({ days }), read: (r) => ({ days: r.days ?? [] }) },
  // 只能写在步骤上，用来看前面某一步得到的内容。
  answer: {
    group: '前面的步骤', label: '得到的内容里', late: true,
    fields: ({ to }) => [
      { key: 'ref', type: 'ref' },
      { key: 'op', type: 'select', preset: 'eq', options: typeof to === 'boolean' ? { eq: '是' } : { eq: '是', ne: '不是', gt: '高于', lt: '低于' } },
      typeof to === 'boolean' ? { key: 'to', type: 'select', options: { true: '是', false: '否' }, bool: true } : { key: 'to', type: typeof to === 'number' ? 'number' : 'text', preset: '' },
    ],
    write: ({ ref, op, to }) => ({ value: `{{${ref}}}`, [op]: to }),
    read: (r) => { const op = ['eq', 'ne', 'gt', 'lt'].find((k) => k in r); return { ref: /^\{\{([^{}|]+)\}\}$/.exec(r.value)?.[1], op, to: r[op] }; },
  },
};

const body = (label, action) => ({ ...fixed(CAR, label, { call: 'vehicle.body.command', params: { action } }), action });
/** 数字和是否不加引号发出去。 */
const literal = (s) => (/^(-?(0|[1-9]\d*)(\.\d+)?|true|false)$/.test(s) ? JSON.parse(s) : s);
/** 没写开头的网址：家里的设备多半没有加密，网站都有。 */
const whole = (url) => (/^(https?:\/\/|\{)/i.test(url) ? url : `${/^(\d+\.|localhost|[^/]*\.(local|lan|home)\b)/.test(url) || !/^[^/:]+\./.test(url) ? 'http' : 'https'}://${url}`);
const pairs = (lines) => lines.split('\n').filter((l) => l.trim()).map((l) => [l.split(':')[0].trim(), l.slice(l.indexOf(':') + 1).trim()]);

export const DO = {
  notify: { group: '提醒', label: '提醒我', fields: () => [{ key: 'text', type: 'text', hint: '提醒内容', words: true }], write: ({ text }) => ({ call: 'notify.show', params: { text, level: 'warning' } }), read: (r) => ({ text: r.params?.text }) },
  fetch: {
    // `result`：后面的步骤怎样取它得到的内容。
    group: NET, label: '请求网址', result: 'text',
    fields: ({ how }) => [
      { key: 'how', type: 'select', preset: 'get', options: { get: '取回内容', text: '发送文字', json: '发送数据' } },
      { key: 'url', type: 'text', hint: '网址，也可以是家里的设备' },
      how === 'text' && { key: 'body', type: 'text', hint: '要发送的文字' },
      how === 'json' && { key: 'rows', type: 'rows', preset: [['', '']] },
      { key: 'headers', type: 'lines', title: '请求头', hint: 'Authorization: Bearer …', optional: true },
    ].filter(Boolean),
    write: ({ as, how, url, body, rows, headers }) => ({
      call: 'net.fetch', as, params: {
        // 刚到家、车刚醒来时，网络往往还没通。
        url: whole(url.trim()), wait_s: 180, ...(headers?.trim() && { headers: Object.fromEntries(pairs(headers)) }),
        ...(how === 'text' && { body }), ...(how === 'json' && { json: Object.fromEntries(rows.map(([k, v]) => [k, literal(v)])) }),
      },
    }),
    read: ({ call, as, params: p }) => call === 'net.fetch' && {
      as, how: p.json ? 'json' : p.body !== undefined ? 'text' : 'get', url: p.url, headers: Object.entries(p.headers ?? {}).map((x) => x.join(': ')).join('\n'),
      ...(p.body !== undefined && { body: p.body }), ...(p.json && { rows: Object.entries(p.json).map(([k, v]) => [k, String(v)]) }),
    },
  },
  close: body('关上车窗', 'close_windows'),
  vent: body('开窗通风', 'vent_windows'),
  charge: body('打开充电口', 'open_charge_port'),
  trunk: body('打开后备箱', 'open_rear_trunk'),
  lock: body('锁上车门', 'lock_doors'),
  awake: {
    group: CAR, label: '锁车后保持唤醒', fields: () => [{ key: 'n', type: 'number', unit: '分钟', min: 1, max: 10080, preset: 60 }],
    write: ({ n }) => ({ call: 'power.keep_awake', params: { minutes: n } }), read: (r) => ({ n: r.params?.minutes }),
  },
  wait: amount(TIME, '等', '分钟', 3, 'wait_s', {}, 60, { min: 0.1 }),
  until: {
    group: TIME, label: '等到', fields: () => [{ key: 'cond', type: 'cond', preset: { kind: 'parked', v: {} } }, { type: 'word', text: '最多等' }, { key: 'n', type: 'number', unit: '分钟', min: 1, preset: 10 }],
    write: ({ cond, n }) => ({ wait_until: [write(IF, cond)], timeout_s: Math.round(n * 60) }),
    read: (r) => { const cond = r.wait_until?.length === 1 && read(IF, r.wait_until[0]); return cond && { cond, n: r.timeout_s / 60 }; },
  },
};

export const GAPS = { 0: '每次都执行', 1800: '半小时内只执行一次', 43200: '12 小时内只执行一次' };

// ---------------------------------------------------------------- 规则和表单互换

const write = (table, { kind, v }) => table[kind].write(v);
const tidy = (v) => JSON.stringify(v, (_, x) => (x && typeof x === 'object' && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).filter(([, y]) => y != null).sort()) : x));
/** 是表里的哪一种。写出来和原来一样才算，所以不会悄悄丢掉什么。 */
function read(table, rule) {
  for (const [kind, k] of Object.entries(table)) {
    if (!k.write) continue;
    const v = k.read ? k.read(rule) : {};
    try { if (v && tidy(k.write(v)) === tidy(rule)) return { kind, v }; } catch { /* 缺了它要的内容，不是这一种。 */ }
  }
  return null;
}

/** 新的一行，填好平时的值。 */
export const fresh = (kind) => ({ kind, v: {} });
/** 这一行要填什么。还没有值的先填上平时的。 */
export function fields(table, { kind, v }) {
  const all = table[kind].fields?.(v) ?? [];
  for (const f of all) if (f.key && !(f.key in v)) v[f.key] = structuredClone(f.preset ?? '');
  return all;
}
/** 还没填，或者超出了范围。 */
export function missing(f, v) {
  const x = v[f.key];
  if (!f.key || f.optional) return false;
  if (f.type === 'cond') return fields(IF, x).some((y) => missing(y, x.v));
  if (f.type === 'rows') return !x.length || x.some(([k]) => !k.trim());
  if (f.type === 'days') return !x.length;
  return x === '' || x === undefined || (f.type === 'number' && !(x >= (f.min ?? -Infinity) && x <= (f.max ?? Infinity)));
}

export function toRule(f) {
  return {
    id: f.id ?? `r-${Math.random().toString(36).slice(2, 10)}`, title: f.title.trim() || name(f),
    ...(f.when.length && { on: f.when.map((x) => write(WHEN, x)) }), if: f.ifs.map((x) => write(IF, x)),
    do: f.steps.map((s) => ({ ...write(DO, s), ...(s.ifs.length && { if: s.ifs.map((x) => write(IF, x)) }) })), cooldown_s: f.when.length ? f.gap : 0,
  };
}
/** 不是用这个应用编的规则，或者用到的应用已经卸载，就读不回来，返回 null。 */
export function toForm(r) {
  const when = [r.on ?? []].flat().map((x) => read(WHEN, x));
  const ifs = (r.if ?? []).map((x) => read(IF, x));
  const steps = r.do.map(({ if: only = [], ...x }) => { const s = read(DO, x), all = only.map((c) => read(IF, c)); return s && all.every(Boolean) && { ...s, ifs: all }; });
  return [...when, ...ifs, ...steps].every(Boolean) ? { id: r.id, title: r.title, gap: r.cooldown_s ?? 0, when, ifs, steps } : null;
}
/** 车主没有起名时，用开头和第一步当名字。 */
function name(f) {
  const say = (table, x) => {
    const [first] = fields(table, x), n = x.v[first?.key], unit = first?.unit ?? '';
    return table[x.kind].label + (first?.type === 'number' ? ` ${n}${/^%|^$/.test(unit) ? '' : ' '}${unit}` : first?.type === 'time' ? ` ${n}` : '');
  };
  return [...[...f.when.slice(0, 1).map((x) => say(WHEN, x)), say(DO, f.steps[0])].join('，')].slice(0, 60).join('');
}

// ---------------------------------------------------------------- 这台车上有的

/** 能插进文字里的读数：规则里的名字 → 给车主看的名字和现在的值。`raw`：只适合发给程序，不适合给人看。 */
export const READ = {};
const drop = (is) => { for (const t of [WHEN, IF, DO, READ]) for (const k of Object.keys(t)) if (is(k)) delete t[k]; };
/** 得到允许没有。还没有决定时，菜单里留一项，选了它就问车主。 */
async function allowed(cap, group, label) {
  const grant = (await evuios.permissions.status())[cap], key = `ask-${cap}`;
  for (const t of [WHEN, IF]) { delete t[key]; if (grant === 'ask') t[key] = { group, label, ask: cap }; }
  return grant === 'while_using' || grant === 'always';
}

export async function loadCar() {
  const s = await evuios.vehicle.state().catch(() => ({}));
  const now = new Date();
  Object.assign(READ, {
    'vehicle.soc': { name: '电量', now: s.soc?.value }, 'vehicle.speed': { name: '车速', now: s.speed?.value },
    'now.time': { name: '现在的时间', now: now.toTimeString().slice(0, 5) }, 'now.date': { name: '今天的日期', now: now.toLocaleDateString('sv') },
    'vehicle.gear': { name: '挡位', now: s.gear?.value, raw: true }, 'vehicle.parked': { name: '是否停稳', now: s.parked, raw: true },
  });
}

// 都先取齐再换掉旧的，正在编的表单不会碰到缺一半的菜单。

/** 车主起过名字的地方。返回有没有。 */
export async function loadPlaces() {
  const places = (await allowed('places', PLACE, '到了或离开常去的地方…')) ? await evuios.places.list() : [];
  drop((k) => k.startsWith('place.'));
  for (const { id, name, signal, here } of places) {
    const n = id === 'home' || id === 'work' ? name : `“${name}”`;
    WHEN[`${signal} in`] = fixed(PLACE, `到${n}`, { signal, becomes: true });
    WHEN[`${signal} out`] = fixed(PLACE, `离开${n}`, { signal, becomes: false });
    IF[`${signal} in`] = fixed(PLACE, `在${n}`, { signal, eq: true });
    IF[`${signal} out`] = fixed(PLACE, `不在${n}`, { signal, eq: false });
    READ[signal] = { name: `是否在${n}`, now: here, raw: true };
  }
  return places.length > 0;
}

const states = (s) => (s.type === 'bool' ? [[true, s.on], [false, s.off]] : s.type === 'choice' ? s.options.map((o) => [o.value, o.label]) : []);

/** 别的应用提供的读数和能做的事。返回有没有读数。 */
export async function loadApps() {
  // 车主不让这里请其他应用帮忙时，就没有可选的。
  const helpers = (await evuios.actions.list().catch(() => [])).filter((x) => x.grant !== 'deny');
  const apps = (await allowed('signals', APPS, '其他应用的读数…')) ? await evuios.signals.list() : [];
  drop((k) => k.includes('/'));
  for (const app of helpers) {
    for (const a of app.actions) {
      const asks = a.confirm === 'every_time' || (a.confirm && app.grant === 'every_time');
      const label = `${asks ? '问我要不要' : ''}让${app.name}${a.title}`;
      const run = (as, value) => ({ call: 'actions.run', as, params: { action: a.name, ...(value !== undefined && { value }), timeout_s: 120 } });
      const add = (key, more, title = label) => { DO[key] = { group: APPS, label: title, result: 'value', ...more }; };
      const filled = (field) => ({ fields: () => [{ key: 'x', ...field }], write: ({ as, x }) => run(as, x), read: (r) => ({ as: r.as, x: r.params?.value }) });
      const i = a.input;
      if (!i) add(a.name, { write: ({ as }) => run(as), read: (r) => ({ as: r.as }) });
      else if (i.type === 'number') add(a.name, filled({ type: 'number', unit: i.unit, min: i.min, max: i.max }));
      else if (i.type === 'text') add(a.name, filled({ type: 'text' }));
      // 只有程序看得懂的内容不能在这里填。
      else for (const [v, state] of states(i)) add(`${a.name} ${v}`, { write: ({ as }) => run(as, v), read: (r) => ({ as: r.as }) }, `${label}：${state}`);
    }
  }
  for (const app of apps) {
    for (const { name: signal, title, type, unit = '', min, max, value, ...s } of app.signals) {
      const name = `${app.name}：${title}`;
      READ[signal] = { name, now: value, raw: type !== 'number' && type !== 'text' };
      if (type === 'number') {
        const add = (table, key, label, after) => { table[`${signal} ${key}`] = amount(APPS, `${name}${label}`, `${unit}${after}`, '', key, { signal }, 1, { min, max }); };
        add(WHEN, 'falls_below', '降到', ' 以下'), add(WHEN, 'rises_above', '升到', ' 以上'), add(IF, 'lt', '低于', ''), add(IF, 'gt', '高于', '');
      }
      if (type === 'text') WHEN[signal] = fixed(APPS, `${name}变了`, { signal });
      for (const [v, state] of states({ type, ...s })) {
        WHEN[`${signal} ${v}`] = fixed(APPS, `${name}变为${state}`, { signal, becomes: v });
        IF[`${signal} ${v}`] = fixed(APPS, `${name}为${state}`, { signal, eq: v });
      }
    }
  }
  return apps.length > 0;
}
