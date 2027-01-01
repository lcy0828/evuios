// EvuiOS 自己的页面共用的部分：调用接口、事件、系统弹窗。
// 应用的名称和文字一律按纯文本显示，不拼接成 HTML。
'use strict';
const SYS = window.__SYS__ ?? {};
/** 首页和设置显示在桌面的窗格里，跳转、事件和弹窗都走桌面。单独打开时没有。 */
const DESK = window.parent !== window && window.__SYS__ ? window.parent : null;

function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props ?? {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    else if (k in el && k !== 'style' && typeof v !== 'string') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...children.flat(9).filter((c) => c != null && c !== false));
  return el;
}
const $ = (s) => document.querySelector(s);
const hasVeil = () => !!(
  (DESK ?? window).document.querySelector('.veil') ||
  document.querySelector('.veil') ||
  (!DESK && window.Desk?.hasInnerVeil?.())
);

const Sys = {
  car: null,
  listeners: {},
  others: [],
  isMine: (page) => page === SYS.page,
  on(name, fn) { (this.listeners[name] ??= []).push(fn); },
  emit(name, data) { for (const fn of this.listeners[name] ?? []) fn(data); for (const s of this.others) s.emit(name, data); },
  /** 去首页、设置或应用。 */
  go(path) { if (DESK) DESK.Desk.go(path); else location.href = path; },
  visible: () => document.visibilityState === 'visible' && (!DESK || DESK.Desk.shows(window)),

  /** 本页的随机名字和请求的序号。断线重发时序号不变，同一件事不会做两遍。 */
  name: [...crypto.getRandomValues(new Uint8Array(12))].map((b) => b.toString(16).padStart(2, '0')).join(''),
  sent: 0,
  /** 等着重发的请求。事件连接一恢复就不用再等。 */
  waiting: new Set(),

  async call(method, params = {}) {
    const once = `${this.name}.${++this.sent}`;
    let r, text;
    for (const wait of [150, 400, 1000, 2000, 3000, 4000, 5000, 5000, 0]) {
      try {
        r = await fetch('/api/v2/system/call', {
          method: 'POST', headers: { 'Content-Type': 'application/json', 'X-EvuiOS-Owner': SYS.owner, 'X-EvuiOS-Once': once }, body: JSON.stringify({ method, params }),
        });
        text = await r.text();
        break;
      } catch {
        if (!wait) throw new Error('和 EvuiOS 的连接断了，请看看有没有做成，再决定是否重试');
        await new Promise((ok) => { const go = () => { clearTimeout(timer); this.waiting.delete(go); ok(); }, timer = setTimeout(go, wait); this.waiting.add(go); });
      }
    }
    if (r.status === 401 || r.status === 423) { (DESK ?? window).location.reload(); return new Promise(() => {}); }
    let v = {};
    try { v = JSON.parse(text); } catch { /* 下面统一说明 */ }
    if (!r.ok || !v.ok) throw new Error(v.error?.message ?? '操作失败');
    return v.result;
  },

  /** 执行一个操作，期间按钮不可再点，失败时说明原因。 */
  async run(button, work) {
    if (button?.disabled) return;
    if (button) button.disabled = true;
    try { return await work(); } catch (e) { toast(e.message, 'warning'); } finally { if (button) button.disabled = false; }
  },

  connect() {
    if (DESK) {
      // 三个系统页同源保活，必须同时接收 theme.changed / state.changed 事件。
      const desk = DESK.Desk.sys;
      this._win = window;
      desk.others = desk.others.filter((s) => {
        if (s === this) return false;
        try { return !!(s._win && !s._win.closed && s._win.frameElement?.isConnected); } catch { return false; }
      });
      desk.others.push(this);
      window.addEventListener('pagehide', () => {
        desk.others = desk.others.filter((s) => s !== this);
      });
      if (desk.car) this.setCar(desk.car);
      window.addEventListener('hashchange', () => DESK.Desk.moved(location.hash));
      let lastAct = 0;
      const act = () => {
        const t = Date.now();
        if (t - lastAct > 800) { lastAct = t; DESK.Desk?.noteActivity?.(); }
      };
      for (const ev of ['pointerdown', 'keydown', 'wheel', 'touchstart']) {
        window.addEventListener(ev, act, { passive: true });
      }
      return;
    }
    if (!SYS.page) return;
    const s = new EventSource(`/api/v2/system/events?page=${SYS.page}&k=${SYS.owner}`);
    s.onopen = () => { for (const x of [this, ...this.others]) [...x.waiting].forEach((go) => go()); };
    s.onmessage = (m) => { const { name, data } = JSON.parse(m.data); this.emit(name, data); };
    s.onerror = () => {
      // 是不是在行驶，按最后知道的算。
      this.setCar({ ...this.car, connected: false, parked: false, gear: null });
      // 服务重启后旧页面的钥匙失效，等后台真正恢复响应再刷新，避免停在浏览器的断连白屏页。
      if (s.readyState === EventSource.CLOSED && !this.reloading) {
        this.reloading = true;
        const probe = async () => {
          const up = await fetch('/healthz', { cache: 'no-store' }).then((r) => r.ok, () => false);
          if (up) location.reload();
          else setTimeout(probe, 1500);
        };
        setTimeout(probe, 1500);
      }
    };
  },
  setCar(c) { this.car = c; for (const s of this.others) s.car = c; this.emit('car.view', c); },
};

