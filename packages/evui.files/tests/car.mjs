// 起一台全新的假车机，和里面真正的车机版程序说话。
import { execFile, execFileSync } from 'node:child_process';
import { closeSync, ftruncateSync, mkdtempSync, openSync, writeSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);
export const pkg = join(import.meta.dirname, '..');
export const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const own = '/opt/games/usr/evuios';
/** 假车机用的镜像。 */
export const IMAGE = execFileSync(join(pkg, 'tests/car/image.sh'), { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }).trim();

/** 一个空的 FAT32 磁盘，U 盘常用的格式。`per` 是几个扇区算一格。 */
export function fat32(path, label, mb = 64, per = 1) {
  const all = mb * 2048, reserved = 32, size = Math.ceil((all / per + 2) * 4 / 512);
  const boot = Buffer.alloc(512), info = Buffer.alloc(512), first = Buffer.alloc(12), name = Buffer.alloc(32);
  boot.write('\xEB\x58\x90MSWIN4.1', 0, 'latin1');
  boot.writeUInt16LE(512, 11); boot[13] = per; boot.writeUInt16LE(reserved, 14); boot[16] = 2; boot[21] = 0xF8;
  boot.writeUInt16LE(63, 24); boot.writeUInt16LE(255, 26); boot.writeUInt32LE(all, 32); boot.writeUInt32LE(size, 36);
  boot.writeUInt32LE(2, 44); boot.writeUInt16LE(1, 48); boot.writeUInt16LE(6, 50); boot[64] = 0x80; boot[66] = 0x29;
  boot.writeUInt32LE(0x20261227, 67); boot.write(label.padEnd(11) + 'FAT32   ', 71, 'latin1'); boot.writeUInt16LE(0xAA55, 510);
  info.writeUInt32LE(0x41615252, 0); info.writeUInt32LE(0x61417272, 484); info.fill(0xFF, 488, 496); info.writeUInt32LE(0xAA550000, 508);
  [0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF].forEach((v, i) => first.writeUInt32LE(v, i * 4));
  name.write(label.padEnd(11), 0, 'latin1'); name[11] = 8;
  const f = openSync(path, 'w');
  ftruncateSync(f, all * 512);
  for (const [b, at] of [[boot, 0], [info, 1], [boot, 6], [info, 7], [first, reserved], [first, reserved + size], [name, reserved + 2 * size]]) writeSync(f, b, 0, b.length, at * 512);
  closeSync(f);
}

