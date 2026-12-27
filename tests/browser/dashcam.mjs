// 哨兵应用从头到尾：真的守护进程和插件，模拟车辆的摄像头，一个造出来的 U 盘，一个收推送的地址。
// 运行：npm test，或者只跑它：node --test dashcam.mjs。SHOTS=文件夹 时把每一步的样子留下来。
import assert from 'node:assert/strict';
import { cp, mkdir, mkdtemp, rename, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import puppeteer from 'puppeteer-core';
import { CHROME, DAEMON, EVPKG, HOME, click, shoot, sleep, start, waiter } from './tools.mjs';

const PORT = 49730;
const BASE = `http://127.0.0.1:${PORT}`;
const APP = 'evui.sentry-viewer';
const SITE = `http://evui--sentry-viewer.localhost:${PORT}`;
const FPS = 10;
let dir, drive, stopServer = () => {}, browser, page, errors = [], recorded;

const until = waiter(async () => `${await app()?.evaluate(() => document.body.innerText.slice(0, 1500)).catch(String)}\n${errors.join('\n')}`);
/** 应用的页面。从远程打开时它没有自己的网址。 */
const app = () => page?.frames().find((f) => f.url().startsWith(SITE) || new URL(f.url(), BASE).pathname.startsWith('/app/'));
const shot = (name) => shoot(page, name);

// ---------------------------------------------------------------- 录像

const u16 = (n) => Buffer.from([n >> 8 & 255, n & 255]);
const u32 = (...all) => Buffer.concat(all.map((n) => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; }));
const box = (name, ...parts) => { const body = Buffer.concat(parts); return Buffer.concat([u32(body.length + 8), Buffer.from(name), body]); };
const le = (n, size) => { const b = Buffer.alloc(size); size === 4 ? b.writeFloatLE(n) : b.writeDoubleLE(n); return b; };
/** 车写在每一帧前面的：D 挡、45 km/h、正在用 FSD、在哪里。 */
const MESSAGE = Buffer.concat([Buffer.from([0x08, 1, 0x10, 1, 0x25]), le(12.5, 4), Buffer.from([0x50, 1, 0x59]), le(31.2304167, 8), Buffer.from([0x61]), le(121.4737012, 8)]);
const SEI = Buffer.concat([Buffer.from([0x06, 5, MESSAGE.length + 4, 0x42, 0x42, 0x42, 0x69]), MESSAGE, Buffer.from([0x80])]);

/** 用浏览器编出能播放的画面，每秒一个完整的。 */
async function record(seconds) {
  await page.goto(`${BASE}/healthz`);
  const r = await page.evaluate(async (seconds, FPS) => {
    const canvas = new OffscreenCanvas(640, 360), g = canvas.getContext('2d'), frames = [];
    const text = (bytes) => { let s = ''; for (const b of bytes) s += String.fromCharCode(b); return btoa(s); };
    let config, bad;
    const encoder = new VideoEncoder({
      output(c, about) {
        if (about?.decoderConfig?.description) config = text(new Uint8Array(about.decoderConfig.description));
        const b = new Uint8Array(c.byteLength);
        c.copyTo(b);
        frames.push({ key: c.type === 'key', data: text(b) });
      },
      error(e) { bad = e; },
    });
    encoder.configure({ codec: 'avc1.42001f', width: 640, height: 360, framerate: FPS, bitrate: 600000, avc: { format: 'avc' } });
    for (let i = 0; i < seconds * FPS; i++) {
      g.fillStyle = '#203a5c'; g.fillRect(0, 0, 640, 360);
      g.fillStyle = '#8fb3d9'; g.fillRect(0, 230, 640, 130);
      g.fillStyle = '#f59e0b'; g.fillRect(i * 4 % 640, 180, 90, 60);
      g.fillStyle = '#fff'; g.font = '48px sans-serif'; g.fillText((i / FPS).toFixed(1), 30, 80);
      const f = new VideoFrame(canvas, { timestamp: i * 1e6 / FPS });
      encoder.encode(f, { keyFrame: i % FPS === 0 });
      f.close();
    }
    await encoder.flush();
    if (bad) throw bad;
    const png = new Uint8Array(await (await canvas.convertToBlob({ type: 'image/png' })).arrayBuffer());
    return { config, frames, png: text(png) };
  }, seconds, FPS);
  return { config: Buffer.from(r.config, 'base64'), frames: r.frames.map((f) => ({ key: f.key, data: Buffer.from(f.data, 'base64') })), png: Buffer.from(r.png, 'base64') };
}

