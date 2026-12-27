// 让预览以为页面是从远程打开的：从这台电脑的局域网地址连过去，但只在本机监听，别的设备连不进来。
import { createServer, connect } from 'node:net';
import { networkInterfaces } from 'node:os';

export function remote(to, port = 0) {
  const own = Object.values(networkInterfaces()).flat().find((a) => a.family === 'IPv4' && !a.internal && /^(10|192\.168|172\.(1[6-9]|2\d|3[01]))\./.test(a.address))?.address;
  if (!own) throw new Error('这台电脑没有连上局域网');
  const s = createServer((a) => {
    const b = connect({ host: '127.0.0.1', port: to, localAddress: own });
    a.pipe(b).pipe(a);
    for (const [x, y] of [[a, b], [b, a]]) x.on('error', () => y.destroy()).on('close', () => y.destroy());
  });
  return new Promise((r) => s.listen(port, '127.0.0.1', () => r({ port: s.address().port, close: () => s.close() })));
}
if (process.argv[1] === import.meta.filename) console.log((await remote(+process.argv[2], +process.argv[3])).port);
