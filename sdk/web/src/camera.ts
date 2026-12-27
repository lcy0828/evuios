import type { Camera, ErrorCode } from './api.gen';
import { boot, call, EvuiError, failure } from './client';
import { canPlayMp4, type Decoder, type Show, throughMediaSource } from './mp4';

export interface LiveView { stop(): void }
export interface AttachOptions {
  /** 每次状态变化时调用。`waiting` 附原因，SDK 会继续重试。 */
  onState?: (state: 'live' | 'waiting' | 'stopped', error?: EvuiError) => void;
}

/** 从哪里读，读不到时怎么说。 */
interface From { url(): Promise<string>; code: ErrorCode; nothing: string }
const fromCar = (camera: Camera): From => ({
  url: async () => (await call('camera.live.open', { camera })).url,
  code: 'vehicle_offline', nothing: '摄像头没有画面',
});

function throughVideoDecoder(codec: string, show: Show): Decoder {
  let failed: Error | undefined;
  // 要从一个完整的画面开始。解码跟不上时也一直丢到下一个，画面不会越来越晚，也不会花。
  let skips = true;
  const d = new VideoDecoder({
    output: (f) => {
      try { show(f, f.displayWidth, f.displayHeight); } finally { f.close(); }
    },
    error: (e) => { failed = e; },
  });
  d.configure({ codec, optimizeForLatency: true });
  return {
    get failed() { return failed; },
    push({ key, at, data }) {
      skips = !key && (skips || d.decodeQueueSize > 8);
      if (!skips && !failed) d.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: at * 1000, data }));
    },
    close() { if (d.state !== 'closed') d.close(); },
  };
}

/** 读到画面中断为止，每出来一个画面调用一次 `show`。 */
async function read(from: From, signal: AbortSignal, show: Show, use: (d: Decoder) => void = () => {}): Promise<void> {
  const through = typeof VideoDecoder !== 'undefined' ? throughVideoDecoder : canPlayMp4 ? throughMediaSource : undefined;
  if (!through) throw new EvuiError('not_supported', '这个浏览器不能播放实时画面');
  const r = await fetch(await from.url(), { signal });
  if (!r.ok || !r.body) throw await failure(r);
  const reader = r.body.getReader();
  let decoder: Decoder | undefined;
  let buf = new Uint8Array(0);
  const take = (n: number) => {
    const b = buf.subarray(0, n);
    buf = buf.subarray(n);
    return b;
  };
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (decoder?.failed) throw new EvuiError('internal', `解码失败：${decoder.failed.message}`, true);
      if (done) throw new EvuiError(from.code, '画面中断', true);
      const next = new Uint8Array(buf.length + value.length);
      next.set(buf);
      next.set(value, buf.length);
      buf = next;
      if (!decoder) {
        if (buf.length < 16) continue;
        const h = take(16);
        if (String.fromCharCode(...h.subarray(0, 4)) !== 'EVH2' || !h[4] || h[4] > 11) {
          throw new EvuiError('not_supported', '没有收到可播放的视频流');
        }
        use(decoder = through(new TextDecoder().decode(h.subarray(5, 5 + h[4]!)), show));
      }
      while (buf.length >= 9) {
        const size = new DataView(buf.buffer, buf.byteOffset).getUint32(0);
        if (!size || size > 8 * 1024 * 1024) throw new EvuiError('invalid_params', '视频帧大小异常');
        if (buf.length < 9 + size) break;
        const header = take(9);
        const head = new DataView(header.buffer, header.byteOffset, header.length);
        decoder.push({ key: !!(head.getUint8(4) & 1), at: head.getUint32(5), data: take(size) });
      }
    }
  } finally {
    void reader.cancel().catch(() => {});
    decoder?.close();
  }
}

/** 权限、清单这类问题重试没有意义。 */
const hopeless = (e: EvuiError) =>
  ['permission_denied', 'cancelled_by_owner', 'not_declared', 'not_supported', 'invalid_params'].includes(e.code);

/** 超过这么久没有新的一帧，就不能再当作实时画面。 */
const STALE_MS = 2500;

