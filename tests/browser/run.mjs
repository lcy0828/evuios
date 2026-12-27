// 用真实浏览器检查：隔离、令牌、权限询问、应用自己的行驶要求、重启恢复。
// 运行：npm install && npm test，需要先 cargo build。可用 CHROME 指定浏览器。
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { after, before, test } from 'node:test';
import { promisify } from 'node:util';
import puppeteer from 'puppeteer-core';

const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const EVPKG = resolve(import.meta.dirname, '../../target/debug/evpkg');
const PORT = 49710;
const BASE = `http://127.0.0.1:${PORT}`;
const APP = 'community.browser-test';
const MUSIC = 'community.browser-music';
const PROGRAM = 'community.browser-program';
const MODULE = 'community.browser-module';
const PLACES = join(import.meta.dirname, '../../examples/community.places');
const BOARD = join(import.meta.dirname, '../../examples/community.home-board');
const SITE = `http://community--browser-test.localhost:${PORT}`;
let dir, music, program, module, server, browser, page, errors;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, fn, ms = 10000) {
  const end = Date.now() + ms;
  let last;
  while (Date.now() < end) {
    try { const v = await fn(); if (v) return v; } catch (e) { last = e; }
    await sleep(50);
  }
  throw new Error(`等不到：${what} ${last?.message ?? ''}\n${page?.url()}\n${page?.frames().map((x) => x.url()).join('\n')}\n${errors}`);
}
const car = (v) => fetch(`http://127.0.0.1:${PORT + 1}/set`, { method: 'POST', body: JSON.stringify(v) });
/** 浏览器和 EvuiOS 之间的“网线”，可以随时拔掉。网址不变，Chrome 按参数把连接交到这里。 */
const wire = {
  port: PORT + 9, down: false, swallow: 0, of: '', links: new Set(),
  start() {
    this.server = net.createServer((a) => {
      if (this.down) return a.destroy();
      const b = net.connect(PORT, '127.0.0.1');
      const link = { a, b, call: false };
      this.links.add(link);
      const end = () => { a.destroy(); b.destroy(); this.links.delete(link); };
      a.on('data', (d) => { link.call ||= !!this.of && d.includes(this.of); b.write(d); });
      // 事情已经做了，回答在半路丢失。
      b.on('data', (d) => { if (link.call && this.swallow > 0) { this.swallow--; return end(); } a.write(d); });
      for (const s of [a, b]) s.on('error', end);
      a.on('close', end);
      // EvuiOS 说完了，还没送到的要先送完。
      b.on('end', () => a.end());
    }).listen(this.port, '127.0.0.1');
  },
  cut() { this.down = true; for (const l of [...this.links]) { l.a.resetAndDestroy(); l.b.destroy(); } },
  mend() { this.down = false; },
};
const chrome = { executablePath: CHROME, headless: true, args: [`--host-resolver-rules=MAP *:${PORT} 127.0.0.1:${wire.port}`] };
async function startServer() {
  server = spawn(EVPKG, ['dev', dir, music, program, module, PLACES, BOARD, '--port', String(PORT)], { stdio: ['ignore', 'pipe', 'inherit'] });
  await until('平台启动', async () => (await fetch(`${BASE}/open/${APP}`)).ok, 20000);
}
async function stopServer() {
  if (server.exitCode !== null || server.signalCode !== null) return;
  const gone = new Promise((r) => server.once('exit', r));
  server.kill('SIGINT');
  await gone;
}
const frame = (site = SITE) => until('应用页面', async () => {
  const f = page.frames().find((x) => x.url().startsWith(site));
  return f && (await f.evaluate(() => !!window.evuios)) && f;
}).catch(async (e) => {
  // 偶发失败时留下现场。
  const seen = await page.evaluate(() => [document.body.innerText.slice(0, 300), [...document.querySelectorAll('.pane')].map((p) => `${p.dataset.app}${p.hidden ? '（隐藏）' : ''}`).join()]).catch(String);
  throw new Error(`${e.message}\n${page.url()}\n${page.frames().map((x) => x.url()).join('\n')}\n${seen}\n${errors}`);
});
const text = (s) => page.$eval(s, (e) => e.innerText);
/** 首页和设置在桌面的一个窗格里。 */
const inner = (name) => until(name, async () => page.frames().find((x) => new URL(x.url()).pathname === `/ui/${name}`));
const main = async (name) => (await inner(name)).$eval('#main', (e) => e.innerText);
/** 点首页上的应用图标。 */
const launch = async (name) => { const f = await inner('home'); await until(name, () => f.evaluate((n) => { const b = [...document.querySelectorAll('.app')].find((x) => x.innerText.includes(n)); b?.click(); return !!b; }, name)); };
const shown = () => page.evaluate(() => [...document.querySelectorAll('.pane')].filter((p) => !p.hidden).sort((a, b) => a.style.order - b.style.order).map((p) => p.dataset.app ?? 'evuios'));
/** Chrome 偶尔不肯退出，最多等 5 秒。 */
async function quit(b) {
  if (!b) return;
  const p = b.process();
  const gone = new Promise((r) => (p.exitCode === null && p.signalCode === null ? p.once('exit', r) : r()));
  let timer;
  void b.close().catch(() => {});
  await Promise.race([gone, new Promise((r) => { timer = setTimeout(r, 5000); })]);
  clearTimeout(timer);
  p.kill('SIGKILL');
  // 它留下的子进程可能还占着输出管道，不为它们多等。
  for (const x of [p.stdin, p.stdout, p.stderr]) x?.destroy();
}
async function open(path) {
  // 始终用同一个标签页：无界面的 Chrome 关掉别的标签页以后，点击不再送到嵌入的页面里。
  if (!page) {
    page = await browser.newPage();
    page.on('pageerror', (e) => errors.push(String(e)));
    page.on('console', (m) => m.type() === 'error' && errors.push(m.text()));
  }
  await page.setViewport({ width: 1920, height: 1080 });
  await page.goto('about:blank');
  errors = [];
  await page.goto(BASE + path);
}
const press = (label) => until(`按钮 ${label}`, () => page.evaluate((l) => {
  const b = [...document.querySelectorAll('.dialog button')].find((x) => x.textContent === l && !x.disabled);
  b?.click();
  return !!b;
}, label));

const letModule = (grant) => page.evaluate((app_id, grant) => Sys.call('app.set_grant', { app_id, cap: 'root', grant }), MODULE, grant);

/** 手动调试留下的数据不能带进测试。 */
const clean = (from) => !from.endsWith('.evpkg-dev');

before(async () => {
  dir = await mkdtemp(join(tmpdir(), 'evuios-browser-'));
  await cp(join(import.meta.dirname, 'app'), dir, { recursive: true, filter: clean });
  music = await mkdtemp(join(tmpdir(), 'evuios-music-'));
  await cp(join(import.meta.dirname, 'music'), music, { recursive: true, filter: clean });
  program = await mkdtemp(join(tmpdir(), 'evuios-program-'));
  await cp(join(import.meta.dirname, 'program'), program, { recursive: true, filter: clean });
  module = await mkdtemp(join(tmpdir(), 'evuios-module-'));
  await cp(join(import.meta.dirname, 'module'), module, { recursive: true, filter: clean });
  await startServer();
  wire.start();
  browser = await puppeteer.launch(chrome);
  // 不然它一直在等车主决定，回到首页就会问，挡住别的测试。
  await open('/');
  await letModule('deny');
});
after(async () => {
  await quit(browser);
  await stopServer();
  wire.server.close();
  for (const d of [dir, music, program, module]) await rm(d, { recursive: true, force: true });
});

test('应用在自己的域名里运行，接口可用，碰不到系统页面', async () => {
  await open(`/open/${APP}`);
  const f = await frame();
  await until('电量', async () => (await f.$eval('#soc', (e) => e.textContent)) === '72');
  const r = await f.evaluate(async () => {
    localStorage.x = '1';
    await evuios.storage.set('k', { a: 1 });
    await evuios.files.write('a.txt', '你好');
    const attempt = async (fn) => { try { return String(await fn()); } catch (e) { return `ERR ${e.name}`; } };
    return {
      origin: location.origin, stored: await evuios.storage.get('k'), file: new TextDecoder().decode(await evuios.files.read('a.txt')), settings: await evuios.settings.get(),
      parent: await attempt(() => parent.document.body.innerHTML), owner: await attempt(async () => (await fetch(parent.origin ?? 'http://127.0.0.1:49710/')).status),
      unknown: await evuios.call('no.such').catch((e) => (e.code === 'internal' ? e.message : e.code)),
    };
  });
  assert.deepEqual(r, { origin: SITE, stored: { a: 1 }, file: '你好', settings: { size: 's' }, parent: 'ERR SecurityError', owner: 'ERR SecurityError', unknown: 'not_supported' });
  const direct = await f.evaluate((b) => fetch(`${b}/`).then((x) => x.status, () => 'blocked'), BASE);
  assert.equal(direct, 'blocked');
});

