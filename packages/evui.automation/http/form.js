// 编一条规则：什么时候、如果、就。
import { DAYS, DO, GAPS, IF, READ, WHEN, fields, fresh, loadApps, loadPlaces, missing, toRule } from './kinds.js';

export const $ = (id) => document.getElementById(id);
export const el = (tag, props = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) k in e ? (e[k] = v) : e.setAttribute(k, v);
  e.append(...kids.flat(9).filter((k) => k || k === 0));
  return e;
};
export const button = (label, onclick, style = '', more = {}) => el('button', { type: 'button', className: `evui-btn ${style}`, onclick, ...more }, label);

/** 正在编的规则，和把它重新画一遍。 */
let form, draw;
/** 给车主的一句说明，和点过保存没有：点过以后，没填好的标红。 */
let hint, checked;

// ---------------------------------------------------------------- 文字里的读数

// 规则里写 `{{vehicle.soc}}`，给车主看的是 `{电量}`；前面步骤得到的是 `{第 1 步得到的内容}` 和 `{第 1 步：today.high}`。
// 换不回原样的就不换，原样给车主看。

const SLOT = /\{\{([^{}|]+)\}\}/g;
function nameOf(ref) {
  const [, as, path] = /^(\w+)\.(.+)$/.exec(ref) ?? [];
  const i = form.steps.findIndex((s) => as && s.v.as === as);
  const name = i < 0 ? READ[ref]?.name : `第 ${i + 1} 步${path === DO[form.steps[i].kind].result ? '得到的内容' : `：${path.replace(/^json\.?/, '')}`}`;
  return name && refOf(name) === ref ? name : undefined;
}
function refOf(name) {
  const [, n, path] = /^第 (\d+) 步(?:得到的内容|：(.*))$/.exec(name) ?? [];
  const step = form.steps[n - 1];
  if (!step?.v.as) return Object.keys(READ).find((k) => READ[k].name === name);
  return `${step.v.as}.${path === undefined ? DO[step.kind].result : jsonRef(path)}`;
}
const jsonRef = (path) => `json${/^(\[|$)/.test(path) ? '' : '.'}${path}`;
const shown = (text) => String(text).replace(SLOT, (all, ref) => { const name = nameOf(ref); return name ? `{${name}}` : all; });
const stored = (text) => text.replace(/\{\{?([^{}]+)\}?\}/g, (all, name) => { const ref = refOf(name); return ref ? `{{${ref}}}` : all; });

/** 试着请求过的结果：步骤的名字 → `{ text, json }`。只在编的时候留着。 */
const tried = new Map();
/** 占位符换成现在的值，真的请求一次。 */
async function tryStep(step) {
  const value = (ref) => {
    if (!READ[ref]) throw new Error('这一步用到了前面得到的内容，不能单独试。先保存，再点“执行一次”。');
    return READ[ref].now ?? '';
  };
  const filled = (_, v) => (typeof v !== 'string' ? v : /^\{\{[^{}|]+\}\}$/.test(v) ? value(v.slice(2, -2)) : v.replace(SLOT, (_, ref) => value(ref)));
  const { url, headers, json, body = json && JSON.stringify(json) } = JSON.parse(JSON.stringify(DO.fetch.write(step.v).params), filled);
  const r = await evuios.net.fetch(url, { headers: { ...(json && { 'Content-Type': 'application/json' }), ...headers }, ...(body !== undefined && { method: 'POST', body }) });
  const got = { text: await r.text() };
  if (!r.ok) throw new Error(`对方回答了错误 ${r.status}`);
  try { got.json = JSON.parse(got.text); } catch { /* 是一段文字。 */ }
  tried.set(step.v.as, got);
}

const MOST = 200;
/** JSON 里能取的每一项：取它的写法和值。名字里有特殊符号的取不了。 */
function leaves(v, path = '', out = []) {
  if (out.length > MOST || v === null) return out;
  if (typeof v !== 'object') out.push([path, v]);
  else if (Array.isArray(v)) v.forEach((x, i) => leaves(x, `${path}[${i}]`, out));
  else for (const [k, x] of Object.entries(v)) if (/^[^./[\]{}|]+$/.test(k) && k === k.trim()) leaves(x, path ? `${path}.${k}` : k, out);
  return out;
}

