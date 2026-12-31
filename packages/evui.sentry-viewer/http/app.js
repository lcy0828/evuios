(() => {
const SIX_CAMS = [
  ['front', '前视主摄'],
  ['back', '后视'],
  ['left_repeater', '左翼子板'],
  ['right_repeater', '右翼子板'],
  ['left_pillar', '左 B 柱'],
  ['right_pillar', '右 B 柱']
];
const FOUR_CAMS = ['front', 'back', 'left_repeater', 'right_repeater'];
const ALL_CAMS = SIX_CAMS.map(x => x[0]);
const CAM_LABELS = Object.fromEntries(SIX_CAMS);
const SNAP_LABELS = {
  ...CAM_LABELS,
  grid2: '双 B 柱同屏抓拍',
  grid4: '四宫格同屏抓拍',
  grid6: '全车六路同屏抓拍',
  pbgrid: '回放多路同屏抓拍',
};
const esc = s => String(s == null ? '' : s).replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const REASON_ZH = {
  sentry_aware_object_detection: '哨兵移动目标检测',
  sentry_aware_accel: '车身震动警报',
  user_interaction_dashcam_icon_tapped: '手动点击保存',
  user_interaction_dashcam_panel_save: '控制面板保存',
  user_interaction_honk: '鸣笛触发保存'
};

let PREFS = { startTab: 'live', defaultGrid: '4', playbackRate: 1 };

const isRemoteCaller = !evuios.app.inCar;
document.documentElement.classList.toggle('in-shell', window.parent !== window);
document.body.classList.toggle('remote', isRemoteCaller);
let curTab = null; // 还没有选
let liveGrid = '4';
let liveFocusCam = 'front';
let playing = null;
let previousGrid = '4';
const liveWorkers = new Map(); // 机位 -> 正在显示的画面

const PAGE = 200; // 一次取这么多个事件
let EVENTS = [], eventsLoaded = false, curEvIdx = 0, curSegIdx = 0;
let shownEvents = ''; // 现在这份列表是照哪份回答画的
let older = null; // 从这个事件往前还有更早的
let placeGrant = 'ask'; // 车主让不让看录像是在哪里拍的
let pbMode = 'quad', pbFocusCam = 'front';
let toastT = null;

function toast(m) {
  const el = document.getElementById('toast');
  el.textContent = m; el.style.display = 'block';
  clearTimeout(toastT); toastT = setTimeout(() => { el.style.display = 'none'; }, Math.max(3000, m.length * 150));
}
// 权限弹窗由系统显示；已经拒绝过就直接返回当前结果。
async function allowed(cap) {
  const now = (await evuios.permissions.status())[cap];
  const grant = now === 'ask' ? await evuios.permissions.request(cap) : now;
  return grant === 'always' || grant === 'while_using';
}
// 页面关掉以后也要用，只有“始终允许”才行。
const always = async cap => (await evuios.permissions.request(cap, true)) === 'always';

// 录像和截图的地址，每个取一次就够。
const urls = new Map();
function clipUrl(path) {
  if (!urls.has(path)) urls.set(path, evuios.dashcam.mediaUrl(path).catch(e => { urls.delete(path); throw e; }));
  return urls.get(path);
}
// 图片滚到眼前才取地址，几百个事件不用一次全问。
const pictures = new IntersectionObserver(seen => seen.forEach(async ({ target: img, isIntersecting }) => {
  if (!isIntersecting) return;
  pictures.unobserve(img);
  try { img.src = await (img.dataset.clip ? clipUrl(img.dataset.clip) : evuios.files.url(img.dataset.file)); } catch { /* 留着底色 */ }
}));
const showPictures = el => el.querySelectorAll('img[data-clip], img[data-file]').forEach(img => pictures.observe(img));

// Build static DOM tiles for Live (6 slots) and Playback (4 slots)
function initStaticGrids() {
  document.getElementById('live-cam-pills').innerHTML = SIX_CAMS.map(([s, lbl]) =>
    `<button class="cam-pill" data-slot="${s}" onclick="focusLiveCam('${s}')">${lbl}</button>`
  ).join('');

  document.getElementById('live-grid').innerHTML = SIX_CAMS.map(([s, lbl]) => `
    <div class="cam-tile" id="ltile-${s}">
      <span class="tile-badge"><span class="live-dot" id="ldot-${s}"></span><span id="llbl-${s}">${lbl}</span></span>
      <button class="tile-action" onclick="toggleZoomLiveCam('${s}')">放大</button>
      <div class="tile-status" id="lstat-${s}">正在连接实时画面…</div>
      <canvas id="lcvs-${s}"></canvas>
    </div>
  `).join('');

  document.getElementById('pb-cam-tabs').innerHTML = ALL_CAMS.map(s =>
    `<button class="cam-pill" data-slot="${s}" onclick="focusPbCam('${s}')">${CAM_LABELS[s]}</button>`
  ).join('');

  document.getElementById('pb-grid').innerHTML = ALL_CAMS.map(s => `
    <div class="cam-tile" id="pbox-${s}">
      <span class="tile-badge" id="ptag-${s}">${CAM_LABELS[s]}</span>
      <button class="tile-action" onclick="togglePbCam('${s}')">切换</button>
      <video id="pvid-${s}" crossorigin="anonymous" muted playsinline preload="metadata"></video>
    </div>
  `).join('');

  const scrubBar = document.getElementById('scrub-bar');
  if (scrubBar) {
    const startScrub = () => { isScrubbing = true; };
    const endScrub = () => { isScrubbing = false; };
    scrubBar.addEventListener('pointerdown', startScrub);
    scrubBar.addEventListener('input', startScrub);
    scrubBar.addEventListener('change', endScrub);
    scrubBar.addEventListener('pointerup', endScrub);
    scrubBar.addEventListener('pointercancel', endScrub);
    scrubBar.addEventListener('lostpointercapture', endScrub);
    window.addEventListener('pointerup', endScrub);
    window.addEventListener('pointercancel', endScrub);
  }
}

async function refreshVehicleState() {
  try {
    updateSentry(await evuios.vehicle.state());
  } catch {
    updateSentry(null);
  }
}

async function start() {
  PREFS = { ...PREFS, ...(await evuios.storage.get('prefs').catch(() => null)) };
  const linked = location.hash.match(/^#live\/(\w+)$/)?.[1];
  const alarm = !curTab && ALL_CAMS.includes(linked);
  if (alarm) liveFocusCam = linked;
  liveGrid = isRemoteCaller || alarm ? '1' : PREFS.defaultGrid;
  pbMode = isRemoteCaller ? 'single' : 'quad';
  // 读偏好的这一会儿，车主可能已经点了别的。
  switchTopTab(alarm ? 'live' : (curTab ?? PREFS.startTab));
  evuios.vehicle.onChange(updateSentry);
  evuios.on('permission.changed', () => { refreshVehicleState(); });
  refreshVehicleState();
}

// ==================== TOP NAVIGATION ====================
window.switchTopTab = function(tab) {
  curTab = tab;
  document.querySelectorAll('#top-tabs button').forEach(b => b.classList.toggle('on', b.dataset.tab === tab));
  document.getElementById('view-live').classList.toggle('hidden', tab !== 'live');
  document.getElementById('view-playback').classList.toggle('hidden', tab !== 'playback');
  document.getElementById('view-album').classList.toggle('hidden', tab !== 'album');
  document.getElementById('view-care').classList.toggle('hidden', tab !== 'care');

  if (tab === 'live') {
    releasePlayback();
    syncLiveStreams();
  } else {
    stopAllLiveStreams();
    if (tab !== 'playback') releasePlayback();
    if (tab === 'care') {
      loadCare();
    } else if (tab === 'playback') {
      if (!eventsLoaded) loadEvents();
      else resumePlayback();
    } else if (tab === 'album') {
      loadCapturesAlbum();
    }
  }
};

// ==================== 1. REAL-TIME 6-CAM STREAMING ====================
function visibleLiveSlots() {
  if (liveGrid === '1') return [liveFocusCam];
  if (liveGrid === '2') return ['left_pillar', 'right_pillar'];
  if (liveGrid === '4') return FOUR_CAMS;
  return SIX_CAMS.map(x => x[0]);
}

window.setLiveGrid = function(g) {
  if (!['1', '2', '4', '6'].includes(g)) return;
  if (g === '2' && !liveFocusCam.endsWith('_pillar')) liveFocusCam = 'left_pillar';
  if (g === '4' && !FOUR_CAMS.includes(liveFocusCam)) liveFocusCam = 'front';
  liveGrid = g;
  syncLiveStreams();
};

window.focusLiveCam = function(slot) {
  if (!ALL_CAMS.includes(slot)) return;
  if (slot === liveFocusCam && !liveWorkers.get(slot)?.live) stopAllLiveStreams();
  liveFocusCam = slot;
  if (liveGrid !== '1') liveGrid = '1';
  syncLiveStreams();
};

window.toggleZoomLiveCam = function(slot) {
  if (liveGrid === '1') setLiveGrid(previousGrid);
  else focusLiveCam(slot);
};

function syncLiveStreams() {
  if (curTab !== 'live' || document.hidden) return;
  const active = new Set(visibleLiveSlots());
  if (liveGrid !== '1') previousGrid = liveGrid;
  const key = [...active].join(',');
  if (playing?.key !== key) stopAllLiveStreams();
  const gridEl = document.getElementById('live-grid');
  gridEl.className = 'live-grid-' + liveGrid;
  const camPills = document.getElementById('live-cam-pills');
  if (camPills) camPills.hidden = !(liveGrid === '1' || isRemoteCaller);
  const remBtn = document.getElementById('btn-remote-sentry');
  if (remBtn) remBtn.textContent = isRemoteCaller ? '复制直达链接' : '手机远程看';

  document.querySelectorAll('#live-grid-seg button').forEach(b => b.classList.toggle('on', b.dataset.g === liveGrid));
  document.querySelectorAll('#live-cam-pills .cam-pill').forEach(b => {
    b.classList.toggle('on', active.has(b.dataset.slot) && (liveGrid !== '1' || b.dataset.slot === liveFocusCam));
  });

  SIX_CAMS.forEach(([slot]) => {
    const tile = document.getElementById('ltile-' + slot);
    const actBtn = tile.querySelector('.tile-action');
    if (active.has(slot)) {
      tile.classList.remove('hidden');
      actBtn.textContent = liveGrid === '1' ? '多画面' : '放大';
      actBtn.setAttribute('aria-label', actBtn.textContent + ' ' + CAM_LABELS[slot]);
    } else {
      tile.classList.add('hidden');
    }
  });
  if (!playing) startLiveView(key, [...active]);
}

function clearTile(slot) {
  const canvas = document.getElementById('lcvs-' + slot);
  canvas.getContext('2d').clearRect(0, 0, canvas.width, canvas.height);
}
function stopAllLiveStreams() {
  const old = playing;
  playing = null;
  old?.view?.stop();
  liveWorkers.forEach((_, slot) => clearTile(slot));
  liveWorkers.clear();
}

let askingCamera = null;
const LIVE_WAIT = {
  vehicle_offline: '摄像头没有画面。车辆休眠时会这样，唤醒车辆或开启哨兵后自动恢复',
  permission_denied: '请在车机的“设置 → 应用 → 哨兵记录仪”里允许使用实时摄像头',
  not_supported: '这个浏览器不能显示实时画面'
};
const everLive = new Set(); // 打开以后有过画面的机位
const OTHER_PILLAR = { left_pillar: 'right_pillar', right_pillar: 'left_pillar' };
/** 别的机位有画面，就说明车醒着，不能再说是休眠。只看一路时没有别的可比，就看刚才有没有过。 */
function sayWhyNoPicture() {
  const awake = [...liveWorkers.values()].some(w => w.live);
  const sentryOff = sentryState?.sentry?.value === false;
  const powertrainOff = sentryState?.drive_rail_on === false || (sentryState?.stationary === true && sentryState?.gear?.value == null);
  liveWorkers.forEach((w, slot) => {
    if (w.live) return;
    // 有的车一次只送一侧 B 柱，另一侧要等换过去才有。
    const other = liveWorkers.get(OTHER_PILLAR[slot]);
    if (w.why === 'vehicle_rejected' && other && other.live) {
      document.getElementById('lstat-' + slot).textContent = '车上一次只送一侧 B 柱的画面，点“放大”看这一侧';
      return;
    }
    if (w.why !== 'vehicle_offline') return;
    const onlyThis = awake || (liveGrid === '1' && everLive.size > 0 && !everLive.has(slot));
    if (onlyThis) {
      document.getElementById('lstat-' + slot).textContent = '车上没有送来这一路画面，其他机位正常';
    } else if (!isRemoteCaller && sentryOff && powertrainOff) {
      document.getElementById('lstat-' + slot).textContent = '动力未启动且哨兵关闭时，原车 AP 电脑默认休眠外置摄像头推流。轻踩一次刹车，或点右上角「开启哨兵」即可立刻出画面';
    } else if (!isRemoteCaller && sentryOff) {
      document.getElementById('lstat-' + slot).textContent = '原车当前未推送摄像头画面，点右上角「开启哨兵」或唤醒车辆后自动恢复';
    } else {
      document.getElementById('lstat-' + slot).textContent = LIVE_WAIT.vehicle_offline;
    }
  });
}
async function startLiveView(key, slots) {
  const current = playing = { key, view: null };
  const canvases = {};
  const show = (slot, state, error) => {
    if (playing !== current) return;
    const live = state === 'live';
    liveWorkers.set(slot, { live, why: error?.code });
    if (live) everLive.add(slot);
    document.getElementById('ldot-' + slot).className = live ? 'live-dot streaming' : 'live-dot';
    document.getElementById('llbl-' + slot).textContent = CAM_LABELS[slot] + (live ? ' · 实时' : '');
    const why = error?.code === 'permission_denied' ? error.message : (LIVE_WAIT[error?.code] || error?.message);
    document.getElementById('lstat-' + slot).textContent = live ? '' : why || '正在连接…';
    sayWhyNoPicture();
  };
  for (const slot of slots) {
    canvases[slot] = document.getElementById('lcvs-' + slot);
    show(slot, 'waiting');
  }
  askingCamera ??= (isRemoteCaller
    ? evuios.permissions.status().then(g => ['while_using', 'always'].includes(g['camera.live']))
    : allowed('camera.live')).finally(() => { askingCamera = null; });
  const ok = await askingCamera.catch(() => false);
  if (playing !== current) return;
  if (!ok) return slots.forEach(slot => show(slot, 'waiting', { code: 'permission_denied', message: LIVE_WAIT.permission_denied }));
  if (slots.length === 1) {
    const [slot] = slots;
    current.view = evuios.camera.attach(canvases[slot], slot, { onState: (state, error) => show(slot, state, error) });
  } else if (evuios.camera.grid) {
    current.view = evuios.camera.grid(({ 2: 'pillars', 4: 'four', 6: 'six' })[liveGrid], canvases, show);
  } else {
    slots.forEach(slot => show(slot, 'waiting', { message: '请更新 EvuiOS 后再看多画面' }));
  }
}

// 原车确认后才显示“已开启”或“已关闭”。车内和远程均可查看并切换哨兵状态。
let sentryPending = false, sentryWant = null, sentryState = null, sentryTimer;
const REMOTE_SENTRY_PERM_MSG = '尚未授权远程开关哨兵：请先在车机屏幕上点一次哨兵开关以授权“开关哨兵模式”';
function updateSentry(state) {
  sentryState = state;
  const button = document.getElementById('sentry-start'), message = document.getElementById('sentry-status');
  const on = state?.sentry?.value;
  if (sentryPending && on !== undefined && on === sentryWant) {
    clearTimeout(sentryTimer);
    sentryPending = false;
    sentryWant = null;
  }
  if (sentryPending) {
    button.hidden = false;
    button.disabled = true;
    button.className = 'sentry-pill';
    message.textContent = sentryWant ? '正在开启哨兵…' : '正在关闭哨兵…';
    button.title = '等待车辆确认…';
    return;
  }
  if (on === true) {
    button.hidden = false;
    button.disabled = false;
    button.className = 'sentry-pill on';
    message.textContent = '哨兵守卫 · 已开启';
    button.title = '原车哨兵模式已开启（锁车期间持续守卫），点击关闭';
  } else if (on === false) {
    const canArm = Boolean(state?.parked || state?.stationary || state?.drive_rail_on === false);
    button.hidden = false;
    button.disabled = !canArm;
    button.className = 'sentry-pill';
    message.textContent = canArm ? '开启哨兵' : '哨兵 · 需驻车';
    button.title = canArm ? '哨兵模式未开启，点击一键开启（同时可唤醒外置摄像头）' : '车辆正在行驶或尚未停稳，暂不能开启哨兵';
  } else {
    button.hidden = false;
    button.disabled = isRemoteCaller;
    button.className = 'sentry-pill';
    message.textContent = isRemoteCaller ? '哨兵未知' : '哨兵状态';
    button.title = isRemoteCaller
      ? '暂未读到原车哨兵状态（车辆可能正在休眠，或需在车机上授权）'
      : '点击读取并授权原车哨兵状态';
  }
}
window.toggleSentry = async function() {
  if (sentryPending) return;
  try {
    if (!sentryState || sentryState.sentry?.value == null) {
      if (isRemoteCaller) return toast(REMOTE_SENTRY_PERM_MSG);
      if (!await allowed('vehicle.state')) return toast('请在车机“应用设置”里允许读取车辆状态');
      await refreshVehicleState();
      if (!sentryState || sentryState.sentry?.value == null) return toast('暂时读不到原车哨兵状态，请稍后再试');
    }
    const currentlyOn = Boolean(sentryState.sentry.value);
    const wantOn = !currentlyOn;
    const canArm = Boolean(sentryState.parked || sentryState.stationary || sentryState.drive_rail_on === false);
    if (wantOn && !canArm) return toast('请先停稳并挂入 P 挡后再开启哨兵模式');

    let grant = (await evuios.permissions.status())['body.sentry'];
    if (isRemoteCaller) {
      if (grant !== 'always' && grant !== 'while_using') {
        return toast(REMOTE_SENTRY_PERM_MSG);
      }
    } else {
      if (grant === 'ask') {
        grant = await evuios.permissions.request('body.sentry', true);
      }
      if (grant !== 'always' && grant !== 'while_using') {
        return toast('没有“开关哨兵模式”权限，请在车机右上角“应用设置”里允许');
      }
    }

    const ok = wantOn
      ? await askOwner('打开原车哨兵模式？', '车辆将持续耗电。有人靠近时可能录像、亮灯和鸣笛。离开此页不会关闭哨兵。', '打开哨兵')
      : await askOwner('关闭原车哨兵模式？', '关闭后车辆锁车期间将不再自动检测和录制哨兵警报。', '关闭哨兵');
    if (!ok || sentryPending) return;

    sentryPending = true;
    sentryWant = wantOn;
    updateSentry(sentryState);
    await evuios.vehicle.command(wantOn ? 'sentry_on' : 'sentry_off');
    if (sentryPending) {
      clearTimeout(sentryTimer);
      sentryTimer = setTimeout(async () => {
        if (!sentryPending) return;
        const state = await evuios.vehicle.state().catch(() => null);
        if (!sentryPending) return;
        sentryPending = false;
        sentryWant = null;
        updateSentry(state);
        if (state?.sentry?.value !== wantOn) {
          toast(wantOn ? '还没有确认开启，请在车机或特斯拉 App 里查看' : '还没有确认关闭，请在车机或特斯拉 App 里查看');
        }
      }, 6500);
    }
  } catch (e) {
    sentryPending = false;
    sentryWant = null;
    updateSentry(sentryState);
    if (isRemoteCaller && (e?.code === 'permission_denied' || /权限|允许|permission/i.test(e?.message || ''))) {
      toast(REMOTE_SENTRY_PERM_MSG);
    } else {
      toast(e.message);
    }
  }
};
window.startSentry = window.toggleSentry;

function compositeGridSnapshot(items, stampSec) {
  const cols = items.length <= 1 ? 1 : items.length <= 4 ? 2 : 3;
  const rows = Math.ceil(items.length / cols);
  const out = document.createElement('canvas');
  out.width = 1920;
  out.height = rows === 1 && cols === 2 ? 640 : 1080;
  const ctx = out.getContext('2d', { alpha: false });
  ctx.fillStyle = '#050608';
  ctx.fillRect(0, 0, out.width, out.height);
  const cw = out.width / cols, ch = out.height / rows;
  const font = '-apple-system,"PingFang SC","Noto Sans CJK SC","Noto Sans SC",sans-serif';
  items.forEach(({ slot, el, w, h, ready }, idx) => {
    const x = (idx % cols) * cw, y = Math.floor(idx / cols) * ch;
    ctx.strokeStyle = 'rgba(255,255,255,0.14)';
    ctx.strokeRect(x + 0.5, y + 0.5, cw - 1, ch - 1);
    if (ready && w > 0 && h > 0) {
      const k = Math.min(cw / w, ch / h);
      const dw = w * k, dh = h * k;
      ctx.drawImage(el, x + (cw - dw) / 2, y + (ch - dh) / 2, dw, dh);
    } else {
      ctx.fillStyle = 'rgba(255,255,255,0.45)';
      ctx.font = `500 22px ${font}`;
      ctx.textAlign = 'center';
      ctx.fillText('暂无画面', x + cw / 2, y + ch / 2);
      ctx.textAlign = 'left';
    }
    const label = CAM_LABELS[slot] || slot;
    ctx.font = `600 22px ${font}`;
    const tw = ctx.measureText(label).width;
    ctx.fillStyle = 'rgba(15,17,21,0.78)';
    ctx.fillRect(x + 12, y + 12, tw + 22, 36);
    ctx.fillStyle = '#ffffff';
    ctx.fillText(label, x + 23, y + 37);
  });
  if (items.length > 1) {
    const ts = fmtClock(stampSec);
    ctx.font = `600 20px ${font}`;
    const tw = ctx.measureText(ts).width;
    ctx.fillStyle = 'rgba(15,17,21,0.78)';
    ctx.fillRect(out.width - tw - 36, out.height - 46, tw + 24, 34);
    ctx.fillStyle = '#e5e7eb';
    ctx.fillText(ts, out.width - tw - 24, out.height - 22);
  }
  return out;
}

window.captureLiveSnapshot = async function() {
  const slots = visibleLiveSlots();
  const items = slots.map(slot => {
    const cvs = document.getElementById('lcvs-' + slot);
    const hasErr = Boolean(document.getElementById('lstat-' + slot).textContent);
    const ready = Boolean(cvs && cvs.width > 0 && cvs.height > 0 && !hasErr);
    return { slot, el: cvs, w: cvs ? cvs.width : 0, h: cvs ? cvs.height : 0, ready };
  });
  const readyItems = items.filter(x => x.ready);
  if (!readyItems.length) return toast('当前机位没有画面，不能抓拍');
  try {
    const nowSec = Date.now() / 1000;
    const at = fileStamp(nowSec);
    if (slots.length === 1) {
      const { slot, el } = readyItems[0];
      await evuios.files.write(`captures/${at}_${slot}.png`, await new Promise(ok => el.toBlob(ok, 'image/png')));
      toast(`已抓拍${CAM_LABELS[slot]}画面，存入相册`);
    } else {
      const out = compositeGridSnapshot(items, nowSec);
      const tag = `grid${slots.length}`;
      await evuios.files.write(`captures/${at}_${tag}.png`, await new Promise(ok => out.toBlob(ok, 'image/png')));
      toast(`已合成抓拍当前 ${readyItems.length} 路同屏画面，存入相册`);
    }
  } catch (e) { toast(e.message); }
};

window.capturePlaybackSnapshot = async function() {
  const ev = EVENTS[curEvIdx];
  if (!ev || ev.encrypted) return toast('当前没有可抓拍的回放画面');
  const slots = pbMode === 'single' ? [pbFocusCam] : segCams(curSegment());
  const items = slots.map(slot => {
    const vid = document.getElementById('pvid-' + slot);
    const ready = Boolean(vid && vid.dataset.clip && vid.readyState >= 2 && vid.videoWidth > 0);
    return { slot, el: vid, w: vid ? vid.videoWidth : 0, h: vid ? vid.videoHeight : 0, ready };
  });
  const readyItems = items.filter(x => x.ready);
  if (!readyItems.length) return toast('回放画面尚未就绪，请稍候再抓拍');
  try {
    const nowSec = Date.now() / 1000;
    const at = fileStamp(nowSec);
    const out = compositeGridSnapshot(items, segStart(curSegment()) + (readyItems[0].el.currentTime || 0));
    const tag = slots.length === 1 ? slots[0] : 'pbgrid';
    const blob = await new Promise((ok, fail) => {
      try { out.toBlob(b => b ? ok(b) : fail(new Error('生成抓拍图片失败')), 'image/png'); }
      catch (err) { fail(err); }
    });
    await evuios.files.write(`captures/${at}_${tag}.png`, blob);
    toast(slots.length === 1 ? `已抓拍${CAM_LABELS[slots[0]]}回放画面，存入相册` : `已合成抓拍 ${readyItems.length} 路回放画面，存入相册`);
  } catch (e) { toast(e.message || '抓拍失败'); }
};

// ==================== 2. HISTORICAL SENTRY PLAYBACK ====================
function pauseAllPlaybackVideos() {
  ALL_CAMS.forEach(s => {
    const v = document.getElementById('pvid-' + s);
    if (v) v.pause();
  });
}

// 从远程打开时，所有内容都来自同一个地址，浏览器对它最多同时连 6 条，六路录像就占满了，别的请求都得等。
// 所以播放器不在屏幕上时先还回去。
let heldAt = null, heldPaused = false, isScrubbing = false;
function releasePlayback() {
  const vids = activePbVideos();
  const v = vids[0];
  if (!v) return;
  heldAt = v.currentTime || 0;
  heldPaused = !vids.some(el => !el.paused && !el.ended);
  ALL_CAMS.forEach(s => {
    const el = document.getElementById('pvid-' + s);
    el.pause(); el.removeAttribute('src'); el.dataset.src = el.dataset.clip = ''; el.load();
  });
}
function resumePlayback() {
  if (heldAt === null) return;
  const t = heldAt, paused = heldPaused;
  heldAt = null;
  heldPaused = false;
  applyPbSources(t, paused);
}

function activePbVideos() {
  if (pbMode === 'single') {
    const v = document.getElementById('pvid-' + pbFocusCam);
    return (v && v.dataset.clip) ? [v] : [];
  }
  return ALL_CAMS.map(s => document.getElementById('pvid-' + s)).filter(v => v && v.dataset.clip);
}
const curSegment = () => EVENTS[curEvIdx] && EVENTS[curEvIdx].segments[curSegIdx];
// Older cars record 4 cameras, newer ones add both B pillars.
function segCams(seg) {
  const have = ALL_CAMS.filter(s => seg && seg.clips && seg.clips[s]);
  return have.some(s => s.endsWith('_pillar')) ? ALL_CAMS : FOUR_CAMS;
}

// 只有记录、没有录像的放不了。
const playable = got => got.filter(e => e.segments.length);
const olderThan = got => (got.length === PAGE ? got[PAGE - 1].id : null);

/** 第一次打开，或者 U 盘上有了变化。正在看的事件还在，就接着看，不打断。 */
async function loadEvents() {
  const pane = document.getElementById('events-pane');
  const say = t => {
    [EVENTS, shownEvents, older] = [[], '', null];
    emptyPlayer();
    pane.innerHTML = `<div class="ev-item" style="cursor:default;">${esc(t)}</div>`;
  };
  try {
    if (!await allowed('dashcam')) return say('没有读取记录仪 U 盘的权限，请在“设置 → 应用”里允许。');
    const got = await evuios.dashcam.events(PAGE);
    placeGrant = (await evuios.permissions.status()).location;
    eventsLoaded = true;
    if (JSON.stringify(got) === shownEvents) return resumePlayback();
    const all = playable(got);
    if (!all.length) return say('U 盘里还没有录像。');
    const watching = EVENTS[curEvIdx], from = (curSegment() || {}).start;
    [EVENTS, shownEvents, older] = [all, JSON.stringify(got), olderThan(got)];
    const still = watching ? EVENTS.findIndex(e => e.id === watching.id) : -1;
    if (still < 0) {
      renderEventList();
      return selectEvent(Math.max(0, EVENTS.findIndex(e => e.kind !== 'recent' && !e.encrypted)));
    }
    curEvIdx = still;
    curSegIdx = Math.max(0, EVENTS[still].segments.findIndex(s => s.start === from));
    renderEventList();
    renderEventTitle();
    renderSegmentsBar();
    loadDriveData(EVENTS[still].encrypted ? null : curSegment());
    resumePlayback();
  } catch (e) { say(e.message); }
}
window.loadOlder = async function() {
  try {
    const got = await evuios.dashcam.events(PAGE, older);
    EVENTS = EVENTS.concat(playable(got));
    older = olderThan(got);
  } catch (e) { return toast(e.message); }
  renderEventList();
};
function emptyPlayer() {
  releasePlayback();
  heldAt = null;
  heldPaused = false;
  document.getElementById('event-header').textContent = '选择左侧哨兵或行车记录仪事件';
  document.getElementById('segments-bar').innerHTML = '';
  loadDriveData(null);
}

const dots = (...parts) => parts.map(p => (p || '').trim()).filter(Boolean).join(' · ');
const placeOf = ev => `${ev.city} ${ev.street}`.trim();
const timeOf = ev => ev.time.replace('T', ' ');
const KIND_ZH = { sentry: '哨兵警报', saved: '手动保存', recent: '最近行车' };
const reasonOf = ev => (ev.kind === 'recent' ? '车一直在录的' : REASON_ZH[ev.reason] || ev.reason);
const triggerCam = ev => ev.trigger_camera || 'front';
/** 从哪一段的第几秒开始放：触发前 5 秒。不知道什么时候触发的，从最后一段开始。 */
const startOf = ev => (ev.trigger ? [ev.trigger.segment, Math.max(0, ev.trigger.at_s - 5)] : [ev.segments.length - 1, 0]);
window.showPlaces = async function() {
  try {
    if (await allowed('location')) { driveCache.clear(); return loadEvents(); }
    placeGrant = (await evuios.permissions.status()).location;
  } catch (e) { return toast(e.message); }
  renderEventList();
};

function renderEventList() {
  const more = placeGrant === 'ask' ? '<div class="ev-item" onclick="showPlaces()"><span style="font-size:13px;color:var(--evui-muted);">没有显示拍摄地点。点这里允许</span></div>' : '';
  const last = older ? '<div class="ev-item" onclick="loadOlder()"><span style="font-size:13px;color:var(--evui-muted);">还有更早的，点这里显示</span></div>' : '';
  const pane = document.getElementById('events-pane');
  pane.innerHTML = more + EVENTS.map((e, i) => {
    const thumbHtml = e.thumbnail
      ? `<img class="ev-thumb" onerror="this.removeAttribute('src')" data-clip="${esc(e.thumbnail)}" alt="" />`
      : `<div class="ev-thumb ev-thumb-empty">影像</div>`;
    const why = e.kind === 'recent' ? '' : `<div class="ev-why">★ ${esc(reasonOf(e))}（${CAM_LABELS[triggerCam(e)]}）</div>`;
    return `
      <div class="ev-item ${i === curEvIdx ? 'active' : ''}" data-i="${i}" onclick="selectEvent(${i})">
        ${thumbHtml}
        <div style="min-width:0;flex:1;">
          <div style="display:flex;justify-content:space-between;font-size:11.5px;color:var(--evui-muted);">
            <span>${esc(dots(KIND_ZH[e.kind], e.city, e.encrypted && '已加密'))}</span>
            <span>${e.segments.length} 段</span>
          </div>
          <div style="font-weight:700;margin-top:3px;font-size:13.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${esc(timeOf(e))}</div>
          ${why}
        </div>
      </div>
    `;
  }).join('') + last;
  showPictures(pane);
}

function updatePbLayout() {
  const cams = segCams(curSegment());
  const locked = !!(EVENTS[curEvIdx] && EVENTS[curEvIdx].encrypted);
  document.getElementById('pb-grid').className = pbMode !== 'quad' ? 'live-grid-1' : (cams.length > 4 ? 'live-grid-6' : 'live-grid-4');
  document.getElementById('btn-pb-mode').textContent = pbMode === 'quad' ? '单路放大' : '多路同屏';
  const lockEl = document.getElementById('pb-locked');
  lockEl.classList.toggle('hidden', !locked);
  lockEl.textContent = '这段录像已被车辆加密或已损坏，这里无法播放和导出。加密的片段请用特斯拉自带的记录仪查看。想让以后的录像能在这里使用，可在“控制 → 安全”中关闭“加密行车记录仪录像”。';
  document.getElementById('btn-export').classList.toggle('hidden', locked);
  const snapBtn = document.getElementById('btn-pb-snap');
  if (snapBtn) snapBtn.classList.toggle('hidden', locked);
  document.getElementById('pb-grid').style.visibility = locked ? 'hidden' : '';
  document.getElementById('pb-cam-tabs').style.display = pbMode === 'single' ? 'flex' : 'none';
  ALL_CAMS.forEach(s => {
    const box = document.getElementById('pbox-' + s);
    box.classList.toggle('hidden', pbMode === 'quad' ? !cams.includes(s) : s !== pbFocusCam);
  });
  document.querySelectorAll('#pb-cam-tabs .cam-pill').forEach(b => {
    b.classList.toggle('on', b.dataset.slot === pbFocusCam);
    b.classList.toggle('hidden', !cams.includes(b.dataset.slot));
  });
}

function renderEventTitle() {
  const ev = EVENTS[curEvIdx];
  document.getElementById('event-header').textContent = dots(placeOf(ev), timeOf(ev), reasonOf(ev));
  document.getElementById('event-sub').textContent = ev.trigger ? '自动定位至触发前 5 秒关键画面' : '从最后一段开始播放';
}
window.selectEvent = function(i) {
  curEvIdx = i;
  const ev = EVENTS[i];
  document.querySelectorAll('#events-pane [data-i]').forEach(el => el.classList.toggle('active', Number(el.dataset.i) === i));
  const [seg, at] = startOf(ev), clips = ev.segments[seg].clips;
  curSegIdx = seg;
  pbFocusCam = clips[triggerCam(ev)] ? triggerCam(ev) : ALL_CAMS.find(s => clips[s]) || 'front';

  renderEventTitle();
  updatePbLayout();
  renderSegmentsBar();
  applyPbSources(at);
};

function renderSegmentsBar() {
  const ev = EVENTS[curEvIdx];
  const bar = document.getElementById('segments-bar');
  if (!ev || ev.segments.length <= 1) { bar.innerHTML = ''; return; }
  bar.innerHTML = ev.segments.map((s, idx) => {
    const isIt = !!ev.trigger && idx === ev.trigger.segment;
    return `<button class="seg-pill ${idx === curSegIdx ? 'active' : ''} ${isIt ? 'trigger' : ''}" onclick="selectSegment(${idx})">${isIt ? '★ ' : ''}${esc(s.start.split('T')[1] || s.start)}</button>`;
  }).join('');
  bar.querySelector('.active').scrollIntoView({ inline: 'center', block: 'nearest' });
}

window.selectSegment = function(idx) {
  curSegIdx = idx;
  const [seg, at] = startOf(EVENTS[curEvIdx]);
  renderSegmentsBar();
  applyPbSources(idx === seg ? at : 0);
};

function applyPbSources(seekSec, keepPaused = false) {
  heldAt = null;
  heldPaused = false;
  const ev = EVENTS[curEvIdx];
  if (!ev) return;
  const seg = curSegment();
  updatePbLayout();
  loadDriveData(ev.encrypted ? null : seg);

  ALL_CAMS.forEach(s => {
    const vid = document.getElementById('pvid-' + s);
    const tag = document.getElementById('ptag-' + s);
    const clip = ev.encrypted ? null : seg.clips[s];
    tag.innerHTML = `${CAM_LABELS[s]}${ev.kind !== 'recent' && s === triggerCam(ev) ? ' <span style="color:#fbbf24;">★触发</span>' : ''}`;
    vid.dataset.clip = clip || '';
    if (clip && (pbMode === 'quad' || s === pbFocusCam)) {
      playClip(vid, clip, seekSec, keepPaused);
    } else {
      vid.pause(); vid.removeAttribute('src'); vid.dataset.src = ''; vid.load();
    }
  });
}
async function playClip(vid, clip, at, keepPaused = false) {
  const go = () => {
    vid.onloadedmetadata = null;
    vid.playbackRate = Number(PREFS.playbackRate || 1);
    if (at < (vid.duration || 60) && Math.abs((vid.currentTime || 0) - at) > 0.02) {
      vid.currentTime = at;
    }
    if (keepPaused) vid.pause();
    else vid.play().catch(() => {});
  };
  vid.onloadedmetadata = go;
  if (vid.dataset.src === clip) return vid.readyState ? go() : undefined;
  vid.dataset.src = clip;
  try {
    const url = await clipUrl(clip);
    // 等地址的时候可能又选了别的。
    if (vid.dataset.src === clip) vid.src = url;
  } catch (e) {
    if (vid.dataset.src === clip) { vid.dataset.src = ''; toast(e.message); }
  }
}

window.focusPbCam = function(s) {
  const vids = activePbVideos();
  const t = (vids[0] && vids[0].currentTime) || 0;
  const wasPaused = vids.length > 0 && !vids.some(v => !v.paused && !v.ended);
  pbMode = 'single'; pbFocusCam = s; updatePbLayout(); applyPbSources(t, wasPaused);
};
window.togglePbCam = function(s) {
  const vids = activePbVideos();
  const t = (vids[0] && vids[0].currentTime) || 0;
  const wasPaused = vids.length > 0 && !vids.some(v => !v.paused && !v.ended);
  if (pbMode === 'quad') { pbMode = 'single'; pbFocusCam = s; } else { pbMode = 'quad'; }
  updatePbLayout(); applyPbSources(t, wasPaused);
};
window.togglePbViewMode = function() {
  const vids = activePbVideos();
  const t = (vids[0] && vids[0].currentTime) || 0;
  const wasPaused = vids.length > 0 && !vids.some(v => !v.paused && !v.ended);
  pbMode = pbMode === 'quad' ? 'single' : 'quad'; updatePbLayout(); applyPbSources(t, wasPaused);
};
window.jumpToTriggerMoment = function() { const ev = EVENTS[curEvIdx]; if (ev) selectSegment(startOf(ev)[0]); };
window.togglePlayActive = function() {
  const vids = activePbVideos();
  if (!vids.length) return;
  const primary = vids[0];
  const anyPlaying = vids.some((v) => !v.paused && !v.ended);
  if (anyPlaying) {
    vids.forEach((v) => v.pause());
    return;
  }
  const dur = (Number.isFinite(primary.duration) && primary.duration > 0) ? primary.duration : 60;
  const atEnd = primary.ended || (primary.currentTime || 0) >= dur - 0.15 || vids.every((v) => v.ended || (Number.isFinite(v.duration) && v.duration > 0 && (v.currentTime || 0) >= v.duration - 0.15));
  const target = atEnd ? 0 : (primary.currentTime || 0);
  const rate = Number(PREFS.playbackRate || 1);
  vids.forEach((v) => {
    v.playbackRate = rate;
    if (atEnd || Math.abs((v.currentTime || 0) - target) > 0.05) {
      v.currentTime = target;
    }
    v.play().catch(() => {});
  });
};
window.togglePlay = window.togglePlayActive;
window.seekAll = function(delta) {
  const vids = activePbVideos();
  if (!vids.length) return;
  const primary = vids[0];
  const dur = (Number.isFinite(primary.duration) && primary.duration > 0) ? primary.duration : 60;
  const target = Math.max(0, Math.min(dur, (primary.currentTime || 0) + delta));
  vids.forEach((v) => { v.currentTime = target; });
};
window.onScrub = function(val) {
  isScrubbing = true;
  const t = parseFloat(val) || 0;
  activePbVideos().forEach(v => { v.currentTime = t; });
};

function fmtSec(s) {
  const sec = Math.max(0, Math.floor(s || 0));
  return `${String(Math.floor(sec / 60)).padStart(2, '0')}:${String(sec % 60).padStart(2, '0')}`;
}
let lastPbSyncAt = 0;
setInterval(() => {
  if (curTab !== 'playback') return;
  const vids = activePbVideos();
  const v = vids[0]; if (!v) return;
  const dur = (isFinite(v.duration) && v.duration > 0) ? v.duration : 60;
  const cur = v.currentTime || 0;
  const bar = document.getElementById('scrub-bar');
  bar.max = dur.toFixed(1);
  if (!isScrubbing) bar.value = cur.toFixed(1);
  const shownTime = isScrubbing ? (parseFloat(bar.value) || 0) : cur;
  document.getElementById('time-label').textContent = `${fmtSec(shownTime)} / ${fmtSec(dur)}`;
  document.getElementById('drive-line').textContent = driveText(drivePointAt(driveData, shownTime), true);
  const nowMs = performance.now();
  if (vids.length > 1 && !v.paused && !v.ended && !v.seeking && nowMs - lastPbSyncAt >= 1000) {
    lastPbSyncAt = nowMs;
    for (let i = 1; i < vids.length; i++) {
      const sv = vids[i];
      if (sv.readyState >= 3 && !sv.seeking && !sv.ended) {
        if (sv.paused) sv.play().catch(() => {});
        if (Math.abs((sv.currentTime || 0) - cur) > 0.35) {
          sv.currentTime = cur;
        }
      }
    }
  }
}, 350);

// ==================== 3. SAVED CAPTURES ALBUM ====================
async function loadCapturesAlbum() {
  const el = document.getElementById('album-grid');
  const say = t => { el.innerHTML = `<div class="evui-card" style="grid-column:1/-1;color:var(--evui-muted);">${esc(t)}</div>`; };
  let files;
  try { files = (await evuios.files.list('captures/')).files; } catch (e) { return say(e.message); }
  if (!files.length) return say('还没有抓拍。在“实时画面”点“抓拍当前画面”，照片会存在车机里，不占用记录仪 U 盘。');
  el.innerHTML = files.sort((a, b) => b.modified_ms - a.modified_ms).map(({ path, modified_ms }) => {
    const cam = path.match(/_([a-z0-9_]+)\.png$/);
    return `
      <div class="snap-card" data-path="${esc(path)}">
        <img data-file="${esc(path)}" alt="" onclick="showCapture(this)" />
        <div style="padding:10px 14px;display:flex;flex-wrap:wrap;justify-content:space-between;align-items:center;gap:8px;">
          <div style="white-space:nowrap;">
            <strong style="font-size:13.5px;">${(cam && SNAP_LABELS[cam[1]]) || '抓拍'}</strong>
            <div style="font-size:11.5px;color:var(--evui-muted);">${fmtClock(modified_ms / 1000)}</div>
          </div>
          <div style="display:flex;gap:8px;">
            <button class="evui-btn btn" onclick="sendCapture(this)">发到手机</button>
            <button class="evui-btn evui-btn-danger btn" onclick="deleteCapture(this)">删除</button>
          </div>
        </div>
      </div>
    `;
  }).join('');
  showPictures(el);
}
const captureOf = button => button.closest('[data-path]').dataset.path;

window.showCapture = async function(target) {
  let url = '';
  if (typeof target === 'string') {
    url = target;
  } else if (target) {
    url = target.getAttribute('src') || target.dataset.src || '';
    if (!url && target.dataset.file) {
      try {
        url = await evuios.files.url(target.dataset.file);
        target.src = url;
      } catch (e) {
        return toast(e.message || '读取抓拍失败');
      }
    }
  }
  if (!url) return toast('图片尚未加载完成，请稍后再试');
  openSheet(`<img class="pic" src="${esc(url)}" alt="" />
    <div style="display:flex;justify-content:flex-end;"><button class="evui-btn evui-btn-primary" onclick="closeSheet()">关闭</button></div>`);
};
window.sendCapture = async function(button) {
  try { openSheet(shareHtml('扫码保存', await evuios.files.share([captureOf(button)], '抓拍'), PHONE_NOTE)); } catch (e) { toast(e.message); }
};
window.deleteCapture = async function(button) {
  const path = captureOf(button);
  if (!await askOwner('删除这张抓拍？', '删除后不能恢复。', '删除')) return;
  try { await evuios.files.delete(path); } catch (e) { return toast(e.message); }
  loadCapturesAlbum();
};

// ==================== 4. APP-INTERNAL PREFERENCES ====================
function syncPrefButtons() {
  document.querySelectorAll('#pref-start button').forEach(b => b.classList.toggle('on', b.dataset.v === PREFS.startTab));
  document.querySelectorAll('#pref-layout button').forEach(b => b.classList.toggle('on', b.dataset.v === String(PREFS.defaultGrid)));
  document.querySelectorAll('#pref-rate button').forEach(b => b.classList.toggle('on', b.dataset.v === String(PREFS.playbackRate)));
}
window.openPrefs = function() { syncPrefButtons(); document.getElementById('prefs-modal').classList.remove('hidden'); };
window.closePrefs = function() { document.getElementById('prefs-modal').classList.add('hidden'); };
window.setPref = function(k, v) {
  PREFS[k] = v;
  if (k === 'playbackRate') {
    const rate = Number(v || 1);
    ALL_CAMS.forEach(s => {
      const vid = document.getElementById('pvid-' + s);
      if (vid) vid.playbackRate = rate;
    });
  }
  evuios.storage.set('prefs', PREFS).catch(e => toast(e.message));
  syncPrefButtons();
};

// ==================== 5. DRIVING DATA EMBEDDED IN THE CLIPS ====================
let driveData = null, driveClip = '';
const driveCache = new Map();

const anyClip = seg => seg && (seg.clips.front || ALL_CAMS.map(s => seg.clips[s]).find(Boolean));
function fetchDriveData(seg) {
  const clip = anyClip(seg);
  if (!clip) return Promise.resolve(null);
  if (!driveCache.has(clip)) driveCache.set(clip, evuios.dashcam.telemetry(clip).catch(() => null));
  return driveCache.get(clip);
}
async function loadDriveData(seg) {
  const key = driveClip = anyClip(seg) || '';
  driveData = null;
  document.getElementById('drive-line').textContent = '';
  const d = await fetchDriveData(seg);
  if (key === driveClip) driveData = d;
}
function drivePointAt(data, t) {
  const pts = data && data.points;
  if (!pts || !pts.length) return null;
  let lo = 0, hi = pts.length - 1;
  while (lo < hi) { const m = (lo + hi + 1) >> 1; if (pts[m].at_s <= t) lo = m; else hi = m - 1; }
  // A gap means the car stopped writing data; an old value must not be shown as current.
  return Math.abs(pts[lo].at_s - t) <= 1 ? pts[lo] : null;
}
const GEARS = { park: 'P', reverse: 'R', neutral: 'N', drive: 'D' };
const ASSISTS = { fsd: 'FSD', autosteer: 'Autosteer', tacc: 'TACC' };
function driveText(p, withPlace) {
  if (!p) return '';
  const out = [`${Math.round(p.speed)} km/h`];
  if (p.gear) out.push(`${GEARS[p.gear]} 挡`);
  if (p.brake) out.push('刹车');
  if (p.blinker_left && p.blinker_right) out.push('双闪');
  else if (p.blinker_left) out.push('左转向灯');
  else if (p.blinker_right) out.push('右转向灯');
  if (p.assist) out.push('辅助驾驶 ' + ASSISTS[p.assist]);
  if (withPlace && p.latitude != null) out.push(`${p.latitude.toFixed(5)}, ${p.longitude.toFixed(5)}`);
  return out.join(' · ');
}

// ==================== 6. SHARED DIALOG ====================
let sheetClosed = null;
function openSheet(html, onClose) {
  document.getElementById('sheet-box').innerHTML = html;
  document.getElementById('sheet').classList.remove('hidden');
  sheetClosed = onClose || null;
}
window.closeSheet = function() {
  document.getElementById('sheet').classList.add('hidden');
  document.getElementById('sheet-box').innerHTML = '';
  const cb = sheetClosed; sheetClosed = null;
  if (cb) cb();
  if (curTab === 'playback') resumePlayback();
};
function askOwner(title, text, yes) {
  return new Promise(resolve => {
    let answer = false;
    openSheet(`<strong style="font-size:18px;">${esc(title)}</strong><div style="font-size:14px;line-height:1.6;color:var(--evui-muted);">${esc(text)}</div>
      <div style="display:flex;justify-content:flex-end;gap:10px;"><button class="evui-btn" onclick="closeSheet()">取消</button>
      <button class="evui-btn evui-btn-primary" id="ask-yes">${esc(yes)}</button></div>`, () => resolve(answer));
    document.getElementById('ask-yes').onclick = () => { answer = true; window.closeSheet(); };
  });
}
window.openRemoteShare = function(ev, path) {
  if (window.parent !== window && typeof path === 'string' && /^\/share\/[0-9a-f]{24,64}$/i.test(path)) {
    ev.preventDefault();
    window.parent.postMessage({ type: 'evuios:share-open', path }, '*');
  }
};
function shareHtml(title, share, note) {
  const direct = isRemoteCaller
    ? `<a class="evui-btn evui-btn-primary" style="text-decoration:none;" href="${esc(share.path)}" onclick="openRemoteShare(event, '${esc(share.path)}')" target="_blank" rel="noopener">打开下载页</a>`
    : `<div>${share.qr_svg}</div><div style="font-size:12.5px;color:var(--evui-muted);word-break:break-all;">${esc(share.url)}</div>`;
  return `<strong style="font-size:18px;">${esc(title)}</strong><div class="qr-box">${direct}
    <div style="font-size:13.5px;line-height:1.6;">${esc(note)}</div></div>
    <div style="display:flex;justify-content:flex-end;"><button class="evui-btn evui-btn-primary" onclick="closeSheet()">完成</button></div>`;
}
const PHONE_NOTE = (isRemoteCaller ? '' : '请先让手机连上车机热点，或和车机连同一个 Wi-Fi，再用相机扫码。') + '链接 20 分钟内有效。';

// ==================== 7. EXPORT ====================
const EXPORT = { anchor: 'trigger', before: 10, after: 20, cams: null, overlay: true };
let exportRun = null;

function segStart(seg) {
  const n = seg.start.match(/\d+/g);
  return n && n.length >= 6 ? new Date(+n[0], n[1] - 1, +n[2], +n[3], +n[4], +n[5]).getTime() / 1000 : 0;
}
function fmtClock(epoch) {
  const d = new Date(epoch * 1000), p = x => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}
/** 能放进文件名的时间。 */
const fileStamp = epoch => fmtClock(epoch).replace(' ', '_').replaceAll(':', '-');
function exportWindow() {
  const ev = EVENTS[curEvIdx];
  const segs = ev.segments;
  const at = EXPORT.anchor === 'trigger' ? segStart(segs[ev.trigger.segment]) + ev.trigger.at_s : EXPORT.now;
  const from = Math.max(at - EXPORT.before, segStart(segs[0])), to = at + EXPORT.after;
  const parts = segs.filter((s, i) => {
    const a = segStart(s), b = segs[i + 1] ? segStart(segs[i + 1]) : a + 90;
    return a < to && b > from;
  });
  return { at, from, to, parts };
}
const chooser = (key, items) => `<div class="seg">${items.map(([v, l]) =>
  `<button class="${String(EXPORT[key]) === String(v) ? 'on' : ''}" onclick="setExport('${key}',${JSON.stringify(v).replace(/"/g, '&quot;')})">${l}</button>`).join('')}</div>`;

