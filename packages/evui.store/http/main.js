// EvuiOS 的商店。用的接口和别人做的商店一样，下载、检查和安装都由 EvuiOS 做。
const $ = (id) => document.getElementById(id);
const inShell = window.parent !== window;
document.documentElement.classList.toggle('in-shell', inShell);

const el = (tag, props = {}, ...kids) => {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids.flat(9).filter((k) => k != null && k !== false));
  return e;
};
const TABS = { find: '发现', updates: '更新', sources: '软件源' };
const LEVEL = { sensitive: '隐私', danger: '危险' };
const DRIVING = { park_only: '停车时使用', video_park_only: '行驶中不能看视频' };
const TAG_LABELS = {
  theme: '配色',
  wallpaper: '壁纸',
  car_wrap: '3D 车衣',
  car_plate: '车牌贴图',
  car_model: '3D 车模',
  font: '全局字体',
  sound: '锁车音',
  hud: 'HUD 预设',
};
const ZONES = [
  ['', '全部'],
  ['apps', '应用'],
  ['themes', '主题套装'],
  ['car', '车模与涂装'],
  ['font_sound', '字体与音效'],
];

let offers = [], sources = [];
let tab = 'find', zone = '', category = '', open = '';
/** 正在装的应用下载到哪里了。上次打开商店时请求的也在里面，这次请求的带 `mine`。 */
const going = new Map();

const keyOf = (o) => `${o.app_id} ${o.source}`;
const source = (o) => sources.find((s) => s.id === o.source);
const sourceOf = (o) => source(o)?.name ?? '';
const origin = (o) => o.official ? '官方' : source(o)?.reviewed ? '社区审核' : '第三方';
const mb = (b) => (b < 1048576 ? `${Math.ceil(b / 1024)} KB` : b < 1048576000 ? `${(b / 1048576).toFixed(1)} MB` : `${(b / 1073741824).toFixed(1)} GB`);
const tagsOf = (o) => Array.isArray(o.appearance_tags) ? o.appearance_tags : (o.theme ? ['theme'] : []);
const isAppearancePkg = (o) => !!(o.theme || o.appearance || tagsOf(o).length);
const hasTag = (o, t) => tagsOf(o).includes(t);
const isPureStaticSkin = (o) => isAppearancePkg(o) && o.has_ui === false && !o.background && o.permissions.length === 0;

/** SemVer 2.0.0 比较（与 Rust semver 规则一致：正式版 1.0.0 > 预发布版 1.0.0-beta.1）。 */
function parseSemver(raw) {
  const clean = String(raw ?? '').trim().replace(/^[vV]/, '').split('+')[0];
  const dash = clean.indexOf('-');
  const coreStr = dash < 0 ? clean : clean.slice(0, dash);
  const preStr = dash < 0 ? null : clean.slice(dash + 1);
  const nums = coreStr.split('.').map((p) => (/^\d+$/.test(p) ? Number(p) : 0));
  while (nums.length < 3) nums.push(0);
  return { nums, pre: preStr ? preStr.split('.') : null };
}
function cmpSemver(va, vb) {
  const a = parseSemver(va), b = parseSemver(vb);
  const len = Math.max(a.nums.length, b.nums.length);
  for (let i = 0; i < len; i++) {
    const d = (a.nums[i] ?? 0) - (b.nums[i] ?? 0);
    if (d !== 0) return d > 0 ? 1 : -1;
  }
  if (!a.pre && !b.pre) return 0;
  if (!a.pre && b.pre) return 1;
  if (a.pre && !b.pre) return -1;
  const plen = Math.max(a.pre.length, b.pre.length);
  for (let i = 0; i < plen; i++) {
    const pa = a.pre[i], pb = b.pre[i];
    if (pa === undefined) return -1;
    if (pb === undefined) return 1;
    if (pa === pb) continue;
    const na = /^\d+$/.test(pa), nb = /^\d+$/.test(pb);
    if (na && nb) {
      const diff = BigInt(pa) - BigInt(pb);
      if (diff !== 0n) return diff > 0n ? 1 : -1;
    } else if (na !== nb) {
      return na ? -1 : 1;
    } else {
      return pa > pb ? 1 : -1;
    }
  }
  return 0;
}
const newer = (a, b) => cmpSemver(a.version, b.version) > 0;