/** 请车主选一项，返回 `{ ref, now }`，没有选返回 null。`before`：能用得到的内容的那几步。`own`：也列出车和其他应用的读数。`words`：是给人看的。 */
function choose(title, before, { own = true, words } = {}) {
  const box = $('pick'), page = el('div', { className: 'evui-stack' });
  return new Promise((done) => {
    const item = (name, now, ref) => el('button', { type: 'button', className: 'evui-item', onclick: () => { done({ ref, now }); box.close(); } },
      el('span', { className: 'evui-grow evui-text' }, name), el('span', { className: 'evui-muted now' }, now === true ? '是' : now === false ? '否' : String(now ?? '').slice(0, 80)));
    const ofStep = (step, busy) => {
      const k = DO[step.kind], as = step.v.as, got = tried.get(as), all = got?.json === undefined ? [] : leaves(got.json);
      const label = busy === step ? '正在请求…' : got ? '再请求一次' : step.v.how === 'get' ? '请求一次，看看有什么' : '真的发送一次，看看回答';
      return el('div', { className: 'evui-stack from' },
        el('div', { className: 'evui-row evui-wrap' }, el('strong', { className: 'evui-grow' }, `第 ${form.steps.indexOf(step) + 1} 步：${k.label}`),
          step.kind === 'fetch' && button(label, () => { fill(step); tryStep(step).then(() => fill(), (e) => fill(null, e.message)); }, '', { disabled: !!busy })),
        el('div', { className: 'evui-list' }, item('得到的全部内容', got?.text, `${as}.${k.result}`), all.slice(0, MOST).map(([path, v]) => item(path || '其中的值', v, `${as}.${jsonRef(path)}`))),
        all.length > MOST && el('p', { className: 'evui-small evui-muted' }, `内容太多，只列出前 ${MOST} 项。`));
    };
    const fill = (busy, problem) => page.replaceChildren(...[
      el('div', { className: 'evui-row' }, el('h2', { className: 'evui-heading evui-grow' }, title), button('取消', () => box.close())),
      problem && el('p', { className: 'bad', role: 'alert' }, problem),
      own && el('div', { className: 'evui-list' }, Object.entries(READ).filter(([, r]) => !(words && r.raw)).map(([ref, r]) => item(r.name, r.now, ref))),
      ...before.map((step) => ofStep(step, busy)),
    ].filter(Boolean));
    fill();
    box.replaceChildren(page);
    box.onclose = () => done(null);
    box.showModal();
  });
}

// ---------------------------------------------------------------- 一行一行

/** 下拉菜单，同一组的放在一起。`late`：前面有步骤得到了内容，可以看它。 */
function menu(table, value, change, late) {
  const groups = {};
  for (const [k, t] of Object.entries(table)) if (k === value || !(t.absent || (t.late && !late))) (groups[t.group ?? ''] ??= []).push(el('option', { value: k, selected: k === value }, t.label ?? t));
  return el('select', { className: 'evui-input', onchange: (e) => change(e.target.value) }, Object.entries(groups).map(([label, all]) => (label ? el('optgroup', { label }, all) : all)));
}

/** 能插入读数的一行文字。 */
function words(value, set, { hint: placeholder = '', bad, ...spec }, before) {
  const input = el('input', { className: `evui-input evui-grow${bad ? ' missing' : ''}`, value: shown(value), placeholder, oninput: () => set(stored(input.value)) });
  const insert = async () => {
    const { selectionStart: from, selectionEnd: to } = input, got = await choose('插入什么', before, spec);
    if (!got) return;
    input.setRangeText(`{${nameOf(got.ref) ?? `{${got.ref}}`}}`, from, to, 'end');
    input.oninput();
    input.focus();
  };
  return el('span', { className: 'line evui-grow' }, input, button('插入读数', insert));
}

const remove = (work) => button('✕', () => { work(); draw(); }, 'evui-btn-quiet', { 'aria-label': '移除' });

/** 一行里要填的一格。 */
function field(spec, v, before) {
  const value = v[spec.key], set = (x) => { v[spec.key] = x; }, redo = (x) => { set(x); draw(); };
  const bad = checked && missing(spec, v), look = (more) => `evui-input ${more}${bad ? ' missing' : ''}`;
  switch (spec.type) {
    case 'word': return el('span', { className: 'evui-muted' }, spec.text);
    case 'number': return [el('input', { className: look('number'), type: 'number', step: 'any', value, ...('min' in spec && { min: spec.min ?? '', max: spec.max ?? '' }), oninput: (e) => set(e.target.valueAsNumber) }), spec.unit && el('span', {}, spec.unit)];
    case 'time': return el('input', { className: look('time'), type: 'time', value, oninput: (e) => set(e.target.value) });
    case 'days': return el('span', { className: `days${bad ? ' missing' : ''}` }, Object.entries(DAYS).map(([day, name]) =>
      el('button', { type: 'button', 'aria-pressed': value.includes(day), 'aria-label': `星期${name}`, onclick: () => redo(Object.keys(DAYS).filter((d) => (d === day) !== value.includes(d))) }, name)));
    case 'select': return menu(spec.options, String(value), (x) => redo(spec.bool ? x === 'true' : x));
    case 'text': return words(value, set, { ...spec, bad }, before);
    case 'rows': return el('div', { className: 'evui-stack' }, value.map((row, i) => el('div', { className: 'line' },
      el('input', { className: `evui-input name${bad && !row[0].trim() ? ' missing' : ''}`, value: row[0], placeholder: '名字', oninput: (e) => { row[0] = e.target.value; } }), '=',
      words(row[1], (x) => { row[1] = x; }, { hint: '内容' }, before), value.length > 1 && remove(() => value.splice(i, 1)))), add('再加一项', () => value.push(['', ''])));
    case 'lines': return el('details', { open: !!value }, el('summary', { className: 'evui-small evui-muted' }, spec.title), el('textarea', { className: 'evui-input', rows: 2, value, placeholder: spec.hint, oninput: (e) => set(e.target.value) }));
    case 'cond': return line(IF, value, redo);
    case 'ref': return button(value ? nameOf(value) ?? value : '选一项…', async () => {
      const got = await choose('看哪一项', before, { own: false });
      if (got) { Object.assign(v, { ref: got.ref, op: typeof got.now === 'number' ? 'gt' : 'eq', to: got.now ?? '' }); draw(); }
    }, bad ? 'missing' : '');
  }
}