function renderExport() {
  const ev = EVENTS[curEvIdx];
  const w = exportWindow();
  const cams = ALL_CAMS.filter(s => w.parts.some(p => p.clips[s]));
  if (!EXPORT.cams) EXPORT.cams = new Set(cams);
  openSheet(`<strong style="font-size:18px;">导出到手机</strong>
    ${ev.trigger ? `<div class="opt-row"><span>以哪一刻为准</span>${chooser('anchor', [['trigger', '触发时刻'], ['now', '当前画面']])}</div>` : ''}
    <div class="opt-row"><span>往前</span>${chooser('before', [[5, '5 秒'], [10, '10 秒'], [30, '30 秒'], [60, '1 分钟']])}</div>
    <div class="opt-row"><span>往后</span>${chooser('after', [[10, '10 秒'], [20, '20 秒'], [40, '40 秒'], [60, '1 分钟']])}</div>
    <div class="opt-row"><span>画面</span><div class="cam-pills">${cams.map(s =>
      `<button class="cam-pill ${EXPORT.cams.has(s) ? 'on' : ''}" onclick="toggleExportCam('${s}')">${CAM_LABELS[s]}</button>`).join('')}</div></div>
    <div class="opt-row"><span>叠加时间、地点和车速</span><button class="tgl ${EXPORT.overlay ? 'on' : ''}" onclick="setExport('overlay',${!EXPORT.overlay})" aria-label="叠加信息"><i></i></button></div>
    <div class="note">合成大约需要 ${Math.round(w.to - w.from)} 秒，期间请停留在本页。对应的 ${w.parts.reduce((n, p) => n + ALL_CAMS.filter(s => p.clips[s]).length, 0)} 个原始录像会一起提供下载，${['always', 'while_using'].includes(placeGrant) ? '不做任何修改，适合用作证据。' : '只去掉里面的位置，其他不做修改。'}</div>
    <div style="display:flex;justify-content:flex-end;gap:10px;flex-wrap:wrap;"><button class="evui-btn" onclick="closeSheet()">取消</button>
      <button class="evui-btn" onclick="runExport(false)">只要原始录像</button>
      <button class="evui-btn evui-btn-primary" onclick="runExport(true)" ${EXPORT.cams.size ? '' : 'disabled'}>合成并导出</button></div>`);
}
window.openExport = function() {
  const ev = EVENTS[curEvIdx];
  if (!ev) return toast('请先选择一个事件');
  const v = activePbVideos()[0];
  EXPORT.anchor = ev.trigger ? 'trigger' : 'now';
  EXPORT.now = segStart(curSegment()) + ((v && v.currentTime) || 0);
  EXPORT.cams = null;
  pauseAllPlaybackVideos();
  renderExport();
};
window.setExport = function(k, v) { EXPORT[k] = v; renderExport(); };
window.toggleExportCam = function(s) { if (!EXPORT.cams.delete(s)) EXPORT.cams.add(s); renderExport(); };