/** 和车写的一样：一个 MP4，每一帧前面是行驶数据。 */
function film({ config, frames }) {
  const samples = frames.map((f) => Buffer.concat([u32(SEI.length), SEI, f.data]));
  const ms = frames.length * 1000 / FPS, matrix = u32(0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000);
  const ftyp = box('ftyp', Buffer.from('mp42'), u32(0), Buffer.from('mp42avc1'));
  const avc1 = box('avc1', Buffer.alloc(6), u16(1), Buffer.alloc(16), u16(640), u16(360), u32(0x480000, 0x480000, 0), u16(1), Buffer.alloc(32), u16(24), u16(0xffff), box('avcC', config));
  const keys = frames.flatMap((f, i) => (f.key ? [i + 1] : []));
  const stbl = box('stbl', box('stsd', u32(0, 1), avc1), box('stts', u32(0, 1, samples.length, 1000 / FPS)), box('stss', u32(0, keys.length, ...keys)),
    box('stsc', u32(0, 1, 1, samples.length, 1)), box('stsz', u32(0, 0, samples.length, ...samples.map((s) => s.length))), box('stco', u32(0, 1, ftyp.length + 8)));
  const minf = box('minf', box('vmhd', u32(1, 0, 0)), box('dinf', box('dref', u32(0, 1), box('url ', u32(1)))), stbl);
  const mdia = box('mdia', box('mdhd', u32(0, 0, 0, 1000, ms, 0x55c40000)), box('hdlr', u32(0, 0), Buffer.from('vide'), u32(0, 0, 0), Buffer.from('\0')), minf);
  const trak = box('trak', box('tkhd', u32(3, 0, 0, 1, 0, ms, 0, 0, 0, 0), matrix, u32(640 << 16, 360 << 16)), mdia);
  const mvhd = box('mvhd', u32(0, 0, 0, 1000, ms, 0x10000, 0x01000000, 0, 0), matrix, u32(0, 0, 0, 0, 0, 0, 2));
  return Buffer.concat([ftyp, box('mdat', ...samples), box('moov', mvhd, trak)]);
}

/** 出了一件事，车留下的东西。`clips`：每一段从什么时候开始，有哪几个镜头。 */
async function happen(folder, id, clips, content, about = {}) {
  const to = join(drive, folder, id), [day, time] = id.split('_');
  await mkdir(to, { recursive: true });
  for (const [start, cams] of Object.entries(clips)) for (const c of cams) await writeFile(join(to, `${day}_${start}-${c}.mp4`), content);
  await writeFile(join(to, 'thumb.png'), recorded.png);
  await writeFile(join(to, 'event.json'), JSON.stringify({ timestamp: `${day}T${time.replaceAll('-', ':')}`, city: '上海市', street: '南京西路', est_lat: '31.2304', est_lon: '121.4737', reason: 'sentry_aware_object_detection', camera: '0', ...about }));
}

// ---------------------------------------------------------------- 收推送的地方

const got = [];
const inbox = createServer(async (q, r) => {
  const body = [];
  for await (const b of q) body.push(b);
  got.push({ url: q.url, ...JSON.parse(Buffer.concat(body)) });
  r.writeHead(200).end('好');
});

// ---------------------------------------------------------------- 平台和页面

async function startServer() {
  stopServer = await start(EVPKG, ['dev', dir, '--official', '--port', PORT], `${BASE}/open/${APP}`, { EVUIOS_TESLACAM_DIR: drive });
}
const press = (label) => until(`按钮 ${label}`, () => click(page, label));
/** 应用里看得见的按钮，或者列表里的一项。 */
const tap = (label) => until(`应用里的 ${label}`, () => app().evaluate((l) => {
  const b = [...document.querySelectorAll('button, a, .ev-item')].filter((x) => x.offsetParent && x.innerText.includes(l)).at(-1);
  b?.click();
  return !!b;
}, label));
const text = (selector) => app().$eval(selector, (e) => e.innerText);
const says = (what, selector = 'body', ms) => until(what, async () => (await text(selector)).includes(what), ms);
async function openApp() {
  await page.goto(`${BASE}/open/${APP}`);
  await until('应用页面', () => app()?.evaluate(() => !!window.evuios && !!window.switchTopTab));
}

