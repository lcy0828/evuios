// 自动化应用：编一条规则、启用、执行，看得到结果；每一种写法存进去再读回来都不走样。
// 运行：npm test，或者只跑它：node --test automation.mjs。SHOTS=文件夹 时把每一步的样子留下来。
import assert from 'node:assert/strict';
import { cp, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import puppeteer from 'puppeteer-core';
import { CHROME, EVPKG, HOME, click, shoot, start, waiter } from './tools.mjs';

const PORT = 49736;
const BASE = `http://127.0.0.1:${PORT}`;
const APP = 'evui.automation';
const HELPER = 'community.rule-helper';
/** 什么样的读数和动作都有一个。 */
const SHAPES = [
  { id: 'number', title: '亮度', type: 'number', unit: '%', min: 0, max: 100 }, { id: 'bool', title: '大灯', type: 'bool', on: '开着', off: '关着' },
  { id: 'choice', title: '颜色', type: 'choice', options: [{ value: 'warm', label: '暖光' }, { value: 'cold', label: '冷光' }] }, { id: 'text', title: '字样', type: 'text' },
];
let dir, stop, browser, page, errors = [];

const app = () => page?.frames().find((f) => f.url().startsWith(`http://evui--automation.localhost:${PORT}`));
const text = (of = app()) => of.evaluate(() => document.body.innerText);
const until = waiter(async () => `${await text(page)}\n----\n${await text()}\n${errors.join('\n')}`);
const says = (what, of) => until(what, async () => (await text(of)).includes(what));
const press = (label) => until(`系统的按钮 ${label}`, () => click(page, label));
/** 点应用里的一个按钮。`within`：在哪一块里找。 */
const tap = (label, within = 'body') => until(`应用里的 ${label}`, () => app().evaluate((l, within) => {
  const b = [...document.querySelectorAll(`${within} button`)].filter((x) => x.offsetParent && !x.disabled && (x.ariaLabel ?? x.innerText).startsWith(l)).at(-1);
  b?.click();
  return !!b;
}, label, within));
/** 在表单的第 n 个下拉菜单里选一项。 */
const pick = (n, label) => app().evaluate((n, label) => {
  const s = document.querySelectorAll('#form select')[n];
  s.value = [...s.options].find((o) => o.textContent === label).value;
  s.dispatchEvent(new Event('change'));
}, n, label);
const fill = async (hint, value) => { const box = await app().waitForSelector(`#form input[placeholder="${hint}"]`); await box.click(); await box.type(value); };
const grant = (cap) => page.evaluate((app_id, cap) => Sys.call('app.set_grant', { app_id, cap, grant: 'while_using' }), APP, cap);

const asked = [];
const site = createServer(async (q, r) => {
  const body = [];
  for await (const b of q) body.push(b);
  asked.push([q.method, q.url, q.headers['x-key'], Buffer.concat(body).toString()]);
  r.setHeader('Content-Type', 'application/json');
  r.end(JSON.stringify({ today: { high: 31, rain: true, 'a.b': 1 }, days: [{ high: 28 }] }));
});

before(async () => {
  dir = await mkdtemp(join(tmpdir(), 'evuios-automation-'));
  await cp(join(import.meta.dirname, '../../packages', APP), join(dir, APP), { recursive: true });
  // 和正式的安装包一样，它是设置里的一页。
  await mkdir(join(dir, APP, '.evpkg-dev/local-repos'), { recursive: true });
  await writeFile(join(dir, APP, '.evpkg-dev/local-repos/preinstalled.json'), JSON.stringify({ in_settings: [APP] }));
  await mkdir(join(dir, HELPER, 'http'), { recursive: true });
  await writeFile(join(dir, HELPER, 'http', 'index.html'), '<!doctype html><title>台灯</title>');
  await writeFile(join(dir, HELPER, 'evpkg.json'), JSON.stringify({
    schema: 'evuios-evpkg/v2', app_id: HELPER, name: '台灯', version: '1.0.0', platform: { api: 1 }, ui: {},
    provides: { signals: SHAPES, actions: [{ id: 'blink', title: '闪一下' }, ...SHAPES.map(({ id, title, ...input }) => ({ id, title: `设置${title}`, input }))] },
  }));
  await Promise.all([new Promise((r) => site.listen(0, HOME, r)), start(EVPKG, ['dev', join(dir, APP), join(dir, HELPER), '--official', '--port', PORT], `${BASE}/open/${APP}`).then((s) => { stop = s; })]);
  browser = await puppeteer.launch({ executablePath: CHROME, headless: true });
  page = await browser.newPage();
  page.on('pageerror', (e) => errors.push(String(e)));
  await page.setViewport({ width: 1920, height: 1080 });
  await page.goto(`${BASE}/open/${APP}`);
  await says('还没有规则');
}, { timeout: 120000 });
after(async () => {
  await browser?.close().catch(() => {});
  await stop?.();
  site.close();
  if (dir) await rm(dir, { recursive: true, force: true });
});

test('编一条几步的规则：先请求网址看看有什么，选用其中的内容，启用后能立即执行，再打开还是原来的样子', { timeout: 60000 }, async () => {
  await shoot(page, '规则-开始');
  await tap('新建规则');
  await tap('保存并启用');
  await says('标红的地方还没填好');
  await pick(2, '请求网址');
  await fill('网址，也可以是家里的设备', `${HOME}:${site.address().port}/weather?soc=`);
  await tap('插入读数');
  await tap('电量', '#pick');
  await tap('＋ 然后');
  await fill('提醒内容', '最高 ');
  await tap('插入读数');
  await tap('请求一次，看看有什么', '#pick');
  await press('使用时允许');
  await until('列出每一项和现在的值', () => app().$eval('#pick', (e) => /^today\.high\s+31/m.test(e.innerText) && /^days\[0\]\.high\s+28/m.test(e.innerText) && !/^today\.a/m.test(e.innerText)));
  await shoot(page, '规则-选内容');
  await tap('today.high', '#pick');
  await page.keyboard.type(' 度');
  await tap('＋ 满足条件才做这一步');
  await tap('选一项…');
  await tap('today.rain', '#pick');
  await shoot(page, '规则-编辑');
  await tap('保存并启用');
  await says(`就向局域网里的 ${HOME} 发送请求（带上电量`, page);
  await shoot(page, '规则-启用');
  await press('启用');
  assert.ok(await until('问齐权限以后回到列表', async () => (await click(page, '始终允许'), app().$('#home:not([hidden]) .evui-switch:checked'))));

  asked.length = 0;
  await tap('执行一次');
  await says('最高 31 度', page);
  assert.deepEqual(asked, [['GET', '/weather?soc=72', undefined, '']]);
  await until('写着做成了', () => app().$eval('#history', (e) => /停稳并挂入 P 挡，请求网址/.test(e.innerText) && !e.querySelector('.bad')));
  await shoot(page, '规则-列表');

  await tap('停稳并挂入 P 挡，请求网址');
  await says('修改规则');
  const boxes = () => app().$$eval('#form input.evui-grow', (all) => all.map((i) => i.value));
  assert.deepEqual(await boxes(), [`http://${HOME}:${site.address().port}/weather?soc={电量}`, '最高 {第 1 步：today.high} 度', '停稳并挂入 P 挡，请求网址']);
  await says('第 1 步：today.rain');
  await tap('‹ 返回');
  assert.deepEqual(errors, []);
});

test('每一种写法、每一个点子都存得进去，读回来和原来一样', { timeout: 60000 }, async () => {
  await page.evaluate(() => Sys.call('place.save_here', { id: 'home', name: '' }));
  await Promise.all(['places', 'signals'].map(grant));
  await until('地方和台灯都进了菜单', () => app().evaluate(() => import('/kinds.js').then(({ WHEN, DO }) => 'place.home in' in WHEN && Object.keys(DO).some((k) => k.includes('rule-helper')) && Object.keys(WHEN).some((k) => k.includes('rule-helper')))));
  const [count, bad] = await app().evaluate(async () => {
    const [{ WHEN, IF, DO, fields, toForm, toRule }, { IDEAS, usable }] = await Promise.all([import('/kinds.js'), import('/main.js')]);
    const some = { number: 5, ref: 'a1.json.x', lines: 'X-Key: a: b' };
    /** 填满：平时空着的，随便填一个。 */
    const full = (table, kind, v = {}) => {
      for (const f of fields(table, { kind, v })) if (v[f.key] === '') v[f.key] = f.key === 'url' ? 'http://b.example/' : some[f.type] ?? '内容';
      return { kind, v };
    };
    const kinds = (table) => Object.keys(table).filter((k) => table[k].write && !table[k].late);
    const form = (more) => ({ id: 'try', title: '试试', gap: 1800, when: [full(WHEN, 'parked')], ifs: [], steps: [{ ...full(DO, 'fetch', { as: 'a1' }), ifs: [] }], ...more });
    const then = (step) => { const { steps: [first] } = form(); return form({ steps: [first, { ...step, ifs: [full(IF, 'answer'), full(IF, 'dark')] }] }); };
    const all = [
      ...kinds(WHEN).map((k) => form({ when: [full(WHEN, k), full(WHEN, 'daily', { at: '08:00', days: ['sat', 'sun'] })] })), ...kinds(IF).map((k) => form({ ifs: [full(IF, k)] })),
      ...kinds(DO).map((k) => then(full(DO, k, DO[k].result && { as: 'a2' }))), then(full(DO, 'fetch', { as: 'a2', how: 'text' })),
      then(full(DO, 'fetch', { as: 'a2', how: 'json', rows: [['b', 'true'], ['n', '1'], ['s', '{{vehicle.soc}}'], ['t', '01']] })), form({ when: [], gap: 0 }),
      ...IDEAS.filter(usable).map((i) => form({ ...i, steps: i.steps.map((s) => ({ ...full(DO, s.kind, { ...s.v, ...(DO[s.kind].result && { as: 'a1' }) }), ifs: [] })) })),
    ];
    const bad = [], plain = (v) => JSON.stringify(v, (_, x) => (x && typeof x === 'object' && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).sort()) : x));
    for (const f of all) {
      await evuios.automation.save(toRule(f)).catch((e) => bad.push([plain(f), e.message]));
      const again = toForm((await evuios.automation.list()).find((r) => r.rule.id === 'try').rule);
      if (plain(again) !== plain(f)) bad.push([plain(f), plain(again)]);
    }
    await evuios.automation.remove('try');
    return [all.length, bad];
  });
  assert.deepEqual(bad, []);
  assert.ok(count > 60, `只有 ${count} 种`);
});