/** 有新版本的应用。几个软件源都有时算最新的那个。 */
function updates() {
  const best = new Map();
  for (const o of offers) if (o.update && !(best.has(o.app_id) && !newer(o, best.get(o.app_id)))) best.set(o.app_id, o);
  return [...best.values()];
}

function openSettingsSection(section) {
  if (window.parent !== window) {
    window.parent.postMessage({ type: 'evuios:settings', section }, '*');
  } else {
    location.href = `/settings#${section}`;
  }
}
function openAppearanceStudio(o) {
  const toCarSkin = hasTag(o, 'car_wrap') || hasTag(o, 'car_plate') || hasTag(o, 'car_model') || hasTag(o, 'font') || hasTag(o, 'sound');
  openSettingsSection(toCarSkin ? 'car-skin' : 'theme');
}

function say(text) {
  $('said').textContent = text;
  $('said').hidden = false;
  clearTimeout(say.timer);
  say.timer = setTimeout(() => { $('said').hidden = true; }, 6000);
}
const button = (label, work, style = '', off = false) => {
  const b = el('button', { className: `evui-btn ${style}`, textContent: label, disabled: off, onclick: async () => {
    b.disabled = true;
    try { await work(); } catch (e) { if (e.code !== 'cancelled_by_owner') say(e.message); }
    b.disabled = false;
  } });
  return b;
};
const tag = (text, kind = '') => el('span', { className: `evui-tag ${kind}`, textContent: text });
const icon = (o, big) => el('img', { className: `icon ${big ? 'big' : ''}`, src: o.icon, alt: '', loading: 'lazy' });
const appearanceBadges = (o) => tagsOf(o).map((t) => TAG_LABELS[t] && tag(TAG_LABELS[t]));

// ------------------------------------------------ 安装

async function install(o) {
  if (going.has(o.app_id)) return;
  going.set(o.app_id, { mine: true });
  draw();
  try {
    // 更新时由 EvuiOS 在几个软件源里挑最新的。
    const r = await evuios.store.install(o.app_id, o.update ? {} : { source: o.source });
    if (r.installed) {
      say(isPureStaticSkin(o)
        ? `“${o.name}” ${r.version} 已装好，点“启用 / 混搭”即可应用到车机`
        : `“${o.name}” ${r.version} 已经装好`);
    } else if (r.waiting) {
      say(`“${o.name}”已经下载好，在 EvuiOS 的首页等你确认`);
    }
  } catch (e) {
    if (e.code !== 'cancelled_by_owner') say(`“${o.name}”没有装上：${e.message}`);
  }
  going.delete(o.app_id);
  await load();
}
/** 进度一直在变，只改文字，正要点的“取消”不会被换掉。 */
function show(app_id) {
  const p = going.get(app_id);
  for (const g of document.querySelectorAll('.going')) {
    if (g.dataset.of !== app_id) continue;
    g.querySelector('i').style.width = p.all ? `${(100 * p.have) / p.all}%` : 0;
    g.querySelector('small').textContent = !p.all ? '正在准备…' : p.state === 'downloading' ? `${mb(p.have)}，共 ${mb(p.all)}` : '正在检查…';
  }
}
evuios.on('store.progress', (p) => {
  const before = going.get(p.app_id);
  // 这次请求的，等到装好了、或者车主决定了才算完。
  if (p.state === 'over' && !before?.mine) going.delete(p.app_id);
  else going.set(p.app_id, { ...p, mine: before?.mine });
  if (before && going.has(p.app_id)) show(p.app_id);
  else draw();
});