before(async () => {
  dir = await mkdtemp(join(tmpdir(), 'evuios-sentry-'));
  drive = await mkdtemp(join(tmpdir(), 'evuios-teslacam-'));
  await cp(join(import.meta.dirname, '../../packages/evui.sentry-viewer'), dir, { recursive: true, dereference: true, filter: (f) => !/\.evpkg-dev|plugin\/target/.test(f) });
  await Promise.all([startServer(), new Promise((r) => inbox.listen(0, HOME, r))]);
  // Chrome 把回环地址当成安全来源。给远程入口一个仅在测试浏览器里指向本机的普通 HTTP 站名。
  browser = await puppeteer.launch({ executablePath: CHROME, headless: true, args: [
    '--autoplay-policy=no-user-gesture-required', '--host-resolver-rules=MAP mobile.test 127.0.0.1', '--no-proxy-server',
  ] });
  page = await browser.newPage();
  page.on('pageerror', (e) => errors.push(String(e)));
  page.on('console', (m) => m.type() === 'error' && errors.push(m.text()));
  await page.setViewport({ width: 1920, height: 1080 });
  recorded = await record(15);
  errors = [];
  const clip = film(recorded), four = ['front', 'back', 'left_repeater', 'right_repeater'];
  await happen('SentryClips', '2026-12-18_22-11-24', { '22-10-13': four, '22-11-13': four }, clip);
  await happen('EncryptedClips/SentryClips', '2026-12-16_09-00-00', { '08-59-50': ['front'] }, Buffer.alloc(5000, 0x5a));
  await happen('SavedClips', '2026-12-17_08-30-00', { '08-29-50': ['front', 'back'] }, clip, { reason: 'user_interaction_honk' });
  await mkdir(join(drive, 'RecentClips'));
  for (const c of four) await writeFile(join(drive, 'RecentClips', `2026-12-18_22-12-13-${c}.mp4`), clip);
}, { timeout: 180000 });
after(async () => {
  await browser?.close().catch(() => {});
  await stopServer();
  inbox.close();
  for (const d of [dir, drive]) if (d) await rm(d, { recursive: true, force: true });
});

// ---------------------------------------------------------------- 用例

test('实时画面有画面，抓拍存在应用自己这里，能发到手机，能删掉', async () => {
  await openApp();
  await press('使用时允许');
  await until('四路都有画面', async () => (await text('#live-grid')).match(/· 实时/g)?.length === 4);
  await shot('1-实时画面');
  await tap('抓拍当前画面');
  await says('已抓拍前视主摄画面', '#toast');
  await tap('抓拍相册');
  await until('相册里有它', () => app().$eval('.snap-card img', (i) => i.naturalWidth > 0));
  assert.match(await text('.snap-card'), /前视主摄/);
  await shot('2-抓拍相册');
  await tap('发到手机');
  const link = await until('二维码', () => app().$eval('.qr-box', (e) => e.querySelector('svg') && e.innerText.match(/\/share\/\w+/)?.[0]));
  assert.match(await (await fetch(BASE + link)).text(), /_front\.png/);
  await tap('完成');
  await tap('删除');
  await says('删除后不能恢复', '#sheet');
  await tap('删除');
  await says('还没有抓拍', '#album-grid');
  assert.deepEqual(errors, []);
});

test('车醒着却没有 B 柱画面时，不说成是休眠', async () => {
  await tap('实时画面');
  await app().evaluate(() => {
    const { attach, grid } = evuios.camera;
    evuios.camera.grid = (_, canvases, show) => {
      for (const side of ['left_pillar', 'right_pillar']) show(side, 'waiting', { code: 'vehicle_offline' });
      return grid('four', canvases, show);
    };
    evuios.camera.attach = (canvas, slot, o) => {
      if (!slot.endsWith('_pillar')) return attach(canvas, slot, o);
      const t = setTimeout(() => o.onState('waiting', { code: 'vehicle_offline', message: '摄像头没有画面' }), 100);
      return { stop: () => clearTimeout(t) };
    };
  });
  await tap('全车六路');
  await until('四路有画面，两路说明白', async () => {
    const t = await text('#live-grid');
    return t.match(/· 实时/g)?.length === 4 && t.match(/车上没有送来这一路画面/g)?.length === 2 && !t.includes('休眠');
  });
  await shot('2-没有 B 柱画面');
  await app().evaluate(() => focusLiveCam('left_pillar'));
  await until('单独看也一样', async () => { const t = await text('#ltile-left_pillar'); return t.includes('车上没有送来这一路画面') && !t.includes('休眠'); });
  await openApp();
  assert.deepEqual(errors, []);
});