function keep(canvas: HTMLCanvasElement, from: From, o: AttachOptions): LiveView {
  const stop = new AbortController();
  const g = canvas.getContext('2d');
  let live = false;
  let last = performance.now();
  let decoder: Decoder | undefined;
  const wait = (e: EvuiError) => {
    live = false;
    g?.clearRect(0, 0, canvas.width, canvas.height);
    o.onState?.('waiting', e);
  };
  let told = false;
  const watch = setInterval(() => {
    if (performance.now() - last < STALE_MS || (told && !live)) return;
    told = true;
    wait(decoder?.held ? new EvuiError('internal', decoder.held, true) : new EvuiError(from.code, from.nothing, true));
  }, 500);
  void (async () => {
    while (!stop.signal.aborted) {
      try {
        await read(from, stop.signal, (image, w, h) => {
          if (stop.signal.aborted) return;
          if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
          g?.drawImage(image, 0, 0);
          last = performance.now();
          if (!live) {
            live = true;
            o.onState?.('live');
          }
        }, (d) => { decoder = d; });
      } catch (e) {
        if (stop.signal.aborted) break;
        const err = e instanceof EvuiError ? e : e instanceof TypeError ? new EvuiError('disconnected', '和车机的连接断开了', true) : new EvuiError('internal', String(e), true);
        told = true;
        wait(err);
        if (hopeless(err)) {
          clearInterval(watch);
          return o.onState?.('stopped', err);
        }
      }
      await new Promise((r) => setTimeout(r, 2000));
    }
    clearInterval(watch);
    o.onState?.('stopped');
  })();
  return { stop: () => stop.abort() };
}

/** 把实时画面画到 `<canvas>` 上，断开后自动重连，直到调用 `stop()`。画面停住时会清空，不留下过时的画面。 */
export function attach(canvas: HTMLCanvasElement, camera: Camera, o: AttachOptions = {}): LiveView {
  return keep(canvas, fromCar(camera), o);
}

/** 和 `attach` 一样，放的是应用自带程序送出的视频，格式要和 `camera.live.open` 的相同。画面没有变化时，每秒也要送一帧。 */
export function play(canvas: HTMLCanvasElement, url: string, o: AttachOptions = {}): LiveView {
  return keep(canvas, { url: async () => url, code: 'disconnected', nothing: '没有收到画面' }, o);
}

/** 取一张实时画面。 */
export async function snapshot(camera: Camera, type: 'image/jpeg' | 'image/png' = 'image/jpeg'): Promise<Blob> {
  const stop = new AbortController();
  const timer = setTimeout(() => stop.abort(), 8000);
  const canvas = document.createElement('canvas');
  let taken = false;
  try {
    await read(fromCar(camera), stop.signal, (image, w, h) => {
      if (taken) return;
      [canvas.width, canvas.height] = [w, h];
      canvas.getContext('2d')?.drawImage(image, 0, 0);
      taken = true;
      stop.abort();
    });
  } catch (e) {
    if (!taken) throw stop.signal.aborted ? new EvuiError('timeout', '摄像头没有画面', true) : e;
  } finally {
    clearTimeout(timer);
  }
  return new Promise((ok, no) => canvas.toBlob((b) => (b ? ok(b) : no(new EvuiError('internal', '生成图片失败'))), type, 0.9));
}

export const canDecode = (): boolean => !!boot && (typeof VideoDecoder !== 'undefined' || canPlayMp4);

const SLOTS: Camera[] = ['front', 'back', 'left_repeater', 'right_repeater', 'left_pillar', 'right_pillar'];
type Layout = 'pillars' | 'four' | 'six';
type GridState = (camera: Camera, state: 'live' | 'waiting' | 'stopped', error?: EvuiError) => void;