/** 菜单里还没得到允许的那一项：先问车主，再换成真正的选项。 */
async function ask(cap) {
  try {
    const grant = await evuios.permissions.request(cap), any = cap === 'places' ? await loadPlaces() : await loadApps();
    hint = grant === 'deny' ? '没有得到允许，可以在设置里改。' : any ? '已经加进选项里了。'
      : cap === 'places' ? '还没有设置家或公司。把车停在那里，打开 EvuiOS 设置 → 常去的地方，点“设为这里”。' : '还没有应用提供读数。行程记录提供行驶时间和停车掉电，可以在商店安装。';
  } catch (e) { hint = e.message; }
  draw();
}

/** 选一种写法，填它要的内容。换成别的写法时交给 `change`。 */
function line(table, x, change, { before = [], first, last } = {}) {
  const pick = (kind) => { const { ask: cap } = table[kind]; if (cap) return ask(cap); hint = ''; change(fresh(kind)); };
  const wide = (spec) => ['rows', 'lines'].includes(spec.type), all = fields(table, x);
  return el('div', { className: 'evui-stack' },
    el('div', { className: 'line' }, first, menu(table, x.kind, pick, before.length > 0), all.filter((s) => !wide(s)).map((s) => field(s, x.v, before)), last),
    all.filter(wide).map((s) => el('div', { className: 'in' }, field(s, x.v, before))));
}
const word = (w) => el('b', { className: 'word' }, w);
/** 一组写法，每一行都能换、能移除。 */
const lines = (table, all, first, join, before) => all.map((x, i) => line(table, x, (y) => { all[i] = y; draw(); }, { before, first: word(i ? join : first), last: remove(() => all.splice(i, 1)) }));
const add = (label, work) => el('div', {}, button(`＋ ${label}`, () => { work(); draw(); }, 'evui-btn-quiet add'));
/** 还没有用过的第一种。 */
function another(table, all) {
  const can = Object.keys(table).filter((k) => !table[k].ask && !table[k].late && !table[k].absent);
  return fresh(can.find((k) => !all.some((x) => x.kind === k)) ?? can[0]);
}

/** 会得到内容的步骤要有个名字，后面才能用。 */
function named(step) {
  if (!DO[step.kind].result || step.v.as) return step;
  let n = 1;
  while (form.steps.some((s) => s.v.as === `a${n}`)) n++;
  step.v.as = `a${n}`;
  tried.delete(step.v.as);
  return step;
}
function step(s, i) {
  const all = form.steps, before = all.slice(0, i).filter((x) => x.v.as);
  return el('div', { className: 'step evui-stack' },
    line(DO, s, (y) => { all[i] = named({ ...y, ifs: s.ifs }); draw(); }, {
      before, first: word(i + 1),
      last: all.length > 1 && el('span', { className: 'last' }, i > 0 && button('↑', () => { all.splice(i - 1, 2, s, all[i - 1]); draw(); }, 'evui-btn-quiet', { 'aria-label': '往前移' }), remove(() => all.splice(i, 1))),
    }),
    el('div', { className: 'in evui-stack' }, lines(IF, s.ifs, '只在', '并且', before),
      add(s.ifs.length ? '并且' : '满足条件才做这一步', () => s.ifs.push(before.length && !s.ifs.length ? fresh('answer') : another(IF, s.ifs)))));
}

// ---------------------------------------------------------------- 整张表

const card = (title, note, ...rows) => el('section', { className: 'evui-card evui-stack' }, el('div', {}, el('h2', { className: 'evui-heading' }, title), el('p', { className: 'evui-small evui-muted' }, note)), rows);

