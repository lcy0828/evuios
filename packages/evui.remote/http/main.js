// 远程：手机和电脑怎么连到车上，连上以后能做什么。
import { begin, get, lost, now, onState, post, url } from './api.js';
import { car, qr, road } from './art.js';
import { busy, copy, h, morph, sheet, toast } from './ui.js';
import * as watch from './watch.js';

const { evuios } = window;
const inCar = evuios.app.inCar;
const inShell = window.parent !== window;
document.documentElement.classList.toggle('in-shell', inShell);
const go = (to) => { location.hash = to; };
function openSettings(section) {
  if (window.parent !== window) {
    window.parent.postMessage({ type: 'evuios:settings', section }, '*');
  } else {
    location.href = `/settings#${section}`;
  }
}

// ---------------------------------------------------------------- 说法

const PLACES = { hkg: '香港', tok: '东京', sin: '新加坡', sel: '首尔', blr: '班加罗尔', syd: '悉尼', sfo: '旧金山', lax: '洛杉矶', sea: '西雅图', den: '丹佛', dfw: '达拉斯', ord: '芝加哥', nyc: '纽约', iad: '阿什本', mia: '迈阿密', tor: '多伦多', hnl: '檀香山', sao: '圣保罗', lhr: '伦敦', par: '巴黎', ams: '阿姆斯特丹', fra: '法兰克福', nue: '纽伦堡', mad: '马德里', waw: '华沙', hel: '赫尔辛基', dbi: '迪拜', jnb: '约翰内斯堡', nai: '内罗毕' };
const place = (code) => PLACES[code] ?? now.tailscale.relays.find((r) => r.code === code)?.name ?? code ?? '其他节点';
const delay = (p) => p.ms == null ? '暂未测速' : `延迟 ${p.ms} 毫秒`;
const SYSTEMS = { android: '安卓', ios: 'iOS', macos: 'Mac', windows: 'Windows', linux: 'Linux', tvos: 'Apple TV' };
const system = (os) => SYSTEMS[os?.toLowerCase()] ?? os;
const day = (at) => new Date(at).toLocaleDateString('zh-CN', { year: new Date(at).getFullYear() === new Date(now.now).getFullYear() ? undefined : 'numeric', month: 'long', day: 'numeric' });
function ago(at) {
  const m = Math.round((now.now - at) / 6e4);
  if (m < 1) return '刚才';
  if (m < 60) return `${m} 分钟前`;
  if (m < 1440) return `${Math.round(m / 60)} 小时前`;
  return m < 43200 ? `${Math.round(m / 1440)} 天前` : day(at);
}
const way = (p) => ({ direct: '直连', peer_relay: '经你自己的中转', relay: `经${place(p.via)}中转` })[p.way];
/** 正在和车说话的那一台，连得最好的在前。 */
const talking = () => now.tailscale.peers.filter((p) => p.active && p.way).sort((a, b) => (a.ms ?? 1e9) - (b.ms ?? 1e9))[0];

// ---------------------------------------------------------------- 小块

const toggle = (label, on, change) => h('input.evui-switch', { type: 'checkbox', role: 'switch', 'aria-label': label, checked: on, onclick: (e) => e.stopPropagation(), onchange: (e) => { const b = e.target; busy(b, () => change(b.checked)).finally(draw); } });
const text = (title, sub) => h('div.evui-grow', h('strong', title), sub && h('p.sub', sub));
/** 点了到别处去的一行。 */
const link = (title, sub, to) => h('button.evui-item.go', { onclick: typeof to === 'string' ? () => go(to) : to }, text(title, sub));
const line = (title, sub, ...more) => h('div.evui-item', text(title, sub), ...more);
const list = (...rows) => { const all = rows.flat().filter(Boolean); return all.length > 0 && h('div.evui-list', all); };
const small = (label, work, kind = '') => h(`button.evui-btn.small${kind}`, { onclick: (e) => busy(e, () => work(e.currentTarget)) }, label);
/** 要在别处输入的一行命令或一段配置。车机上只能看着敲，手机上点一下就复制。 */
const code = (value) => h('div.code', h('code', value), !inCar && h('button.evui-btn.small', { onclick: (e) => copy(value, e.currentTarget) }, '复制'));
const back = (to = '') => h('button.back', { 'aria-label': '返回', onclick: () => go(to) });
const page = (title, control, ...body) => h('section.side', { 'data-key': title }, h('header.top', back(title === '用自己的机器中转' ? 'relay' : ''), h('h1', title), control), ...body);

