// 自带应用的用例共用的：等一件事发生、起一个 EvuiOS、点系统弹窗。run.mjs 不用它，那里还要看商店和设置。
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { networkInterfaces } from 'node:os';
import { join, resolve } from 'node:path';

export const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
export const [EVPKG, DAEMON] = ['evpkg', 'evuios-daemon'].map((n) => resolve(import.meta.dirname, '../../target/debug', n));

/** 应用到不了车机自己的 127.0.0.1，所以用这台电脑在局域网里的地址，像家里的一台设备。 */
export const HOME = Object.values(networkInterfaces()).flat().find((a) => a.family === 'IPv4' && !a.internal && /^(10|192\.168|172\.(1[6-9]|2\d|3[01]))\./.test(a.address))?.address;
assert.ok(HOME, '这台电脑没有连网');

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
/** 返回的函数一直试到有结果。等不到时附上 `scene` 说的现场。 */
export const waiter = (scene) => async (what, fn, ms = 15000) => {
  const end = Date.now() + ms;
  let last;
  while (Date.now() < end) {
    try { const v = await fn(); if (v) return v; } catch (e) { last = e; }
    await sleep(50);
  }
  throw new Error(`等不到：${what} ${last?.message ?? ''}\n${await scene().catch(String)}`);
};

/** 起一个程序，等 `url` 能打开。第一次可能要编译插件。返回的函数关掉它，等它完全退出。 */
export async function start(program, args, url, env = {}) {
  const p = spawn(program, args.map(String), { env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'inherit'] });
  const stop = async () => {
    if (p.exitCode !== null || p.signalCode !== null) return;
    const gone = new Promise((r) => p.once('exit', r));
    p.kill('SIGINT');
    await gone;
  };
  const gone = new Promise((_, no) => p.once('exit', (code) => no(new Error(`${program} 自己退出了，退出码 ${code}`))));
  await Promise.race([gone, waiter(async () => `${program} ${args.join(' ')}`)('平台启动', async () => (await fetch(url)).ok, 120000)]).catch(async (e) => { await stop(); throw e; });
  return stop;
}

export const shoot = (page, name) => process.env.SHOTS && page.screenshot({ path: join(process.env.SHOTS, `${name}.png`) });

/** 点系统弹窗里的一个按钮，或者选项列表里的一行。 */
export const click = (page, label) => page.evaluate((l) => {
  const b = [...document.querySelectorAll('.dialog button')].find((x) => (x.querySelector('strong') ?? x).textContent === l && !x.disabled);
  b?.click();
  return !!b;
}, label);