test('一次只送一侧 B 柱的车，另一侧写明怎么换过去', async () => {
  await tap('实时画面');
  await app().evaluate(() => {
    const { grid, attach } = evuios.camera;
    evuios.camera.grid = (_, canvases, show) => {
      const four = grid('four', canvases, show);
      const left = attach(canvases.left_pillar, 'left_pillar', { onState: (...args) => show('left_pillar', ...args) });
      show('right_pillar', 'waiting', { code: 'vehicle_rejected' });
      return { stop: () => { four.stop(); left.stop(); } };
    };
  });
  await tap('全车六路');
  await until('左边有画面，右边写明', async () => (await text('#ltile-left_pillar')).includes('· 实时') && (await text('#ltile-right_pillar')).includes('一次只送一侧 B 柱'));
  await shot('2-一次一侧 B 柱');
  await openApp();
  assert.deepEqual(errors, []);
});

test('回放从触发前 5 秒开始，叠着车速和挡位；在哪里拍的，车主允许了才写', async () => {
  await tap('事件回放');
  await press('使用时允许');
  await until('三种录像都在列表里', async () => { const t = await text('#events-pane'); return ['哨兵警报', '手动保存', '最近行车', '已加密'].every((x) => t.includes(x)) && t; });
  const watch = () => app().evaluate(() => [...document.querySelectorAll('#pb-grid video')].filter((v) => v.offsetParent).map((v) => [v.id, v.videoWidth, v.paused, v.currentTime]));
  const playing = await until('四路都在放', async () => { const v = await watch(); return v.length === 4 && v.every(([, width, paused, at]) => width === 640 && !paused && at > 6) && v; });
  assert.ok(playing.every(([, , , at]) => at < 12), `从触发前 5 秒开始：${playing}`);
  await says('45 km/h · D 挡 · 辅助驾驶 FSD', '#drive-line');
  assert.match(await text('#event-header'), /^2026-12-18 22:11:24 · 哨兵移动目标检测$/);
  assert.ok(!(await text('#drive-line')).includes('31.23'), '还没有允许看位置');
  await shot('3-事件回放');

  await tap('没有显示拍摄地点');
  await press('使用时允许');
  await says('上海市 南京西路 · 2026-12-18 22:11:24', '#event-header');
  await says('31.23042, 121.47370', '#drive-line');

  // 换一段、换一个镜头、换一个事件。
  await tap('22:10:13');
  await until('从头放前一段', async () => { const v = await watch(); return v.length === 4 && v.every(([, , paused, at]) => !paused && at < 5); });
  await tap('单路放大');
  await until('只剩触发的镜头', async () => { const v = await watch(); return v.length === 1 && v[0][0] === 'pvid-front' && !v[0][2]; });
  await tap('最近行车');
  await until('最近行车也能放', async () => { const v = await watch(); return v.length === 1 && v[0][3] > 0; });
  assert.match(await text('#event-header'), /2026-12-18 · 车一直在录的/);
  await tap('已加密');
  await says('这段录像已被车辆加密', '#pb-locked');
  await tap('多路同屏');
  assert.deepEqual(errors, []);
});

test('导出合成一段视频，和原始录像一起用手机下载', { timeout: 120000 }, async () => {
  await tap('22:11:24');
  await tap('导出到手机');
  await tap('5 秒');
  await tap('10 秒');
  await shot('4-导出');
  await tap('合成并导出');
  await until('正在合成', () => app().$eval('#ex-bar', (e) => parseFloat(e.style.width) > 20));
  const link = await until('二维码', () => app().$eval('.qr-box', (e) => e.querySelector('svg') && e.innerText.match(/\/share\/\w+/)?.[0]), 60000);
  await shot('5-扫码下载');
  const list = await (await fetch(BASE + link)).text();
  const names = [...list.matchAll(/<b>([^<]+)<\/b>/g)].map((m) => m[1]);
  assert.match(names[0], /^哨兵警报_2026-12-18_22-11-24\.(mp4|webm)$/);
  assert.deepEqual(names.slice(1, -1), ['哨兵警报_2026-12-18_22-11-24.txt', ...['front', 'back', 'left_repeater', 'right_repeater'].map((c) => `2026-12-18_22-11-13-${c}.mp4`)]);
  const about = await (await fetch(`${BASE}${link}/f/1`)).text();
  assert.match(about, /时间：2026-12-18 22:11:24\r\n类型：哨兵警报 · 哨兵移动目标检测\r\n触发镜头：前视主摄\r\n地点：上海市 南京西路\r\n/);
  assert.deepEqual(Buffer.from(await (await fetch(`${BASE}${link}/f/2`)).arrayBuffer()), film(recorded), '原始录像没有动过');
  await tap('完成');
  // 触发前 5 秒到录像结束，约 9 秒。
  const made = await app().evaluate(async () => {
    const { files } = await evuios.files.list('cache/exports/');
    const v = document.createElement('video');
    v.src = await evuios.files.url(files.find((f) => /\.(mp4|webm)$/.test(f.path)).path);
    await new Promise((ok, no) => { v.onloadedmetadata = ok; v.onerror = no; });
    // 边录边写的文件不一定写着多长，跳到最后就知道。
    v.currentTime = 1e6;
    await new Promise((ok) => { v.onseeked = ok; });
    return [v.videoWidth, v.videoHeight, v.currentTime];
  });
  assert.deepEqual(made.slice(0, 2), [1920, 1080]);
  assert.ok(made[2] > 7 && made[2] < 12, `${made[2]} 秒`);
  assert.deepEqual(errors, []);
});

