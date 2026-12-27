#!/usr/bin/env node
// 只给看页面用：装成后台程序，什么都不连。用 `curl '127.0.0.1:49692/?set=relay'` 换成别的情形。
import http from 'node:http';
import { spawn } from 'node:child_process';

const DAY = 864e5, now = () => Date.now();
const qr = ['111111101101001111111', '100000100110101000001', '101110101011001011101', '101110100101101011101', '101110101100101011101', '100000101001101000001', '111111101010101111111', '000000001101100000000', '101010111011010010010', '011010010100111101101', '110101101011001011010', '001011010110100110100', '110110111001011101011', '000000001011101001101', '111111101001001010110', '100000100111010111001', '101110101100110100110', '101110100011011010101', '101110101101001101011', '100000101010110010110', '111111101100101101001'];
const phone = { id: 'n1', name: 'demo-phone', os: 'android', mine: true, online: true, active: true, way: 'direct', via: null, ms: 38, seen: now() };
const base = () => ({
  version: '1.0.0', now: now(),
  tailscale: {
    on: true, phase: 'on', error: null, name: 'evuios', host: 'evuios', domain: 'evuios.tail1234.ts.net', account: 'owner@example.com', ip4: '100.64.0.8', ip6: 'fd7a:115c:a1e0::8',
    url: 'http://evuios/', https: null, expires: now() + 176 * DAY, control: null, net: { udp: true, hard_nat: false, mapped: false, ipv6: false }, relay: 'hkg',
    relays: [['home', 'Demo Relay', null, true], ['hkg', 'Hong Kong', 61], ['tok', 'Tokyo', 88], ['sin', 'Singapore', 97], ['lax', 'Los Angeles', 182], ['sfo', 'San Francisco', 190], ['fra', 'Frankfurt', 241], ['nue', 'Nuremberg', 247], ['syd', 'Sydney', null]].map(([code, name, ms, own = false]) => ({ code, name, ms, own })),
    peers: [phone, { id: 'n2', name: 'demo-laptop', os: 'macOS', mine: true, online: true, active: false, way: null, via: null, ms: null, seen: now() }, { id: 'n3', name: 'demo-server', os: 'linux', mine: true, online: false, active: false, way: null, via: null, ms: null, seen: now() - 759 * DAY }],
  },
  ssh: {
    on: true, port: 49602, wifi: true, wifi_ips: ['192.0.2.23'], free: true, password: false, host_print: 'SHA256:3kq0m2Zt9yVb7Qn1xUe5cLr8sWd4PfHgJ6aTzN0oIi4', trouble: null,
    keys: [{ id: 'ab12', name: 'demo@laptop', kind: 'ED25519', print: 'SHA256:q8Zt9yVb7Qn1xUe5cLr8sWd4PfHgJ6aTzN0oIi43kq0', added: now() - 3 * DAY }],
    sessions: [{ id: '1', from: '192.0.2.8', who: 'demo@laptop', way: 'wifi', since: now() - 6e5, doing: '命令行' }],
  },
  screen: { on: true, able: true, why: null, encoder: 'software', size: [1920, 1200], watching: [] },
  log: [{ at: now() - 6e5, text: 'demo@laptop 从同一个 Wi-Fi 打开了命令行' }, { at: now() - 9e6, text: 'demo-phone 看了 4 分钟车机屏幕' }, { at: now() - 1.6 * DAY, text: '加了一把密钥 demo@laptop' }],
});
let state = base();
const kinds = {
  on() { },
  asleep(s) { s.screen.display = 'off'; },
  off(s) { s.tailscale = { ...s.tailscale, on: false, phase: 'off', peers: [], relays: [], url: null, account: null, net: null }; s.ssh = { ...s.ssh, on: false, keys: [], sessions: [] }; s.screen.on = false; s.log = []; },
  login(s) { kinds.off(s); s.tailscale = { ...s.tailscale, on: true, phase: 'login', login: { url: 'https://login.tailscale.com/a/1a2b3c4d5e6f', qr } }; },
  starting(s) { kinds.off(s); s.tailscale = { ...s.tailscale, on: true, phase: 'starting' }; },
  approve(s) { kinds.off(s); s.tailscale = { ...s.tailscale, on: true, phase: 'approve' }; },
  error(s) { kinds.off(s); s.tailscale = { ...s.tailscale, on: true, phase: 'error', error: '连不上 Tailscale 的服务器，车机现在可能没有网络' }; },
  relay(s) { s.tailscale.peers[0] = { ...phone, way: 'relay', via: 'nue', ms: 312 }; s.tailscale.relay = 'nue'; s.tailscale.net.hard_nat = true; },
  own(s) { s.tailscale.peers[0] = { ...phone, way: 'peer_relay', via: '家里的 NAS', ms: 46 }; },
  idle(s) { s.tailscale.peers[0] = { ...phone, active: false, way: null, ms: null }; },
  nossh(s) { s.ssh = { ...s.ssh, on: false, keys: [], sessions: [] }; },
};
const lives = new Set();
const tell = () => { state.now = now(); for (const r of lives) r.write(`${JSON.stringify(state)}\n`); };
const patch = { 'tailscale': (b) => { Object.assign(state.tailscale, 'name' in b ? { name: b.name, host: b.name, url: `http://${b.name}/` } : {}); if ('on' in b) { state = base(); kinds[b.on ? 'login' : 'off'](state); } if (b.key) state = base(); if ('control' in b) state.tailscale.control = b.control; },
  'tailscale/logout': () => { state = base(); kinds.off(state); }, 'tailscale/check': () => { }, 'ssh': (b) => { const { password, ...more } = b; Object.assign(state.ssh, more); if (password !== undefined) state.ssh.password = !!password; },
  'ssh/keys': (b) => { state.ssh.keys.push({ id: String(now()), name: b.github ? `${b.github}@github` : b.text.trim().split(/\s+/)[2] ?? '没有名字', kind: 'ED25519', print: 'SHA256:Zt9yVb7Qn1xUe5cLr8sWd4PfHgJ6aTzN0oIi43kq0q8', added: now() }); },
  'ssh/keys/remove': (b) => { state.ssh.keys = state.ssh.keys.filter((k) => k.id !== b.id); }, 'ssh/end': (b) => { state.ssh.sessions = state.ssh.sessions.filter((k) => k.id !== b.id); }, 'screen': (b) => { state.screen.on = b.on; } };