/** 屏幕右下角：短消息和下载进度。 */
const corner = () => $('.toasts') ?? document.body.appendChild(h('div', { class: 'toasts', role: 'status' }));
function toast(text, level = 'info', from = '') {
  const el = h('div', { class: `notice ${level}` }, h('div', { class: 'evui-grow' }, from && h('div', { class: 'evui-small evui-muted' }, from), h('div', { class: 'said' }, text)));
  el.onclick = () => el.remove();
  corner().append(el);
  setTimeout(() => el.remove(), 8000);
  return el;
}

/** 选项带 `note` 时逐行列出，其余放在底部：一两个并排，再多就竖着排，会去做的在最上面。
 *  `icon` 是在问的应用，`beside` 时图标在标题左边；`notes` 是顺带说的，小一号、灰一些。
 *  返回一个对象：`answer` 在选择后得到选项的值，`close()` 收起，`text()` 是 `input` 里填的内容。
 *  `slow`：刚出现时按钮不可点，防止误触。 */
function dialog({ icon, beside, title, sub, body = [], caution, notes = [], choices, input, timeout, slow }) {
  let done, clock;
  const answer = new Promise((ok) => { done = ok; });
  const finish = (v) => { clearTimeout(clock); veil.remove(); done(v); };
  const button = (c) => h('button', {
    class: c.note ? 'evui-item' : `evui-btn ${{ primary: 'evui-btn-primary', danger: 'evui-btn-danger' }[c.style] ?? ''}`, disabled: !!slow, onclick: () => finish(c.value),
  }, c.note ? [c.app_id ? h('img', { class: 'icon', src: `/icon/${c.app_id}`, alt: '' }) : ['car', 'phone'].includes(c.value) && h('span', { class: `icon ${c.value}` }), h('span', { class: 'evui-grow' }, h('strong', {}, c.label), h('span', { class: 'evui-small evui-muted' }, c.note)), '›'] : c.label);
  const rows = choices.filter((c) => c.note).map(button);
  const rest = choices.filter((c) => !c.note), side = rest.map(button);
  const cancel = side[rest.findIndex((c) => c.value === 'cancel')];
  const down = side.length > 2;
  // 问的是以后允不允许：几个答案一样重，先不决定就点右上角。
  const settles = down && rest.some((c) => c.value === 'deny') && rest.some((c) => c.value === 'always');
  if (settles) {
    side.forEach((b) => { b.className = 'evui-btn'; });
    cancel.className = 'later';
  }
  const shown = side.filter((b) => !settles || b !== cancel);
  if (down && rest.at(-1).style !== 'plain') shown.reverse();
  const buttons = [...rows, ...side];
  const isPwd = input?.type === 'password';
  let field;
  const getText = () => (input?.trim === false ? (field?.value ?? '') : (field?.value.trim() ?? ''));
  field = input && h('input', {
    id: `dlg-in-${++Sys.sent}`,
    class: 'evui-input evui-grow', style: 'width:100%',
    type: input.type ?? 'text',
    value: input.value ?? '', placeholder: input.placeholder ?? '', 'aria-label': input.label,
    autocapitalize: 'off', autocomplete: input.autocomplete ?? 'off', spellcheck: 'false',
    inputmode: input.inputmode ?? 'text', maxlength: String(input.maxlength ?? 200),
    onkeydown: (e) => { if (e.key === 'Enter' && !e.isComposing && e.keyCode !== 229 && getText() && !side.at(-1)?.disabled) finish(choices.at(-1).value); },
  });
  const eyeBtn = isPwd && input.revealable !== false && h('button', {
    type: 'button', class: 'evui-btn', style: 'min-height:48px;padding:0 14px;flex:none',
    onclick: () => {
      const show = field.type === 'password';
      field.type = show ? 'text' : 'password';
      eyeBtn.textContent = show ? '隐藏' : '显示';
      field.focus();
    },
  }, '显示');
  const fieldBox = field && h('div', { class: 'evui-stack', style: 'gap:6px' },
    h('label', { class: 'evui-small evui-muted', for: field.id }, input.label),
    eyeBtn ? h('div', { class: 'evui-row', style: 'gap:8px' }, field, eyeBtn) : field);
  const veil = h('div', { class: 'veil' }, h('div', { class: `dialog ${icon && !beside ? 'asks' : ''}`, role: 'alertdialog', 'aria-label': title },
    h('div', { class: `head ${beside ? 'beside' : ''}` }, icon && h('img', { class: 'icon', src: `/icon/${icon}`, alt: '' }), h('h2', {}, title), sub && h('div', { class: 'evui-muted evui-small' }, sub)),
    body, rows.length > 0 && h('div', { class: 'evui-list places' }, rows), fieldBox,
    caution && h('div', { class: 'says' }, String(caution).split('\n').map((c) => h('p', { class: 'caution' }, c))),
    notes.length > 0 && h('div', { class: 'says evui-small evui-muted' }, notes.map((n) => h('p', {}, n))),
    h('div', { class: `choices ${down ? 'down' : ''}` }, shown), settles && cancel));
  document.body.append(veil);
  if (field) setTimeout(() => field.focus(), 30);
  // 居中的字超过三行就不好读了
  const box = veil.firstChild;
  box.classList.toggle('long', [...box.querySelectorAll('p')].some((p) => p.clientHeight > 80));
  if (slow) setTimeout(() => buttons.forEach((b) => { b.disabled = false; }), 400);
  // 到时间就算取消。平时不催，最后十秒才数给他看。
  const count = (left) => { cancel.dataset.left = left; if (left > 1) clock = setTimeout(count, 1000, left - 1); };
  if (timeout && cancel) clock = setTimeout(count, Math.max(0, (timeout - 10) * 1000), Math.min(10, timeout));
  return { answer, close: () => finish('cancel'), text: getText, veil };
}
const ask = (o) => dialog({ ...o, choices: [{ value: 'cancel', label: '取消' }, { value: 'ok', label: o.ok ?? '确定', style: o.style ?? 'primary' }] }).answer.then((v) => v === 'ok');
window.dialog = dialog;
window.ask = ask;