test('推送由自带的插件发：车主同意才开，每个新的警报发一次，页面关着、重启以后也一样', { timeout: 240000 }, async () => {
  await tap('存储与提醒');
  await says('最近一次录像', '#drive-card');
  const about = await text('#drive-card');
  assert.ok(['剩余空间', '哨兵警报', '最近行车', '已加密', '2026-12-18 22:12:13', '有录像已被车辆加密'].every((t) => about.includes(t)), about);

  await tap('设置推送地址');
  await tap('自定义');
  const fill = (v) => app().$eval('#push-url', (e, v) => { e.value = v; }, v);
  await fill('http://example.com/hook');
  await tap('保存');
  await says('没有加密', '#toast');
  await shot('6-推送地址');
  await fill(`http://${HOME}:${inbox.address().port}/hook?key=geheim`);
  await tap('保存');
  await press('始终允许');
  await says('地址已保存', '#toast');
  const card = await text('#notify-card');
  assert.ok(card.includes(`${HOME}:${inbox.address().port}/…heim`) && !card.includes('key='), card);

  await tap('发送测试消息');
  await says('已发送，请查看手机', '#toast', 30000);
  assert.deepEqual(got.splice(0).map((m) => [m.url, m.title]), [['/hook?key=geheim', '哨兵推送测试']]);

  const flip = (key) => app().$eval(`[data-key="${key}"]`, (b) => b.click());
  const isOn = (key) => app().$eval(`[data-key="${key}"]`, (b) => b.classList.contains('on'));
  // 这台电脑还剩多少空间不一定。
  await flip('drive');
  await until('不提醒 U 盘异常', async () => !(await isOn('drive')));
  await flip('on');
  await says('警报的时间、车外截图会自动发送到', '#sheet');
  await shot('7-确认推送');
  await tap('确认开启');
  await press('始终允许');
  await until('推送已打开', () => isOn('on'));
  await flip('place');
  await says('地点、车外截图', '#sheet');
  await tap('确认开启');
  await press('始终允许');
  await until('附上地点', () => isOn('place'));
  await shot('8-存储与提醒');

  // 车写完以后，平台下一次看到就说。盘上原来有的不发。
  const clips = { '22-59-50': ['front'] };
  await happen('SentryClips', '2026-12-18_23-00-00', clips, film(recorded), { reason: 'sentry_aware_accel' });
  await until('收到推送', () => got.length > 0, 60000);
  const [m] = got.splice(0);
  assert.deepEqual([m.title, m.message, m.image_mime], ['哨兵警报', '时间：2026-12-18 23:00:00\n地点：上海市 南京西路\n原因：车身震动\n镜头：前视', 'image/png']);
  assert.ok(Buffer.from(m.image_base64, 'base64').equals(recorded.png));
  await says('最近一次推送：', '#notify-card');
  await tap('事件回放');
  await says('2026-12-18 23:00:00', '#events-pane');

  // 车刚启动时，U 盘往往还没有挂上。
  await page.goto('about:blank');
  await stopServer();
  await rename(drive, `${drive}-away`);
  await startServer();
  await page.goto(BASE);
  await until('插件已经找过一遍', () => page.evaluate(async (app_id) => (await Sys.call('app.detail', { app_id })).plugin.running, APP));
  await sleep(1000);
  await page.goto('about:blank');
  await rename(`${drive}-away`, drive);
  await happen('SentryClips', '2026-12-18_23-30-00', { '23-29-50': ['front'] }, film(recorded));
  await until('页面关着也收到推送', () => got.length > 0, 60000);
  assert.deepEqual(got.map((m) => [m.message.split('\n')[0], m.event.count]), [['时间：2026-12-18 23:30:00', 1]]);
  assert.deepEqual(errors, []);
});

