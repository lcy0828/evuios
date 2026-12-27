//! 应用自己的文件。大的内容不整个经过页面：下载和另存由 EvuiOS 边收边存，页面只听进度。
import type { Methods } from './api.gen';
import { call, describe, EvuiError, failure, fromBase64, on, toBase64 } from './client';

/** 一次写这么多。 */
const PIECE = 4 * 1024 * 1024;

export const fileUrl = (path: string): Promise<string> => call('files.url', { path }).then((r) => r.url);

export async function readFile(path: string, offset = 0, length = Infinity): Promise<Uint8Array<ArrayBuffer>> {
  const first = await call('files.read', { path, offset, length: Math.min(length, 1024 * 1024) });
  const part = fromBase64(first.base64);
  if (offset + part.length >= Math.min(first.size, offset + length)) return part;
  // 更大的不用 base64。整个从头读，所以不会前一半是旧的、后一半是新的。
  const r = await fetch(await fileUrl(path), { headers: { Range: `bytes=${offset}-${length === Infinity ? '' : offset + length - 1}` } });
  if (!r.ok) throw await failure(r);
  return new Uint8Array(await r.arrayBuffer());
}

export async function writeFile(path: string, data: string | Blob | ArrayBuffer | Uint8Array<ArrayBuffer>, append = false): Promise<number> {
  const all = data instanceof Blob ? data : new Blob([data]);
  const put = async (to: string, at: number, more: boolean) =>
    (await call('files.write', { path: to, base64: toBase64(new Uint8Array(await all.slice(at, at + PIECE).arrayBuffer())), append: more })).size;
  if (all.size <= PIECE) return put(path, 0, append);
  // 换掉一个文件时，写完整了才换上。
  const to = append ? path : `${path}.part`;
  let size = 0;
  for (let at = 0; at < all.size; at += PIECE) size = await put(to, at, append || at > 0);
  if (!append) await call('files.move', { from: to, to: path });
  return size;
}

export interface SaveOptions {
  /** 大约每半秒说一次已经有多少字节。`all` 是一共多少，不知道时为 null。 */
  onProgress?: (have: number, all: number | null) => void;
  /** 中止后真正停下，原来的文件不变。 */
  signal?: AbortSignal | null;
}

/** 浏览器对一个网址最多同时开 6 个连接。保存要很久，最多占两个，其余的排队，别的调用就不用等。 */
let busy = 0;
const waiting: (() => void)[] = [];

async function turn(signal?: AbortSignal | null): Promise<void> {
  while (busy >= 2) {
    await new Promise<void>((go) => {
      waiting.push(go);
      signal?.addEventListener('abort', () => go(), { once: true });
    });
    signal?.throwIfAborted();
  }
  busy++;
}

/** 由 EvuiOS 存到自己的文件 `path`。页面关掉也会存完。 */
async function saving<T>(path: string, { onProgress, signal }: SaveOptions, work: () => Promise<T>): Promise<T> {
  signal?.throwIfAborted();
  await turn(signal);
  let done = false;
  const off = onProgress && on('files.progress', (e) => e.path === path && e.state !== 'failed' && onProgress(e.have, e.all));
  const stop = async () => {
    // 可能刚刚发出，EvuiOS 还没有收到。
    while (!done && !(await call('files.stop', { path }).catch(() => ({ stopped: true }))).stopped) await new Promise((r) => setTimeout(r, 100));
  };
  signal?.addEventListener('abort', stop, { once: true });
  try {
    return await work();
  } catch (e) {
    signal?.throwIfAborted();
    throw e;
  } finally {
    done = true;
    off?.();
    signal?.removeEventListener('abort', stop);
    busy--;
    waiting.splice(0).forEach((go) => go());
  }
}

export const saveClip = (path: string, saveAs: string, options: SaveOptions = {}): Promise<number> =>
  saving(saveAs, options, () => call('dashcam.save', { path, save_as: saveAs })).then((r) => r.size);

export const saveShared = (item: { file: { url: string } | null }, saveAs: string, options: SaveOptions = {}): Promise<number> => {
  if (!item.file) throw new TypeError('这样东西里没有文件，内容在 data 里');
  const { url } = item.file;
  return saving(saveAs, options, () => call('share.save', { url, save_as: saveAs })).then((r) => r.size);
};

/** 正文里的一段。自己的文件 `file` 和录像 `clip` 多大都行，不经过页面，可以只取一部分。 */
export type BodyPart = NonNullable<Methods['net.fetch']['params']['body_parts']>[number];

export interface DownloadOptions extends SaveOptions, Pick<RequestInit, 'method' | 'headers' | 'body'> {
  bodyParts?: BodyPart[];
  /** 连不上时最多等几秒再开始。 */
  wait_s?: number;
  /** 没下完就停下时，留着已经下好的部分。以后再下同样的网址、存到同样的地方时接着来，EvuiOS 重新启动过也行。 */
  resume?: boolean;
}

export interface Downloaded { size: number; url: string; headers: Headers }

async function download<M extends 'net.fetch' | 'devices.fetch'>(method: M, to: object, saveAs: string, { onProgress, signal, resume, ...init }: DownloadOptions): Promise<Downloaded> {
  const { head, body } = await describe(init);
  const params = { ...to, ...head, save_as: saveAs, ...(resume && { resume }), ...(body && { body_base64: toBase64(new Uint8Array(body)) }) };
  const r = await saving(saveAs, { onProgress, signal }, () => call(method, params as Methods[M]['params']));
  if (r.size === undefined) {
    const said = new TextDecoder().decode(fromBase64(r.body_base64)).trim().slice(0, 200);
    throw new EvuiError('network_failed', `没有保存，对方回答 ${r.status}${said && `：${said}`}`);
  }
  return { size: r.size, url: r.url, headers: new Headers(r.headers) };
}

export const netDownload = (url: string | URL, saveAs: string, options: DownloadOptions = {}): Promise<Downloaded> =>
  download('net.fetch', { url: new URL(url).href }, saveAs, options);

export const deviceDownload = (id: string, path: string, saveAs: string, options: DownloadOptions = {}): Promise<Downloaded> =>
  download('devices.fetch', { id, path }, saveAs, options);

/** 表单里的一个文件：自己的文件或录像。`name` 是告诉对方的文件名，不写就用原来的。 */
export type FormFile = Extract<BodyPart, { file: string } | { clip: string }> & { name?: string; type?: string };

export function form(fields: Record<string, string | FormFile>): { headers: { 'Content-Type': string }; bodyParts: BodyPart[] } {
  // 手机用普通 http 打开的页面没有 randomUUID。
  const line = `----evuios${crypto.getRandomValues(new Uint32Array(4)).join('')}`;
  const quoted = (s: string) => `"${s.replace(/\r\n|\r|\n/g, '%0D%0A').replaceAll('"', '%22')}"`;
  const bodyParts: BodyPart[] = [];
  for (const [key, value] of Object.entries(fields)) {
    const start = `--${line}\r\nContent-Disposition: form-data; name=${quoted(key)}`;
    if (typeof value === 'string') {
      bodyParts.push({ text: `${start}\r\n\r\n${value}\r\n` });
      continue;
    }
    const { name = ('file' in value ? value.file : value.clip).split('/').pop()!, type = 'application/octet-stream', ...part } = value;
    bodyParts.push({ text: `${start}; filename=${quoted(name)}\r\nContent-Type: ${type}\r\n\r\n` }, part, { text: '\r\n' });
  }
  bodyParts.push({ text: `--${line}--\r\n` });
  return { headers: { 'Content-Type': `multipart/form-data; boundary=${line}` }, bodyParts };
}