function pickRecorderType() {
  if (typeof MediaRecorder !== 'function' || !HTMLCanvasElement.prototype.captureStream) return null;
  return ['video/mp4;codecs=avc1.640028', 'video/mp4;codecs=avc1.42E028', 'video/mp4', 'video/webm;codecs=vp9', 'video/webm;codecs=vp8', 'video/webm']
    .find(t => MediaRecorder.isTypeSupported(t)) || null;
}
const once = (el, name, run, ms) => new Promise((ok, fail) => {
  const done = fn => arg => { clearTimeout(t); el.removeEventListener(name, good); el.removeEventListener('error', bad); fn(arg); };
  const good = done(ok), bad = done(() => fail(new Error('有录像无法读取，可能已损坏')));
  const t = setTimeout(done(() => fail(new Error('读取 U 盘太慢，请重试'))), ms);
  el.addEventListener(name, good); el.addEventListener('error', bad);
  run();
});

async function composeVideo(ev, w, cams, run) {
  const type = pickRecorderType();
  if (!type) throw new Error('当前浏览器不能合成视频，请选择“只要原始录像”');
  const cvs = document.createElement('canvas');
  cvs.width = 1920; cvs.height = 1080;
  const ctx = cvs.getContext('2d', { alpha: false });
  const cols = cams.length <= 1 ? 1 : cams.length <= 4 ? 2 : 3, rows = Math.ceil(cams.length / cols);
  const bar = EXPORT.overlay ? 84 : 0, cw = 1920 / cols, ch = (1080 - bar) / rows;
  const place = placeOf(ev);
  const font = '-apple-system,"PingFang SC","Noto Sans CJK SC","Noto Sans SC",sans-serif';

  const draw = (vids, clock, point) => {
    ctx.fillStyle = '#000'; ctx.fillRect(0, 0, 1920, 1080);
    cams.forEach((s, i) => {
      const v = vids[s], x = (i % cols) * cw, y = bar + Math.floor(i / cols) * ch;
      if (v && v.videoWidth) {
        const k = Math.min(cw / v.videoWidth, ch / v.videoHeight);
        ctx.drawImage(v, x + (cw - v.videoWidth * k) / 2, y + (ch - v.videoHeight * k) / 2, v.videoWidth * k, v.videoHeight * k);
      }
      ctx.font = `600 24px ${font}`;
      const label = CAM_LABELS[s] + (v ? '' : '（无录像）');
      ctx.fillStyle = 'rgba(0,0,0,.6)'; ctx.fillRect(x + 12, y + 12, ctx.measureText(label).width + 24, 38);
      ctx.fillStyle = '#fff'; ctx.fillText(label, x + 24, y + 39);
    });
    if (!bar) return;
    ctx.fillStyle = '#111214'; ctx.fillRect(0, 0, 1920, bar);
    ctx.fillStyle = '#fff'; ctx.font = `700 32px ${font}`;
    ctx.fillText(fmtClock(clock), 24, 52);
    ctx.font = `500 26px ${font}`;
    ctx.fillText(place, 400, 51, 640);
    ctx.textAlign = 'right';
    ctx.fillText(point ? driveText(point, true) : '这一刻没有车速数据', 1896, 51, 820);
    ctx.textAlign = 'left';
  };

  draw({}, w.from, null);
  const stream = cvs.captureStream(30);
  const rec = new MediaRecorder(stream, { mimeType: type, videoBitsPerSecond: 8e6 });
  const chunks = [];
  rec.ondataavailable = e => { if (e.data.size) chunks.push(e.data); };
  let recError = null;
  rec.onerror = () => { recError = new Error('视频编码失败，请选择“只要原始录像”'); };
  const total = w.to - w.from;
  let made = 0;
  try {
    for (const part of w.parts) {
      const base = segStart(part), vids = {};
      const data = EXPORT.overlay ? await fetchDriveData(part) : null;
      try {
        await Promise.all(cams.filter(s => part.clips[s]).map(async s => {
          const v = vids[s] = document.createElement('video');
          v.crossOrigin = 'anonymous'; // 视频在另一个地址上，不声明就不能画进合成画面
          v.muted = true; v.playsInline = true; v.preload = 'auto';
          const url = await clipUrl(part.clips[s]);
          await once(v, 'loadeddata', () => { v.src = url; }, 20000);
        }));
        const list = Object.values(vids), master = list[0];
        if (!master) continue;
        const a = Math.max(0, w.from - base), b = Math.min(w.to - base, master.duration || 60);
        if (b - a < 0.2) continue;
        await Promise.all(list.map(v => a < 0.05 ? null : once(v, 'seeked', () => { v.currentTime = a; }, 20000)));
        draw(vids, base + a, drivePointAt(data, a));
        await Promise.all(list.map(v => v.play()));
        if (rec.state === 'inactive') rec.start(1000); else rec.resume();
        let lastT = -1, movedAt = performance.now(), synced = movedAt;
        await new Promise((ok, fail) => {
          const tick = () => {
            const t = master.currentTime, now = performance.now();
            if (run.cancelled) return fail(new Error('已取消'));
            if (recError) return fail(recError);
            if (document.hidden) return fail(new Error('导出期间请停留在本页，请重新导出'));
            if (t > lastT) { lastT = t; movedAt = now; }
            if (now - movedAt > 10000) return fail(new Error('读取 U 盘太慢，请重试'));
            if (now - synced > 500) {
              synced = now;
              list.forEach(v => { if (v !== master && !v.ended && Math.abs(v.currentTime - t) > 0.2) v.currentTime = t; });
            }
            draw(vids, base + t, drivePointAt(data, t));
            run.progress((made + Math.max(0, t - a)) / total);
            if (t >= b || master.ended) return ok();
            requestAnimationFrame(tick);
          };
          tick();
        });
        made += b - a;
        rec.pause();
      } finally {
        Object.values(vids).forEach(v => { v.pause(); v.removeAttribute('src'); v.load(); });
      }
    }
    if (rec.state === 'inactive') throw new Error('选择的时间段没有录像');
    await new Promise(ok => { rec.onstop = ok; rec.stop(); });
    return { blob: new Blob(chunks, { type }), ext: type.includes('mp4') ? 'mp4' : 'webm' };
  } finally {
    if (rec.state !== 'inactive') rec.stop();
    stream.getTracks().forEach(t => t.stop());
  }
}

