// 一个首页要做的事：列出装了什么，点了就打开，有变化时重新列一遍。
const $ = (id) => document.getElementById(id);
let hidden = []; // 车主不想在这里看到的
let editing = false;

/** 应用和网页图标放在一起。它们没有共同的编号，自己起一个。 */
async function tiles() {
  const { apps, shortcuts } = await evuios.apps.list();
  return [
    ...apps.filter((a) => a.app_id !== evuios.app.id && !a.theme_only).map((a) => ({ id: a.app_id, name: a.name, icon: a.icon, note: a.playing ? '♪ 正在播放' : a.update && '有新版本', open: () => evuios.apps.open(a.app_id) })),
    ...shortcuts.map((s) => ({ id: `${s.app_id}/${s.id}`, name: s.title, color: s.color, open: () => evuios.apps.open(s.app_id, s.id) })),
  ];
}

function tile(t) {
  const icon = document.createElement(t.icon ? 'img' : 'span');
  icon.className = 'icon';
  if (t.icon) Object.assign(icon, { src: t.icon, alt: '' });
  else { icon.textContent = [...t.name][0]; icon.style.background = t.color; }
  const note = Object.assign(document.createElement('span'), { className: 'evui-tag badge', textContent: t.note || '', hidden: !t.note });
  const b = document.createElement('button');
  const off = hidden.includes(t.id);
  b.className = `tile ${off ? 'off' : ''}`;
  b.append(icon, t.name, note);
  b.onclick = () => (editing ? toggle(t.id, off) : t.open().catch((e) => alert(e.message)));
  return b;
}

async function toggle(id, off) {
  hidden = off ? hidden.filter((x) => x !== id) : [...hidden, id];
  await evuios.storage.set('hidden', hidden);
  await draw();
}

async function draw() {
  const all = await tiles();
  $('grid').replaceChildren(...all.filter((t) => editing || !hidden.includes(t.id)).map(tile));
  $('edit').textContent = editing ? '完成' : '编辑';
}

function tick() {
  const now = new Date();
  $('time').textContent = now.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
  $('date').textContent = now.toLocaleDateString('zh-CN', { month: 'long', day: 'numeric', weekday: 'long' });
}

$('edit').onclick = () => { editing = !editing; draw(); };
$('settings').onclick = () => evuios.apps.settings();
$('use').onclick = async () => { $('use').hidden = await evuios.home.request(); };

evuios.apps.onChange(draw);
// 当首页以前，“查看和打开应用”可能只在使用时允许，切走以后收不到变化，回来再列一遍。
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') draw(); });
setInterval(tick, 1000);
tick();
(async () => {
  hidden = (await evuios.storage.get('hidden')) ?? [];
  $('use').hidden = (await evuios.call('system.info')).home;
  await draw();
})();
