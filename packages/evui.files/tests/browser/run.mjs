// 用真的浏览器把应用走一遍：EvuiOS 是真的，车机版程序是真的，只有车是假的。
//   npm install && node run.mjs [名字里的一段]
// 要有 Docker 和 Chrome（不在平常的位置时写 CHROME=…），先在仓库最外层运行一次 cargo build -p evpkg-cli。
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import puppeteer from 'puppeteer-core';
import { IMAGE } from '../car.mjs';
import { remote } from './remote.mjs';

const PORT = 49650, PROGRAM = 49624, PASSCODE = '2468', D = '/mnt/usb/走查';
const pkg = join(import.meta.dirname, '../..'), only = process.argv[2] ?? '';
const EVPKG = process.env.EVPKG ?? join(pkg, '../../target/debug/evpkg');
const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const run = promisify(execFile), wait = (ms) => new Promise((r) => setTimeout(r, ms));

/** 一直试到成。 */
async function until(what, fn, ms = 8000) {
  let last;
  for (const end = Date.now() + ms; Date.now() < end; await wait(30)) { try { const v = await fn(); if (v) return v; } catch (e) { last = e; } }
  throw new Error(`没有等到${what}${last ? `：${last.message}` : ''}`);
}
/** 在假车机里执行，返回它说的话。 */
const sh = async (cmd, ...more) => (await run('docker', ['exec', ...more, `evui-files-car-${PROGRAM}`, 'bash', '-c', cmd], { maxBuffer: 1 << 26 }).catch((e) => { throw new Error(`${cmd.slice(0, 60)}… 没有做成：${e.stderr}`); })).stdout.trimEnd();
/** 在假车机里挂上、卸下磁盘。它自己没有这个权限，从旁边进去做。 */
const mount = (cmd) => run('docker', ['run', '--rm', '--privileged', '--network', 'none', '--platform', 'linux/amd64', '--pid', `container:evui-files-car-${PROGRAM}`, IMAGE, 'nsenter', '-t', '1', '-m', 'bash', '-c', cmd]).catch((e) => { throw new Error(e.stderr); });
const has = (what, cmd, want) => until(what, async () => (await sh(cmd)) === want);

// ---------------------------------------------------------------- 眼睛和手