test('车在哪个时区由车机屏幕上的浏览器说，应用问得到；夏令时什么时候变也一起说', async (t) => {
  t.after(() => page.emulateTimezone());
  /** 那时候那里的时间比 UTC 早多少秒。 */
  const early = (zone, s) => Date.parse(`${new Date(s * 1e3).toLocaleString('sv', { timeZone: zone }).replace(' ', 'T')}Z`) / 1e3 - s;
  const now = Math.floor(Date.now() / 1e3);
  await open(`/open/${APP}`);
  for (const zone of ['Australia/Adelaide', 'America/New_York']) {
    await page.emulateTimezone(zone);
    await page.reload();
    const info = await until(zone, async () => { const i = await (await frame()).evaluate(() => evuios.call('system.info')); return i.timezone === zone && i; });
    assert.equal(info.utc_offset_s, early(zone, now), zone);
  }
  const said = await page.evaluate(() => { const call = Sys.call; let p; Sys.call = async (_, x) => { p = x; }; tellTime(); Sys.call = call; return p.ahead; });
  assert.ok(said.length > 2, JSON.stringify(said));
  for (const [i, [from, ahead]] of said.entries()) {
    assert.equal(ahead, early('America/New_York', i ? from : now - 7 * 86400));
    if (i) assert.notEqual(ahead, early('America/New_York', from - 1), '就是在那一秒变的');
  }
});

test('读隐私数据先问，车身动作问到定下来为止，由车主在系统弹窗里决定', async () => {
  await open(`/open/${APP}`);
  const f = await frame();
  const vin = f.evaluate(() => evuios.call('vehicle.vin.get').catch((e) => e.code));
  await until('询问', async () => (await text('.dialog')).includes('车架号'));
  await press('使用时允许');
  assert.equal((await vin).vin, 'LRWSIMULATED00001');
  const trunk = () => f.evaluate(() => evuios.vehicle.command('open_rear_trunk').then((x) => x.outcome, (e) => e.code));
  for (const [answer, expected] of [['取消', 'cancelled_by_owner'], ['只允许这一次', 'written'], ['打开后备箱', 'written'], ['以后不再问', 'written']]) {
    const r = trunk();
    await press(answer);
    assert.equal(await r, expected, answer);
  }
  assert.equal(await trunk(), 'written', '不再弹窗');
  await page.evaluate((a) => Sys.call('app.set_grant', { app_id: a, cap: 'body.trunk', grant: 'ask' }), APP);
  assert.deepEqual(errors, []);
});

test('后台用到还没同意的权限，回到首页再问；“以后再说”之后不再自己弹出', async () => {
  await car({ gear: 'park', speed_kph: 0, battery_soc_percent: 72 });
  await open(`/open/${APP}`);
  const f = await frame();
  // 同一条规则隔一会儿才能再执行，所以用三条。
  for (const below of [60, 40, 20]) {
    const rule = { id: `soc-${below}`, title: '电量提醒', on: { signal: 'vehicle.soc', falls_below: below }, do: [{ call: 'notify.show', params: { text: `不到 ${below} 了` } }] };
    await f.evaluate((r) => evuios.call('automation.put', { rule: r }), rule);
    const on = f.evaluate((id) => evuios.call('automation.set_enabled', { id, enabled: true }).then((r) => r.enabled, (e) => e.code), rule.id);
    await press('启用');
    assert.equal(await on, true);
  }
  const grant = (g) => page.evaluate((a, g) => Sys.call('app.set_grant', { app_id: a, cap: 'notify', grant: g }), APP, g);
  const wants = () => page.evaluate(() => Sys.call('overview').then((o) => o.wants));
  const ran = () => page.evaluate((a) => Sys.call('app.detail', { app_id: a }).then((d) => d.runs.map((r) => r.ok)), APP);
  await grant('ask');
  const asking = () => page.evaluate(() => document.querySelector('.dialog h2')?.textContent ?? '');

  await page.click('[data-app]:not([hidden]) .back');
  await car({ battery_soc_percent: 50 });
  await until('首页上弹出询问', async () => (await asking()).includes('关闭页面后也能显示提醒'));
  await press('以后再说');
  await until('首页留着一条', async () => (await main('home')).includes('要用“显示提醒”'));
  await until('今天不再自己问', async () => (await wants())[0]?.due === false);
  await car({ battery_soc_percent: 30 });
  await until('规则又试了一次', async () => (await ran()).length === 2);
  await sleep(500);
  assert.equal(await asking(), '');
  await until('去决定', async () => (await inner('home')).evaluate(() => { const b = [...document.querySelectorAll('#main .notice button')].find((x) => x.textContent === '去决定'); b?.click(); return !!b; }));
  await press('始终允许');
  await until('提示收起', async () => !(await main('home')).includes('要用“显示提醒”'));
  await car({ battery_soc_percent: 10 });
  await until('规则这次做到了', async () => (await main('home')).includes('不到 20 了'));
  assert.deepEqual([await wants(), await ran(), errors], [[], [true, false, false], []]);
  await car({ battery_soc_percent: 72 });
});

test('切走后音乐继续，能在屏幕下方控制；其他应用看不见它，它也看不到隐私数据', async () => {
  const site = `http://community--browser-music.localhost:${PORT}`;
  await car({ gear: 'park', speed_kph: 0 });
  await open('/');
  await launch('测试音乐');
  const m = await frame(site);
  assert.deepEqual(await m.evaluate(() => [parent.length, document.visibilityState]), [0, 'visible'], '数不出旁边有几个应用');
  await m.click('#play');
  await until('在播放', () => m.evaluate(() => !audio.paused));
  assert.equal(await page.$eval('#player', (e) => e.hidden), true, '自己在屏幕上时不用');
  await page.click('[data-app]:not([hidden]) .back');
  assert.deepEqual(await shown(), ['evuios']);
  await until('下方出现曲名', async () => (await text('#player')).includes('第 1 首'));
  assert.deepEqual(await m.evaluate(() => [audio.paused, document.visibilityState, String(seen)]), [false, 'hidden', 'hidden']);
  await page.click('#next');
  await until('下一首', async () => (await text('#player')).includes('第 2 首'));
  await car({ key: 'next' });
  await until('方向盘切歌', async () => (await text('#player')).includes('第 3 首'));
  // 只听得见的应用不算“正在使用”。
  assert.equal(await m.evaluate(() => evuios.call('vehicle.vin.get').then(() => 'ok', (e) => e.code)), 'no_display', '不能在别的应用上面弹窗');

  await launch('浏览器测试');
  const f = await frame();
  assert.deepEqual(await shown(), [APP]);
  assert.equal(await f.evaluate(() => parent.length), 0);
  await page.click('#toggle');
  await until('暂停', () => m.evaluate(() => audio.paused));
  await page.click('#toggle');
  await until('继续', () => m.evaluate(() => !audio.paused));
  await car({ gear: 'drive', speed_kph: 40 });
  await until('遮住', () => page.$eval(`[data-app="${APP}"] .lock`, (e) => !e.hidden), 1500);
  assert.equal(await m.evaluate(() => audio.paused), false, '行驶中能听');
  await car({ gear: 'park', speed_kph: 0 });
  await page.click('#stop');
  await until('关掉', () => !page.frames().some((x) => x.url().startsWith(site)));
  assert.equal(await page.$eval('#player', (e) => e.hidden), true);
  assert.deepEqual(errors, []);
});