test('手机从警报进入单路，可切换双 B 柱、四宫格和六路，导出录像可下载到手机', async () => {
  const far = `http://mobile.test:${PORT + 2}`;
  await stopServer();
  const args = { '--bind': `127.0.0.1:${PORT}`, '--remote': `127.0.0.1:${PORT + 2}`, '--simulate': `127.0.0.1:${PORT + 1}`, '--store-root': join(dir, '.evpkg-dev'), '--run-root': join(tmpdir(), `evr-${process.pid}`) };
  stopServer = await start(DAEMON, Object.entries(args).flat(), BASE, { EVUIOS_TESLACAM_DIR: drive, RUST_LOG: 'warn' });
  await page.goto(BASE);
  await page.evaluate(async (app_id) => {
    for (const cap of ['camera.live', 'body.sentry', 'dashcam']) await Sys.call('app.set_grant', { app_id, cap, grant: 'always' });
    await Sys.call('privacy.configure', { new_passcode: '2468', remote_camera: true });
  }, APP);

  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await page.goto(`${far}/open/${APP}#live/right_repeater`);
  await page.type('#pass', '2468');
  await page.click('#form .evui-btn-primary');
  await until('应用页面', () => app()?.evaluate(() => !!window.evuios && !!window.switchTopTab));
  assert.deepEqual(await app().evaluate(() => [isSecureContext, typeof VideoDecoder]), [false, 'undefined']);
  const one = async camera => {
    await says('· 实时', `#llbl-${camera}`);
    // 模拟摄像头里的方块在移动。只解出第一帧时，页面也会写“实时”。
    const picture = () => app().$eval(`#lcvs-${camera}`, (canvas) => canvas.toDataURL());
    const first = await picture();
    await until(`${camera} 的画面在动`, async () => (await picture()) !== first);
    assert.deepEqual(await app().evaluate(() => [
      document.querySelectorAll('#live-grid .cam-tile:not(.hidden)').length,
      document.querySelectorAll('video[src^="blob:"]').length,
      document.querySelector('#live-grid').scrollWidth <= document.documentElement.clientWidth,
    ]), [1, 1, true]);
  };
  await one('right_repeater');
  const multi = async (label, count) => {
    await tap(label);
    await until(label, async () => (await text('#live-grid')).match(/· 实时/g)?.length === count);
    const pictures = () => app().evaluate(() => [...document.querySelectorAll('#live-grid .cam-tile:not(.hidden) canvas')].map(c => c.toDataURL()));
    const first = await pictures();
    assert.equal(first.length, count);
    await until('各机位都在动', async () => (await pictures()).every((p, i) => p !== first[i]));
    assert.equal(await app().evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await app().evaluate(() => evuios.permissions.status());
    await shot('9-' + label);
  };
  await multi('双 B 柱', 2);
  await app().click('#ltile-left_pillar .tile-action');
  await one('left_pillar');
  await multi('四宫格', 4);
  await multi('全车六路', 6);
  await page.setViewport({ width: 844, height: 390, isMobile: true, hasTouch: true });
  await shot('9-横屏六路');
  await multi('双 B 柱', 2);
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await tap('左 B 柱');
  await one('left_pillar');
  await shot('9-手机直播');
  await tap('右 B 柱');
  await one('right_pillar');
  await tap('打开哨兵');
  await says('持续耗电', '#sheet');
  await tap('打开哨兵');
  await says('哨兵已开启', '#sentry');
  await page.setViewport({ width: 1920, height: 1080 });
  await tap('事件回放');
  await tap('22:11:24');
  await tap('导出到手机');
  await tap('只要原始录像');
  await tap('打开下载页');
  await press('打开');
  const tab = await (await browser.waitForTarget((t) => t.url().includes('/share/'), { timeout: 5000 })).page();
  await until('下载页', async () => (await tab.evaluate(() => document.body.innerText)).includes('2026-12-18_22-11-13-front.mp4'));
  await tab.close();
});