/** 一段会动的画面，当作车机屏幕。 */
function video(res, q) {
  const [size, fps, kbps] = { save: ['960x600', 15, 700], clear: ['1920x1200', 30, 5000] }[q] ?? ['1280x800', 30, 2500];
  const src = process.env.FAKE_SCREEN ? ['-loop', '1', '-framerate', String(fps), '-i', process.env.FAKE_SCREEN] : ['-f', 'lavfi', '-i', `testsrc2=size=${size}:rate=${fps}`];
  const f = spawn('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-re', ...src, '-vf', `scale=${size.replace('x', ':')}`, '-c:v', 'libx264', '-preset', 'veryfast', '-tune', 'zerolatency', '-profile:v', 'baseline', '-b:v', `${kbps}k`, '-g', String(fps * 2), '-bf', '0', '-pix_fmt', 'yuv420p', '-bsf:v', 'h264_metadata=aud=insert', '-f', 'h264', 'pipe:1'], { stdio: ['ignore', 'pipe', 'inherit'] });
  const head = Buffer.alloc(16); head.write('EVH2'); head[4] = 11; head.write('avc1.42c028', 5); res.writeHead(200, { 'Content-Type': 'application/octet-stream' }); res.write(head);
  let buf = Buffer.alloc(0); const t0 = now();
  const aud = Buffer.from([0, 0, 0, 1, 9]);
  f.stdout.on('data', (d) => {
    buf = Buffer.concat([buf, d]);
    for (let e; (e = buf.indexOf(aud, 5)) > 0;) {
      const frame = buf.subarray(0, e); buf = buf.subarray(e);
      const h = Buffer.alloc(9); h.writeUInt32BE(frame.length); h[4] = frame.includes(Buffer.from([0, 0, 0, 1, 0x67])) ? 1 : 0; h.writeUInt32BE(now() - t0, 5);
      res.write(h); res.write(frame);
    }
  });
  res.on('close', () => f.kill());
}
http.createServer(async (q, r) => {
  const path = new URL(q.url, 'http://x').pathname.replace(/^\/api\//, '');
  const json = (v, code = 200) => r.writeHead(code, { 'Content-Type': 'application/json' }).end(JSON.stringify(v));
  if (path === 'state') return json(state);
  if (path === 'live') { r.writeHead(200, { 'Content-Type': 'application/x-ndjson' }); lives.add(r); r.on('close', () => lives.delete(r)); return r.write(`${JSON.stringify(state)}\n`); }
  if (path === 'qr') return json({ qr });
  if (path === 'screen/live') return video(r, new URL(q.url, 'http://x').searchParams.get('quality'));
  let b = ''; for await (const c of q) b += c; b = JSON.parse(b || '{}');
  if (path === 'tailscale/ping') { await new Promise((k) => setTimeout(k, 700)); return json({ way: 'direct', via: null, ms: 41 }); }
  if (path === 'relay/try') { await new Promise((k) => setTimeout(k, 900)); return json(b.host?.startsWith('bad') ? { ok: false, ms: null, stun_ms: null, why: '连不上这个地址' } : { ok: true, ms: 23, stun_ms: 21, why: null }); }
  if (!patch[path]) return json({ error: { message: '没有这个接口' } }, 404);
  await new Promise((k) => setTimeout(k, 250)); patch[path](b); tell(); json(state);
}).listen(Number(process.env.PORT), '127.0.0.1');
http.createServer((q, r) => { const k = new URL(q.url, 'http://x').searchParams.get('set'); if (kinds[k]) { state = base(); kinds[k](state); tell(); } r.setHeader('Content-Type', 'text/plain; charset=utf-8'); r.end(`可以换成：${Object.keys(kinds).join(' ')}\n`); }).listen(49692, '127.0.0.1').on('error', () => {});