test('分屏：两个应用同时可用，各自锁定；切走的应用回来时还在原处', async () => {
  await open(`/open/${APP}`);
  const f = await frame();
  await f.evaluate(() => { window.mark = 'here'; });
  const button = (label) => page.evaluate((l) => [...document.querySelectorAll('.pane:not([hidden]) .bar .evui-btn')].find((b) => b.textContent === l).click(), label);
  await button('分屏');
  await until('右边是首页', async () => String(await shown()) === `${APP},evuios`);
  await launch('测试音乐');
  await until('两个应用', async () => String(await shown()) === `${APP},${MUSIC}`);
  const [a, b] = await page.evaluate(() => [...document.querySelectorAll('.pane:not([hidden])')].map((p) => p.getBoundingClientRect().width));
  assert.ok(Math.abs(a - b) < 2 && a > 900, `${a} ${b}`);
  await car({ gear: 'drive', speed_kph: 40 });
  await until('只遮住停车用的那个', () => page.evaluate(() => [...document.querySelectorAll('[data-app] .lock')].map((l) => l.hidden).join() === 'false,true'), 1500);
  await car({ gear: 'park', speed_kph: 0 });
  await until('恢复', () => page.evaluate(() => [...document.querySelectorAll('[data-app] .lock')].every((l) => l.hidden)));
  // 弹窗盖住整块屏幕，说明是谁在问。
  const vin = f.evaluate(() => evuios.vehicle.command('open_rear_trunk').then((x) => x.outcome, (e) => e.code));
  await until('询问', async () => (await text('.dialog')).includes('浏览器测试'));
  await press('取消');
  assert.equal(await vin, 'cancelled_by_owner');
  await page.setViewport({ width: 390, height: 844 });
  await until('窄屏只留一个', async () => String(await shown()) === APP);
  await page.setViewport({ width: 1920, height: 1080 });

  await page.click('[data-app]:not([hidden]) .back');
  await until('首页', async () => String(await shown()) === 'evuios');
  await sleep(2500);
  await launch('浏览器测试');
  assert.equal(await (await frame()).evaluate(() => window.mark), 'here', '没有重新加载');
  await page.goBack();
  await until('浏览器的返回', async () => String(await shown()) === 'evuios');
  assert.equal(new URL(page.url()).pathname, '/');
  await page.goForward();
  await until('浏览器的前进', async () => String(await shown()) === APP);
  assert.deepEqual(errors, []);
});

test('切走的应用一直留着；车机内存不多时，从最久没看的开始关，正在看的和放声音的不关', async () => {
  await open(`/open/${APP}`);
  await frame();
  const go = (path) => page.evaluate((p) => window.eval('go')(p), path);
  const kept = () => page.evaluate(() => [...document.querySelectorAll('[data-app]')].map((p) => p.dataset.app).sort().join());
  const low = () => page.evaluate(() => window.eval('Sys').emit('memory.low', {}));
  const rest = ['community.home-board', 'community.places'];
  for (const id of [MUSIC, ...rest, 'evuios']) {
    await sleep(20);
    await go(id === 'evuios' ? '/' : `/open/${id}`);
    await until(id, async () => String(await shown()) === id);
  }
  assert.equal(await kept(), [APP, MUSIC, ...rest].sort().join());
  await low();
  assert.equal(await kept(), [MUSIC, ...rest].sort().join());
  await go('/open/community.places');
  for (let i = 0; i < 4; i++) await low();
  assert.equal(await kept(), 'community.places');
  assert.deepEqual(errors, []);
});