/** 现在能对它做什么。 */
function act(o, whole) {
  if (going.has(o.app_id)) {
    const g = el('div', { className: 'going' }, el('div', { className: 'meter' }, el('i')), el('small', { className: 'evui-muted evui-num' }));
    g.dataset.of = o.app_id;
    return [g, button('取消', () => evuios.store.stop(o.app_id))];
  }
  if (o.other_publisher) return button('不能安装', () => {}, '', true);
  const start = () => evuios.apps.open(o.app_id);
  const pureSkin = isPureStaticSkin(o);
  return [
    o.update ? button('更新', () => install(o), 'evui-btn-primary') : !o.installed && button('安装', () => install(o), 'evui-btn-primary'),
    o.installed && pureSkin && (whole || !o.update) && button('启用 / 混搭', () => openAppearanceStudio(o), 'evui-btn-primary'),
    o.installed && !pureSkin && !o.in_settings && o.has_ui !== false && (whole || !o.update) && button('打开', start),
    whole && o.installed && button('应用设置', () => evuios.apps.settings(o.app_id)),
    whole && o.installed && o.removable && button('卸载', () => evuios.apps.uninstall(o.app_id)),
  ];
}

// ------------------------------------------------ 三个页面和应用的详情

function matchesZone(o) {
  if (!zone) return true;
  if (zone === 'apps') return !isAppearancePkg(o) || o.has_ui !== false;
  if (zone === 'themes') return hasTag(o, 'theme') || hasTag(o, 'wallpaper') || hasTag(o, 'hud');
  if (zone === 'car') return hasTag(o, 'car_wrap') || hasTag(o, 'car_plate') || hasTag(o, 'car_model');
  if (zone === 'font_sound') return hasTag(o, 'font') || hasTag(o, 'sound');
  return true;
}

const from = (o) => offers.some((x) => x.app_id === o.app_id && x.source !== o.source) && `来自“${sourceOf(o)}”`;
const card = (o) => el('article', { className: 'evui-card offer' },
  el('button', { className: 'about', onclick: () => { open = keyOf(o); draw(); scrollTo(0, 0); } }, icon(o),
    el('span', {},
      el('strong', {}, o.name, ' ', o.high && tag('高权限', 'evui-tag-danger')),
      (tagsOf(o).length > 0) && el('span', { className: 'evui-row evui-wrap', style: 'gap:5px;margin:4px 0' },
        ...appearanceBadges(o),
        isPureStaticSkin(o) && tag('免权限静态包', 'evui-tag-success')),
      el('small', { className: 'evui-small evui-muted short' }, o.summary),
      el('small', { className: 'evui-small evui-muted' }, [o.update ? `${o.installed} → ${o.version}` : o.official ? '官方' : `${origin(o)} · ${o.publisher}`, from(o)].filter(Boolean).join(' · ')))),
  el('div', { className: 'do' }, act(o)));
const cards = (list, none) => (list.length ? el('div', { className: 'offers' }, list.map(card)) : el('p', { className: 'evui-empty', textContent: none }));

