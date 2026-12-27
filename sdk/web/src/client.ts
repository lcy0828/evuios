import type { ErrorCode, Events, Methods } from './api.gen';

/** EvuiOS 在页面最前面写入的启动信息。 */
export interface Boot {
  session: string;
  app_id: string;
  version: string;
  driving: 'allowed' | 'park_only' | 'video_park_only';
  video_lock: boolean;
  media_keys: boolean;
  own_origin: boolean;
  in_car: boolean;
  light: boolean;
  home: string;
  base: string;
}

declare global {
  interface Window { __EVUIOS__?: Boot }
}

export const boot: Boot | undefined = window.__EVUIOS__;

export class EvuiError extends Error {
  constructor(readonly code: ErrorCode, message: string, readonly retryable = false) {
    super(message);
    this.name = 'EvuiError';
  }
}

export const outside = () => new EvuiError('not_supported', '页面不在 EvuiOS 里运行。开发时请用 evpkg dev 打开');

/** 给外壳发消息。外壳是唯一可能的父页面，由服务端的 frame-ancestors 保证。 */
export function tellShell(type: string, more: object = {}): void {
  if (window.parent !== window) window.parent.postMessage({ type: `evuios:${type}`, ...more }, '*');
}

export const fromShell = (e: MessageEvent): boolean => e.source === window.parent && window.parent !== window;

/** 请外壳重新加载本页，外壳会限制次数。 */
export function reload(reason: string): void {
  tellShell('reload', { reason, path: location.pathname + location.search + location.hash });
}

export async function failure(r: Response): Promise<EvuiError> {
  const v = await r.json().catch(() => undefined);
  const e = v?.error;
  if (e?.code === 'session_expired') reload('session_expired');
  return new EvuiError(e?.code ?? 'internal', e?.message ?? `请求失败（${r.status}）`, e?.retryable ?? false);
}

/** 等着重发的请求。事件连接一恢复就不用再等。 */
const waiting = new Set<() => void>();
const pause = (ms: number) => new Promise<void>((r) => {
  const go = () => { clearTimeout(timer); waiting.delete(go); r(); };
  const timer = setTimeout(go, ms);
  waiting.add(go);
});

/** 断线后隔多久再发。加起来约 20 秒，够车机换一个网络。 */
const AGAIN_AFTER = [150, 400, 1000, 2000, 3000, 4000, 5000, 5000];
let sent = 0;

export async function call<M extends keyof Methods>(
  method: M,
  ...[params]: {} extends Methods[M]['params'] ? [params?: Methods[M]['params']] : [params: Methods[M]['params']]
): Promise<Methods[M]['result']> {
  if (!boot) throw outside();
  // 序号不变，EvuiOS 就知道是同一个请求：动作只做一次，回答是第一次的那份。
  const body = JSON.stringify({ seq: ++sent, method, params: params ?? {} });
  for (let i = 0; ; i++) {
    let r: Response;
    let answer: string;
    try {
      r = await fetch('/api/v2/call', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-EvuiOS-Session': boot.session },
        body,
      });
      answer = await r.text();
    } catch {
      const wait = AGAIN_AFTER[i];
      if (wait === undefined) throw new EvuiError('disconnected', '和 EvuiOS 的连接断了，不知道这件事做成了没有', true);
      await pause(wait);
      continue;
    }
    if (!r.ok) throw await failure(new Response(answer, { status: r.status }));
    return JSON.parse(answer).result;
  }
}

type Listener<E extends keyof Events> = (data: Events[E]) => void;
const listeners = new Map<string, Set<Listener<never>>>();
/** 后来才订阅的人也应当立刻知道的事。 */
const latest = new Map<string, unknown>();

/** 订阅事件，返回取消订阅的函数。车辆状态会立即收到最近一次的值。 */
export function on<E extends keyof Events>(event: E, fn: Listener<E>): () => void {
  let set = listeners.get(event);
  if (!set) listeners.set(event, (set = new Set()));
  set.add(fn as Listener<never>);
  if (latest.has(event)) queueMicrotask(() => set.has(fn as Listener<never>) && fn(latest.get(event) as Events[E]));
  return () => void set.delete(fn as Listener<never>);
}

/** 应用自己有没有在听，不算 SDK 的那一个。 */
export const appListens = (event: string): boolean => (listeners.get(event)?.size ?? 0) > 1;

export function emit(name: string, data: unknown): void {
  if (name === 'vehicle.state.changed' || name === 'vehicle.availability.changed') latest.set(name, data);
  for (const fn of [...(listeners.get(name) ?? [])]) {
    try {
      fn(data as never);
    } catch (e) {
      // 一个监听者出错不影响其他监听者。
      reportError(e);
    }
  }
}