test('向别的应用或手机要一样东西，拿到后自动回到原处', async () => {
  const places = `http://community--places.localhost:${PORT}`;
  const ask = (f, types) => f.evaluate((types) => evuios.share.ask({ types, title: '收货地点' }).then((x) => x, (e) => e.code), types);
  const choose = (label) => until(label, () => page.evaluate((l) => { const b = [...document.querySelectorAll('.dialog .places button')].find((x) => x.innerText.includes(l) && !x.disabled); b?.click(); return !!b; }, label));
  const button = (label) => page.evaluate((l) => [...document.querySelectorAll('.pane:not([hidden]) .bar .evui-btn')].find((b) => b.textContent.includes(l)).click(), label);
  const gone = () => until('地点应用关掉', () => !page.frames().some((x) => x.url().startsWith(places)));

  // 先在地点应用里存一个车现在的位置，它自己没有位置权限。
  await open('/open/community.places');
  const p = await frame(places);
  await until('添加按钮', () => p.evaluate(() => !document.querySelector('#add').hidden && document.querySelector('#say').textContent !== ''));
  await p.click('#add');
  await choose('车现在的位置');
  await until('已保存', () => p.evaluate(() => document.querySelector('.evui-item input')?.value.startsWith('停车点')));

  // 从首页打开，保证地点应用没有开着。
  await open(`/open/${APP}`);
  const f = await frame();
  await f.evaluate(() => { window.mark = 'here'; });
  let got = ask(f, ['evuios/place']);
  await choose('常用地点');
  const pick = await frame(places);
  await until('写明为谁选', async () => (await text('[data-app="community.places"] .bar')).includes('为“浏览器测试”选择：收货地点'));
  assert.deepEqual(await shown(), ['community.places']);
  await until('列表', () => pick.evaluate(() => { const b = document.querySelector('.place'); if (b) setTimeout(() => b.click()); return !!b; }));
  assert.equal((await got).data.latitude, 31.230416);
  await until('回到原处', async () => String(await shown()) === APP);
  assert.equal(await f.evaluate(() => window.mark), 'here');
  await gone();

  // 分屏时占用原来的一半，之后恢复成原样。
  await button('分屏');
  await until('分屏', async () => String(await shown()) === `${APP},evuios`);
  got = ask(f, ['evuios/place']);
  await choose('常用地点');
  await frame(places);
  assert.deepEqual(await shown(), ['community.places', 'evuios']);
  await button('取消');
  assert.equal(await got, 'cancelled_by_owner');
  await until('恢复分屏', async () => String(await shown()) === `${APP},evuios`);
  await gone();

  // 浏览器的返回也是取消。
  got = ask(f, ['evuios/place']);
  await choose('常用地点');
  await frame(places);
  await page.goBack();
  assert.equal(await got, 'cancelled_by_owner');
  await until('回来了', async () => (await shown()).includes(APP));
  await gone();

  // 手机发来一张图片。
  got = f.evaluate(async () => { const x = await evuios.share.ask({ types: ['image/*', 'evuios/link'], title: '照片' }); return [x.type, x.from.name, x.file.name, (await (await fetch(x.file.url)).blob()).size]; });
  await page.evaluate(() => Sys.on('share.phone', (s) => { window.link = s.url; }));
  await choose('手机');
  await until('二维码', () => page.evaluate(() => !!document.querySelector('.dialog .qr svg')));
  const link = new URL(await page.evaluate(() => window.link));
  const other = await puppeteer.launch(chrome);
  const phone = await other.newPage();
  await phone.setViewport({ width: 390, height: 844 });
  await phone.goto(BASE + link.pathname);
  assert.match(await phone.$eval('body', (e) => e.innerText), /照片[^]*浏览器测试/);
  assert.equal((await fetch(BASE + link.pathname)).status, 200);
  const album = await mkdtemp(join(tmpdir(), 'evuios-album-')); // 应用目录一有变化就会刷新页面
  const png = join(album, '猫 1.png');
  await writeFile(png, Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64'));
  // 照片已经收到，“收到了”这句话却丢在路上。自动重发后仍然算成功，只收一张。
  wire.of = 'POST /phone/ask/';
  wire.swallow = 1;
  await (await phone.$('#f')).uploadFile(png);
  await until('手机上写明成功', () => phone.$eval('#say', (e) => e.textContent.includes('已发到车机')));
  assert.equal(wire.swallow, 0);
  assert.deepEqual(await got, ['image/png', '手机', '猫 1.png', 70]);
  await until('二维码收起', () => page.evaluate(() => !document.querySelector('.dialog')));
  await quit(other);
  assert.equal((await fetch(BASE + link.pathname)).status, 404, '链接只能用一次');
  await rm(album, { recursive: true });
  assert.deepEqual(errors, []);
});

test('连接断开后自己接上：动作不做两遍，事件和正在问的问题都不丢', async () => {
  await open(`/open/${APP}`);
  const f = await frame();
  await page.evaluate((id) => Sys.call('app.set_grant', { app_id: id, cap: 'vin', grant: 'while_using' }), APP);
  await f.evaluate(() => { window.mark = 1; window.got = []; evuios.on('settings.changed', (s) => got.push(s.size)); });
  await until('电量', async () => (await f.$eval('#soc', (e) => e.textContent)) === '72');
  const log = async () => (await (await fetch(`http://127.0.0.1:${PORT + 1}/state`)).json()).log.length;
  const before = await log();

  // 正在问车主时断开，恢复后问题还在，回答后只做一次；回答又丢了一次。
  const r = f.evaluate(() => evuios.vehicle.command('open_rear_trunk').then((x) => x.outcome, (e) => `${e.code} ${e.message}`));
  await until('询问', async () => (await text('.dialog')).includes('打开后备箱'));
  wire.cut();
  await sleep(700);
  const owner = await page.evaluate(() => SYS.owner);
  // 断线期间，别处改了设置。
  const v = await (await fetch(`${BASE}/api/v2/system/call`, { method: 'POST', headers: { 'X-EvuiOS-Owner': owner, 'Content-Type': 'application/json' }, body: JSON.stringify({ method: 'app.set_setting', params: { app_id: APP, key: 'size', value: 'l' } }) })).json();
  assert.equal(v.ok, true, JSON.stringify(v));
  wire.of = 'POST /api/v2/call ';
  wire.swallow = 1;
  wire.mend();
  await until('断线期间的设置', () => f.evaluate(() => got.join() === 'l'));
  assert.equal(await page.$$eval('.dialog', (d) => d.length), 1);
  await press('只允许这一次');
  assert.equal(await r, 'written');
  assert.equal(await log(), before + 1);
  assert.equal(wire.swallow, 0);

  // 刚恢复时应用先连上、外壳后连上，也不会被当成“不在屏幕上”。
  for (let i = 0; i < 5; i++) {
    wire.cut();
    const vin = f.evaluate(() => evuios.call('vehicle.vin.get').then((x) => x.vin, (e) => `${e.code} ${e.message}`));
    await sleep(100 + i * 130);
    wire.mend();
    assert.equal(await vin, 'LRWSIMULATED00001');
  }
  assert.equal(await f.evaluate(() => window.mark), 1, '页面没有重新加载');
});

/** 家里的一台 MQTT 消息服务器：核对密码，把读数切成零碎的小段发出去。 */
async function broker(password) {
  const links = new Set();
  const seen = [];
  const server = net.createServer((s) => {
    links.add(s);
    s.on('error', () => {}).on('close', () => links.delete(s));
    s.on('data', (d) => {
      seen.push(d[0]);
      if (d[0] === 0x10) return s.write(Buffer.from([0x20, 2, 0, d.toString().endsWith(password) ? 0 : 4]));
      if (d[0] !== 0x82) return;
      s.write(Buffer.from([0x90, 3, 0, 1, 0]));
      server.say('家/客厅/温度', '21.5', s);
    });
  });
  server.say = async (topic, value, to) => {
    const t = Buffer.from(topic);
    const body = Buffer.concat([Buffer.from([t.length >> 8, t.length & 255]), t, Buffer.from(value)]);
    const all = Buffer.concat([Buffer.from([0x30, body.length]), body]);
    for (let i = 0; i < all.length; i += 7) for (const s of to ? [to] : links) { s.write(all.subarray(i, i + 7)); await sleep(2); }
  };
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  return Object.assign(server, { links, seen });
}

test('和家里的设备一直连着：新读数立刻显示，断了自己重连，收回权限立刻断开', async (t) => {
  const home = await broker('secret');
  t.after(() => { home.close(); for (const s of home.links) s.destroy(); });
  const id = 'community.home-board';
  await open(`/open/${id}`);
  const f = await frame(`http://community--home-board.localhost:${PORT}`);
  const say = () => f.$eval('#say', (e) => e.textContent);
  const sys = (method, more) => page.evaluate((m, p) => Sys.call(m, p), method, { app_id: id, ...more });
  await until('还没有选定', async () => (await say()).includes('先选定'));
  assert.deepEqual(await sys('app.link_device', { id: 'broker', address: `127.0.0.1:${home.address().port}` }), { linked: true, doubts: [] });
  await until('说明登录失败', async () => (await say()).includes('用户名或密码不对'));

  // 改完设置马上重连。
  await sys('app.set_setting', { key: 'user', value: 'me' });
  await sys('app.set_setting', { key: 'password', value: 'secret' });
  const card = () => f.$$eval('.evui-card', (c) => c.map((x) => [...x.children].map((e) => e.textContent).join('=')));
  await until('第一条读数', async () => String(await card()) === '21.5=家/客厅/温度');
  await home.say('家/客厅/温度', '22');
  await home.say('家/洗衣机', '洗完了');
  await until('新读数', async () => String(await card()) === '22=家/客厅/温度,洗完了=家/洗衣机');

  // 服务器重启，车也换了一次网络。
  for (const s of home.links) s.destroy();
  await until('说明断线', async () => (await say()).includes('自动重连'));
  await until('重连', async () => (await say()).includes('已连接'));
  wire.cut();
  await until('说明断线', async () => (await say()).includes('自动重连'));
  wire.mend();
  await until('重连', async () => (await say()).includes('已连接'));
  assert.equal(home.links.size, 1, '旧的连接没有留下');

  await sys('app.set_grant', { cap: 'devices', grant: 'deny' });
  await until('收回权限后断开', async () => (await say()).includes('收回') && home.links.size === 0);
  const tries = home.seen.length;
  await sleep(1500);
  assert.equal(home.seen.length, tries, '没有允许就不再尝试');
  await sys('app.set_grant', { cap: 'devices', grant: 'while_using' });
  await until('允许后马上恢复', async () => (await say()).includes('已连接'));

  // 标准的 WebSocket：没连上时有原因，应用看不到中间那一步。
  assert.deepEqual(await f.evaluate(() => new Promise((r) => {
    const s = evuios.net.connect('wss://example.com/', { protocols: ['a'] });
    const saw = [];
    for (const k of ['open', 'message', 'error']) s.addEventListener(k, () => saw.push(k));
    s.onclose = (e) => r([s instanceof WebSocket, saw, s.failure.code, e.code]);
  })), [true, ['error'], 'not_declared', 4903]);
  const unexpected = errors.filter((e) => !/WebSocket|ERR_/.test(e));
  assert.deepEqual(unexpected, []);
});

test('点到别的网站的链接、脚本里的跳转都交给 EvuiOS 打开，应用留在原处，占不了整个窗口', async () => {
  await open(`/open/${APP}`);
  const f = await frame();
  await f.evaluate(() => {
    window.mark = 'here';
    window.link = (href, target = '') => { const a = Object.assign(document.createElement('a'), { href, target, textContent: '链接' }); document.body.append(a); a.click(); a.remove(); };
  });
  // 电脑上没有车机那样的独立窗口，所以由外壳先问再打开。
  const asked = async (what) => { await until(what, async () => (await text('.dialog h2')) === '离开 EvuiOS，打开 example.com？'); await press('取消'); };
  for (const [what, act] of [
    ['普通链接', () => link('https://example.com/a')],
    ['新窗口的链接', () => link('https://example.com/b', '_blank')],
    ['想跳出框架的链接', () => link('https://example.com/c', '_top')],
    ['window.open', () => { window.got = window.open('https://example.com/d'); }],
    ['脚本里的跳转', () => { location.href = 'https://example.com/e'; }],
  ]) {
    await f.evaluate(act);
    await asked(what);
    assert.deepEqual([f.url(), await f.evaluate(() => window.mark)], [`${SITE}/`, 'here'], what);
  }
  assert.equal(await f.evaluate(() => window.got), null);
  // 页面里自己放的框和已经处理过的点击，不管。
  await f.evaluate(() => {
    const i = Object.assign(document.createElement('iframe'), { name: 'inside', srcdoc: '<p>原来的</p>' });
    document.body.append(i);
    addEventListener('click', (e) => { if (e.target.dataset?.own) e.preventDefault(); }, true);
    const a = Object.assign(document.createElement('a'), { href: 'https://example.com/f' });
    a.dataset.own = '1';
    document.body.append(a);
    a.click();
  });
  await sleep(300);
  assert.equal(await page.$('.dialog'), null);
  // 绕开这些也跳不走整个窗口：不能让车主以为眼前的是 EvuiOS。
  assert.equal(await f.evaluate(() => { try { top.location.href = 'https://example.com/'; return 'ok'; } catch (e) { return e.name; } }), 'SecurityError');
  assert.equal(new URL(page.url()).pathname, `/open/${APP}`);
  assert.deepEqual(errors.filter((e) => !e.includes('Unsafe attempt to initiate navigation')), []);

  // 没写进清单的打不开，日志里说明原因。
  assert.equal(await f.evaluate(() => evuios.openExternal('https://other.example.net/').catch((e) => e.code)), 'network_blocked');
  // 应用自己的页面没有标签页可开，就在原处打开。
  await f.evaluate(() => link('/second', '_blank'));
  await until('自己的页面', async () => (await frame()).url() === `${SITE}/second`);
});

test('设备上的图片直接放进页面；请求跟着跳转走，说明最后到了哪里', async (t) => {
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
  const home = createServer((q, r) => {
    if (q.url === '/moved') return r.writeHead(302, { Location: '/pic.png' }).end();
    r.writeHead(200, { 'Content-Type': 'image/png', 'Set-Cookie': 'a=1; Path=/' }).end(png);
  });
  await new Promise((r) => home.listen(0, '127.0.0.1', r));
  t.after(() => { home.close(); home.closeAllConnections(); });
  await open(`/open/${APP}`);
  const f = await frame();
  await page.evaluate((id, address) => Sys.call('app.link_device', { app_id: id, id: 'cam', address }), APP, `127.0.0.1:${home.address().port}`);
  const r = await f.evaluate(async () => {
    const image = new Image();
    image.src = await evuios.devices.mediaUrl('cam', '/pic.png');
    await image.decode();
    const about = async (p, init) => { const x = (await evuios.devices.fetch('cam', p, init)).clone(); return [x.status, x.url, x.redirected, (await x.arrayBuffer()).byteLength]; };
    return { width: image.naturalWidth, plain: await about('/pic.png'), moved: await about('/moved'), manual: await about('/moved', { redirect: 'manual' }),
      error: await about('/moved', { redirect: 'error' }).catch((e) => e.name), cookie: (await evuios.devices.fetch('cam', '/x')).headers.get('x-set-cookie') };
  });
  assert.deepEqual(r, { width: 1, plain: [200, '/pic.png', false, png.length], moved: [200, '/pic.png', true, png.length], manual: [302, '/moved', false, 0], error: 'TypeError', cookie: 'a=1; Path=/' });
  assert.deepEqual(errors, []);
});

test('大文件不用整个放进页面：分段读写自己的文件；下载看得到进度，停得下，接得上；表单里能带文件', async (t) => {
  const film = randomBytes(3 << 20);
  const got = [];
  // 没放行时，电影每次只给 1 MB。
  let held = true;
  const nas = createServer(async (q, r) => {
    const body = [];
    for await (const b of q) body.push(b);
    got.push({ url: q.url, range: q.headers.range, type: q.headers['content-type'], body: Buffer.concat(body) });
    // 进度和回答走的是两条路，晚一点回答，“发完了”就一定先到。
    if (q.method === 'POST') return setTimeout(() => r.writeHead(201).end('收到'), 300);
    if (q.url === '/none') return r.writeHead(404).end('没有这部电影');
    const from = Number(/bytes=(\d+)-/.exec(q.headers.range)?.[1] ?? 0);
    r.writeHead(from ? 206 : 200, { ETag: '"1"', 'Content-Length': film.length - from, ...(from && { 'Content-Range': `bytes ${from}-${film.length - 1}/${film.length}` }) });
    if (held) r.write(film.subarray(from, from + (1 << 20))); else r.end(film.subarray(from));
  });
  await new Promise((r) => nas.listen(0, '127.0.0.1', r));
  t.after(() => { nas.close(); nas.closeAllConnections(); });
  await open(`/open/${APP}`);
  const f = await frame();
  await page.evaluate((id, address) => Sys.call('app.link_device', { app_id: id, id: 'cam', address }), APP, `127.0.0.1:${nas.address().port}`);

  assert.deepEqual(await f.evaluate(async () => {
    const big = new Uint8Array(9 << 20).map((_, i) => i * 7 + (i >> 8));
    const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
    const { files } = evuios;
    return {
      written: await files.write('maps/big', big),
      whole: same(await files.read('maps/big'), big),
      part: same(await files.read('maps/big', 5, 3 << 20), big.subarray(5, 5 + (3 << 20))),
      end: same(await files.read('maps/big', 2 << 20), big.subarray(2 << 20)),
      longer: await files.write('maps/big', new Blob(['尾巴']), true),
      url: (await (await fetch(await files.url('maps/big'))).arrayBuffer()).byteLength,
      moved: await files.move('maps', 'old').then(() => files.list()).then((l) => l.files.map((x) => x.path).filter((p) => p.includes('big'))),
      deleted: await files.delete('old').then(() => files.list()).then((l) => l.files.filter((x) => x.path.includes('big')).length),
    };
  }), { written: 9 << 20, whole: true, part: true, end: true, longer: (9 << 20) + 6, url: (9 << 20) + 6, moved: ['old/big'], deleted: 0 });

  got.length = 0;
  const saved = () => f.evaluate(async () => (await evuios.files.list('films/')).files.map((x) => [x.path, x.size]));
  assert.deepEqual(await f.evaluate(async () => {
    const stop = new AbortController();
    let last;
    const onProgress = (have, all) => { last = [have, all]; if (have === 1 << 20) stop.abort(); };
    return [await evuios.devices.download('cam', '/film', 'films/a.mp4', { resume: true, signal: stop.signal, onProgress }).catch((e) => e.name), last];
  }), ['AbortError', [1 << 20, film.length]]);
  assert.deepEqual(await saved(), [['films/a.mp4.part', 1 << 20]]);
  held = false;
  assert.deepEqual(await f.evaluate(async () => {
    const r = await evuios.devices.download('cam', '/film', 'films/a.mp4', { resume: true });
    return [r.size, r.url, r.headers.get('etag')];
  }), [film.length, '/film', '"1"']);
  assert.deepEqual([got.map((x) => x.range), await saved()], [[undefined, 'bytes=1048576-'], [['films/a.mp4', film.length]]]);
  assert.equal(await f.evaluate(() => evuios.devices.download('cam', '/none', 'films/a.mp4').catch((e) => `${e.code} ${e.message}`)), 'network_failed 没有保存，对方回答 404：没有这部电影');

  // 边收边存的最多同时两个，别的调用不用等它们。
  held = true;
  got.length = 0;
  await f.evaluate(() => {
    window.stop = new AbortController();
    window.all = Promise.all([1, 2, 3].map((n) => evuios.devices.download('cam', `/film?${n}`, `films/${n}`, { signal: stop.signal }).catch((e) => e.name)));
  });
  await until('两个都在下载', () => got.length === 2);
  await f.evaluate(() => evuios.storage.set('k', 1));
  await sleep(300);
  assert.equal(got.length, 2);
  assert.deepEqual(await f.evaluate(() => { stop.abort(); return all; }), ['AbortError', 'AbortError', 'AbortError']);
  assert.deepEqual(await saved(), [['films/a.mp4', film.length]]);

  assert.deepEqual(await f.evaluate(async () => {
    // 手机用普通 http 打开的页面没有它。
    Object.defineProperty(crypto, 'randomUUID', { value: undefined });
    const form = evuios.net.form({ '标"题': '你好\r\n', film: { file: 'films/a.mp4', type: 'video/mp4' }, end: { file: 'films/a.mp4', name: '结尾', offset: 3145720 } });
    let gone = [0, 0];
    const r = await evuios.devices.fetch('cam', '/upload', { method: 'POST', ...form, onProgress: (...x) => { gone = x; } });
    return [r.status, await r.text(), gone[0] === gone[1] && gone[0] > 3 * 1024 * 1024];
  }), [201, '收到', true]);
  const { type, body } = got.at(-1);
  const form = await new Response(body, { headers: { 'Content-Type': type } }).formData();
  assert.deepEqual([form.get('标"题'), form.get('film').name, form.get('film').type, form.get('end').name], ['你好\r\n', 'a.mp4', 'video/mp4', '结尾']);
  assert.ok(Buffer.from(await form.get('film').arrayBuffer()).equals(film));
  assert.ok(Buffer.from(await form.get('end').arrayBuffer()).equals(film.subarray(3145720)));

  // 页面关掉也会下完。车主在设置里看得到，也停得下。
  held = true;
  await f.evaluate(() => void evuios.devices.download('cam', '/film?4', 'films/四').catch(() => {}));
  await until('开始下载', () => got.at(-1).url === '/film?4');
  await open(`/settings#app/${APP}`);
  await until('正在保存', async () => (await main('settings')).includes('films/四\n1.0 MB，共 3.0 MB'));
  await (await inner('settings')).evaluate(() => [...document.querySelectorAll('#main button')].find((x) => x.textContent === '停止').click());
  await until('停下了', async () => !(await main('settings')).includes('films/四'));
  assert.deepEqual(errors, []);
});

test('谁在用摄像头总看得见：在顶栏、在屏幕底部，或者在右上角', async () => {
  await car({ gear: 'park', speed_kph: 0 });
  await open(`/open/${APP}`);
  const f = await frame();
  await page.evaluate((id) => Sys.call('app.set_grant', { app_id: id, cap: 'camera.live', grant: 'always' }), APP);
  const said = () => page.evaluate(() => { const e = document.querySelector('#filming'); return e.hidden ? '' : `${getComputedStyle(e).position} ${e.innerText}`; });
  const tag = () => page.$eval(`[data-app="${APP}"] .camera`, (e) => !e.hidden);
  await f.evaluate(() => { window.view = evuios.camera.attach(document.body.appendChild(document.createElement('canvas')), 'front'); });
  await until('顶栏上的标签', tag);
  assert.equal(await said(), '', '顶栏上已经写了');
  assert.equal(await f.evaluate(() => evuios.screen.fill(true)), true);
  await until('占满屏幕时在右上角', async () => (await said()) === 'fixed ● 浏览器测试正在使用摄像头');
  await until('顶栏收完', () => page.evaluate(() => document.elementFromPoint(900, 6)?.className === 'edge'));
  await page.mouse.click(900, 6);
  await until('叫出顶栏后只留标签', () => page.evaluate(() => getComputedStyle(document.querySelector('#filming')).display === 'none'));
  await f.evaluate(() => evuios.screen.fill(false));
  // 顶栏可能还在滑动，不按位置点。
  await page.$eval('[data-app]:not([hidden]) .back', (b) => b.click());
  await until('切走后在屏幕底部', async () => (await said()) === 'static ● 浏览器测试正在使用摄像头');
  await page.click('#filming button');
  await until('点了就去它的设置', async () => (await main('settings')).includes('实时摄像头'));
  await f.evaluate(() => view.stop());
  await until('停下就消失', async () => (await said()) === '' && !(await tag()));
  await page.evaluate((id) => Sys.call('app.set_grant', { app_id: id, cap: 'camera.live', grant: 'ask' }), APP);
  assert.deepEqual(errors, []);
});

test('照办应用自己的要求：只停车用的离开 P 挡就遮住，只锁视频的停下视频；断线时按最后知道的算', async () => {
  await open(`/open/${APP}`);
  const old = await frame();
  const lock = () => page.$eval('[data-app] .lock', (e) => !e.hidden);
  await until('未锁', async () => !(await lock()));
  assert.equal(await old.evaluate(() => evuios.screen.fill(true)), true);
  await car({ gear: 'drive', speed_kph: 40 });
  await until('遮住', lock, 1500);
  assert.deepEqual(await page.evaluate(() => [document.querySelector('[data-app] .host').inert, document.querySelector('.full')]), [true, null], '点不到，也不再占满屏幕');
  const online = () => page.evaluate(() => Sys.car.connected);
  wire.cut();
  await until('断线', async () => !(await online()));
  assert.equal(await lock(), true, '断线不等于停好了');
  wire.mend();
  await until('重新连上', online);
  await car({ gear: 'park', speed_kph: 0 });
  await until('恢复', async () => !(await lock()), 1500);

  const file = join(dir, 'evpkg.json');
  const m = JSON.parse(await readFile(file, 'utf8'));
  m.ui.driving = 'video_park_only';
  m.version = '1.0.1';
  await writeFile(file, JSON.stringify(m));
  const f = await until('更新后自动换成新页面', async () => {
    const x = await frame();
    return (await x.evaluate(() => evuios.app.version)) === '1.0.1' && x;
  });
  const shown = () => f.$eval('#v', (e) => getComputedStyle(e).visibility);
  await until('可以看视频', async () => (await shown()) === 'visible');
  await car({ gear: 'drive', speed_kph: 40 });
  await until('视频停止', async () => (await shown()) === 'hidden', 1500);
  await until('外壳按新规则不再遮住', () => page.$eval('[data-app] .lock', (e) => e.hidden));
  await car({ gear: 'park', speed_kph: 0 });
});

test('全屏盖不住系统弹窗，叫得回顶栏；视频停下时自己退出', async () => {
  await car({ gear: 'park', speed_kph: 0 });
  await open(`/open/${APP}`);
  const f = await frame();
  const go = () => f.evaluate(() => document.querySelector('#v').requestFullscreen().then(() => 'ok', (e) => e.name));
  await until('可以全屏', async () => (await go()) === 'ok');
  const size = () => f.evaluate(() => { const r = document.querySelector('#v').getBoundingClientRect(); return [r.width, r.height, document.fullscreenElement?.id, evuios.screen.full]; });
  await until('占满屏幕', async () => String(await size()) === '1920,1080,v,true');
  assert.match(await page.$eval('.toasts', (e) => e.innerText), /“浏览器测试”占满了屏幕，点屏幕最上面可以显示返回按钮/, '写明是谁占满的');
  // 浏览器自己的全屏会盖住一切，必须没有用上。
  assert.equal(await page.evaluate(() => document.fullscreenElement), null);
  const native = await f.evaluate(() => { const i = document.createElement('iframe'); document.body.append(i); const ok = i.contentDocument.fullscreenEnabled; i.remove(); return ok; });
  assert.equal(native, false, '拿到没有改过的接口也不能全屏');
  await until('停稳', () => page.evaluate(() => Sys.car.parked));
  const shot = f.evaluate(() => evuios.vehicle.command('open_rear_trunk').then((x) => x.outcome, (e) => e.code));
  const top = () => page.evaluate(() => { const b = [...document.querySelectorAll('.dialog button')].at(-1), r = b.getBoundingClientRect(); return document.elementFromPoint(r.x + 5, r.y + 5) === b; });
  await until('弹窗在最上面', top);
  await press('取消');
  assert.equal(await shot, 'cancelled_by_owner');
  await page.mouse.click(900, 6);
  await until('点最上面叫回顶栏', () => page.evaluate(() => document.querySelector('[data-app] .back').getBoundingClientRect().top >= 0));

  await car({ gear: 'drive', speed_kph: 40 });
  await until('不留下一块空白', async () => String((await size()).slice(2)) === ',false', 1500);
  await car({ gear: 'park', speed_kph: 0 });
});

test('直接打开应用网址会回到外壳里', async () => {
  await open('/');
  await page.goto(`${SITE}/`);
  await until('外壳', () => page.url() === `${BASE}/open/${APP}`);
});

test('页面由自带的程序提供：cookie、实时连接照常可用，别的网站碰不到它，停了能在原处启动', async (t) => {
  const site = `http://community--browser-program.localhost:${PORT}`;
  const who = (f) => f.$eval('#who', (e) => e.textContent);
  await open(`/open/${PROGRAM}`);
  const f = await frame(site);
  const before = await until('程序的页面', () => who(f));
  assert.equal(await f.$eval('#who', (e) => getComputedStyle(e).color), 'rgb(1, 2, 3)', '包里有的文件直接给');
  const r = await f.evaluate(async () => {
    document.cookie = 'lang=zh; SameSite=Strict; path=/';
    const heard = (o, n, start) => new Promise((ok, no) => { const all = []; o.onmessage = (e) => { all.push(e.data); if (all.length === n) { o.close(); ok(all); } }; o.onerror = () => no(new Error('连不上')); start?.(o); });
    return {
      app: evuios.app.id, status: await evuios.native.status(),
      hello: await (await fetch('/hello')).json(), visible: document.cookie,
      echo: (await (await fetch('/echo', { method: 'POST', body: 'x'.repeat(3_000_000) })).text()).length,
      events: await heard(new EventSource('/events'), 2),
      socket: await heard(new WebSocket('/ws'), 1, (s) => { s.onopen = () => s.send('你好'); }),
    };
  });
  assert.equal(r.app, PROGRAM);
  assert.equal(r.status.running, true);
  assert.deepEqual(r.hello, { cookie: 'sid=abc; theme=dark; lang=zh', ours: true });
  assert.deepEqual([r.visible, r.echo, r.events, r.socket], ['theme=dark; lang=zh', 3_000_000, ['1', '2'], ['你好']]);

  // 车主在同一个浏览器里打开的别的网站。
  const other = createServer((q, s) => s.setHeader('Content-Type', 'text/html').end('<!doctype html><title>别的网站</title>'));
  await new Promise((ok) => other.listen(0, '127.0.0.1', ok));
  t.after(() => other.close());
  await page.goto(`http://127.0.0.1:${other.address().port}/`);
  const tried = await page.evaluate(async (site) => {
    const asked = [await fetch(`${site}/hit`, { mode: 'no-cors' }), await fetch(`${site}/hit`, { method: 'POST', mode: 'no-cors', body: '1' })];
    await new Promise((ok) => { const i = new Image(); i.onload = i.onerror = ok; i.src = `${site}/hit`; });
    const socket = await new Promise((ok) => { const s = new WebSocket(`${site.replace('http', 'ws')}/ws`); s.onopen = () => ok('连上了'); s.onclose = () => ok('没连上'); });
    return [...asked.map((r) => r.type), socket];
  }, site);
  assert.deepEqual(tried, ['opaque', 'opaque', '没连上'], '问到了 EvuiOS，但没有再往后传');
  await open(`/open/${PROGRAM}`);
  let again = await frame(site);
  assert.deepEqual(await again.evaluate(async () => (await fetch('/seen')).json()), { hits: 0, sockets: 1 });

  await again.evaluate(async () => { await fetch('/quit', { method: 'POST' }); while ((await evuios.native.status()).running) await new Promise((r) => setTimeout(r, 50)); location.reload(); });
  again = await until('说明', async () => { const x = await frame(site); return (await x.$eval('#title', (e) => e.textContent)) === '程序没有在运行' && x; });
  assert.equal(await again.$eval('#go', (e) => e.textContent), '启动');
  await again.click('#go');
  await until('程序的页面回来', async () => { const now = await who(await frame(site)); return now && now !== before; });
});

test('请另一个应用帮忙：只问一次，内容有来有回，也能直接用它的程序；在设置里改成不允许，立刻用不了', async () => {
  await open(`/open/${MUSIC}`);
  const helper = await frame(`http://community--browser-music.localhost:${PORT}`);
  await helper.evaluate(() => { evuios.actions.onRun((action, value, from) => { if (!value?.song) throw new Error('没有写是哪一首'); return { action, from, all: ['夜曲', value.song] }; }); });
  await page.click('[data-app]:not([hidden]) .back');
  await launch('浏览器测试');
  const f = await frame();
  const asked = (what) => until(what, async () => (await text('.dialog h2')) === what);
  const add = (value) => f.evaluate((v) => evuios.actions.run('community.browser-music/add', v).catch((e) => e.message), value);
  const first = add({ song: '晴天' });
  await asked('“浏览器测试”想要让“测试音乐”加入播放列表（内容由应用决定）');
  assert.ok((await text('.dialog')).includes('用“测试音乐”提供的功能都不再问你'));
  await press('始终允许');
  assert.deepEqual(await first, { action: 'add', from: APP, all: ['夜曲', '晴天'] });
  assert.equal(await add({}), '“测试音乐”没能完成：没有写是哪一首');

  const hello = f.evaluate(() => evuios.net.fetch('http://community.browser-program.evuios/hello', { headers: { 'X-EvuiOS-From': 'evui.store' } }).then((r) => r.json(), (e) => e.message));
  await asked('“浏览器测试”想要使用“程序测试”的问候');
  await press('始终允许');
  assert.deepEqual(await hello, { ours: true, from: APP });
  assert.deepEqual(await f.evaluate(async () => ({
    all: (await evuios.actions.list()).map((a) => [a.name, a.grant, a.actions.map((x) => x.name), a.service?.url]).sort(),
    kept: await evuios.net.fetch('http://community.browser-program.evuios/seen').then(() => '', (e) => e.code),
    heard: await new Promise((ok) => { const s = evuios.net.connect('ws://community.browser-program.evuios/ws'); s.onopen = () => s.send('你好'); s.onmessage = (e) => { s.close(); ok(e.data); }; s.onclose = (e) => ok(e.reason); }),
  })), {
    all: [['测试音乐', 'always', ['community.browser-music/add'], null], ['程序测试', 'always', [], 'http://community.browser-program.evuios/']],
    kept: 'network_blocked', heard: '你好',
  });

  const says = async (app, ...parts) => {
    await page.evaluate((s) => Desk.go(s), `/settings#app/${app}`);
    for (const part of parts) await until(part, async () => (await main('settings')).includes(part));
  };
  await says('community.browser-program', '服务，由它自带的程序提供，别的应用第一次用到时问你', '哪些应用用到了它');
  await says(APP, '请哪些应用帮忙');
  await (await inner('settings')).select('select[aria-label="测试音乐"]', 'deny');
  await until('立刻用不了', async () => (await add({ song: '晴天' })) === '车主不让它使用“测试音乐”');
  await says(MUSIC, '动作，别的应用第一次用到时问你');
  await (await inner('settings')).select('select[aria-label="浏览器测试"]', 'always');
  await until('在另一边改也一样', async () => (await add({ song: '晴天' })).from === APP);
  assert.deepEqual(errors, []);
});

test('修改车机系统：先让车主看到改哪些文件，设置里看得到结果；在电脑上不会真的改', async () => {
  const opened = async () => { await open(`/open/${MODULE}`); return frame(`http://community--browser-module.localhost:${PORT}`); };
  let f = await opened();
  const control = (action) => f.evaluate((a) => evuios.module.control(a).catch((e) => e.code), action);
  assert.equal(await control('start'), 'permission_denied');
  await letModule('ask');
  const r = control('start');
  await until('询问', async () => (await text('.dialog')).includes('“模块测试”想要修改车机系统'));
  const asked = await text('.dialog');
  for (const part of ['开发版，没有签名', '/usr/share/evuios-test.txt', '运行 module/start', '恢复原样']) assert.ok(asked.includes(part), asked);
  assert.ok(!asked.includes('往下滑'), asked);
  await press('取消');
  assert.equal(await r, 'cancelled_by_owner');
  // 命令中间写上几十个空行，也看得出后面还有。
  const long = f.evaluate(() => evuios.root.run(`echo ok${'\n'.repeat(60)}echo hidden`).catch((e) => e.code));
  await until('命令的询问', async () => (await text('.dialog')).includes('在框里往下滑'));
  await press('取消');
  assert.equal(await long, 'cancelled_by_owner');

  await open(`/settings#app/${MODULE}`);
  const shows = (what) => until(what, async () => (await main('settings')).includes(what));
  const click = async (label) => { const s = await inner('settings'); await until(`按钮 ${label}`, () => s.evaluate((t) => { const b = [...document.querySelectorAll('#main button')].find((x) => x.textContent === t); b?.click(); return !!b; }, label)); };
  await shows('没有生效');
  await click('再试一次');
  await shows('要先得到你的同意，才能修改车机系统');
  await click('现在决定');
  await press('始终允许');
  await shows('这里不是车机，没有改动系统');
  f = await opened();
  assert.deepEqual(await control('restart'), { on: false, busy: false, waiting: false, reason: '这里不是车机，没有改动系统', files: [], car_table: null });
  await letModule('deny');
  await until('不允许以后', async () => (await f.evaluate(() => evuios.module.status())).reason.includes('没有允许'));
  assert.deepEqual(errors, []);
});

test('平台重启后页面自己恢复', async () => {
  await open(`/open/${APP}`);
  const f = await frame();
  await until('可以看视频', async () => (await f.$eval('#v', (e) => getComputedStyle(e).visibility)) === 'visible');
  await f.evaluate(() => evuios.storage.set('restart', 7));
  await stopServer();
  await until('知道断线了', () => page.evaluate(() => !Sys.car.connected), 3000);
  assert.equal(await f.$eval('#v', (e) => getComputedStyle(e).visibility), 'visible', '断线不等于在行驶');
  await startServer();
  await until('恢复', async () => (await (await frame()).evaluate(() => evuios.storage.get('restart'))) === 7, 20000);
});

test('商店和设置的每一页都能打开', async () => {
  await open('/');
  await until('应用列表', async () => (await main('home')).includes('浏览器测试'));
  await launch('设置');
  // 设置页已经打开时再跳到另一节，和第一次打开走的不是同一条路。
  const pages = { usage: '内存与空间', places: '常去的地方', [`app/${APP}`]: '应用与权限', privacy: '隐私与远程', theme: '外观', sources: '软件源', car: '车辆与系统', log: '使用记录', apps: '应用与权限', about: '高级' };
  for (const [s, title] of Object.entries(pages)) {
    await page.evaluate((s) => Desk.go(`/settings#${s}`), s);
    await until(`设置 ${s}`, async () => {
      const f = await inner('settings');
      return new URL(f.url()).hash === `#${s}` && (await f.$eval('#side [aria-pressed="true"]', (e) => e.textContent)) === title && (await main('settings')).length > 4;
    });
    assert.deepEqual(errors, [], s);
  }
  assert.ok((await main('settings')).includes('开发者模式'));
  await page.evaluate(() => Desk.go('/settings#places'));
  await until('可以保存位置', async () => (await inner('settings')).evaluate(() => { const b = [...document.querySelectorAll('#main button')].find((x) => x.textContent === '设为这里'); b?.click(); return !!b; }));
  await until('家已保存', async () => (await main('settings')).includes('改成这里'));
  await page.evaluate(() => Desk.go('/settings#car'));
  for (const on of [true, false]) {
    await until('暂缓升级的开关', async () => (await inner('settings')).evaluate((on) => { const b = document.querySelector('[aria-label="暂缓系统升级"]'); if (b.checked !== on) b.click(); return b.checked === on; }, on));
    await until(on ? '车收到了' : '车恢复了', async () => (await page.evaluate(() => Sys.call('overview'))).updates_held.on === on);
  }
  await open(`/settings#app/${APP}`);
  await until('应用设置', async () => (await main('settings')).includes('大小'));
  await page.evaluate((app_id) => Sys.call('app.set_grant', { app_id, cap: 'vin', grant: 'deny' }), APP);
  await until('在别处改的授权', async () => (await (await inner('settings')).$eval('select[aria-label="车架号"]', (e) => e.value)) === 'deny');
  await (await inner('settings')).select('select[aria-label="大小"]', 'l');
  await open(`/open/${APP}`);
  await until('设置生效', async () => (await (await frame()).evaluate(() => evuios.settings.get())).size === 'l');
});

test('安装时看得到下载到哪里，可以取消；更新直接装好；手机发来的要在车上确认', async (t) => {
  const at = await mkdtemp(join(tmpdir(), 'evuios-shop-'));
  const [ID, key, dist] = ['community.browser-shop', join(at, 'keys/publisher.secret'), join(at, 'dist')];
  const evpkg = (...args) => promisify(execFile)(EVPKG, args, { env: { ...process.env, TMPDIR: at } });
  const publish = async (version) => {
    await writeFile(join(at, 'app/evpkg.json'), JSON.stringify({ schema: 'evuios-evpkg/v2', app_id: ID, version, name: '商店测试', summary: '只用于自动测试', platform: { api: 1 }, ui: {} }));
    await rm(dist, { recursive: true, force: true });
    await evpkg('pack', join(at, 'app'), '--out', dist, '--key', key);
    await evpkg('repo', dist, '--key', key, '--name', '测试源');
    return join(dist, `${ID}-${version}.evpkg`);
  };
  // 没放行时，应用包只给一半。
  let held = true;
  const web = createServer(async (q, r) => {
    const body = await readFile(join(dist, q.url));
    r.writeHead(200, { 'Content-Length': body.length });
    if (held && q.url.endsWith('.evpkg')) r.write(body.subarray(0, body.length / 2)); else r.end(body);
  });
  await new Promise((r) => web.listen(0, '127.0.0.1', r));
  t.after(async () => { web.close(); web.closeAllConnections(); await rm(at, { recursive: true, force: true }); });
  await mkdir(join(at, 'app/http'), { recursive: true });
  await writeFile(join(at, 'app/http/index.html'), '<!doctype html><title>商店测试</title>');
  await writeFile(join(at, 'app/http/film'), randomBytes(3e6));
  await evpkg('keygen', join(at, 'keys'));
  await publish('1.0.0');

  await open('/');
  let f = await inner('home');
  const said = (where) => f.evaluate((s) => document.querySelector(s)?.innerText ?? '', where);
  const click = (label) => until(`按钮 ${label}`, () => f.evaluate((l) => {
    const b = [...document.querySelectorAll(document.querySelector('.dialog') ? '.dialog button' : '#main button, .toasts button')].find((x) => x.textContent === l && !x.disabled);
    b?.click();
    return !!b;
  }, label));
  const url = `http://127.0.0.1:${web.address().port}/repo.json`;
  await f.evaluate((url) => Sys.call('store.add_source', { url }), url);
  // 首页上的“安装商店”走的就是它。
  const install = () => f.evaluate((id, url) => { installOffer(id, url).catch((e) => toast(e.message, 'warning')); }, ID, url);
  await install();
  await until('下载到一半', async () => /商店测试\s+已下载 1\.4 MB，共 2\.9 MB/.test(await said('.toasts')));
  await click('取消');
  await until('已取消', async () => { const s = await said('.toasts'); return s.includes('已取消下载') && !s.includes('共 2.9 MB'); });
  held = false;
  await install();
  await until('安装说明', async () => (await said('.dialog')).includes('占用 2.9 MB'));
  await click('安装');
  await until('装好了', async () => (await said('.toasts')).includes('已装好“商店测试” 1.0.0'));

  await publish('1.1.0');
  await f.evaluate(() => { location.hash = 'updates'; return Sys.call('store.sync'); });
  await click('更新');
  await until('更新好了', async () => (await said('.toasts')).includes('商店测试已更新到 1.1.0'));
  assert.equal(await said('.dialog'), '', '更新不用确认');

  const packed = await publish('1.2.0');
  const phones = await browser.createBrowserContext();
  try {
    const phone = await phones.newPage();
    await phone.goto(BASE + new URL((await f.evaluate(() => Sys.call('phone.link'))).url).pathname);
    await (await phone.$('[name=f]')).uploadFile(packed);
    await (await phone.$('[name=s]')).uploadFile(`${packed}.sig.json`);
    await phone.$eval('[data-kind=package] button', (b) => b.click());
    await until('手机发完', async () => (await phone.$eval('[data-kind=package] output', (e) => e.textContent)) === '已上传，请在车机屏幕上确认安装');
  } finally { await phones.close(); }
  await until('车上问要不要更新', async () => (await said('.dialog')).includes('更新“商店测试”到 1.2.0？'));
  // 没有决定就离开，首页上还写着。
  await open('/');
  f = await inner('home');
  await until('首页上写着', async () => (await said('#main')).includes('商店测试　可以更新到 1.2.0，等你确认'));
  await click('查看');
  await click('安装');
  await until('装好了', async () => (await said('.toasts')).includes('已装好“商店测试” 1.2.0'));
  await until('不再写着', async () => !(await said('#main')).includes('等你确认'));
  assert.deepEqual(errors.filter((e) => !e.includes('422')), []);
  await f.evaluate(async (app_id, url) => { await Sys.call('app.uninstall', { app_id, delete_data: true }); await Sys.call('store.remove_source', { url }); }, ID, url);
});

test('备份存到手机，再从手机恢复，车上确认后才生效', async () => {
  await open('/settings');
  const go = (s) => page.evaluate((s) => Desk.go(`/settings#${s}`), s);
  const click = async (text) => { const f = await inner('settings'); await until(`按钮 ${text}`, () => f.evaluate((t) => { const b = [...document.querySelectorAll('#main button, .dialog button')].find((x) => x.textContent === t && !x.disabled); b?.click(); return !!b; }, text)); };
  /** 二维码里的内容，和页面收到的是同一份。 */
  const answer = (method, act) => Promise.all([
    page.waitForResponse((r) => r.url().endsWith('/api/v2/system/call') && r.request().postData()?.includes(method)).then(async (r) => (await r.json()).result), act()]).then(([r]) => r);
  const home = async () => (await (await inner('settings')).evaluate(() => Sys.call('place.list'))).places.find((p) => p.id === 'home').set;
  await go('places');
  if (!(await home())) { await click('设为这里'); await until('家已保存', home); }

  await go('backup');
  const made = await answer('backup.make', () => click('备份到手机'));
  const dialog = async () => (await inner('settings')).evaluate(() => document.querySelector('.dialog')?.innerText ?? '');
  await until('恢复码', async () => (await dialog()).includes(made.code));
  const file = join(dir, '..', `evuios-${process.pid}.evbackup`);
  await writeFile(file, Buffer.from(await (await fetch(`${BASE}${made.href}/f/0`)).arrayBuffer()));
  await click('我已保存文件和恢复码');
  await (await inner('settings')).evaluate(() => Sys.call('place.remove', { id: 'home' }));

  const { url } = await answer('backup.receive', () => click('从备份恢复'));
  // 手机：另一个浏览器环境，走同一根网线。
  const phones = await browser.createBrowserContext();
  try {
    const phone = await phones.newPage();
    await phone.setViewport({ width: 390, height: 844 });
    await phone.goto(BASE + new URL(url).pathname);
    const said = () => phone.$eval('#say', (e) => e.textContent);
    await (await phone.$('#f')).uploadFile(file);
    await phone.type('#code', 'AAAAA-AAAAA-AAAAA-AAAAA');
    await phone.click('#go');
    await until('恢复码不对', async () => (await said()).includes('恢复码不对'));
    await phone.$eval('#code', (e) => { e.value = ''; });
    await phone.type('#code', made.code.toLowerCase());
    // 发送途中断一次线。
    wire.cut();
    setTimeout(() => wire.mend(), 700);
    await phone.click('#go');
    await until('手机发完', async () => (await said()).includes('请在车上的屏幕确认'));
  } finally { await phones.close(); await rm(file, { force: true }); }
  await until('车上说明里面有什么', async () => { const t = await dialog(); return t.includes('常去的地方：家') && t.includes('浏览器测试'); });
  assert.equal(await home(), false, '确认之前什么也不改');
  await click('恢复');
  await until('家回来了', home);
  await until('说明收起', async () => (await dialog()) === '');
});