/** 编完、删掉或者放弃以后才返回。给的是 `toForm` 的结果，或者 `{ id, title, fixed }`：不能在这里改的，只能看和删，`fixed` 是它的说明。 */
export function edit(given) {
  form = structuredClone(given);
  [hint, checked] = ['', false];
  tried.clear();
  form.steps?.forEach(named);
  const initialSnap = JSON.stringify(form);
  const isDirty = () => !form.fixed && JSON.stringify(form) !== initialSnap;
  return new Promise((done) => {
    let closed = false, pushedHistory = false;
    if (location.hash !== '#edit') {
      try {
        history.pushState({ evuiEdit: true }, '', '#edit');
        pushedHistory = true;
      } catch { /* ignore */ }
    }
    const onBeforeUnload = (e) => { if (!closed && isDirty()) e.preventDefault(); };
    const onPopState = () => { if (location.hash !== '#edit') close(true); };
    addEventListener('beforeunload', onBeforeUnload);
    addEventListener('popstate', onPopState);
    const close = (fromHistory = false) => {
      if (closed) return;
      closed = true;
      removeEventListener('beforeunload', onBeforeUnload);
      removeEventListener('popstate', onPopState);
      if ($('pick')?.open) $('pick').close();
      $('form').hidden = true;
      $('form').replaceChildren();
      $('home').hidden = false;
      if (!fromHistory && pushedHistory && location.hash === '#edit') {
        try { history.back(); } catch { /* ignore */ }
      }
      done();
    };
    /** 做完就关上，没做成就说明原因。车主在系统的确认框里点了取消，也算做完。 */
    const run = (work) => async (e) => {
      e.target.disabled = true;
      try { await work(); } catch (x) { if (x.code !== 'cancelled_by_owner') { hint = ''; return paint(x.message); } }
      close();
    };
    const save = run(async () => {
      checked = true;
      const { when, ifs, steps } = form;
      const all = [...when.map((x) => [WHEN, x]), ...ifs.map((x) => [IF, x]), ...steps.flatMap((s) => [[DO, s], ...s.ifs.map((x) => [IF, x])])];
      if (all.some(([table, x]) => fields(table, x).some((s) => missing(s, x.v)))) throw new Error('标红的地方还没填好。');
      const rule = toRule(form);
      await evuios.automation.save(rule);
      form.id = rule.id;
      await evuios.automation.enable(rule.id);
    });
    const erase = (e) => { e.target.textContent = '再点一次就删除'; e.target.onclick = run(() => evuios.automation.remove(form.id)); };
    const whole = () => [
      card('什么时候', '任何一个发生就开始。', lines(WHEN, form.when, '', '或者'),
        form.when.length ? el('div', { className: 'line' }, word(), menu(GAPS, String(form.gap), (v) => { form.gap = Number(v); })) : el('p', {}, '不会自己开始，只在你点“执行一次”时做。'),
        el('div', { className: 'in' }, add(form.when.length ? '或者' : '加一个时机', () => form.when.push(another(WHEN, form.when))))),
      card('如果', '全都满足才做。读不到的算不满足。', lines(IF, form.ifs, '', '并且'), el('div', { className: 'in' }, add(form.ifs.length ? '并且' : '加一个条件', () => form.ifs.push(another(IF, form.ifs))))),
      card('就', '一步一步做，有一步没做成就停下。', form.steps.map(step), el('div', { className: 'in' }, add('然后', () => form.steps.push({ ...fresh('notify'), ifs: [] })))),
      el('div', { className: 'evui-card line' }, el('b', {}, '名称'), el('input', { className: 'evui-input evui-grow', maxLength: 60, value: form.title, placeholder: '可以不填', 'aria-label': '名称', oninput: (e) => { form.title = e.target.value; } })),
    ];
    const paint = (problem) => $('form').replaceChildren(...[
      // 滚到下面时也看得到。
      el('header', { className: 'evui-stack top' },
        el('div', { className: 'evui-row evui-wrap' }, button('‹ 返回', () => close(false)), el('h1', { className: 'evui-title evui-grow' }, form.fixed ? form.title : form.id ? '修改规则' : '新建规则'), !form.fixed && button('保存并启用', save, 'evui-btn-primary')),
        problem && el('p', { className: 'bad', role: 'alert' }, problem), hint && el('p', { role: 'status' }, hint)),
      ...(form.fixed ? [el('div', { className: 'evui-card evui-stack' }, form.fixed.split('\n').map((t) => el('p', {}, t)), el('p', { className: 'evui-small evui-muted' }, '这条规则不能在这里改，用到的应用可能已经卸载了。'))] : whole()),
      form.id && el('div', {}, button('删除这条规则', erase, 'evui-btn-danger')),
    ].filter(Boolean));
    draw = () => paint();
    draw();
    $('home').hidden = true;
    $('form').hidden = false;
    scrollTo(0, 0);
  });
}
