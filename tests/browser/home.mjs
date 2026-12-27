// 别人做的首页，和官方商店。应用来自一个临时的软件源。
// 运行：npm test，或者只跑它：node --test home.mjs。
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { promisify } from 'node:util';
import puppeteer from 'puppeteer-core';
import { CHROME, EVPKG, click, shoot, start, waiter } from './tools.mjs';

const PORT = 49736;
const BASE = `http://127.0.0.1:${PORT}`;
const [TILES, STORE, NOTES] = ['community.big-tiles', 'evui.store', 'community.notes'];
let at, stop, browser, page, web, held = false;

const site = (id) => page.frames().find((f) => f.url().startsWith(`http://${id.replace('.', '--')}.localhost:${PORT}/`));
/** EvuiOS 自带的首页或设置，在桌面的一个窗格里。 */
const own = (name) => page.frames().find((f) => new URL(f.url()).pathname === `/ui/${name}`);
const text = (of) => of?.evaluate(() => document.body.innerText) ?? '';
const shown = () => page.evaluate(() => [...document.querySelectorAll('.pane')].filter((p) => !p.hidden).sort((a, b) => a.style.order - b.style.order).map((p) => p.dataset.app ?? 'evuios'));
const until = waiter(async () => `${page.url()} ${await shown()}\n${await text(page)}\n${(await Promise.all(page.frames().slice(1).map(async (f) => `== ${f.url()}\n${(await text(f)).slice(0, 600)}`))).join('\n')}`);
const says = (where, what) => until(what, async () => (await text(where())).includes(what));
const press = (label) => until(`系统弹窗里的 ${label}`, () => click(page, label));
/** 点一个页面里的按钮：文字刚好是 `label`，或者以它开头的一行。 */
const tap = (where, label, scope = 'body') => until(`按钮 ${label}`, () => where().evaluate((l, s) => {
  const all = [...document.querySelectorAll(`${s} button, ${s} a`)].filter((x) => x.offsetParent && !x.disabled);
  const b = all.find((x) => x.textContent.trim() === l) ?? all.find((x) => x.innerText.trim().startsWith(l));
  b?.click();
  return !!b;
}, label, scope));
const store = () => site(STORE);
const tiles = () => site(TILES);
const sys = (method, params = {}) => page.evaluate((m, p) => Sys.call(m, p), method, params);
const open = async (path) => { await page.goto('about:blank'); await page.goto(BASE + path); };
/** 点屏幕最上面，再点顶栏里的按钮。 */
const bar = async (label) => {
  await until('顶栏', () => page.evaluate(() => { const e = [...document.querySelectorAll('.pane:not([hidden]) .edge')].find((x) => x.offsetParent); e?.click(); return !!e; }));
  await tap(() => page, label, '.pane:not([hidden]) .bar');
};

const evpkg = (...args) => promisify(execFile)(EVPKG, args, { env: { ...process.env, TMPDIR: at } });
/** 写一个最简单的应用，返回它的文件夹。 */
async function make(app_id, name, version, more) {
  const dir = join(at, app_id);
  await mkdir(join(dir, 'http'), { recursive: true });
  await writeFile(join(dir, 'evpkg.json'), JSON.stringify({ schema: 'evuios-evpkg/v2', app_id, version, name, summary: `${name}，只用于自动测试`, platform: { api: 1 }, ui: {}, ...more }));
  await writeFile(join(dir, 'http/index.html'), `<!doctype html><title>${name}</title><h1>${name} ${version}</h1>`);
  return dir;
}
/** 软件源里现在有哪些应用：[标识, 名字, 版本, 还有什么]。 */
async function publish(apps, withdrawn = []) {
  const [dist, key] = [join(at, 'dist'), join(at, 'keys/publisher.secret')];
  await rm(dist, { recursive: true, force: true });
  for (const [app_id, name, version, more] of apps) {
    const dir = await make(app_id, name, version, more);
    if (app_id.endsWith('large')) await writeFile(join(dir, 'http/film'), randomBytes(3e6));
    await evpkg('pack', dir, '--out', dist, '--key', key);
  }
  await writeFile(join(dist, 'withdrawn.json'), JSON.stringify(withdrawn));
  await evpkg('repo', dist, '--key', key, '--name', '测试源');
}
const LARGE = ['community.large', '大应用', '1.0.0', { category: '工具', permissions: { required: [{ cap: 'vin', reason: '测试用途' }] } }];

