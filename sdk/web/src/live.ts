//! 一直开着的连接：对应用来说就是标准的 `WebSocket`，现成的库可以直接使用。
import { boot, EvuiError, on, outside, toBase64 } from './client';

/** `wait_s`：连不上时最多等几秒。 */
export interface ConnectOptions { protocols?: string | string[]; headers?: Record<string, string>; wait_s?: number }

/** 标准的 `WebSocket`，多一个 `failure`：没连上时说明原因。 */
export class LiveSocket extends WebSocket {
  failure: EvuiError | null = null;

  constructor(to: object, protocols: string | string[] = []) {
    if (!boot) throw outside();
    const url = new URL('/api/v2/connect', location.href);
    url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
    url.searchParams.set('s', boot.session);
    url.searchParams.set('to', toBase64(new TextEncoder().encode(JSON.stringify(to))));
    super(url, protocols);
    // 浏览器不会说明为什么连不上，所以 EvuiOS 总是先接通，第一条消息说明结果。应用看不到这一步。
    const hold = (e: Event) => e.stopImmediatePropagation();
    this.addEventListener('open', hold);
    this.addEventListener('message', (e) => {
      e.stopImmediatePropagation();
      this.removeEventListener('open', hold);
      const { error } = JSON.parse(e.data);
      if (error) this.failure = new EvuiError(error.code, error.message, error.retryable);
      this.dispatchEvent(new Event(error ? 'error' : 'open'));
    }, { once: true });
  }
}

const RETRY_AFTER = [1000, 2000, 5000, 10000, 30000];
/** 不再允许，或应用在后台：到点再试也没有用，等情况变了再连。 */
const NO_USE = [4901, 4903];

/**
 * 保持连接：断了就隔一会儿重连，回到前台、授权或设备变化时马上重连。
 * `open` 打开一个连接，`use` 每次连接都会调用，在里面设置 `onopen`、`onmessage`。返回停止的函数。
 */
export function keepOpen(open: () => WebSocket, use: (socket: WebSocket) => void): () => void {
  let socket: WebSocket;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let idle = false;
  let tries = 0;
  const go = () => {
    clearTimeout(timer);
    idle = false;
    let since = Infinity;
    socket = open();
    socket.addEventListener('open', () => { since = Date.now(); });
    socket.addEventListener('close', (e) => {
      if (stopped) return;
      idle = true;
      if (Date.now() - since > 30000) tries = 0;
      if (!NO_USE.includes(e.code)) timer = setTimeout(go, RETRY_AFTER[Math.min(tries++, RETRY_AFTER.length - 1)]);
    });
    use(socket);
  };
  let stopped = false;
  const now = () => { if (idle && document.visibilityState === 'visible') go(); };
  const offs = [on('permission.changed', now), on('devices.changed', now)];
  document.addEventListener('visibilitychange', now);
  go();
  return () => {
    stopped = true;
    clearTimeout(timer);
    offs.forEach((off) => off());
    document.removeEventListener('visibilitychange', now);
    socket.close();
  };
}