const views = {
  find() {
    const said = $('query').value.trim().toLowerCase();
    const visibleOffers = offers.filter((o) => !o.in_settings);
    const zoneFiltered = visibleOffers.filter(matchesZone);
    const kinds = (zone === '' || zone === 'apps')
      ? [...new Set(zoneFiltered.filter((o) => !isAppearancePkg(o)).map((o) => o.category).filter(Boolean))]
      : [];
    if (!kinds.includes(category)) category = '';
    const found = zoneFiltered.filter((o) => (!category || o.category === category) && `${o.name} ${o.summary} ${o.author} ${o.app_id}`.toLowerCase().includes(said));
    const hasSkinAny = visibleOffers.some(isAppearancePkg);
    const emptyMsg = zone === 'car'
      ? '当前软件源暂无 3D 车模或车衣涂装包，你也可以前往「设置 → 外观与定制」直接切换原厂车型、上传车衣或手机扫码制作。'
      : zone === 'themes'
        ? '当前软件源暂无额外主题套装，你可在「设置 → 外观与定制」选用内置主题或上传壁纸。'
        : zone === 'font_sound'
          ? '当前软件源暂无字体或锁车音包，你可在「设置 → 外观与定制」直接上传 .ttf/.otf 字体或 .wav 锁车音效。'
          : (offers.length ? '没有找到匹配内容' : sources.length ? '软件源里还没有应用，或者还没有连上网。' : '还没有软件源，请到“软件源”里添加一个。');
    return [
      el('div', { className: 'evui-row evui-wrap', style: 'justify-content:space-between;gap:10px' },
        el('div', { className: 'evui-tabs' }, ZONES.map(([z, label]) =>
          el('button', { className: 'evui-tab', ariaPressed: String(z === zone), onclick: () => { zone = z; category = ''; draw(); } }, label))),
        (zone === 'themes' || zone === 'car' || zone === 'font_sound' || hasSkinAny) &&
          button('打开外观与车模工坊 ›', () => openSettingsSection(zone === 'car' || zone === 'font_sound' ? 'car-skin' : 'theme'))),
      kinds.length > 1 && el('div', { className: 'evui-tabs' }, ['', ...kinds].map((k) => el('button', { className: 'evui-tab', ariaPressed: String(k === category), onclick: () => { category = k; draw(); } }, k || '全部类别'))),
      cards(found, emptyMsg)];
  },
  updates() {
    const list = updates();
    return [
      el('div', { className: 'evui-row evui-wrap' }, el('p', { className: 'evui-muted evui-grow', textContent: list.length ? '更新直接装好。新版本多要的权限，第一次用到时会问你。' : '' }),
        button('检查更新', async () => { await evuios.store.refresh(); await load(); }),
        list.length > 1 && button('全部更新', async () => { for (const o of list) await install(o); }, 'evui-btn-primary', going.size > 0)),
      cards(list, '装着的应用都是最新版本。')];
  },
  sources() {
    const url = el('input', { className: 'evui-input', type: 'url', placeholder: 'https://…/repo.json', ariaLabel: '软件源地址', autocomplete: 'off' });
    const add = async (at) => {
      url.blur();
      const s = await evuios.store.addSource(at.trim());
      if (!s) return;
      say(`已添加“${s.name}”，共 ${s.count} 个应用`);
      await load();
    };
    const about = (s) => (s.error ? `没有读到新内容：${s.error}` : s.synced_at ? `更新于 ${new Date(s.synced_at).toLocaleString('zh-CN', { dateStyle: 'medium', timeStyle: 'short' })}` : '还没有读到过');
    return [
      el('div', { className: 'evui-row evui-wrap' },
        el('p', { className: 'evui-muted evui-grow', textContent: '应用与外观套装均来自这些软件源，EvuiOS 会核对签名与静态资产合法性。只添加你信任的软件源。' }),
        button('管理软件源', () => openSettingsSection('sources'))),
      sources.length > 0 && el('div', { className: 'evui-list' }, sources.map((s) => el('div', { className: 'evui-item' },
        el('div', { className: 'evui-grow' },
          el('strong', {}, s.name, ' ', s.official ? tag('官方') : s.reviewed && tag('审核源')),
          el('div', { className: 'evui-small evui-muted evui-text', textContent: [`${s.count} 个条目`, s.host, about(s)].filter(Boolean).join(' · ') }))))),
      el('div', { className: 'evui-row evui-wrap' }, el('div', { className: 'evui-grow' }, url),
        evuios.app.inCar && button('用手机填', async () => add((await evuios.share.ask({ types: ['evuios/link'], title: '软件源地址' })).data.url)),
        button('添加', () => add(url.value), 'evui-btn-primary')),
      el('div', { className: 'evui-row evui-wrap' },
        button('刷新全部', async () => { await evuios.store.refresh(); await load(); }))];
  },
};