// 放在 cache 里的不进备份。手机可能还在下载前几次导出的，更早的才删掉。
const EXPORTS = 'cache/exports/', KEEP_EXPORTS = 5;
async function tidyExports() {
  const { files } = await evuios.files.list(EXPORTS);
  const folders = [...new Set(files.map(f => f.path.split('/').slice(0, 3).join('/')))].sort().reverse();
  for (const f of folders.slice(KEEP_EXPORTS - 1)) await evuios.files.delete(f);
}
/** 分段存进自己的文件，看得到进度。 */
async function keepVideo(path, blob, run) {
  const step = 4 * 1024 * 1024;
  for (let at = 0; at < blob.size; at += step) {
    if (run.cancelled) throw new Error('已取消');
    await evuios.files.write(path, blob.slice(at, at + step), at > 0);
    run.progress(Math.min(1, (at + step) / blob.size));
  }
}
/** 和录像放在一起，以后翻出来还知道是哪一次。 */
function aboutText(ev, w, clips) {
  return [
    `时间：${timeOf(ev)}`,
    `类型：${dots(KIND_ZH[ev.kind], ev.kind !== 'recent' && reasonOf(ev))}`,
    ev.kind !== 'recent' && `触发镜头：${CAM_LABELS[triggerCam(ev)]}`,
    placeOf(ev) && `地点：${placeOf(ev)}`,
    ev.latitude != null && `经纬度：${ev.latitude}, ${ev.longitude}`,
    `导出范围：${fmtClock(w.from)} 到 ${fmtClock(w.to)}`,
    '原始录像：', ...clips.map(c => '  ' + c),
  ].filter(Boolean).join('\r\n') + '\r\n';
}