before(async () => {
  at = await mkdtemp(join(tmpdir(), 'evuios-home-'));
  const dirs = [await make(NOTES, '备忘', '1.0.0', { permissions: { required: [{ cap: 'notify', reason: '测试' }] } })];
  for (const [from, id] of [['packages', STORE], ['examples', TILES]]) {
    dirs.push(join(at, id));
    await cp(join(import.meta.dirname, '../..', from, id), join(at, id), { recursive: true, filter: (f) => !f.endsWith('.evpkg-dev') });
  }
  await evpkg('keygen', join(at, 'keys'));
  await publish([LARGE, ['community.small', '小应用', '1.0.0', { category: '娱乐' }]]);
  // 没放行时，应用包只给一半。
  web = createServer(async (q, r) => {
    const body = await readFile(join(at, 'dist', q.url)).catch(() => null);
    if (!body) return r.writeHead(404).end();
    r.writeHead(200, { 'Content-Length': body.length });
    if (held && q.url.endsWith('.evpkg')) r.write(body.subarray(0, body.length / 2)); else r.end(body);
  });
  await new Promise((r) => web.listen(0, '127.0.0.1', r));
  stop = await start(EVPKG, ['dev', ...dirs, '--official', '--port', PORT], `${BASE}/`);
  browser = await puppeteer.launch({ executablePath: CHROME, headless: true });
  page = await browser.newPage();
  await page.setViewport({ width: 1920, height: 1080 });
}, { timeout: 120000 });
after(async () => {
  await browser?.close().catch(() => {});
  await stop?.();
  web?.close();
  web?.closeAllConnections();
  if (at) await rm(at, { recursive: true, force: true });
});

test('商店：添加软件源、看详情、下载时能取消、装好、打开、更新', { timeout: 120000 }, async () => {
  await open(`/open/${STORE}`);
  await until('先问一次', async () => (await text(page)).includes('允许“商店”安装应用吗？'));
  await press('始终允许');
  await says(store, '还没有软件源');
  await tap(store, '软件源');
  await store().type('[type=url]', `http://127.0.0.1:${web.address().port}/repo.json`);
  await tap(store, '添加');
  await until('系统问要不要添加', async () => /“商店”想添加一个软件源[\s\S]*repo\.json/.test(await text(page)));
  await press('添加');
  await says(store, '已添加“测试源”，共 2 个应用');
  await tap(store, '发现');
  await says(store, '小应用');
  await shoot(page, 'store');
  // 分类和搜索。
  await tap(store, '娱乐');
  await until('只剩这一类', async () => !(await text(store())).includes('大应用'));
  await store().type('#query', '大应');
  await says(store, '没有找到应用');
  await tap(store, '全部');
  await until('按名字找到', async () => { const t = await text(store()); return t.includes('大应用') && !t.includes('小应用'); });
  await tap(store, '大应用');
  await until('详情', async () => /会申请这些权限\s+车架号\s+隐私\s+用途：测试用途/.test(await text(store())));
  await shoot(page, 'store-details');

  held = true;
  await tap(store, '安装');
  await until('下载到一半', async () => /1\.4 MB，共 2\.9 MB/.test(await text(store())));
  await tap(store, '取消');
  await until('取消了，可以再装', async () => store().evaluate(() => !document.querySelector('.going') && [...document.querySelectorAll('button')].some((b) => b.textContent === '安装')));
  held = false;
  await tap(store, '安装');
  await until('系统的安装说明', async () => /安装“大应用” 1\.0\.0？[\s\S]*占用 2\.9 MB[\s\S]*由“商店”请求安装/.test(await text(page)));
  await shoot(page, 'store-install');
  await press('安装');
  await says(store, '“大应用” 1.0.0 已经装好');
  await tap(store, '打开');
  await press('始终允许');
  await until('打开了', async () => (await shown()).join() === 'community.large' && (await text(site('community.large'))).includes('大应用 1.0.0'));

  await publish([[...LARGE.slice(0, 2), '1.1.0', LARGE[3]], ['community.small', '小应用', '1.0.0', { category: '娱乐' }]]);
  await tap(() => page, '‹ 返回', '.pane:not([hidden]) .bar');
  await page.evaluate((id) => Desk.go(`/open/${id}`), STORE);
  await tap(store, '‹ 返回');
  await tap(store, '更新');
  await tap(store, '检查更新');
  await says(store, '1.0.0 → 1.1.0');
  await tap(store, '更新', '.offer');
  await says(store, '“大应用” 1.1.0 已经装好');
  assert.ok(!(await text(page)).includes('大应用” 1.1.0？'), '更新不用再确认');
  await says(store, '装着的应用都是最新版本');
});