// ------------------------------------------------ 权限和危险动作的询问

const prompts = new Map();
function showPrompt(p) {
  // 一般只有车机屏幕能回答。在自己的手机上也能做的事，应用在哪里打开就在哪里问。
  const here = SYS.in_car || (p.anywhere && p.page);
  if (DESK || !here || prompts.has(p.id) || (p.page && !Sys.isMine(p.page))) return;
  const code = p.code && h('pre', { class: 'script' }, p.code);
  const d = dialog({
    title: p.title, choices: p.choices, input: p.input, caution: p.caution, slow: true,
    // 装、卸和添加软件源说的是另一个应用，那里不放图标，免得看错。
    ...(p.install ? aboutInstall(p.install) : { icon: !p.anywhere && !p.input && !p.choices.some((c) => c.note) && p.app_id, sub: p.publisher, body: [p.lines.length > 0 && h('div', { class: 'says' }, p.lines.map((l) => h('p', {}, l))), code], notes: p.notes, timeout: p.timeout_s }),
  });
  // 写上几十个空行，后面的就在框外面了
  if (code && code.scrollHeight > code.clientHeight + 4) code.after(h('p', { class: 'evui-small evui-muted more' }, '还没有显示完，在框里往下滑能看到后面的。'));
  prompts.set(p.id, d);
  d.answer.then((value) => { if (prompts.delete(p.id)) Sys.call('prompt.answer', { id: p.id, value, text: d.text() }).catch(() => {}); });
}
Sys.on('prompt', showPrompt);
Sys.on('prompt.closed', ({ id }) => { const d = prompts.get(id); prompts.delete(id); d?.close(); });

