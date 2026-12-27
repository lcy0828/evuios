// 占满屏幕看车机画面：双指放大，拖动，双击放大和还原，换清晰度。
import { lost, now, url } from './api.js';
import { h, toast } from './ui.js';

const { evuios } = window;
const QUALITIES = [['save', '省流量'], ['smooth', '流畅'], ['clear', '清晰']];
let view, quality = 'smooth';

export function open(hasSentry) {
  if (view) return view.update(hasSentry);
  const canvas = h('canvas'), note = h('p.note', '正在接通…');
  const sentry = h('button.evui-btn', { onclick: () => {
    close();
    evuios.apps.open('evui.sentry-viewer').catch((e) => toast(e.message));
  } }, '打开哨兵记录仪');
  const hint = h('p');
  const rest = h('div.rest', { hidden: true }, h('div', { role: 'status' },
    h('span', { html: '<svg viewBox="0 0 64 56" aria-hidden="true"><rect x="3" y="3" width="58" height="40" rx="6"/><path d="M22 52h20M32 43v9M39 30a11 11 0 0 1-13-15 10 10 0 1 0 13 15Z"/></svg>' }),
    h('h1', '中控已熄屏'), hint), sentry);
  const pick = h('div.pick', QUALITIES.map(([id, label]) => h('button', { onclick: () => { quality = id; play(); } }, label)));
  const box = h('div.watch', canvas, note, rest, h('div.bar', h('button.back', { 'aria-label': '返回', onclick: close }), pick, document.fullscreenEnabled ? h('button.full', { 'aria-label': '占满屏幕', onclick: full }) : h('span')));
  document.body.append(box);
  evuios.screen.fill(true);
  let live, playing = 0, hide;
  const move = zoom(box, canvas);
  function stop() {
    playing++;
    live?.stop();
    live = null;
    canvas.hidden = true;
    canvas.getContext('2d')?.clearRect(0, 0, canvas.width, canvas.height);
  }
  function play() {
    if (document.hidden || lost || now.screen.display === 'off') return;
    stop();
    const id = playing;
    canvas.hidden = false;
    note.hidden = false;
    note.textContent = '正在接通…';
    [...pick.children].forEach((b, i) => b.setAttribute('aria-pressed', String(QUALITIES[i][0] === quality)));
    live = evuios.camera.play(canvas, url(`screen/live?quality=${quality}`), { onState: (s, e) => { if (id !== playing) return; note.hidden = s === 'live'; note.textContent = s === 'live' ? '' : e?.message ?? '正在接通…'; } });
  }
  function show() {
    box.classList.remove('calm');
    clearTimeout(hide);
    if (live) hide = setTimeout(() => box.classList.add('calm'), 3500);
  }
  function sync() {
    const asleep = !lost && now.screen.display === 'off';
    rest.hidden = !asleep;
    pick.hidden = asleep || lost;
    box.classList.toggle('asleep', asleep);
    if (asleep || document.hidden || lost) {
      stop();
      note.hidden = !lost;
      note.textContent = lost ? '正在重新连接…' : '';
    } else if (!live) play();
    else return;
    show();
  }
  view = {
    update(available) {
      sentry.hidden = !available;
      const message = '车辆在线。留在此页，中控亮起后会自动播放。' + (available ? '' : '想看车外，可从 EvuiOS 首页打开哨兵记录仪。');
      if (hint.textContent !== message) hint.textContent = message;
      sync();
    },
    end() {
      document.removeEventListener('visibilitychange', sync);
      clearTimeout(hide);
      stop();
      move();
      box.remove();
      evuios.screen.fill(false);
      if (document.fullscreenElement) document.exitFullscreen();
    },
  };
  document.addEventListener('visibilitychange', sync);
  box.addEventListener('pointerdown', show);
  view.update(hasSentry);
}
export function close() {
  view?.end();
  view = null;
  if (location.hash === '#watch') location.hash = '';
}
async function full() {
  if (document.fullscreenElement) return document.exitFullscreen();
  try { await document.querySelector('.watch').requestFullscreen(); } catch { return; }
  await screen.orientation?.lock?.('landscape').catch(() => {});
}

function zoom(box, canvas) {
  let s = 1, x = 0, y = 0, last = 0;
  const fingers = new Map();
  const put = () => {
    s = Math.min(6, Math.max(1, s));
    const [w, t] = [canvas.offsetWidth * (s - 1) / 2, canvas.offsetHeight * (s - 1) / 2];
    x = Math.min(w, Math.max(-w, x)); y = Math.min(t, Math.max(-t, y));
    canvas.style.transform = `translate(${x}px,${y}px) scale(${s})`;
  };
  const at = (px, py, to) => { const r = box.getBoundingClientRect(); const [cx, cy] = [px - r.left - r.width / 2, py - r.top - r.height / 2]; const was = s; s = Math.min(6, Math.max(1, to)); x = cx - (cx - x) * s / was; y = cy - (cy - y) * s / was; put(); };
  const down = (e) => {
    if (canvas.hidden || e.target.closest('.bar')) return;
    fingers.set(e.pointerId, [e.clientX, e.clientY]);
    if (fingers.size === 1) { if (e.timeStamp - last < 300) at(e.clientX, e.clientY, s > 1 ? 1 : 2.5); last = e.timeStamp; }
  };
  const drag = (e) => {
    const was = fingers.get(e.pointerId);
    if (!was) return;
    const spread = () => { const [a, b] = [...fingers.values()]; return Math.hypot(a[0] - b[0], a[1] - b[1]); };
    if (fingers.size === 2) { const before = Math.max(1, spread()); fingers.set(e.pointerId, [e.clientX, e.clientY]); const [a, b] = [...fingers.values()]; at((a[0] + b[0]) / 2, (a[1] + b[1]) / 2, s * spread() / before); return; }
    x += e.clientX - was[0]; y += e.clientY - was[1];
    fingers.set(e.pointerId, [e.clientX, e.clientY]);
    put();
  };
  const up = (e) => fingers.delete(e.pointerId);
  const wheel = (e) => { if (canvas.hidden) return; e.preventDefault(); at(e.clientX, e.clientY, s * Math.exp(-e.deltaY / 400)); };
  box.addEventListener('pointerdown', down); box.addEventListener('wheel', wheel, { passive: false });
  addEventListener('pointermove', drag); addEventListener('pointerup', up); addEventListener('pointercancel', up);
  return () => { removeEventListener('pointermove', drag); removeEventListener('pointerup', up); removeEventListener('pointercancel', up); };
}