export function connect(): void {
  if (!boot) return;
  const source = new EventSource(`/api/v2/events?s=${boot.session}`);
  source.onmessage = (m) => {
    const { name, data } = JSON.parse(m.data);
    if (name === 'session.expired') return reload('session_expired');
    emit(name, data);
    if (name === 'app.reload') reload('updated');
  };
  source.onopen = () => [...waiting].forEach((go) => go());
  // 断线时浏览器自己重连；被拒绝后不再重连，说明令牌已失效，例如 EvuiOS 重启过。
  source.onerror = () => {
    if (source.readyState === EventSource.CLOSED) setTimeout(() => reload('session_expired'), 1000);
  };
}

/** 和浏览器的 `fetch` 一样，多几项。 */
export type FetchInit = RequestInit & {
  /** 连不上时最多等几秒，连上了再发，适合车刚醒来、网络还没通的时候。最多 3600，车休眠的时间也算。 */
  wait_s?: number;
  /** 正文依次由哪些内容接成。里面自己的文件和录像多大都行，不经过页面。拼表单用 `evuios.net.form`。 */
  bodyParts?: Methods['net.fetch']['params']['body_parts'];
  /** 大约每半秒说一次正文已经发出去多少字节、一共多少。 */
  onProgress?: (sent: number, all: number) => void;
};

/**
 * 请求清单 `network.domains` 里的网站，或局域网里的地址（要 `network.local` 权限），不受跨域限制。用法与浏览器的 `fetch` 相同，支持流式读取。
 * 对方要求记住的 cookie 在响应头 `x-set-cookie` 里，下次带不带由应用决定。
 */
export const netFetch = async (input: string | URL, init?: FetchInit): Promise<Response> => send({ url: new URL(input).href }, init);

/** 请求车主选定的一台设备，`path` 以 / 开头。刚到家、Wi-Fi 可能还没连上时写 `wait_s`。用法与浏览器的 `fetch` 相同，支持流式读取。 */
export const deviceFetch = (id: string, path: string, init?: FetchInit): Promise<Response> => send({ device: id, url: path }, init);

/** 要发什么，按 EvuiOS 的写法。 */
export async function describe({ bodyParts, wait_s, ...init }: FetchInit) {
  // 正文变成什么字节、算哪种类型，由浏览器自己决定。
  const request = new Request('http://placeholder.invalid/', { ...init, mode: 'cors', redirect: 'follow', signal: null });
  const headers = Object.fromEntries(new Headers(init.headers));
  const type = request.headers.get('content-type');
  if (type && !headers['content-type']) headers['content-type'] = type;
  return {
    head: { method: (init.method ?? 'GET').toUpperCase(), headers, ...(bodyParts && { body_parts: bodyParts }), ...(wait_s && { wait_s }), ...((init.redirect ?? 'follow') !== 'follow' && { redirect: 'manual' as const }) },
    body: init.body == null ? undefined : await request.arrayBuffer(),
  };
}

async function send(to: { url: string; device?: string }, init: FetchInit = {}): Promise<Response> {
  if (!boot) throw outside();
  const { redirect = 'follow', onProgress } = init;
  const { head, body } = await describe(init);
  const progress = onProgress && Math.random().toString(36).slice(2);
  const off = onProgress && on('net.progress', (e) => e.id === progress && onProgress(e.sent, e.all));
  const r = await fetch('/api/v2/fetch', {
    method: 'POST',
    headers: { 'X-EvuiOS-Session': boot.session, 'X-EvuiOS-Fetch': toBase64(new TextEncoder().encode(JSON.stringify({ ...to, ...head, ...(progress && { progress }) }))) },
    body: body ?? null,
    signal: init.signal ?? null,
  }).finally(off);
  const about = r.headers.get('X-EvuiOS-Fetch-Answer');
  if (!about) throw await failure(r);
  const { status, url, headers: answered } = JSON.parse(new TextDecoder().decode(fromBase64(about)));
  if (redirect === 'error' && status >= 300 && status < 400 && answered.location) throw new TypeError(`对方转到了别处：${answered.location}`);
  // 浏览器不让网页看到原来的这一项。
  if (answered['set-cookie']) answered['x-set-cookie'] = answered['set-cookie'];
  const empty = status === 204 || status === 205 || status === 304;
  // 自己造的 Response 没有这两项，复制出来的也没有。
  const whole = (x: Response): Response => Object.defineProperties(x, {
    url: { value: url }, redirected: { value: url !== to.url.split('#')[0] }, clone: { value: () => whole(Response.prototype.clone.call(x)) },
  });
  return whole(new Response(empty ? null : r.body, { status, headers: answered }));
}

export function toBase64(b: Uint8Array): string {
  let s = '';
  for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode(...b.subarray(i, i + 0x8000));
  return btoa(s);
}

export function fromBase64(s: string): Uint8Array<ArrayBuffer> {
  const b = atob(s);
  const out = new Uint8Array(b.length);
  for (let i = 0; i < b.length; i++) out[i] = b.charCodeAt(i);
  return out;
}