Sys.on('hello', (v) => { if (DESK) return; 
  // 断线期间已经有结果的询问，不再留在屏幕上。
  for (const [id, d] of [...prompts]) if (!v.prompts.some((p) => p.id === id)) { prompts.delete(id); d.close(); }
  v.prompts.forEach(showPrompt);
  Sys.setCar(v.car);
});
Sys.on('car', (c) => { if (!DESK) Sys.setCar(c); });
Sys.on('locked', () => { if (!DESK) location.reload(); });
Sys.on('theme.changed', () => document.querySelectorAll('link[href*="evuios.css"]').forEach((old) => {
  const next = h('link', { rel: 'stylesheet', href: `/sdk/v1/evuios.css?t=${Date.now()}` });
  next.onload = () => old.remove();
  next.onerror = () => next.remove();
  old.after(next);
}));
const shown = new Map();
const takeDown = (n) => { const k = `${n.app_id} ${n.id}`; shown.get(k)?.remove(); shown.delete(k); return k; };
Sys.on('notice', (n) => { if (DESK) return; const k = takeDown(n); if (document.visibilityState === 'visible') shown.set(k, toast(n.text, n.level, n.app_name)); });
Sys.on('notice.cleared', takeDown);

// ------------------------------------------------ 下载和安装

const mb = (b) => (b < 1048576 ? `${Math.ceil(b / 1024)} KB` : b < 1048576000 ? `${(b / 1048576).toFixed(1)} MB` : `${(b / 1073741824).toFixed(1)} GB`);
const coming = new Map();
/** 正在下载什么、到哪里了。只在首页和设置里显示，不挡住应用。 */
Sys.on('install.progress', (p) => {
  if (!DESK) return;
  let c = coming.get(p.app_id);
  const end = () => { clearTimeout(c?.quiet); coming.delete(p.app_id); c?.el.remove(); };
  if (p.over) return end();
  if (!c) {
    c = { bar: h('i'), text: h('div', { class: 'evui-small evui-muted evui-num' }) };
    c.el = h('div', { class: 'notice', 'aria-live': 'off' }, h('div', { class: 'evui-grow evui-stack', style: 'gap:8px' }, h('strong', { class: 'clip' }, p.name), h('div', { class: 'meter' }, c.bar), c.text),
      h('button', { class: 'evui-btn', onclick: (e) => Sys.run(e.currentTarget, () => Sys.call('store.stop', { app_id: p.app_id })) }, '取消'));
    coming.set(p.app_id, c);
    corner().append(c.el);
  }
  if (p.have !== c.have) { c.have = p.have; c.since = Date.now(); }
  c.bar.style.width = `${(100 * p.have) / p.all}%`;
  c.text.textContent = p.have >= p.all ? '正在检查…' : `${Date.now() - c.since > 5000 ? '正在等网络，' : ''}已下载 ${mb(p.have)}，共 ${mb(p.all)}`;
  // 和 EvuiOS 的连接断了就先收起，恢复后会再出现。
  clearTimeout(c.quiet);
  c.quiet = setTimeout(end, 5000);
});