test('不是在这里编的规则也看得到、能停用，点两次才删掉；停用的不能执行', { timeout: 60000 }, async () => {
  await app().evaluate(() => evuios.automation.save({ id: 'other', title: '别处来的', on: { app_start: true }, if: [{ any: [{ signal: 'vehicle.soc', lt: 5 }, { signal: 'vehicle.parked', eq: true }] }], do: [{ call: 'notify.show', params: { text: '好' } }] }));
  await page.setViewport({ width: 390, height: 844 });
  await page.reload();
  await says('别处来的');
  await shoot(page, '规则-手机');
  await tap('别处来的');
  await says('这条规则不能在这里改');
  await tap('删除这条规则');
  await tap('再点一次就删除');
  await until('没有了', async () => !(await text()).includes('别处来的'));
  await tap('停稳并挂入 P 挡，请求网址');
  await shoot(page, '规则-手机-编辑');
  await tap('‹ 返回');
  await app().$eval('.evui-switch', (b) => b.click());
  await until('停用了', async () => !(await app().$('.evui-switch:checked')) && !(await text()).includes('执行一次'));
  assert.deepEqual(errors, []);
});

test('它是设置里的一页：首页没有它的图标，从设置里打开，返回还是设置', { timeout: 60000 }, async () => {
  const system = (name) => page.frames().find((f) => new URL(f.url()).pathname === `/ui/${name}`);
  const push = (name, box, label) => until(`${name} 里的 ${label}`, () => system(name)?.evaluate((box, l) => {
    const b = [...document.querySelectorAll(`${box} button`)].find((x) => x.innerText === l);
    b?.click();
    return !!b;
  }, box, label));
  await page.setViewport({ width: 1920, height: 1080 });
  await page.goto(`${BASE}/`);
  await until('首页', () => system('home')?.$('.app'));
  assert.deepEqual(await system('home').$$eval('.app', (all) => all.map((b) => b.innerText)), ['设置', '台灯']);
  await push('home', '.apps', '设置');
  await push('settings', '#side', '自动化 ›');
  await says('停稳并挂入 P 挡，请求网址');
  await shoot(page, '设置里的自动化');
  await page.evaluate(() => [...document.querySelectorAll('.pane .back')].find((b) => b.offsetParent).click());
  await until('回到设置', () => page.evaluate(() => location.pathname === '/settings'));
  assert.deepEqual(errors, []);
});
