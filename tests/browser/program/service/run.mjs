#!/usr/bin/env node
// 一个普通的网页程序，除了 PORT 和 EVUIOS_PAGE_KEY，不知道自己在 EvuiOS 里。
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';

const seen = { hits: 0, sockets: 0 };
const PAGE = `<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><title>程序的页面</title><link rel="stylesheet" href="/style.css"></head>
<body><h1 id="who">${process.pid}</h1></body></html>`;

const server = createServer(async (q, s) => {
  const json = (v) => s.setHeader('Content-Type', 'application/json').end(JSON.stringify(v));
  switch (`${q.method} ${q.url}`) {
    case 'GET /':
      // 照搬到车上以前，它用自己的办法保护页面；在窗格里由 EvuiOS 负责。
      return s.writeHead(200, { 'Content-Type': 'text/html', 'Set-Cookie': ['sid=abc; HttpOnly; SameSite=Strict', 'theme=dark'], 'Content-Security-Policy': "default-src 'none'", 'X-Frame-Options': 'DENY' }).end(PAGE);
    case 'GET /hello':
      return json({ cookie: q.headers.cookie, ours: q.headers['x-evuios-key'] === process.env.EVUIOS_PAGE_KEY, from: q.headers['x-evuios-from'] });
    case 'POST /echo':
      return q.pipe(s);
    case 'GET /events':
      s.writeHead(200, { 'Content-Type': 'text/event-stream' }).write('data: 1\n\n');
      return void setTimeout(() => s.write('data: 2\n\n'), 200);
    case 'GET /seen':
      return json(seen);
    case 'POST /quit':
      s.end();
      return void setTimeout(() => process.exit(0), 50);
    default:
      if (q.url === '/hit') seen.hits++;
      s.writeHead(404).end();
  }
});
server.on('upgrade', (q, s) => {
  seen.sockets++;
  const accept = createHash('sha1').update(`${q.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
  s.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  s.on('error', () => s.destroy());
  // 只认测试里用的短消息：去掉掩码，原样发回去。
  s.on('data', (d) => {
    if ((d[0] & 15) !== 1) return s.end();
    const n = d[1] & 127, mask = d.subarray(2, 6);
    s.write(Buffer.concat([Buffer.from([0x81, n]), d.subarray(6, 6 + n).map((b, i) => b ^ mask[i % 4])]));
  });
});
server.listen(Number(process.env.PORT), '127.0.0.1');
process.on('SIGTERM', () => process.exit(0));