function details(o) {
  const more = [
    ['来自', sourceOf(o)], ['发布者', o.publisher], ['下载', mb(o.size)], ['装好后占用', o.unpacked > 0 && mb(o.unpacked)],
    tagsOf(o).length > 0 && ['包含部件', tagsOf(o).map((t) => TAG_LABELS[t] || t).join('、') + '（支持整套启用或自由混搭）'],
    ['行驶中', DRIVING[o.driving]], ['后台运行', o.background && '关掉页面后仍会在后台运行，可以在应用设置里关掉'],
  ].filter(Boolean).filter(([, v]) => v);
  return [
    el('div', {}, button('‹ 返回列表', () => { open = ''; draw(); })),
    el('div', { className: 'evui-row evui-wrap', style: 'gap:22px' }, icon(o, true),
      el('div', { className: 'evui-grow evui-stack', style: 'gap:6px' },
        el('h2', { className: 'evui-title' }, o.name, ' ', o.high && tag('高权限', 'evui-tag-danger')),
        tagsOf(o).length > 0 && el('div', { className: 'evui-row evui-wrap', style: 'gap:6px' },
          ...appearanceBadges(o),
          isPureStaticSkin(o) && tag('零脚本 · 免 Root 无损挂载', 'evui-tag-success')),
        el('p', { className: 'evui-muted', textContent: `${o.official ? '官方' : `${origin(o)} · ${o.author}`} · ${o.update ? `${o.installed} → ${o.version}` : o.version}` })),
      el('div', { className: 'do' }, act(o, true))),
    o.other_publisher && el('p', { className: 'warn', textContent: '你已经装了另一个发布者的同名应用。要换成这个，请先卸载它。' }),
    o.missing.length > 0 && el('p', { className: 'warn', textContent: '这台车目前缺少它需要的部分功能，可能无法完整使用。' }),
    el('p', { className: 'evui-text long', textContent: o.description || o.summary }),
    o.changelog && el('div', { className: 'evui-stack', style: 'gap:6px' }, el('h3', { className: 'evui-heading', textContent: '这个版本' }), el('p', { className: 'evui-muted evui-text long', textContent: o.changelog })),
    el('h3', { className: 'evui-heading', textContent: o.permissions.length ? '会申请这些权限' : (isPureStaticSkin(o) ? '不需要任何权限（纯静态安全包）' : '不需要任何权限') }),
    o.permissions.length > 0 && el('div', { className: 'evui-list' }, o.permissions.map((p) => el('div', { className: 'evui-item' }, el('div', { className: 'evui-grow' },
      el('strong', {}, p.title, ' ', LEVEL[p.level] && tag(LEVEL[p.level], p.level === 'danger' ? 'evui-tag-danger' : 'evui-tag-warning')), el('div', { className: 'evui-small evui-muted', textContent: `用途：${p.reason}` }))))),
    el('div', { className: 'evui-list' }, more.map(([k, v]) => el('div', { className: 'evui-item' }, el('span', { className: 'evui-muted', style: 'width:7em', textContent: k }), el('span', { className: 'evui-grow evui-text', textContent: v })))),
  ];
}

function draw() {
  const some = updates().length;
  $('tabs').replaceChildren(...Object.entries(TABS).map(([k, t]) => el('button', { className: 'evui-tab', ariaPressed: k === tab && !open, onclick: () => { [tab, open] = [k, '']; draw(); } }, k === 'updates' && some ? `${t} ${some}` : t)));
  const o = offers.find((x) => keyOf(x) === open);
  if (!o) open = '';
  $('main').replaceChildren(...(o ? details(o) : views[tab]()).flat().filter(Boolean));
  for (const id of going.keys()) show(id);
}
async function load() {
  ({ offers, sources } = await evuios.store.list());
  const preferred = new Map();
  const bundled = (o) => source(o)?.official && !source(o).host;
  for (const o of offers) {
    if (!o.official || !(bundled(o) || source(o)?.reviewed)) continue;
    const prev = preferred.get(o.app_id);
    if (!prev || newer(o, prev) || (cmpSemver(prev.version, o.version) === 0 && bundled(o))) preferred.set(o.app_id, o);
  }
  offers = offers.filter((o) => !o.official || !(bundled(o) || source(o)?.reviewed) || preferred.get(o.app_id) === o);
  if (!$('main').querySelector('input:focus')) draw();
}
async function start() {
  try { await load(); } catch (e) {
    $('main').replaceChildren(el('div', { className: 'evui-empty evui-stack', style: 'justify-items:center' }, el('p', { textContent: `读不到软件源：${e.message}` }), button('再试一次', start)));
  }
}

$('query').placeholder = '搜索应用、主题、车模涂装或字体音效';
$('query').oninput = () => { [tab, open] = ['find', '']; draw(); };
evuios.store.onChange(() => load().catch(() => {}));
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') load().catch(() => {}); });
start();