window.runExport = async function(compose) {
  releasePlayback();
  const ev = EVENTS[curEvIdx], w = exportWindow();
  const cams = ALL_CAMS.filter(s => EXPORT.cams.has(s));
  const run = exportRun = { cancelled: false, progress(p) { const el = document.getElementById('ex-bar'); if (el) el.style.width = Math.min(100, p * 100).toFixed(1) + '%'; } };
  openSheet(`<strong style="font-size:18px;" id="ex-title">${compose ? '正在合成视频…' : '正在准备原始录像…'}</strong><div class="prog"><i id="ex-bar"></i></div>
    <div style="display:flex;justify-content:flex-end;"><button class="evui-btn" onclick="closeSheet()">取消</button></div>`, () => { run.cancelled = true; });
  const folder = EXPORTS + fileStamp(Date.now() / 1000), name = `${folder}/${KIND_ZH[ev.kind]}_${fileStamp(w.at)}`;
  const clips = w.parts.flatMap(p => ALL_CAMS.map(s => p.clips[s]).filter(Boolean)), paths = [];
  let webm = false;
  try {
    await tidyExports();
    if (compose) {
      const out = await composeVideo(ev, w, cams, run);
      document.getElementById('ex-title').textContent = '正在保存…';
      run.progress(0);
      paths.push(`${name}.${out.ext}`);
      await keepVideo(paths[0], out.blob, run);
      webm = out.ext === 'webm';
    }
    paths.push(name + '.txt');
    await evuios.files.write(name + '.txt', aboutText(ev, w, clips));
    const share = await evuios.files.share({ paths, clips }, dots(placeOf(ev), timeOf(ev)));
    if (run.cancelled) throw new Error('已取消');
    sheetClosed = null;
    openSheet(shareHtml('扫码下载', share, PHONE_NOTE + (webm ? '合成视频是 WebM 格式，部分 iPhone 不能存进相册。' : '')));
  } catch (e) {
    evuios.files.delete(folder).catch(() => {});
    if (run.cancelled) return;
    sheetClosed = null;
    openSheet(`<strong style="font-size:18px;">没有导出成功</strong><div style="font-size:14px;line-height:1.6;">${esc(e.message || '请重试')}</div>
      <div style="display:flex;justify-content:flex-end;gap:10px;"><button class="evui-btn" onclick="closeSheet()">关闭</button>
      <button class="evui-btn evui-btn-primary" onclick="openExport()">重新选择</button></div>`);
  }
};