/** 多个镜头共用一个连接。双 B 柱预览只包含车机裁剪后的两侧，分到各自的画布上。 */
export function grid(layout: Layout, canvases: Partial<Record<Camera, HTMLCanvasElement>>, onState: GridState): LiveView {
  const slots = layout === 'four' ? SLOTS.slice(0, 4) : layout === 'pillars' ? SLOTS.slice(4) : SLOTS;
  const stop = new AbortController();
  const { signal } = stop;
  const active = new Set<Camera>();
  const seen = new Map<Camera, number>();
  const clear = (slot: Camera, error?: EvuiError) => {
    active.delete(slot);
    seen.delete(slot);
    const c = canvases[slot];
    if (c) c.getContext('2d')?.clearRect(0, 0, c.width, c.height);
    onState(slot, error ? 'waiting' : 'stopped', error);
  };
  const watch = setInterval(() => {
    for (const [slot, last] of seen) {
      if (performance.now() - last > STALE_MS) clear(slot, new EvuiError('vehicle_offline', '没有收到画面', true));
    }
  }, 500);
  const readGrid = async () => {
    const through = typeof VideoDecoder !== 'undefined' ? throughVideoDecoder : canPlayMp4 ? throughMediaSource : undefined;
    if (!through) throw new EvuiError('not_supported', '这个浏览器不能播放实时画面');
    const { url } = await call('camera.live.grid', { layout });
    if (signal.aborted) return;
    const r = await fetch(url, { signal });
    if (!r.ok || !r.body) throw await failure(r);
    const reader = r.body.getReader();
    const decoders = new Map<number, Decoder>();
    for (const slot of slots) seen.set(slot, performance.now());
    const targets = (i: number) => i === 6 ? SLOTS.slice(4) : [SLOTS[i]!];
    const show = (i: number): Show => (image, w, h) => {
      if (signal.aborted || !decoders.has(i)) return;
      if (i === 6 && (w !== 736 || h !== 256)) return;
      const width = i === 6 ? w / 2 : w;
      targets(i).forEach((slot, side) => {
        const c = canvases[slot];
        if (!c) return;
        if (c.width !== width || c.height !== h) [c.width, c.height] = [width, h];
        c.getContext('2d')?.drawImage(image, side * width, 0, width, h, 0, 0, width, h);
        seen.set(slot, performance.now());
        if (!active.has(slot)) {
          active.add(slot);
          onState(slot, 'live');
        }
      });
    };
    const drop = (i: number) => {
      decoders.get(i)?.close();
      decoders.delete(i);
      for (const slot of targets(i)) clear(slot, new EvuiError('vehicle_rejected', '预览中断，正在重连。也可单独选择镜头', true));
    };
    let buf = new Uint8Array(0);
    try {
      while (!signal.aborted) {
        const { value, done } = await reader.read();
        if (done) throw new EvuiError('vehicle_offline', '画面中断', true);
        const next = new Uint8Array(buf.length + value.length);
        next.set(buf);
        next.set(value, buf.length);
        buf = next;
        while (buf.length) {
          const i = buf[0]!;
          if (i === 255) {
            clear('right_pillar', new EvuiError('vehicle_rejected', '此版本只支持单侧预览，点“放大”查看右侧'));
            buf = buf.subarray(1);
            continue;
          }
          if ((i & 127) > 6 || targets(i & 127).some(s => !slots.includes(s))) throw new EvuiError('internal', '未知的机位');
          if (i >= 128) {
            drop(i & 127);
            buf = buf.subarray(1);
            continue;
          }
          if (buf.length < 26) break;
          const head = new DataView(buf.buffer, buf.byteOffset, 26);
          const n = head.getUint32(17);
          if (head.getUint32(1) !== 0x45564832 || !buf[5] || buf[5] > 11 || !n || n > 8 * 1024 * 1024) throw new EvuiError('internal', '多画面数据格式错误');
          if (buf.length < 26 + n) break;
          const key = !!(buf[21]! & 1);
          const frame = { key, at: head.getUint32(22), data: buf.subarray(26, 26 + n) };
          try {
            if (decoders.get(i)?.failed) drop(i);
            if (!decoders.has(i) && key) {
              const codec = new TextDecoder().decode(buf.subarray(6, 6 + buf[5]));
              decoders.set(i, through(codec, show(i)));
            }
            decoders.get(i)?.push(frame);
          } catch { drop(i); }
          buf = buf.subarray(26 + n);
        }
      }
    } finally {
      void reader.cancel().catch(() => {});
      for (const d of decoders.values()) d.close();
      decoders.clear();
    }
  };
  void (async () => {
    while (!signal.aborted) {
      try { await readGrid(); } catch (e) {
        if (signal.aborted) return;
        const error = e instanceof EvuiError ? e : new EvuiError('disconnected', '和车机的连接断开了', true);
        for (const slot of slots) clear(slot, error);
        if (hopeless(error)) { clearInterval(watch); return; }
      }
      if (!signal.aborted) await new Promise(r => setTimeout(r, 2000));
    }
  })();
  return { stop() {
    clearInterval(watch);
    stop.abort();
    for (const slot of slots) clear(slot);
  } };
}