/** 能得到最高权限的应用，在哪里都看得出来。 */
const highTag = (a) => a.high && h('span', { class: 'evui-tag evui-tag-danger' }, '高权限');
/** 要装的是什么。EvuiOS 检查过以后写的，不是商店写的；引号里的是应用自己写的。 */
function aboutInstall(v) {
  const quote = (t) => t && h('div', { class: 'evui-small evui-muted' }, `“${t}”`);
  const list = v.permissions.map((p) => h('div', { class: 'evui-item' }, h('div', { class: 'evui-grow' }, h('strong', {}, p.title, v.replaces && p.new && '（新增）'), quote(p.reason)),
    p.level !== 'normal' && h('span', { class: 'evui-small evui-muted', style: 'flex:none' }, '用到时再问你')));
  const more = [
    v.domains.length > 0 && `会连接：${v.domains.map((d) => (d === '*' ? '任何网站' : d)).join('、')}`,
    v.devices.length > 0 && `想连接的设备：${v.devices.join('、')}。具体是哪一台由你以后选，没选之前连不上。`,
    v.background && `会在后台运行${v.while_off ? '，屏幕关着时也不停' : ''}，可以在应用设置里关掉。`,
    v.by && `由“${v.by}”请求安装。`,
  ].filter(Boolean);
  return {
    icon: v.app_id, beside: true,
    sub: [`${v.publisher} · 占用 ${mb(v.bytes)}`, v.high && [' · ', h('span', { style: 'color:var(--evui-danger);white-space:nowrap' }, '高权限')]],
    body: [
      v.summary && h('p', {}, `“${v.summary}”`),
      v.warnings.length > 0 && h('div', { class: 'says' }, v.warnings.map((w) => h('p', { style: 'color:var(--evui-warning)' }, w))),
      list.length ? h('div', { class: 'evui-list' }, list) : h('p', { class: 'evui-muted' }, '不需要任何权限。'),
      more.length > 0 && h('div', { class: 'says evui-small evui-muted evui-text' }, more.map((m) => h('p', {}, m))),
    ],
  };
}
/** 显示安装说明，确认后安装。返回是否已安装。 */
async function reviewInstall(v) {
  if (DESK?.Desk?.reviewInstall) return DESK.Desk.reviewInstall(v);
  const ok = await ask({ title: v.title, ok: '安装', slow: true, ...aboutInstall(v) });
  if (!ok) { Sys.call('store.cancel', { id: v.id }).catch(() => {}); return false; }
  await Sys.call('store.install', { id: v.id });
  toast(`已装好“${v.name}” ${v.version}`);
  return true;
}
// 手机发来的应用。正忙着别的时不打断，首页上会一直写着有应用等着确认。首页要先收起二维码，所以晚一步。
Sys.on('install.review', (v) => setTimeout(() => { if (DESK && SYS.in_car && Sys.visible() && !hasVeil()) reviewInstall(v).catch((e) => toast(e.message, 'warning')); }));
/** 装上软件源里的应用。更新直接装好：多出来的权限第一次用到时再问，不在这里拦。返回是否已安装。 */
async function installOffer(app_id, source_url) {
  const v = await Sys.call('store.prepare', { app_id, source_url });
  if (!v.installed) return reviewInstall(v);
  const asks = v.permissions.filter((p) => p.new && p.level !== 'normal').map((p) => p.title);
  toast(`${v.name}已更新到 ${v.version}${asks.length ? `。新增“${asks.join('”“')}”权限，第一次用到时会问你` : ''}`);
  return true;
}

/** 网页图标：有独立窗口就用独立窗口，否则在当前页打开。 */
async function openShortcut({ app_id, id }) {
  const r = await Sys.call('shortcut.open', { app_id, id });
  if (!r.opened) (DESK ?? window).location.href = r.url;
  return r.opened;
}

const DRIVING = { park_only: '停车时可用', video_park_only: '行驶中不能看视频' };
const when = (s) => (s ? new Date(s * 1000).toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '');
/** 到几点，不是今天的才写日期。 */
const until = (iso) => {
  const t = new Date(iso);
  return t.toDateString() === new Date().toDateString() ? t.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' }) : when(t / 1000);
};
const toggle = (checked, change, label) => h('input', { type: 'checkbox', class: 'evui-switch', role: 'switch', 'aria-label': label, checked, onchange: async (e) => {
  const el = e.target;
  el.disabled = true;
  try { await change(el.checked); } catch (err) { el.checked = !el.checked; if (err.message !== '已取消') toast(err.message, 'warning'); }
  el.disabled = false;
} });
document.addEventListener('click', (e) => {
  const to = e.target.closest?.('a[href]')?.getAttribute('href');
  if (!DESK || !to || !/^\/($|settings|theme|open\/)/.test(to)) return;
  e.preventDefault();
  Sys.go(to);
});