// ==================== 8. STORAGE & ALERTS ====================
const fmtSize = b => b >= 1e9 ? (b / 1e9).toFixed(1) + ' GB' : (b / 1e6).toFixed(0) + ' MB';

/** 盘有什么问题。`quiet`：后台的插件发现车在开，却没有新的录像。 */
function troubles(d, quiet) {
  if (!d) return [['danger', '没有找到记录仪 U 盘。没有 U 盘时，车辆不会保存任何录像。']];
  const out = [], left = fmtSize(d.free_bytes), share = d.free_bytes / (d.total_bytes || 1);
  if (quiet) out.push(['danger', '车在行驶，但超过 5 分钟没有新的录像，请检查记录仪是否已停止。']);
  if (d.free_bytes < 2e9 || (share < 0.03 && d.free_bytes < 8e9)) out.push(['danger', `U 盘只剩 ${left}，新的录像可能存不进去。`]);
  else if (d.free_bytes < 8e9 || share < 0.1) out.push(['warn', `U 盘空间不多了，剩余 ${left}。`]);
  if (d.encrypted.files) out.push(['info', '有录像已被车辆加密，只能用特斯拉自带的记录仪查看。想在这里回放和导出，可在“控制 → 安全”中关闭“加密行车记录仪录像”，只对之后的录像生效。']);
  if (d.empty_files) out.push(['info', `有 ${d.empty_files} 个空的录像文件，通常是录制时断电或拔出 U 盘造成的。`]);
  if (!d.latest) out.push(['warn', 'U 盘里没有任何录像，请确认记录仪已开启。']);
  return out;
}