test('首页换成别的应用：打开 EvuiOS 先看到它，从别处返回也回到它，自带的一直都在', { timeout: 120000 }, async () => {
  await open(`/open/${TILES}`);
  await until('先问一次', async () => (await text(page)).includes('允许“大图标首页”查看和打开应用吗？'));
  await press('使用时允许');
  await says(tiles, '商店');
  await tap(tiles, '设为首页');
  await until('系统问要不要', async () => (await text(page)).includes('把“大图标首页”设为首页？'));
  await press('设为首页');
  await until('是首页了', () => tiles().evaluate(() => document.querySelector('#use').hidden));

  await open('/');
  await until('打开就是它', async () => (await shown()).join() === TILES && (await text(tiles())).includes('商店'));
  assert.equal(new URL(page.url()).pathname, '/');
  await shoot(page, 'tiles');
  assert.equal(await page.evaluate(() => getComputedStyle(document.querySelector('.pane:not([hidden]) .bar')).position), 'absolute', '顶栏平时收着');
  await tap(tiles, '商店');
  await until('打开了商店', async () => (await shown()).join() === STORE);
  await tap(() => page, '‹ 返回', '.pane:not([hidden]) .bar');
  await until('回到它', async () => (await shown()).join() === TILES);
  // 它自己不能把自己关掉。
  await tiles().evaluate(() => evuios.exit());

  await bar('EvuiOS 首页');
  await until('自带的首页', async () => (await shown()).join() === 'evuios' && (await text(own('home'))).includes('‹ 大图标首页'));
  await tap(() => own('home'), '‹ 大图标首页');
  await until('再回到它', async () => (await shown()).join() === TILES);
  await bar('设置');
  await until('设置', async () => (await shown()).join() === 'evuios' && (await text(own('settings'))).includes('应用与权限'));
  await tap(() => own('settings'), '‹ 返回');
  await until('从设置回来', async () => (await shown()).join() === TILES);

  // 分屏：别的应用旁边是它，它自己旁边是自带的。
  await tap(tiles, '商店');
  await until('商店', async () => (await shown()).join() === STORE);
  await tap(() => page, '分屏', '.pane:not([hidden]) .bar');
  await until('旁边是它', async () => (await shown()).join() === `${STORE},${TILES}`);
  await bar('占满');
  await until('只剩它', async () => (await shown()).join() === TILES);
  await bar('分屏');
  await until('旁边是自带的', async () => (await shown()).join() === `${TILES},evuios`);
  await bar('占满');

  // 有事等着车主时，屏幕底部说一声。
  await tap(tiles, '备忘');
  await until('打开了备忘', async () => (await shown()).join() === NOTES && (await site(NOTES).evaluate(() => !!window.evuios)));
  await site(NOTES).evaluate(() => evuios.notify('该换空调滤芯了'));
  await tap(() => page, '‹ 返回', '.pane:not([hidden]) .bar');
  await until('底部写着', () => page.evaluate(() => { const t = document.querySelector('#todo'); return !t.hidden && t.innerText.includes('该换空调滤芯了'); }));
  await shoot(page, 'tiles-todo');
  await page.click('#see');
  await until('到自带首页看', async () => (await shown()).join() === 'evuios' && (await text(own('home'))).includes('该换空调滤芯了'));
  await tap(() => own('home'), '知道了');
  await tap(() => own('home'), '‹ 大图标首页');
  await until('不再写着', () => page.evaluate(() => document.querySelector('#todo').hidden));
});

test('首页打不开时用自带的，可以再试，也可以换回来', { timeout: 120000 }, async () => {
  await open('/');
  await until('打开就是它', async () => (await shown()).join() === TILES && (await text(tiles())).includes('商店'));
  // 它一直重新加载自己。
  for (let i = 0; i < 6 && tiles(); i++) {
    await tiles().evaluate(() => parent.postMessage({ type: 'evuios:reload', path: '/' }, '*')).catch(() => {});
    await new Promise((r) => setTimeout(r, 400));
  }
  await until('换成自带的，说明原因', async () => (await shown()).join() === 'evuios' && (await text(own('home'))).includes('你选的首页“大图标首页”没有正常打开：它反复出错'));
  await shoot(page, 'home-stuck');
  await tap(() => own('home'), '再试一次');
  await until('又是它', async () => (await shown()).join() === TILES && (await text(tiles())).includes('商店'));
  // 卸载以后也还有首页。
  await sys('app.uninstall', { app_id: TILES, delete_data: false });
  await until('自带的首页，不再说它打不开', async () => { const t = await text(own('home')); return (await shown()).join() === 'evuios' && t.includes('商店') && !t.includes('没有正常打开'); });
});