export async function car({ port = 49631, name = `evui-files-test-${port}` } = {}) {
  const key = `test-${Math.random().toString(36).slice(2)}`, headers = { 'X-EvuiOS-Key': key }, at = `http://127.0.0.1:${port}/api/`;
  const said = [];
  // EvuiOS 的那一头：记下提醒，说出时区。
  const evuios = createServer((q, r) => {
    let b = '';
    q.on('data', (d) => { b += d; }).on('end', () => {
      const m = JSON.parse(b);
      said.push(m);
      r.setHeader('content-type', 'application/json');
      r.end(JSON.stringify({ result: m.method === 'system.info' ? { utc_offset_s: 28800 } : null }));
    });
  });
  await new Promise((r) => evuios.listen(0, '127.0.0.1', r));
  const share = mkdtempSync(join(tmpdir(), 'evui-files-'));
  fat32(join(share, 'fat.img'), 'MUSIC');
  await run('docker', ['rm', '-f', name]).catch(() => {});
  const start = () => run('docker', ['run', '-d', '--name', name, '--init', '--platform', 'linux/amd64', '--network', 'host', '--privileged', '--memory', '1g', '--pids-limit', '512',
    '--read-only', '--tmpfs', '/run', '--tmpfs', '/root', '--tmpfs', '/mnt', '--tmpfs', '/media', '--mount', 'type=volume,dst=/opt/games/usr', '--mount', 'type=volume,dst=/mnt/usb', '--tmpfs', '/tmp:exec', '-v', `${share}:/share`, '-v', `${pkg}:${own}/apps/evui.files:ro`,
    '-e', `PORT=${port}`, '-e', `EVUIOS_PAGE_KEY=${key}`, '-e', `EVUIOS_API=http://127.0.0.1:${evuios.address().port}/x`,
    '-e', `EVUIOS_DATA_DIR=${own}/data/evui.files`, '-e', `EVUIOS_APP_DIR=${own}/apps/evui.files`,
    IMAGE, 'sh', '-c', `mkdir -p ${own}/data/evui.files && exec ${own}/apps/evui.files/native/files`]);
  await start();
  const ask = (route, q, o = {}) => fetch(`${at}${route}${q ? `?${new URLSearchParams(q)}` : ''}`, { ...o, headers: { ...headers, ...o.headers } });
  const back = async (r) => {
    const v = await r.json().catch(() => ({}));
    if (!r.ok) throw Object.assign(new Error(v.error?.message ?? r.status), { code: v.error?.code, status: r.status });
    return v;
  };
  const me = {
    port, name, key, headers, said, own, ask, share,
    get: async (route, q) => back(await ask(route, q)),
    post: async (route, b) => back(await ask(route, null, { method: 'POST', body: JSON.stringify(b) })),
    upload: async (q, body, o) => back(await ask('upload', q, { method: 'POST', body, ...o })),
    lines: async (route, q) => (await (await ask(route, q)).text()).trim().split('\n').map((l) => JSON.parse(l)),
    /** 在车机里执行，返回它说的话。 */
    sh: async (cmd) => (await run('docker', ['exec', name, 'bash', '-c', cmd], { maxBuffer: 1 << 28 })).stdout.trimEnd(),
    ws(route, q) {
      const s = new WebSocket(`${at.replace('http', 'ws')}${route}?${new URLSearchParams(q)}`, { headers });
      s.binaryType = 'arraybuffer';
      return new Promise((ok, no) => { s.onopen = () => ok(s); s.onerror = () => no(new Error('连不上')); });
    },
    /** 一个一直开着的页面。 */
    async page() {
      const s = await me.ws('live', {}), p = { s, jobs: new Map(), said: [], places: null, terms: null, close: () => s.close() };
      s.onmessage = (e) => {
        const m = JSON.parse(e.data);
        p.said.push(m);
        for (const j of [m.job, ...(m.jobs ?? [])].filter(Boolean)) p.jobs.set(j.id, j);
        if (m.places) p.places = m.places;
        if (m.terms) p.terms = m.terms;
      };
      p.until = async (what, yes, ms = 8000) => { for (const end = Date.now() + ms; Date.now() < end; await wait(20)) { const v = yes(p); if (v) return v; } throw new Error(`没有等到${what}`); };
      /** 像页面一样：先读一遍，再说在看它。 */
      p.look = async (path) => { const { mark } = await me.get('list', { path }); p.watch([path, mark]); };
      p.watch = (...watch) => s.send(JSON.stringify({ watch }));
      p.over = (id, ms = 30000) => p.until('做完', () => { const j = p.jobs.get(id); return ['done', 'failed', 'stopped'].includes(j?.state) && j; }, ms);
      p.do = async (order, ms) => p.over((await me.post('job', order)).id, ms);
      await p.until('第一句话', () => p.places);
      return p;
    },
    stop: async () => { await run('docker', ['stop', '-t', '8', name]).catch(() => {}); await run('docker', ['rm', '-fv', name]).catch(() => {}); evuios.close(); evuios.closeAllConnections(); },
  };
  for (let i = 0; ; i++) {
    if (await ask('list', { path: '/' }).then((r) => r.ok, () => false)) break;
    if (i > 200) throw new Error(`程序没有起来：${(await run('docker', ['logs', name]).catch((e) => e)).stderr}`);
    await wait(100);
  }
  return me;
}

/** 一组互不相干的测试同时做。`only` 是名字里的一段。 */
export async function suite(all, only = process.argv[2]) {
  const todo = Object.entries(all).filter(([n]) => !only || n.includes(only));
  let bad = 0;
  await Promise.all(todo.map(async ([name, f]) => {
    const begun = Date.now();
    try { await f(); console.log(`过  ${name}  ${Date.now() - begun} 毫秒`); } catch (e) { bad++; console.log(`坏  ${name}\n    ${(e.stack ?? String(e)).split('\n').slice(0, 14).join('\n    ')}`); }
  }));
  console.log(`${todo.length} 项，坏了 ${bad} 项`);
  return bad;
}