async function loadCare() {
  renderRemoteGuide();
  const card = document.getElementById('drive-card');
  let d, told;
  try {
    if (!await allowed('dashcam')) throw new Error('没有读取 U 盘的权限，请在“设置 → 应用”里允许。');
    [d, told] = await Promise.all([evuios.dashcam.disk(), evuios.storage.get('drive')]);
  } catch (e) {
    card.innerHTML = `<h2>记录仪 U 盘</h2><div class="note warn">${esc(e.message)}</div>`;
    document.getElementById('notify-card').innerHTML = '<h2>哨兵推送到手机</h2><div class="note">需要先允许读取记录仪 U 盘。</div>';
    return;
  }
  let html = '<h2>记录仪 U 盘</h2>';
  if (d) {
    const kinds = [['sentry', '哨兵警报', '#f59e0b'], ['saved', '手动保存', '#3e6ae1'], ['recent', '最近行车', '#22c55e'], ['encrypted', '已加密', '#a78bfa']];
    const total = d.total_bytes;
    if (total) {
      html += `<div class="care-row"><span>剩余空间</span><strong>${fmtSize(d.free_bytes)} / ${fmtSize(total)}</strong></div>
        <div class="space-bar">${kinds.map(([k, , c]) => `<i style="width:${(d[k].bytes / total * 100).toFixed(2)}%;background:${c}"></i>`).join('')}</div>`;
    }
    html += kinds.filter(([k]) => d[k].files).map(([k, l, c]) =>
      `<div class="care-row" style="min-height:0;"><span><i class="key-dot" style="background:${c}"></i>${l}</span><span style="color:var(--evui-muted);">${d[k].files} 个文件 · ${fmtSize(d[k].bytes)}</span></div>`).join('');
    if (d.latest) html += `<div class="care-row" style="min-height:0;"><span>最近一次录像</span><span style="color:var(--evui-muted);">${esc(d.latest.replace('T', ' '))}</span></div>`;
  }
  const list = troubles(d, !!told && told.said.includes('quiet'));
  html += list.length ? list.map(([level, text]) => `<div class="note ${level}">${esc(text)}</div>`).join('') : '<div class="note">一切正常。</div>';
  html += '<div style="font-size:12.5px;color:var(--evui-muted);">这里只读取 U 盘，不会修改或删除录像。</div>';
  card.innerHTML = html;
  loadPush();
}

// ==================== 9. PUSH ====================
// 由自带的插件发，页面关着也行。车主选的存在 push 里，改了就告诉它一声。
const WECOM = 'https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=';
const SERVICES = {
  wecom: ['企业微信', '企业微信群机器人', WECOM + '…', '企业微信群 → 群机器人 → 添加后复制 Webhook 地址，以 https://qyapi.weixin.qq.com 开头。'],
  ntfy: ['ntfy', 'ntfy', 'https://ntfy.sh/主题名', '手机装好 ntfy 并订阅一个主题，填写 https://ntfy.sh/主题名。主题名请取长一些，知道主题名的人都能看到推送。'],
  webhook: ['自定义', '自定义地址', 'https://', '以 JSON 发送，图片在 image_base64 里。发给家里的设备可以用 http:// 开头的地址。']
};
let PUSH = null, pushState = null;

async function loadPush() {
  try {
    const [kept, last, grants] = await Promise.all([evuios.storage.get('push'), evuios.storage.get('last'), evuios.permissions.status()]);
    PUSH = { on: false, since: 0, service: 'wecom', url: '', live_origin: '', photo: true, place: false, drive: true, ...kept };
    pushState = { last, grants };
    renderPush();
  } catch (e) { toast(e.message); }
}
// 知道完整地址的人就能看到推送，或者冒充它，所以屏幕上只露出一头一尾。
const masked = url => {
  if (!url) return '';
  try {
    const u = new URL(url);
    return `${u.host}/…${url.slice(-4)}`;
  } catch {
    const s = String(url);
    return s.length > 12 ? `${s.slice(0, 8)}…${s.slice(-4)}` : s;
  }
};

function renderPush() {
  const p = PUSH, { last, grants } = pushState, el = document.getElementById('notify-card');
  const row = (key, title, note) => `<div class="care-row"><span>${title}<small>${note}</small></span>
    <button class="tgl ${p[key] ? 'on' : ''}" data-key="${key}" onclick="togglePush('${key}')" aria-label="${title}"><i></i></button></div>`;
  const missing = (text, cap) => `<div class="note warn" style="display:flex;align-items:center;gap:12px;"><span style="flex:1;">${text}</span><button class="evui-btn btn" onclick="allowPush('${cap}')">允许</button></div>`;
  let html = '<h2>哨兵推送到手机</h2>';
  if (!p.url) {
    html += `<div style="font-size:14px;line-height:1.6;color:var(--evui-muted);">有哨兵警报时，把截图和时间发到你的手机，也可以附上地点。支持企业微信群机器人、ntfy 和自定义地址。</div>
      <div><button class="evui-btn evui-btn-primary" onclick="setupPush()">设置推送地址</button></div>`;
  } else {
    html += row('on', '开启推送', esc(`${SERVICES[p.service][1]} · ${masked(p.url)}`))
      + row('photo', '附带截图', '关闭后只发文字')
      + row('place', '附上地点', '警报发生在哪里')
      + row('drive', 'U 盘异常也提醒', '空间不足、读不到 U 盘、行驶中停止录像');
    html += `<div class="care-row"><span>实时画面链接<small>${esc(p.live_origin || '不附带')}</small></span>
      <button class="evui-btn btn" onclick="setupLiveLink()">${p.live_origin ? '更改' : '添加'}</button></div>`;
    if (p.on && grants.dashcam !== 'always') html += missing('现在还收不到推送：关掉页面以后也要能读 U 盘。', 'dashcam');
    if (p.on && p.place && grants.location !== 'always') html += missing('推送里没有地点：“车辆位置”没有设为始终允许。', 'location');
    if (last && last.error) html += `<div class="note danger">最近一次推送有问题：${esc(last.error)}</div>`;
    else if (last) html += `<div style="font-size:12.5px;color:var(--evui-muted);">最近一次推送：${fmtClock(last.at / 1000)}</div>`;
    html += '<div style="display:flex;gap:10px;flex-wrap:wrap;"><button class="evui-btn" onclick="testPush()">发送测试消息</button><button class="evui-btn" onclick="setupPush()">更换地址</button></div>';
  }
  el.innerHTML = html;
}
async function savePush(change) {
  try {
    await evuios.storage.set('push', { ...PUSH, ...change });
    await evuios.plugin.send({ type: 'push' });
  } catch (e) { toast(e.message); }
  await loadPush();
}
const IN_SETTINGS = '可以在“设置 → 应用 → 哨兵记录仪”里改';
window.setupLiveLink = function() {
  const origin = PUSH.live_origin || (isRemoteCaller ? location.origin : '');
  const how = { ntfy: '点警报打开对应镜头', wecom: '点消息里的链接打开对应镜头', webhook: '链接放在 live_url 字段' };
  openSheet(`<strong>附上实时画面链接</strong>
    <div class="note">填写手机访问 EvuiOS 的网址。${how[PUSH.service]}。接收警报的人都能看到车机地址，打开后仍需隐私密码。</div>
    <input class="evui-input" id="live-url" inputmode="url" autocomplete="off" spellcheck="false" aria-label="远程入口" placeholder="http://evuios/" value="${esc(origin)}">
    <div style="display:flex;justify-content:flex-end;gap:10px;flex-wrap:wrap;">
      ${PUSH.live_origin ? '<button class="evui-btn" id="live-remove" style="margin-right:auto;">移除</button>' : ''}
      <button class="evui-btn" onclick="closeSheet()">取消</button><button class="evui-btn evui-btn-primary" id="live-save">保存并附带</button></div>`);
  const save = async live_origin => { await savePush({ live_origin }); window.closeSheet(); };
  const remove = document.getElementById('live-remove');
  if (remove) remove.onclick = () => save('');
  document.getElementById('live-save').onclick = () => {
    try {
      const u = checkUrl('live', document.getElementById('live-url').value.trim());
      if (u.search || u.hash || u.pathname !== '/' || u.host.length > 260) return toast('只填写车机入口，不要带路径、参数或密码');
      save(u.origin);
    } catch (e) { toast(e.message); }
  };
};
window.togglePush = async function(key) {
  const next = { ...PUSH, [key]: !PUSH[key] };
  // 会多发出去一些内容时，先说清楚是什么、发到哪里。
  if (next[key] && next.on && key !== 'drive') {
    const what = ['警报的时间', next.place && '地点', next.photo && '车外截图', next.live_origin && '实时画面链接'].filter(Boolean).join('、');
    if (!await askOwner('确认把内容发出车外', `开启后，${what}会自动发送到 ${masked(next.url)}。能看到这个群或主题的人，都能看到这些内容。`, '确认开启')) return;
  }
  try {
    if (next.on && key === 'on') {
      if (!await always('dashcam')) return toast(`没有开启：关掉页面以后也要能读 U 盘，请选“始终允许”。${IN_SETTINGS}`);
      next.since = Date.now(); // 在这之前发生的不发
    }
    if (next.place && key === 'place' && !await always('location')) return toast(`没有附上地点：“车辆位置”要选“始终允许”。${IN_SETTINGS}`);
  } catch (e) { return toast(e.message); }
  savePush(next);
};
window.allowPush = async function(cap) {
  try { if (!await always(cap)) toast(`没有允许。${IN_SETTINGS}`); } catch (e) { toast(e.message); }
  loadPush();
};