const codes = {};
/** 还没有画好时先空着，好了自己补上。 */
function picture(value) {
  if (codes[value] === undefined) {
    codes[value] = null;
    get(`qr?text=${encodeURIComponent(value)}`).then((r) => { codes[value] = qr(r.qr); draw(); }).catch(() => { delete codes[value]; });
  }
  return codes[value] ?? '';
}
const home = (hash = '') => { const t = now.tailscale; return t.phase === 'on' && `${t.https ?? t.url}open/evui.remote${hash && `#${hash}`}`; };
const big = (title, value) => sheet({ title, body: h('div.qr.big', { html: picture(value) }) });
/** 要打字、要粘贴的几页，在手机上做更方便。 */
const onPhone = (hash) => inCar && home(hash) && h('div.phone', h('button.qr', { 'aria-label': '放大二维码', html: picture(home(hash)), onclick: () => big('用手机扫码打开', home(hash)) }), h('p', '用手机扫码打开这一页，复制和粘贴更方便'));

// ---------------------------------------------------------------- 手机到车的路

function withKey() {
  return sheet({ title: '用密钥登录', ok: '登录',
    body: [h('p', '在 Tailscale 后台的 Settings → Keys 里生成，不要给密钥加标签。'), h('input.evui-input', { name: 'key', type: 'password', placeholder: 'tskey-auth-…', autocomplete: 'off', spellcheck: 'false', required: true, pattern: '\\s*tskey-.+' })],
    work: (f) => post('tailscale', { on: true, key: f.get('key').trim() }) });
}
const turnOn = (e) => busy(e, () => post('tailscale', { on: true }));

/** 现在是什么情形，一句话说清楚，再给一件能做的事。 */
function route() {
  const t = now.tailscale, p = talking();
  if (!inCar && t.phase !== 'on') return [h('div', { html: road() }), h('h1', '自带的 Tailscale 未连接'), h('p', '请在车机的「设置 → 远程」里登录。')];
  if (t.phase === 'login') {
    return [h('div.qr.big', { html: qr(t.login.qr) }), h('h1', '用手机扫码登录'), h('p', '手机上也要安装 Tailscale，登录同一个个人账号。'), h('button.quiet', { onclick: withKey }, '改用密钥登录')];
  }
  const say = (title, note, ...more) => [h('div', { 'data-key': 'road', html: road(p?.way && t.phase === 'on' ? p.way : null, p?.way === 'peer_relay' ? '自己的中转' : p ? place(p.via) : '') }), h('h1', title), note && h('p', note), ...more];
  if (!t.on) return say('连接手机和车机', '用独立的 Tailscale 连接。先在「隐私与远程」设置隐私密码。', h('button.evui-btn.evui-btn-primary', { onclick: turnOn }, '打开 Tailscale'));
  if (t.phase === 'approve') return say('等你批准', '你的 Tailscale 后台要求先批准新设备。批准以后，这里会自动连上。');
  if (t.phase === 'error') return say('没有连上', t.error, h('button.evui-btn', { onclick: turnOn }, '再试一次'));
  if (t.phase !== 'on') return say('正在连接…');
  if (!p) return [...say('车已经连上', '现在没有手机或电脑在用。'), address()];
  if (p.way === 'relay') return [...say(`${p.name} 绕道${place(p.via)}`, delay(p) + (p.ms >= 150 ? '，画面可能会卡' : '')), h('button.quiet', { onclick: () => go('relay') }, '怎样更快'), address()];
  return [...say(p.way === 'direct' ? `${p.name} 直连着车` : `${p.name} 经你自己的中转连着车`, delay(p)), address()];
}
function address() {
  const t = now.tailscale;
  if (!inCar) return null;
  const linkUrl = t.https ?? t.url;
  const ipUrl = t.ip4 ? `http://${t.ip4}/` : null;
  const showFallbackIp = ipUrl && !linkUrl.includes(t.ip4);
  const sentryUrl = `${linkUrl}open/evui.sentry-viewer`;
  return h('div.address',
    h('div.evui-grow',
      h('div', { style: 'font-size:12.5px;color:var(--evui-muted);margin-bottom:4px' }, '手机远程访问（Tailscale 内网）'),
      h('div.evui-row.evui-wrap', { style: 'gap:10px;align-items:center' },
        h('strong.url', linkUrl),
        others.has('evui.sentry-viewer') && h('button.evui-btn', { style: 'min-height:36px;padding:0 12px;font-size:13.5px', onclick: () => big('扫码直达手机远程哨兵（可添加到主屏幕）', sentryUrl) }, '远程哨兵码')),
      showFallbackIp && h('div', { style: 'font-size:12.5px;color:var(--evui-muted);margin-top:4px' }, `若域名打不开，改输 IP：${ipUrl}`),
      h('p', '手机打开 Tailscale（同账号），扫右侧二维码或在手机浏览器输入上方网址即可远程看车机与哨兵')),
    h('button.qr', { 'aria-label': '放大二维码', html: picture(home()), onclick: () => big('用手机扫码打开', home()) }));
}

/** 在手机和电脑上打开时，先看到的是画面。 */
function screen() {
  const s = now.screen;
  const ready = s.able && s.on;
  const asleep = ready && s.display === 'off';
  const note = !s.able ? s.why : !s.on ? '请先在车机的「远程」里允许看屏幕' : asleep ? ['中控已熄屏', h('b', '等待亮屏')] : '看车机屏幕';
  return h(`button.screen${ready ? '' : '.off'}`, { onclick: () => go('watch'), disabled: !ready },
    h('span.car', { html: car }), ready && !asleep && h('i.play'), h('span.say', note));
}
function wayLine() {
  const t = now.tailscale, p = talking();
  const said = !t.on ? '自带的 Tailscale 没有打开' : t.phase !== 'on' ? { login: '等你登录 Tailscale', approve: '等你在后台批准', error: '没有连上' }[t.phase] ?? '正在连接…' : p ? `${way(p)}，${delay(p)}` : '已经连上';
  return h('button.wayline', { onclick: () => go('way') }, h(`i.dot${p?.way === 'direct' ? '.good' : ''}`), said);
}

// ---------------------------------------------------------------- 能做的事

let others = new Set();
const openApp = (id) => () => evuios.apps.open(id).catch((x) => toast(x.message));
function menu() {
  const { tailscale: t, ssh: s, screen: v } = now;
  const online = t.peers.filter((p) => p.online).length;
  const best = t.relays.find((r) => r.code === t.relay);
  return h('section.side', { 'data-key': 'menu' },
    list(
      inCar && line('车机屏幕', v.watching.length ? `${v.watching.map((w) => w.who).join('、')} 正在看` : v.able ? '在手机上看车机整个屏幕' : v.why, v.able && toggle('允许看车机屏幕', v.on, (on) => post('screen', { on }))),
      others.has('evui.sentry-viewer') && link('远程哨兵（6 路实时与录像）', inCar ? '车外 6 路摄像头实时画面、历史回放与手机推送' : '直接查看车外 6 路实时摄像头、哨兵录像与抓拍', openApp('evui.sentry-viewer')),
      others.has('evui.files') && link('文件和终端', '在网页里管文件、敲命令', openApp('evui.files'))),
    list(
      link('命令行（SSH）', !s.on ? '没有打开' : s.sessions.length ? `${s.sessions.length} 个正在连着` : s.wifi_ips.length ? `同一 Wi-Fi · 端口 ${s.port}` : s.free && t.phase === 'on' ? '同账号免密 · 端口 22' : s.trouble || (s.wifi && !s.keys.length && !s.password && !s.temp_password_until ? '请设置密码、公钥或临时救急密码' : '已启用'), 'ssh'),
      t.phase === 'on' && link('在线设备（Peers）', `${t.peers.length} 台设备，${online} 台在线${online > 0 ? ' · ' + t.peers.filter((p) => p.online).slice(0, 3).map((p) => p.name).join(' / ') : ''}`, 'devices'),
      t.phase === 'on' && link('中转与直连', best?.ms != null ? `直连不上时走${place(best.code)}，${best.ms} 毫秒` : '直连不上时用', 'relay'),
      inCar && link('Tailscale 与 Headscale 控制端',
        `${t.control ? `自建 Headscale：${t.control}` : '官方控制端'}${t.name ? ` · 节点名 ${t.name}` : ''}${t.phase === 'on' && t.account ? ` · ${t.account}` : ''}`,
        'account'),
      inCar && t.phase !== 'on' && line('一次性 Auth Key 免扫码登录', '适合自建 Headscale 或无法扫码的场景（密钥一次性使用，不落盘明文）', small('用密钥登录', withKey)),
      link('使用记录', now.log[0]?.text, 'log')));
}

function askPassword() {
  return sheet({ title: now.ssh.password ? '换一个密码' : '设一个密码', ok: '保存',
    body: [h('p', '用户名为 root。至少 12 个字符，混合大小写、数字或符号，最多 72 字节。'), h('input.evui-input', { name: 'password', type: 'password', autocomplete: 'new-password', placeholder: '至少 12 个字符', minlength: 12, required: true })],
    work: (f) => post('ssh', { password: f.get('password') }) });
}
function addKey() {
  return sheet({ title: '添加密钥', ok: '添加',
    body: [h('textarea.evui-input', { name: 'text', rows: 4, placeholder: '粘贴公钥，以 ssh- 开头', spellcheck: 'false' }), h('label.field', '或者用你在 GitHub 上公开的密钥', h('input.evui-input', { name: 'github', placeholder: 'GitHub 用户名', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false' })), null],
    work: async (f) => {
      const [text, github] = [f.get('text').trim(), f.get('github').trim()];
      if (!text && !github) throw new Error('请粘贴公钥，或者填 GitHub 用户名');
      if (!text && !await sheet({ title: '信任这些公钥？', body: h('p', `将允许 GitHub 用户 ${github} 当前的全部 SSH 公钥以 root 登录。请确认账号属于你。`), ok: '确认导入', danger: true })) return;
      await post('ssh/keys', text ? { text } : { github });
    } });
}
let tempPassPlain = null;
function importUSBKeys() {
  return busy(document.body, async () => {
    const r = await post('ssh/keys/usb-scan', {});
    const found = r.keys || [];
    if (!found.length) {
      toast('未在手套箱 U 盘根目录或二级目录找到 *.pub / authorized_keys 公钥文件');
      return;
    }
    const ok = await sheet({
      title: `从 U 盘发现 ${found.length} 把 SSH 公钥`,
      ok: `一键导入全部 (${found.length})`,
      body: [
        h('p', '确认以下公钥属于你本人，导入后将允许使用这些私钥以 root 登录独立 SSH 端口：'),
        list(found.map((k) => line(k.name || k.file, `${k.kind} · ${k.print} · ${k.file}`))),
      ],
    });
    if (!ok) return;
    const res = await post('ssh/keys/usb-import', { lines: found.map((k) => k.line) });
    toast(`已从 U 盘导入 ${res.imported || found.length} 把公钥`);
  });
}
function ssh() {
  const s = now.ssh, t = now.tailscale;
  const tempActive = s.temp_password_until && s.temp_password_until > now.now;
  if (!tempActive) tempPassPlain = null;
  const tempMins = tempActive ? Math.max(1, Math.ceil((s.temp_password_until - now.now) / 60000)) : 0;
  const open = s.password || tempActive || s.keys.length > 0;
  const remotePath = !s.on ? null : t.phase !== 'on' ? h('p.sub', '请先在车机上登录 Tailscale') :
    [s.free && code(`ssh root@${t.host}`), open && code(`ssh -p ${s.port} root@${t.host}`), !s.free && !open && h('p.sub', '还没有设置密码或公钥')];
  if (!inCar) return page('命令行（SSH）', null, h('p.lead', '在车机的「设置 → 远程」管理开关、密码和密钥。'),
    s.on ? list(line('Tailscale', remotePath), s.wifi && line('同一个 Wi-Fi', s.wifi_ips.length ? s.wifi_ips.map((ip) => code(`ssh -p ${s.port} root@${ip}`)) : s.trouble || (open ? '车机尚未连接 Wi-Fi' : '请先设置密码或公钥')),
    line('车机指纹', h('span.print', s.host_print || s.trouble))) : list(line('命令行已关闭')));
  return page('命令行（SSH）', toggle('打开命令行', s.on, (on) => post('ssh', { on })),
    !s.on && h('p.lead', '开启后，同一 Tailscale 账号的设备默认可以用 root 登录，能读写整个车机。Wi-Fi 入口需要单独开启并设置密码或公钥。独立端口 SSH 行车挂挡时也不断连。'),
    s.on && list(
      h('div.evui-item.path', { 'data-key': 'tailnet' }, h('div.evui-grow', h('strong', 'Tailscale'), remotePath)),
      line('自己的设备不用密码', '端口 22 只认同一 Tailscale 账号，可直接以 root 登录，不再弹窗确认', toggle('自己的设备不用密码', s.free, (free) => post('ssh', { free })))),
    s.on && list(
      h('div.evui-item.path', { 'data-key': 'wifi' }, h('div.evui-grow', h('strong', '在同一个 Wi-Fi 里'),
        !s.wifi ? null : !open ? h('p.sub', '先在下面设一个密码、生成临时救急密码或导入公钥') : s.wifi_ips.length ? s.wifi_ips.map((ip) => code(`ssh -p ${s.port} root@${ip}`)) : h('p.sub', '车机现在没有连 Wi-Fi'),
        h('p.sub', s.trouble ?? 'Tailscale 出问题时，还能走这条路')), toggle('同一个 Wi-Fi 也能连', s.wifi, (wifi) => post('ssh', { wifi })))),
    s.on && s.sessions.length > 0 && [h('h2.group', '正在连着'), list(s.sessions.map((x) => h('div.evui-item', { 'data-key': x.id }, text(x.who, `${x.doing}，${x.way === 'wifi' ? '同一个 Wi-Fi' : 'Tailscale'}，${ago(x.since)}连上`), small('断开', () => post('ssh/end', { id: x.id })))))],
    s.on && [h('h2.group', '30 分钟临时救急密码与公钥保险箱'), list(
      line('临时救急密码（30 分钟自动失效）',
        tempActive
          ? (tempPassPlain ? `当前临时密码：${tempPassPlain}（约 ${tempMins} 分钟后自动失效，仅内存保存不落盘）` : `临时密码有效中（剩余约 ${tempMins} 分钟，如需查看可重新生成）`)
          : '不背长期密码，临时连接调试时一键生成，30 分钟后自动销毁',
        small(tempActive ? '重新生成' : '生成临时密码', async () => {
          const r = await post('ssh/temp-password', { action: 'create' });
          tempPassPlain = r.password || null;
          toast(tempPassPlain ? `临时密码：${tempPassPlain}（30 分钟有效）` : '已生成 30 分钟临时密码');
        }),
        tempActive && small('立即失效', async () => {
          await post('ssh/temp-password', { action: 'clear' });
          tempPassPlain = null;
          toast('临时救急密码已失效');
        })),
      tempActive && tempPassPlain && h('div.evui-item', h('div.evui-grow', h('strong', '本次临时密码（仅展示一次）'), code(tempPassPlain))),
      line('常规密码', s.password ? '已经设好' : '没有设', small(s.password ? '更换' : '设置', askPassword), s.password && small('删掉', () => post('ssh', { password: '' }))),
      s.keys.map((k) => h('div.evui-item', { 'data-key': k.id }, text(k.name, `${k.kind} 密钥，${ago(k.added)}添加`), small('删掉', async () => { if (await sheet({ title: `删掉 ${k.name}？`, body: h('p', '这把密钥将失效。删掉最后一项凭据会断开独立端口的连接。'), ok: '删掉', danger: true })) await post('ssh/keys/remove', { id: k.id }); }))),
      line('从 U 盘一键导入公钥', '扫描手套箱 U 盘里的 *.pub / authorized_keys 文件，车机免打字导入', small('扫描 U 盘', importUSBKeys)),
      link('粘贴公钥或导入 GitHub 公钥', null, addKey))],
    s.on && list(
      line('端口', `${s.port}。与 22、2222 分开，可在 Tailscale 和 Wi-Fi 使用`, small('更换', () => sheet({ title: '更换端口', ok: '保存', body: h('input.evui-input', { name: 'port', type: 'number', min: 1024, max: 65535, value: s.port, required: true }), work: (f) => post('ssh', { port: Number(f.get('port')) }) }))),
      h('div.evui-item', h('div.evui-grow', h('strong', '车机的指纹'), h('p.sub.print', s.host_print), h('p.sub', '第一次连接时，电脑上显示的应当和这里一样')))),
    s.on && s.trouble && h('p.wrong', s.trouble));
}

let allRelays = false;
function relay() {
  const t = now.tailscale, n = t.net;
  const net = !n ? null : !n.udp ? '车机现在的网络不让直连，只能走中转。' : n.hard_nat ? '车机现在的网络不容易直连，要看手机那边的网络。' : '车机可以收发 UDP，能否直连还取决于手机网络。';
  const most = Math.max(200, ...t.relays.map((r) => r.ms ?? 0));
  const sorted = [...t.relays].sort((a, b) => (b.own - a.own) || ((a.ms ?? 1e9) - (b.ms ?? 1e9)));
  const shown = allRelays ? sorted : sorted.slice(0, 6);
  return page('中转', small('再测一次', () => post('tailscale/check')),
    h('p.lead', '手机和车会尝试直连，连不上时自动使用中转。', net && h('br'), net, t.udp_port && h('br'), t.udp_port && `车机直连端口 UDP ${t.udp_port}`),
    h('div.relays', shown.map((r) => h(`div${r.code === t.relay ? '.now' : ''}`, { 'data-key': r.code }, h('span', r.own ? r.name : place(r.code), r.own && h('small', '自己的')), h('i', { style: `--w:${(r.ms ?? 0) / most}` }), h('b', r.ms == null ? '未测到' : `${r.ms} 毫秒`))),
      sorted.length > 6 && h('button.quiet', { onclick: () => { allRelays = !allRelays; draw(); } }, allRelays ? '收起' : `全部 ${sorted.length} 个`)),
    list(link('用自己的机器中转', '有公网地址的服务器、家里的 NAS 都行', 'own')));
}

let kind = 'peer';
let tried = null;
function own() {
  const tab = (id, label) => h('button.evui-tab', { 'aria-pressed': String(kind === id), onclick: () => { kind = id; draw(); } }, label);
  const steps = (...all) => h('ol.steps', all.map((s) => h('li', s)));
  const admin = '打开 login.tailscale.com，进 Access controls，把这一段加进去：';
  return page('用自己的机器中转', null, h('div.evui-tabs', tab('peer', 'Tailscale 自带的'), tab('derp', '自己搭 DERP')),
    kind === 'peer'
      ? steps(
        [h('p', '在中转机上安装支持 Peer Relay 的新版 Tailscale，登录同一账号。'), code('sudo tailscale up')],
        [h('p', '让它当中转，再在它的防火墙里放行 UDP 40000。'), code('sudo tailscale set --relay-server-port=40000')],
        [h('p', admin), code('"grants": [{\n  "src": ["autogroup:member"],\n  "dst": ["中转机器的 100 开头的地址"],\n  "app": { "tailscale.com/cap/relay": [] }\n}]')])
      : h('form.try', { onsubmit: (e) => { e.preventDefault(); const f = new FormData(e.target); busy(e.target.querySelector('button'), async () => { tried = null; draw(); tried = { host: f.get('host').trim(), port: Number(f.get('port')), stun_port: Number(f.get('stun')) }; tried.r = await post('relay/try', tried); draw(); }); } },
        h('label.field.wide', '地址', h('input.evui-input', { name: 'host', placeholder: '域名或公网 IP', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false', required: true })),
        h('label.field', '端口', h('input.evui-input', { name: 'port', type: 'number', value: 443, required: true })), h('label.field', 'STUN 端口', h('input.evui-input', { name: 'stun', type: 'number', value: 3478, required: true })),
        h('button.evui-btn', '检查'),
        tried?.r && h('p.wide', tried.r.ok ? `连得上，${tried.r.ms} 毫秒` : `连不上：${tried.r.why}`)),
    kind === 'derp' && tried?.r?.policy && h('div.policy', h('p.lead', tried.r.stun_ms == null ? 'STUN 暂未收到回应，请检查 UDP 端口。' : `STUN 延迟 ${tried.r.stun_ms} 毫秒。`),
      h('p', '在 Tailscale 管理后台的 Access controls 合并以下配置，保留已有规则。区域号 900 已使用时，请换成 900 至 999 中的空闲编号。'), code(tried.r.policy)),
    onPhone('own'));
}

function devices() {
  const t = now.tailscale;
  return page('设备', null, list(t.peers.map((p) => h('div.evui-item', { 'data-key': p.id },
    text(p.name, [system(p.os), p.online ? (p.active && p.way ? `${way(p)}，${delay(p)}` : '在线') : `${ago(p.seen)}在线`].join('，')),
    p.online && small('测一下', async () => { const r = await post('tailscale/ping', { id: p.id }); toast(`${p.name}：${way(r)}，${r.ms} 毫秒`); })))),
    !t.peers.length && h('p.lead', '手机上装好 Tailscale，登录同一个账号，就会出现在这里。'));
}

function account() {
  const t = now.tailscale;
  return page('Tailscale 与 Headscale 控制端', null,
    t.on && list(line(t.account || '尚未登录', 'Tailscale 账号', small('退出', async () => { if (await sheet({ title: '退出这个账号？', body: h('p', '手机和电脑会马上连不上车，要在车里重新扫码。'), ok: '退出', danger: true })) await post('tailscale/logout'); })),
      t.phase === 'on' && line('登录到什么时候', t.expires ? `${day(t.expires)}。在 Tailscale 后台能关掉这台车的到期` : '一直有效', t.expires && small('续期', () => post('tailscale', { on: true }))),
      line('车辆节点名称（--hostname）', t.host ? `${t.host}，手机上用它当网址` : (t.name || 'tesla'), small('更改', () => sheet({ title: '车辆节点名称', ok: '保存', body: h('input.evui-input', { name: 'name', value: t.name, maxlength: 40, pattern: '[A-Za-z0-9]([A-Za-z0-9\\-]*[A-Za-z0-9])?', placeholder: '字母、数字和减号', autocomplete: 'off', autocapitalize: 'off', required: true }), work: (f) => post('tailscale', { name: f.get('name').toLowerCase() }) }))),
      t.phase === 'on' && line('虚拟内网 IPv4', t.ip4)),
    list(
      line('自定义控制服务器（支持自建 Headscale）', t.control ?? '当前使用官方 Tailscale；留空即官方，填写自建 Headscale URL 即可直连私有控制端',
        small(t.control ? '更改' : '填写', () => sheet({ title: '自定义控制服务器（Headscale）', ok: '保存并重连', body: [h('p', '切换控制服务器会自动隔离机器密钥并重新登录。留空恢复官方。'), h('input.evui-input', { name: 'control', type: 'url', value: t.control ?? '', placeholder: 'https://hs.example.com', autocomplete: 'off' }), null], work: (f) => post('tailscale', { control: f.get('control').trim() || null }) })),
        t.control && small('恢复官方', () => post('tailscale', { control: null }))),
      line('一次性 Auth Key 免扫码授权', '在官方或自建 Headscale 生成的 Pre-Auth Key，一次性使用不落盘明文', small('用密钥登录', withKey))),
    list(line('用 Tailscale 远程连接', '关闭后，独立的 Wi-Fi 命令行仍可使用', toggle('用 Tailscale 远程连接', t.on, (on) => post('tailscale', { on })))));
}

const log = () => page('使用记录', null, now.log.length ? list(now.log.map((l) => line(l.text, ago(l.at)))) : h('p.lead', '谁连进来过、看过什么，都会记在这里，只存在车上。'));
const wayPage = () => h('section.side.hero', { 'data-key': 'way' }, h('header.top', back()), route());

function privacyBar() {
  if (!inCar) return null;
  const p = now?.privacy;
  const warnings = [];
  if (p?.known && !p.has_passcode) {
    warnings.push(h('div.priv-card.warn', { 'data-key': 'no-passcode' },
      h('span.priv-dot.warn'),
      h('p.evui-grow', '尚未设置隐私密码（手机连入同一 Tailscale 扫码将引导首次设密，也可先在车机设好）'),
      h('button.evui-btn.evui-btn-primary.small', { onclick: () => openSettings('privacy') }, '设置隐私密码与远程权限')));
  }
  if (p?.known && !p.remote_access_enabled) {
    warnings.push(h('div.priv-card.warn', { 'data-key': 'remote-off' },
      h('span.priv-dot.warn'),
      h('p.evui-grow', '系统“允许远程打开”总开关当前已关闭，外部设备无法打开车机页面'),
      h('button.evui-btn.evui-btn-primary.small', { onclick: () => openSettings('privacy') }, '前往开启')));
  }
  if (warnings.length > 0) {
    return h('section.priv-top', { 'data-key': 'priv-warn' }, warnings,
      h('div.priv-ready-row', h('span'), h('button.priv-link', { onclick: () => openSettings('privacy') }, '隐私密码与权限设置 ›')));
  }
  return h('section.priv-top.ready', { 'data-key': 'priv-ready' },
    h('div.priv-ready-row',
      p?.known ? h('span.priv-status', h('span.priv-dot.ok'), '隐私密码与远程打开总开关已就绪') : h('span'),
      h('button.priv-link', { onclick: () => openSettings('privacy') }, '隐私密码与权限设置 ›')));
}

// ---------------------------------------------------------------- 画出来

const VIEWS = { ssh, relay, own, devices, account, log, way: wayPage };
const app = document.getElementById('app');
let nativeInfo = null;
let nativeChecked = false;
async function checkNative() {
  if (now) return;
  try {
    nativeInfo = await evuios.native.status();
  } catch {
    nativeInfo = null;
  }
  nativeChecked = true;
  if (!now) draw();
}
function humanNativeReason(raw) {
  if (!raw) return '远程服务当前未在运行，点击下方按钮即可启动。';
  if (/异常退出\s*[（(]\d+[）)]/.test(raw)) return '远程后台服务当前未在运行，点击下方按钮可尝试重新启动。';
  return raw;
}
function renderBootFallback() {
  const stopped = nativeChecked && nativeInfo && !nativeInfo.running;
  const waiting = nativeChecked && nativeInfo?.waiting;
  const title = waiting ? '需要授权后启动远程服务' : stopped ? '远程服务未启动' : '正在连接远程服务…';
  const desc = waiting
    ? '请在车机屏幕确认授予后台权限，完成后自动恢复远程连接。'
    : stopped
      ? humanNativeReason(nativeInfo.reason)
      : '正在拉起独立 Tailscale 组网、SSH 与远程看屏服务，请稍候…';
  const actBtn = (stopped || waiting) && h('button.evui-btn.evui-btn-primary', {
    onclick: async (e) => {
      const b = e.currentTarget;
      b.disabled = true;
      try {
        await evuios.native.control('start');
        toast('已请求启动远程服务');
        setTimeout(checkNative, 1200);
      } catch (err) {
        if (err.code !== 'cancelled_by_owner') toast(err.message || '启动失败');
      } finally {
        b.disabled = false;
      }
    },
  }, waiting ? '去授权' : '启动远程服务');
  return h('div.remote-shell', { 'data-key': 'boot-fallback' },
    privacyBar(),
    h('div.remote-empty-wrap',
      h('section.evui-card.remote-empty-card',
        h('div.evui-row', { style: 'gap:10px' },
          h(`span.evui-dot${stopped ? '' : '.warn'}`),
          h('strong', { style: 'font-size:21px' }, title)),
        h('p.evui-muted', { style: 'line-height:1.6' }, desc),
        h('div.evui-row.evui-wrap', { style: 'gap:10px;margin-top:6px' },
          actBtn,
          h('button.evui-btn', { onclick: () => openSettings('remote') }, '隐私与远程设置 ›')))));
}
function draw() {
  document.getElementById('offline').hidden = !lost || !now;
  if (!now) {
    const fb = renderBootFallback();
    if (app.firstElementChild) morph(app.firstElementChild, fb); else app.append(fb);
    return;
  }
  const at = location.hash.slice(1);
  if (at === 'watch' && !inCar && now.screen.on && now.screen.able) return watch.open(others.has('evui.sentry-viewer'));
  watch.close();
  const view = Object.hasOwn(VIEWS, at) && (inCar || at !== 'account') ? at : '';
  const left = inCar ? h('section.hero', route()) : h('section.hero.look', screen(), wayLine());
  const next = h('div.remote-shell', { 'data-key': 'shell' },
    privacyBar(),
    h('main', { 'data-key': 'main', 'data-view': view }, left, view ? VIEWS[view]() : menu()));
  if (app.firstElementChild) morph(app.firstElementChild, next); else app.append(next);
}
addEventListener('hashchange', () => { tried = null; scrollTo(0, 0); draw(); });
onState(draw);
const look = () => evuios.apps.list().then((r) => { others = new Set(r.apps.map((a) => a.app_id)); draw(); }).catch(() => {});
evuios.apps.onChange(look);
look();
draw();
checkNative();
setInterval(() => { if (!now && document.visibilityState === 'visible') checkNative(); }, 3500);
begin();