/** 在页面里找看得见的：选择器、正好是这几个字的，或者 `{ row }` 那一行的“更多”。 */
function look(w) {
  const seen = (x) => x && x.getClientRects().length && getComputedStyle(x).visibility !== 'hidden';
  // 有菜单或者弹窗时先在那里面找。
  const top = [...document.querySelectorAll('.for-menu, .for-dialog')].at(-1);
  let e;
  if (w.row) e = [...document.querySelectorAll('.row')].find((r) => r.querySelector('b').textContent === w.row)?.querySelector('.more');
  else if (/^[.#[]/.test(w)) e = [...document.querySelectorAll(w)].find(seen);
  else {
    for (const from of [top, document].filter(Boolean)) {
      const all = [...from.querySelectorAll('button, b, span, small, h1, h2, p, input, a')].filter(seen);
      // 菜单里有的后面还跟着一句说明。
      e ??= all.findLast((x) => x.textContent.trim() === w || x.getAttribute('aria-label') === w) ?? all.findLast((x) => x.matches('button') && x.textContent.trim().startsWith(w));
    }
  }
  if (!seen(e)) return null;
  e.scrollIntoViewIfNeeded?.();
  return e;
}
/** 没有被别的东西盖住，也没有在动。 */
function free(x) {
  const r = x.getBoundingClientRect(), t = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
  return !x.disabled && !!t && (x.contains(t) || t.contains(x));
}
function hands(page, at, touch) {
  const me = { page, errors: [] };
  page.on('pageerror', (e) => me.errors.push(e.stack ?? String(e)));
  // 改到一半要离开时浏览器问的那一句。
  page.on('dialog', (d) => d.accept());
  page.on('console', (m) => { if (m.type() === 'error') me.errors.push(m.text()); });
  /** 应用的页面。刷新以后是新的一个。 */
  me.app = () => until('应用的页面', async () => { const f = page.frames().find((x) => x !== page.mainFrame() && /evui--files|\/app\//.test(x.url())); return f && await f.$('.row, .empty, .say') && f; }, 15000);
  me.open = (path = '/open/evui.files') => page.goto(at + path);
  me.go = async (p) => {
    const f = await me.app();
    await until('后台程序连上', () => f.evaluate(() => document.getElementById('stop').hidden && document.querySelector('.crumb')));
    assert.ok(await f.evaluate(async (p) => (await import(new URL('files.js', document.baseURI))).go(p), p), `打不开 ${p}`);
  };
  me.see = (what, ms) => until(`“${what.row ?? what}”出现`, async () => (await (await me.app()).evaluateHandle(look, what)).asElement(), ms);
  me.gone = (what, ms) => until(`“${what.row ?? what}”消失`, async () => !(await (await me.app()).evaluateHandle(look, what)).asElement(), ms);
  me.tap = (what) => until(`能点的“${what.row ?? what}”`, async () => {
    const e = (await (await me.app()).evaluateHandle(look, what)).asElement();
    if (!e || !await e.evaluate(free)) return false;
    // 系统的弹窗和右下角的提醒在应用外面，也不能盖着它。
    const at = await e.boundingBox();
    if (!at || await page.evaluate((x, y) => !!document.elementFromPoint(x, y)?.closest('.veil, .notice'), at.x + at.width / 2, at.y + at.height / 2)) return false;
    const inList = await e.evaluate((x) => { const l = x.closest('.list'); window.landed = false; l?.addEventListener('pointerdown', () => { window.landed = true; }, { once: true }); return !!l; });
    await (touch ? e.tap() : e.click());
    // 列表刚动过，这一下不算数，和人一样再点一次。
    return !inList || await e.evaluate(() => window.landed).catch(() => true);
  }, 12000);
  me.names = async () => (await me.app()).$$eval('.row b', (l) => l.map((b) => b.textContent));
  me.listed = (name) => until(`列表里有“${name}”`, async () => (await me.names()).includes(name));
  me.text = async (s) => (await me.app()).$eval(s, (e) => e.innerText);
  /** 正在看的那个终端里的字。 */
  me.screen = async () => (await me.app()).$eval('.screen:not([hidden]) .xterm-rows', (e) => [...e.children].map((r) => r.textContent.replaceAll('\u00a0', ' ').trimEnd()).join('\n').trimEnd());
  me.says = (re, ms) => until(`终端里有 ${re}`, async () => re.test(await me.screen()), ms).catch(async (e) => { throw new Error(`${e.message}\n${await me.screen()}`); });
  /** EvuiOS 弹出的选择。 */
  me.choose = (label) => until(`可以选的“${label}”`, () => page.evaluate((l) => { const b = [...document.querySelectorAll('.dialog .places button')].find((x) => x.innerText.includes(l) && !x.disabled); b?.click(); return !!b; }, label));
  me.press = (label) => until(`系统弹窗里的“${label}”`, () => page.evaluate((l) => { const b = [...document.querySelectorAll('.dialog button')].find((x) => x.textContent.trim() === l && !x.disabled); b?.click(); return !!b; }, label));
  me.sys = (method, params) => page.evaluate((m, p) => Sys.call(m, p), method, params);
  return me;
}

// ---------------------------------------------------------------- 起来

const dir = mkdtempSync(join(tmpdir(), 'evui-files-browser-')), mine = join(dir, 'evui.files'), other = join(dir, 'community.files-test');
for (const f of ['http', 'native', 'icon.svg', 'tests/car']) cpSync(join(pkg, f), join(mine, f), { recursive: true });
writeFileSync(join(mine, 'evpkg.json'), readFileSync(join(pkg, 'evpkg.json'), 'utf8').replace(/"port": \d+/, `"port": ${PROGRAM}`));
mkdirSync(join(other, 'http'), { recursive: true });
writeFileSync(join(other, 'evpkg.json'), JSON.stringify({ schema: 'evuios-evpkg/v2', app_id: 'community.files-test', version: '1.0.0', name: '别的应用', summary: '只用于自动测试', platform: { api: 1 }, ui: { entry: 'index.html' } }));
writeFileSync(join(other, 'http/index.html'), '<!doctype html><meta charset="utf-8"><title>别的应用</title><p>在这里</p>');

let log = '';
const evuios = spawn(EVPKG, ['dev', mine, other, '--program', join(mine, 'tests/car/run.sh'), '--port', String(PORT), '--official'], { stdio: ['ignore', 'pipe', 'pipe'] });
for (const s of [evuios.stdout, evuios.stderr]) s.on('data', (d) => { log += d; });

/** 浏览器和 EvuiOS 之间的“网线”，可以拔掉，也可以没有声音：车机睡着时就是这样，连着，可是什么也不来。 */
const links = new Set();
let cut = false, asleep = false;
const wire = net.createServer((a) => {
  if (cut) return a.destroy();
  if (asleep) return links.add(a.on('error', () => {}).on('close', () => links.delete(a)));
  const b = net.connect(PORT, '127.0.0.1');
  a.sleep = () => { a.unpipe(b); b.unpipe(a); };
  links.add(a);
  a.pipe(b).pipe(a);
  for (const [x, y] of [[a, b], [b, a]]) x.on('error', () => y.destroy()).on('close', () => { y.destroy(); links.delete(a); });
});
await new Promise((r) => wire.listen(0, '127.0.0.1', r));

const launch = (...args) => puppeteer.launch({ executablePath: CHROME, headless: true, handleSIGINT: false, handleSIGTERM: false, args: ['--autoplay-policy=no-user-gesture-required', ...args] });
const [one, two] = await Promise.all([
  launch(`--host-resolver-rules=MAP *:${PORT} 127.0.0.1:${wire.address().port}`),
  // 远程打开时应用在另一个进程里，触摸的模拟传不过去，所以让它们在一起。
  launch('--disable-site-isolation-trials', '--disable-features=IsolateOrigins,site-per-process,IsolateSandboxedIframes'),
]);
const c = hands((await one.pages())[0], `http://127.0.0.1:${PORT}`);
await c.page.setViewport({ width: 1920, height: 1040 });
const far = await remote(PORT);
const p = hands((await two.pages())[0], `http://127.0.0.1:${far.port}`, true);
await p.page.setViewport({ width: 390, height: 844, hasTouch: true, isMobile: true });

/** 每一项开始前都是同样的东西。 */
const fresh = () => sh(`rm -rf ${D} /mnt/usb/.evuios-trash && mkdir -p ${D}/目标 ${D}/里面 && cd ${D} && cp '/mnt/usb/照片/2026 国庆/海边日落.jpg' 1.jpg && cp '/mnt/usb/照片/2026 国庆/雪山.jpg' 2.jpg && cp '/mnt/usb/音乐/路上听/示例曲子 1.mp3' 3.mp3 && cp /mnt/usb/TeslaCam/SavedClips/2026-12-24_08-05-40/2026-12-24_08-04-07-front.mp4 4.mp4 && cp /mnt/usb/文档/照片备份.tar.gz 5.tar.gz && printf '第一行\\n第二行\\n' > 备忘.txt && printf '停在负二层\\n' | iconv -f UTF-8 -t GB18030 > 老的.txt && seq 1 5 > 里面/数字.txt`);
const NAMES = ['里面', '目标', '1.jpg', '2.jpg', '3.mp3', '4.mp4', '5.tar.gz', '备忘.txt', '老的.txt'];

const all = {
  async 第一次打开先问车主() {
    await c.open();
    await c.press('始终允许');
    // 第一次要现做一盘样例，久一点。
    await c.see('.row', 180000);
    await c.gone('#stop');
  },

  async 打开就看到U盘() {
    await c.open();
    await c.tap('走查');
    await until('列表', async () => String(await c.names()) === String(NAMES));
    assert.equal(await c.text('.crumbs'), 'U 盘\n›\n走查');
  },

  async 图片声音视频文字和压缩包() {
    const f = await c.app();
    await c.tap('1.jpg');
    await until('图片画出来', () => f.$eval('.whole img', (i) => i.naturalWidth > 0));
    await c.tap('下一个');
    await until('下一张', async () => (await c.text('.look .title b')) === '2.jpg' && await f.$eval('.whole img', (i) => i.naturalWidth > 0));
    await c.tap('3.mp3');
    await until('声音', () => f.$eval('.look audio', (a) => a.duration > 1));
    await c.tap('4.mp4');
    await until('视频放起来', () => f.$eval('.look video', async (v) => { if (v.paused) await v.play(); return v.videoWidth > 0 && v.currentTime > 0.1; }));
    await c.tap('5.tar.gz');
    await until('压缩包里的', () => f.$$eval('.inside > div', (l) => l.length > 2));
    await c.tap('备忘.txt');
    await until('文字', async () => (await c.text('.look pre')) === '第一行\n第二行\n');
    await c.tap('老的.txt');
    await until('老的编码也认得', async () => (await c.text('.look pre')) === '停在负二层\n');
    await c.tap('关闭');
    await c.gone('.look');
  },

  async 复制移动改名和压缩() {
    const many = async (...names) => { await c.tap('.browse > .bar > .tool[aria-label="更多"]'); await c.tap('选择'); for (const n of names) await c.tap(n); };
    await many('备忘.txt', '老的.txt');
    await c.see('已选 2 项');
    await c.tap('复制');
    await c.go(`${D}/目标`);
    await c.tap('放到这里');
    await has('两个都复制了', `ls ${D}/目标`, '备忘.txt\n老的.txt');
    await c.go(D);
    await many('备忘.txt', '老的.txt');
    await c.tap('复制');
    await c.go(`${D}/目标`);
    await c.tap('放到这里');
    await c.see('有 2 个同名的');
    await c.tap('都留着');
    await has('又多了两个', `ls ${D}/目标 | wc -l`, '4');
    await c.go(D);
    await c.tap({ row: '1.jpg' });
    await c.tap('改名');
    await c.see('.dialog input');
    await c.page.keyboard.type('日落');
    await c.page.keyboard.press('Enter');
    await c.listed('日落.jpg');
    await c.tap({ row: '里面' });
    await c.tap('压缩成 zip');
    await c.listed('里面.zip');
    await c.tap({ row: '里面.zip' });
    await c.tap('解压到这里');
    await has('解压出来', `cat '${D}/里面 (2)/数字.txt'`, '1\n2\n3\n4\n5');
    await c.tap({ row: '2.jpg' });
    await c.tap('移动到…');
    await c.go(`${D}/里面`);
    await c.tap('放到这里');
    await has('移过去了', `ls ${D}/里面 && ls ${D} | grep -c 2.jpg || true`, '2.jpg\n数字.txt\n0');
  },

  async 一直在变的文件夹也点得中() {
    await sh(`cd ${D} && for i in $(seq 250); do date +%N > 一直在变.txt; sleep 0.02; done > /dev/null 2>&1 &`);
    await c.listed('一直在变.txt');
    const f = await c.app();
    for (const name of ['1.jpg', '备忘.txt', '2.jpg', '老的.txt']) {
      const r = await (await f.evaluateHandle((n) => [...document.querySelectorAll('.row b')].find((b) => b.textContent === n), name)).asElement().boundingBox();
      await c.page.mouse.move(r.x + 9, r.y + 9);
      await c.page.mouse.down();
      await wait(250);
      await c.page.mouse.up();
      await until(`按一下就打开 ${name}`, async () => (await c.text('.look .title b')) === name, 1500);
    }
    await c.tap('关闭');
  },

  async 列表刚动过时不会点到别的() {
    const f = await c.app(), at = async (name) => (await (await f.evaluateHandle((n) => [...document.querySelectorAll('.row')].find((r) => r.querySelector('b').textContent === n), name)).asElement().boundingBox());
    const r = await at('1.jpg'), press = async () => { await c.page.mouse.down(); await c.page.mouse.up(); };
    // 对准了 1.jpg，手指落下以前上面插进来一个，这里换成了它。
    await c.page.mouse.move(r.x + 200, r.y + r.height / 2);
    await sh(`mkdir ${D}/中间`);
    await c.listed('中间');
    await press();
    await wait(300);
    assert.equal(await c.text('.crumbs'), 'U 盘\n›\n走查');
    assert.equal((await at('1.jpg')).y, r.y + r.height);
    // 看清楚了再点，就是现在的这一个。
    await wait(300);
    await press();
    await until('打开了', async () => (await c.text('.crumbs')).endsWith('中间'));
    // 点文件夹时多点了一下，不会接着打开里面的。
    await c.go(D);
    await wait(500);
    const to = await at('里面');
    await sh(`mkdir -p ${D}/里面/更里面`);
    await c.page.mouse.move(to.x + 200, to.y + to.height / 2);
    await press();
    await until('进去了', async () => (await c.text('.crumbs')).endsWith('里面'));
    await press();
    await wait(300);
    assert.equal(await c.text('.crumbs'), 'U 盘\n›\n走查\n›\n里面');
  },

  async 删掉又重新建的文件夹() {
    await c.go(`${D}/目标`);
    await sh(`rm -rf ${D}/目标 && mkdir ${D}/目标`);
    await wait(600);
    await sh(`echo > ${D}/目标/新的.txt`);
    await c.listed('新的.txt');
  },

  async 删除撤销和回收站() {
    await c.tap({ row: '备忘.txt' });
    await c.tap('删除');
    await c.see('“备忘.txt”已放进回收站');
    await has('没有了', `ls ${D} | grep -c 备忘 || true`, '0');
    await c.tap('撤销');
    await c.listed('备忘.txt');
    await c.tap({ row: '3.mp3' });
    await c.tap('删除');
    await c.see('“3.mp3”已放进回收站');
    await c.tap('回收站');
    await until('打开回收站', async () => (await c.text('.crumbs')) === '回收站');
    await c.listed('3.mp3');
    assert.match(await c.text('.row'), /原来在 .*走查/);
    await c.tap({ row: '3.mp3' });
    await c.tap('彻底删除');
    await c.tap('.dialog .evui-btn-danger');
    await until('真的没有了', async () => !(await c.names()).includes('3.mp3'));
    await c.tap('后退');
    await c.listed('备忘.txt');
  },

  async 改文字() {
    await c.tap('备忘.txt');
    await c.tap('编辑');
    await c.tap('.editor textarea');
    await c.page.keyboard.down('Control');
    await c.page.keyboard.press('End');
    await c.page.keyboard.up('Control');
    await c.page.keyboard.type('第三行');
    await c.see('改过了，还没有保存');
    await c.tap('保存');
    await has('存进去了', `cat ${D}/备忘.txt`, '第一行\n第二行\n第三行');
    await c.tap('改回去');
    await has('改回去了', `cat ${D}/备忘.txt`, '第一行\n第二行');
    await c.page.keyboard.type('我的');
    await sh(`echo 别人的 >> ${D}/备忘.txt`);
    await c.tap('保存');
    await c.see('这个文件被改过了');
    await c.tap('用我的替换');
    await has('用我的', `grep -c 我的 ${D}/备忘.txt; grep -c 别人的 ${D}/备忘.txt || true`, '1\n0');
    await c.page.keyboard.type('不要的');
    await c.tap('完成');
    await c.tap('不保存');
    await c.gone('.editor');
    assert.equal(await sh(`grep -c 不要的 ${D}/备忘.txt || true`), '0');
    await c.tap('关闭');
  },

  async 查找和算大小() {
    await c.tap('.browse > .bar > .tool[aria-label="查找"]');
    await c.page.keyboard.type('数字');
    await c.see('找到 1 个');
    await c.tap({ row: '数字.txt' });
    await c.tap('打开所在的文件夹');
    await until('到了那里', async () => (await c.text('.crumbs')).endsWith('里面'));
    await c.tap('后退');
    await c.tap('.browse > .bar > .tool[aria-label="更多"]');
    await c.tap('算一下每个文件夹多大');
    await until('大的在前', async () => String((await c.names()).slice(0, 2)) === '3.mp3,4.mp4');
    await until('文件夹有多大', () => c.app().then((f) => f.$$eval('.row', (l) => /10 B/.test(l.find((r) => r.textContent.includes('里面')).innerText))));
    await c.tap('名称');
    await until('按名称', async () => (await c.names())[0] === '里面');
  },

  async 自带的键盘() {
    const keys = async (...list) => { for (const k of list) await c.tap(`.key[aria-label=${JSON.stringify(k)}]`); };
    await c.tap('终端');
    await c.says(/走查# $|走查#$/);
    await keys('e', 'c', 'h', 'o', '空格', 'h', 'i', '回车');
    await c.says(/\nhi\n/);
    await keys('e', 'c', 'h', 'o', '空格', 'Shift', 'a', 'b', '回车');
    await c.says(/\nAb\n/);
    await keys('e', 'c', 'h', 'o', '空格', 'Shift', 'Shift', 'a', 'b', '1', 'Shift', 'c', '回车');
    await c.says(/\nAB!c\n|event not found/);
    await keys('s', 'l', 'e', 'e', 'p', '空格', '9', '9', '回车');
    await c.see('sleep');
    await keys('Ctrl', 'c');
    await c.gone('sleep');
    await c.says(/\^C/);
    await keys('up');
    await c.says(/# sleep 99$/);
    await c.tap('删掉整行');
    await c.says(/#$/);
    await keys('l', 's', '空格', '/', 'm', 'n', 't', '/', 'u', 'Tab');
    await c.says(/# ls \/mnt\/usb\/$/);
    const back = (await (await c.app()).$('.key[aria-label="back"]'));
    const r = await back.boundingBox();
    await c.page.mouse.move(r.x + r.width / 2, r.y + r.height / 2);
    await c.page.mouse.down();
    await c.says(/# ls$/);
    await c.page.mouse.up();
    await c.tap('删掉整行');
    await c.tap('.key[aria-label="hide"]');
    await c.gone('#keys');
    await c.tap('键盘');
    await c.see('#keys');
  },

  async 实体键盘和常用命令() {
    await c.tap('.screen');
    await c.page.keyboard.type('cd /tmp && echo real');
    await c.page.keyboard.press('Enter');
    await c.says(/\nreal\n/);
    await until('标签写着在哪', async () => (await c.text('.tab.is-on span')) === 'tmp');
    await c.tap('常用命令');
    await c.tap('内存还剩多少');
    await c.says(/# free -h$/);
    assert.doesNotMatch(await c.screen(), /Mem:/);
    await c.page.keyboard.press('Enter');
    await c.says(/Mem:/);
    await c.tap('新开一个终端');
    await until('两个', () => c.app().then((f) => f.$$eval('.tab', (l) => l.length === 2)));
    await c.says(/走查#$/);
    await c.page.keyboard.type('exit');
    await c.page.keyboard.press('Enter');
    await until('剩一个', () => c.app().then((f) => f.$$eval('.tab', (l) => l.length === 1)));
    await c.says(/Mem:/);
  },

  async 并排拖动和变窄() {
    await c.tap('并排');
    await c.see('#split');
    const f = await c.app(), wide = () => f.$eval('#files', (e) => e.offsetWidth), was = await wide();
    const r = await (await f.$('#split')).boundingBox(), y = r.y + r.height / 2;
    await c.page.mouse.move(r.x + 7, y);
    await c.page.mouse.down();
    await c.page.mouse.move(r.x - 200, y, { steps: 4 });
    await c.page.mouse.up();
    assert.ok(Math.abs(was - await wide() - 207) < 12, `${was} → ${await wide()}`);
    assert.equal(await f.$eval('body', (b) => b.className), '');
    await c.page.setViewport({ width: 960, height: 1040 });
    await until('切换单独一排', () => f.$eval('body', (b) => b.className === 'is-tight'));
    // 工具条上的一个也不能被挤出去。
    assert.deepEqual(await f.$$eval('.browse > .bar > .tool', (l) => { const e = document.querySelector('.browse').getBoundingClientRect(); return l.filter((b) => b.getClientRects().length && b.getBoundingClientRect().right > e.right).map((b) => b.ariaLabel); }), []);
    await c.page.setViewport({ width: 820, height: 1040 });
    await c.gone('并排');
    await c.page.setViewport({ width: 1920, height: 1040 });
    await c.see('并排');
    await until('还是并排', () => f.$eval('#main', (m) => m.dataset.mode === 'both'));
    await wait(500);
    await c.page.reload();
    await until('刷新后一样宽', async () => Math.abs(await (await c.app()).$eval('#files', (e) => e.offsetWidth) - (was - 207)) < 12);
    await c.tap('文件');
  },

  async U盘拔掉再插上() {
    await c.go(D);
    await mount('mkdir -p /tmp/usb && mount --bind /mnt/usb /tmp/usb && umount -l /mnt/usb');
    await c.see('没有插上');
    await until('离开了 U 盘', async () => !(await c.text('.crumbs')).includes('走查'));
    await mount('mount --bind /tmp/usb /mnt/usb && umount /tmp/usb');
    await c.gone('没有插上');
    await c.go(D);
  },

  async 别的应用来要一个文件() {
    await c.open('/open/community.files-test');
    const f = await until('别的应用', () => c.page.frames().find((x) => x.url().includes('community--files-test')));
    await until('SDK', () => f.evaluate(() => !!window.evuios?.share));
    const got = f.evaluate(() => evuios.share.ask({ types: ['text/*'], title: '一段文字' }).then(async (x) => [x.type, x.from.name, x.file.name, await (await fetch(x.file.url)).text()], (e) => e.message));
    await c.choose('文件和终端');
    // 上次开着终端也一样，这时只要文件这一半。
    await until('只有文件', () => c.app().then((f) => f.$eval('#main', (m) => m.dataset.mode === 'files')));
    await c.go(D);
    await c.tap('老的.txt');
    await c.see('选这个');
    await c.tap('1.jpg');
    await until('类型不对的不能选', async () => (await c.text('.look .title b')) === '1.jpg');
    await c.gone('选这个');
    await c.tap('备忘.txt');
    await c.tap('选这个');
    assert.deepEqual(await got, ['text/plain', '文件和终端', '备忘.txt', '第一行\n第二行\n']);
  },

  async 别的应用交来一样东西() {
    await c.open('/open/community.files-test');
    const f = await until('别的应用', () => c.page.frames().find((x) => x.url().includes('community--files-test')));
    await until('SDK', () => f.evaluate(() => !!window.evuios?.share));
    f.evaluate(async () => {
      await evuios.files.write('清单.csv', new Blob(['a,b\n1,2\n']));
      await evuios.share.send({ type: 'text/csv', title: '清单', path: '清单.csv' });
    }).catch(() => {});
    await c.choose('文件和终端');
    await c.go(`${D}/目标`);
    await c.see('存下“清单.csv”');
    await c.tap('放到这里');
    await has('存下来了', `cat ${D}/目标/清单.csv`, 'a,b\n1,2');
  },

  async 从手机放进来和发到手机() {
    await c.open();
    await c.go(`${D}/目标`);
    await c.page.evaluate(() => Sys.on('share.phone', (s) => { window.link = s.url; }));
    await c.tap('新建');
    await c.tap('从手机放进来');
    await c.choose('手机');
    const link = new URL(await until('手机要打开的地址', () => c.page.evaluate(() => window.link)));
    const photo = join(dir, '猫 1.png');
    writeFileSync(photo, Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64'));
    await p.page.goto(`http://127.0.0.1:${PORT}${link.pathname}`);
    await (await p.page.$('#f')).uploadFile(photo);
    await has('放进来了', `stat -c %s '${D}/目标/猫 1.png'`, '70');
    await c.listed('猫 1.png');
    await c.tap({ row: '猫 1.png' });
    await c.tap('发到手机或其他应用');
    await until('二维码', () => c.page.evaluate(() => { const b = [...document.querySelectorAll('.dialog .places button')].find((x) => x.innerText.includes('手机')); b?.click(); return !!document.querySelector('.dialog .qr svg'); }));
    await c.press('完成');
    // 手机上打开的是系统自己的页面。
    p.errors.length = 0;
  },

  async 从手机上打开() {
    await c.sys('privacy.configure', { current_passcode: null, new_passcode: PASSCODE, policy: null, remote_access: null });
    await p.open();
    await until('密码', () => p.page.evaluate(() => document.body.innerText.includes('输入隐私密码')));
    for (const k of [...PASSCODE, '解锁']) await p.page.evaluate((k) => [...document.querySelectorAll('button')].find((b) => b.textContent.trim() === k).click(), k);
    await p.go(`${D}/目标`);
    const up = join(dir, '上传的.txt');
    writeFileSync(up, '从电脑来\n');
    await p.tap('新建');
    const [chooser] = await Promise.all([p.page.waitForFileChooser(), p.tap('上传文件')]);
    await chooser.accept([up]);
    await has('上传了', `cat ${D}/目标/上传的.txt`, '从电脑来');
    await p.listed('上传的.txt');
    const got = join(dir, 'got');
    mkdirSync(got);
    const cdp = await two.target().createCDPSession();
    await cdp.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: got });
    await p.tap({ row: '上传的.txt' });
    await p.tap('下载');
    await until('下载好了', () => readFileSync(join(got, '上传的.txt'), 'utf8') === '从电脑来\n');
    await p.go(D);
    await p.tap({ row: '里面' });
    await p.tap('压缩后下载');
    await until('文件夹也下载好了', () => readdirSync(got).includes('里面.zip'));
    // 车机上开过，都结束了，回来看文件。
    await c.tap('终端');
    await c.says(/#/);
    await (await c.app()).evaluate(async () => { const { now, post } = await import(new URL('api.js', document.baseURI)); for (const { id } of now.terms) await post('term/close', { id }); });
    await c.see('没有打开着的终端');
    await c.tap('文件');
    await p.tap('终端');
    await p.see('.strip');
    await p.tap('打开手机的键盘');
    await p.page.keyboard.type(`cat ${D}/里面/数字.txt | tr -d "\\n"`);
    await p.page.keyboard.press('Enter');
    await p.says(/12345/);
    await p.page.keyboard.type('sleep 99');
    await p.page.keyboard.press('Enter');
    await p.see('sleep');
    await p.tap('Ctrl');
    await p.page.keyboard.type('c');
    await p.gone('sleep');
    // 手机上新开的，车机切过去就看得到。
    await c.tap('终端');
    await c.says(/12345/);
    // 两块屏幕看同一个，大小听最后在用的那块的。程序一启动就问终端的那些，不算有人在用。
    await p.see('.screen.is-foreign');
    await c.page.keyboard.type(`bash -c 'trap "echo moved" WINCH; printf "\\e[?1004h"; read -rsn99 -t1 x; printf "\\e[?1004l"; echo done'`);
    await c.page.keyboard.press('Enter');
    await c.says(/\ndone\n/);
    assert.ok(!/\nmoved\n/.test(await c.screen()), '窗口的大小变来变去');
    await p.see('.screen.is-foreign', 100);
    await c.tap('文件');
    await p.tap('文件');
  },

  async 断开了自己连回来() {
    await c.open();
    await c.go(D);
    await c.tap('终端');
    await c.says(/#/);
    const enter = async (s) => { await c.page.keyboard.type(`echo ${s}`); await c.page.keyboard.press('Enter'); };
    await enter('before');
    await c.says(/\nbefore\n/);
    const f = await c.app();
    const pull = async () => {
      cut = true;
      for (const a of [...links]) a.destroy();
      await until('页面知道断了', () => f.evaluate(async () => !(await import(new URL('api.js', document.baseURI))).now.on));
      await wait(50);
    };
    // 闪一下就好的，打的字一个也不少。
    await pull();
    await enter('blink');
    cut = false;
    await c.says(/\nblink\n/);
    // 久了就说出来，这时打的不会等到连上以后突然执行。刚连上打的都在。
    await pull();
    await c.see('#offline');
    await enter('lost');
    await sh(`echo 断开时写的 > ${D}/断开时.txt`);
    cut = false;
    await c.gone('#offline', 15000);
    await enter('after');
    await c.says(/\nblink\n[^]*\nafter\n/);
    assert.ok(!(await c.screen()).includes('lost'));
    await c.tap('文件');
    await c.listed('断开时.txt');
  },

  async 车机睡着了也知道() {
    await c.open();
    await c.go(D);
    await c.tap('终端');
    await c.says(/#/);
    asleep = true;
    for (const a of links) a.sleep?.();
    // 不真的等那么久。
    const f = await c.app();
    await f.evaluate(() => { const real = Date.now; Date.now = () => real() + 20000; });
    await c.see('#offline', 6000);
    // 醒来以后，以前的连接都不认了。
    asleep = false;
    for (const a of [...links]) a.destroy();
    await c.gone('#offline', 15000);
    await c.page.keyboard.type('echo awake');
    await c.page.keyboard.press('Enter');
    await c.says(/\nawake\n/);
    await c.tap('文件');
    await sh(`echo > ${D}/醒来以后.txt`);
    await c.listed('醒来以后.txt');
  },

  async 没有人看着时做完会提醒() {
    await sh(`truncate -s 5G ${D}/很大的文件`);
    await c.tap({ row: '很大的文件' });
    await c.tap('压缩成 zip');
    await c.see('#tasks');
    // 手机上也没有人在看。
    await p.page.goto('about:blank');
    await c.page.evaluate(() => Desk.go('/'));
    await until('屏幕上的提醒', () => c.page.evaluate(() => document.body.innerText.includes('压缩 很大的文件 已完成')), 40000);
    await c.open();
    await c.go(D);
    await c.listed('很大的文件.zip');
  },

  async 不同意就说清楚() {
    await c.sys('app.set_grant', { app_id: 'evui.files', cap: 'root', grant: 'deny' });
    await c.see('没有最高权限', 15000);
    await wait(1500);
    for (const s of ['#offline', '#keys']) await c.gone(s, 100);
    await c.sys('app.set_grant', { app_id: 'evui.files', cap: 'root', grant: 'always' });
    await c.gone('#stop', 20000);
    await c.go(D);
    await c.listed('备忘.txt');
  },

  async 后台程序重新起来以后接着用() {
    await c.open();
    await c.go(D);
    await run('docker', ['kill', `evui-files-car-${PROGRAM}`]);
    await c.see('#offline');
    await c.gone('#offline', 30000);
    await c.listed('备忘.txt');
    assert.ok(c.errors.filter((e) => e.includes('api/term')).length < 3, '程序停着时终端一直在重连');
    await c.tap('终端');
    await c.says(/#$/);
    await c.tap('文件');
  },
};

/** 不留下东西。 */
async function leave(code) {
  await Promise.race([Promise.all([one.close(), two.close()]), wait(4000)]);
  for (const b of [one, two]) b.process().kill('SIGKILL');
  evuios.kill('SIGINT');
  await Promise.race([new Promise((r) => (evuios.exitCode === null ? evuios.once('exit', r) : r())), wait(6000)]);
  await run('docker', ['rm', '-f', `evui-files-car-${PROGRAM}`]).catch(() => {});
  rmSync(dir, { recursive: true, force: true });
  process.exit(code);
}
for (const s of ['SIGINT', 'SIGTERM']) process.once(s, () => leave(1));
// 一项没有做成，它还在等的别的事会跟着落空，不再说一遍。
process.on('unhandledRejection', () => {});

// ---------------------------------------------------------------- 做

let bad = 0, n = 0;
const begun = Date.now();
try {
  await until('EvuiOS 起来', async () => (await fetch(`http://127.0.0.1:${PORT}/`)).ok, 20000);
  for (const [name, f] of Object.entries(all)) {
    // 第一项是打开和同意，后面的都要先有它。
    if (n && !name.includes(only)) continue;
    const at = Date.now();
    for (const h of [c, p]) h.errors.length = 0;
    try {
      if (n++) { await fresh(); if (name !== '打开就看到U盘') { if (!c.page.frames().some((x) => x.url().includes('evui--files'))) await c.open(); await c.go(D); } }
      await f();
      // 故意断开的时候，连不上是应该的。
      const own = (e) => !/断开|睡着|重新起来|不同意/.test(name) || !/Failed to load resource|WebSocket connection/.test(e);
      assert.deepEqual([...c.errors, ...p.errors].filter(own), [], '页面里有报错');
      console.log(`过  ${name}  ${Date.now() - at} 毫秒`);
    } catch (e) {
      bad++;
      const shots = join(tmpdir(), 'evui-files-failed');
      mkdirSync(shots, { recursive: true });
      for (const [who, h] of [['车机', c], ['手机', p]]) await h.page.screenshot({ path: join(shots, `${name}-${who}.png`) }).catch(() => {});
      console.log(`坏  ${name}  ${Date.now() - at} 毫秒\n    ${(e.stack ?? String(e)).split('\n').slice(0, 6).join('\n    ')}\n    页面里的报错：${[...new Set([...c.errors, ...p.errors])].slice(0, 5).join('\n    ') || '没有'}`);
      if (n === 1) throw new Error('打不开，后面的不用试了');
      cut = asleep = false;
      // 从头打开，不影响后面的。
      await c.open().then(() => c.go(D)).catch(() => {});
    }
  }
} catch (e) { bad++; console.log(e.stack, log.split('\n').slice(-20).join('\n')); }
if (bad) console.log(`坏的时候的截图在 ${join(tmpdir(), 'evui-files-failed')}`);
console.log(`${n} 项，坏了 ${bad} 项，一共 ${Math.round((Date.now() - begun) / 1000)} 秒`);
await leave(bad ? 1 : 0);