/** 路由器或者设备自己起的名字，和局域网里的地址。 */
const isNear = host => !host.includes('.') || /\.(local|lan|home|internal|localdomain|arpa)$/.test(host)
  || /^(10|192\.168|172\.(1[6-9]|2\d|3[01])|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7]))\./.test(host) || /^\[f[cd]/.test(host);
/** 整理好的地址。有问题时抛出原因。 */
function checkUrl(service, text) {
  let u;
  try { u = new URL(text); } catch { throw new Error('请填写完整的网址，以 https:// 开头'); }
  if (!/^https?:$/.test(u.protocol)) throw new Error('请填写完整的网址，以 https:// 开头');
  if (u.username || u.password) throw new Error('网址里不能带用户名和密码');
  if (u.protocol === 'http:' && !isNear(u.hostname)) throw new Error('这个网址没有加密，请换成 https:// 开头的');
  if (service === 'wecom' && !(u.href.startsWith(WECOM) && u.href.length > WECOM.length)) throw new Error('这不是群机器人的地址，它以 https://qyapi.weixin.qq.com 开头，后面带着 key');
  if (service === 'ntfy' && u.pathname === '/') throw new Error('少了主题名，例如 https://ntfy.sh/主题名');
  return u;
}
/** 看得出是哪一家的，不用车主选对。 */
const whose = url => (url.startsWith('https://qyapi.weixin.qq.com/') ? 'wecom' : url.startsWith('https://ntfy.sh/') ? 'ntfy' : null);
window.setupPush = function() {
  let service = PUSH.service;
  const $ = id => document.getElementById(id);
  const draw = typed => {
    service = whose(typed) || service;
    const [, , example, how] = SERVICES[service];
    openSheet(`<strong style="font-size:18px;">推送到哪里</strong>
      <div class="seg" id="push-service">${Object.entries(SERVICES).map(([k, [name]]) => `<button class="${k === service ? 'on' : ''}" data-v="${k}" style="flex:1;">${name}</button>`).join('')}</div>
      <div class="note">${how}</div>
      <input class="evui-input" id="push-url" inputmode="url" autocomplete="off" spellcheck="false" aria-label="推送地址" placeholder="${esc(example)}" value="${esc(typed)}">
      <div style="display:flex;justify-content:flex-end;gap:10px;flex-wrap:wrap;">${isRemoteCaller ? '' : '<button class="evui-btn" id="push-phone" style="margin-right:auto;">用手机填写</button>'}
        <button class="evui-btn" onclick="closeSheet()">取消</button><button class="evui-btn evui-btn-primary" id="push-save">保存</button></div>`);
    $('push-service').onclick = e => { if (e.target.dataset.v) { service = e.target.dataset.v; draw($('push-url').value); } };
    if ($('push-phone')) $('push-phone').onclick = async () => {
      try { draw((await evuios.share.ask({ types: ['evuios/link'], title: '推送地址' })).data.url); }
      catch (e) { if (e.code !== 'cancelled_by_owner') toast(e.message); }
    };
    $('push-save').onclick = async () => {
      try {
        const typed = $('push-url').value.trim();
        service = whose(typed) || service;
        const u = checkUrl(service, typed);
        if (isNear(u.hostname) && !await always('network.local')) return toast(`没有保存：发给家里的设备，访问局域网要选“始终允许”。${IN_SETTINGS}`);
        await evuios.storage.delete('last');
        // 换了地方，要不要发由车主重新决定。
        await savePush({ service, url: u.href, on: false, live_origin: '' });
        window.closeSheet();
        toast('地址已保存，请打开推送开关');
      } catch (e) { toast(e.message); }
    };
  };
  draw('');
};

const hearing = new Set();
evuios.plugin.onMessage(m => {
  hearing.forEach(f => f(m));
  if (m.type === 'sent' && curTab === 'care') loadPush();
});
/** 等插件说一句话，等不到时为 null。 */
const heard = (type, ms) => new Promise(ok => {
  const done = m => { clearTimeout(t); hearing.delete(f); ok(m); };
  const f = m => { if (m.type === type) done(m); };
  const t = setTimeout(done, ms, null);
  hearing.add(f);
});
window.testPush = async function() {
  toast('正在发送…');
  const there = heard('testing', 5000), result = heard('tested', 60000);
  try { await evuios.plugin.send({ type: 'test' }); } catch (e) { return toast(e.message); }
  if (!await there) return toast('负责推送的后台插件没有在运行，原因写在“设置 → 应用 → 哨兵记录仪”里');
  const r = await result;
  toast(!r ? '一分钟了还没有结果，请检查车机的网络' : r.error || '已发送，请查看手机');
};
window.openRemoteSentryGuide = function() {
  if (isRemoteCaller) {
    const link = `${location.origin}/open/evui.sentry-viewer`;
    if (navigator.clipboard?.writeText) {
      navigator.clipboard.writeText(link).then(() => toast('已复制远程哨兵直达链接，可收藏到手机桌面')).catch(() => toast(link));
    } else {
      toast(link);
    }
    return;
  }
  openSheet(`<strong style="font-size:18px;">手机远程实时看哨兵（免 Root · 全平台）</strong>
    <div class="note">无需破解原车二进制、不挑手机系统（iPhone / 安卓 / 电脑浏览器通用），熄屏期间也能直连观看 6 路摄像头实时画面与历史回放。</div>
    <ol style="margin:0;padding-left:20px;font-size:14px;line-height:1.7;color:var(--evui-text);">
      <li>在 EvuiOS 桌面打开 <b>「远程」</b>，用手机扫码登录同一个 Tailscale 账号。</li>
      <li>在 <b>「设置 → 隐私与远程」</b> 设置隐私密码并开启“允许远程打开”。</li>
      <li>手机浏览器打开车机的 Tailscale 地址 <code>/open/evui.sentry-viewer</code>，添加到主屏幕即可像独立 App 一样随时查看。</li>
      <li>还可在 <b>「存储与推送」</b> 里开启企业微信 / ntfy / Webhook 告警，哨兵触发时自动推截图与直达镜头链接。</li>
    </ol>
    <div style="display:flex;justify-content:flex-end;gap:10px;flex-wrap:wrap;">
      <button class="evui-btn" onclick="closeSheet();switchTopTab('care')">去配置手机推送</button>
      <button class="evui-btn evui-btn-primary" onclick="closeSheet()">知道了</button>
    </div>`);
};

function renderRemoteGuide() {
  const box = document.getElementById('remote-guide-card');
  if (!box) return;
  if (isRemoteCaller) {
    const link = `${location.origin}/open/evui.sentry-viewer`;
    box.innerHTML = `<h2>手机远程看哨兵 <span style="font-size:12px;color:var(--evui-success);font-weight:600;margin-left:6px;">● 当前已远程直连</span></h2>
      <div class="note">当前正通过远程加密通道访问，支持车机熄屏期间实时查看 6 路摄像头、回放历史哨兵片段与导出视频。</div>
      <div class="care-row"><span>直达网址<small style="word-break:break-all;">${esc(link)}</small></span>
        <button class="evui-btn btn" onclick="openRemoteSentryGuide()">复制</button></div>
      <div style="font-size:12.5px;color:var(--evui-muted);">提示：在 iPhone Safari 点“分享 → 添加到主屏幕”或安卓浏览器点“添加到桌面”，即可一键直达远程哨兵。</div>`;
  } else {
    box.innerHTML = `<h2>手机远程看哨兵（iPhone / 安卓 / 电脑）</h2>
      <div class="note">EvuiOS 自带免 Root 跨平台远程哨兵方案：通过 Tailscale 加密通道与隐私密码直连车机，不篡改任何原车程序、不影响 CarPlay，支持熄屏期间实时查看 6 路画面与告警推送。</div>
      <div style="display:flex;gap:10px;flex-wrap:wrap;">
        <button class="evui-btn evui-btn-primary" onclick="openRemoteSentryGuide()">查看配置步骤</button>
        <button class="evui-btn" onclick="window.parent !== window ? window.parent.postMessage({type:'evuios:settings',section:'privacy'},'*') : (location.href='/settings#privacy')">隐私密码与远程权限</button>
      </div>`;
  }
}

initStaticGrids();
evuios.dashcam.onChange(e => {
  // 换了一个盘，同样的名字也可能是别的内容。
  if (e.what === 'removed' || e.what === 'connected') { urls.clear(); driveCache.clear(); }
  if (curTab === 'care') loadCare();
  if (e.what === 'clip') return;
  if (curTab === 'playback') loadEvents(); else eventsLoaded = false;
});
// 离开时把连接还给浏览器，回来再接上。
evuios.on('app.suspend', e => {
  if (isRemoteCaller && e.reason === '屏幕已关闭') return;
  stopAllLiveStreams(); releasePlayback();
});
evuios.on('app.resume', () => { if (curTab === 'live') syncLiveStreams(); });
document.addEventListener('visibilitychange', () => {
  if (document.hidden) stopAllLiveStreams();
  else if (curTab === 'live') syncLiveStreams();
  else if (curTab === 'playback') resumePlayback();
});
start();
})();
