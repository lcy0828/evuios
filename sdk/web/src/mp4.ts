/**
 * 没有 `VideoDecoder` 时用：手机从普通的 http 网址打开就是这样。浏览器自带的播放器只收 MP4，
 * 所以把每一帧都包成一小段 MP4 交给它，不等下一帧。
 */

type Bytes = Uint8Array<ArrayBuffer>;
/** 带起始码的一帧 H.264，`at` 是毫秒。 */
export interface Frame { key: boolean; at: number; data: Bytes }
/** 画面出来时调用，`image` 可以直接画到 `<canvas>` 上，只在这次调用里有效。 */
export type Show = (image: CanvasImageSource, width: number, height: number) => void;
export interface Decoder {
  push(f: Frame): void;
  /** 有了它就不会再有画面，要从头来。 */
  readonly failed: Error | undefined;
  /** 在等什么，写给人看的。 */
  readonly held?: string | undefined;
  close(): void;
}

const u16 = (n: number) => [(n >> 8) & 255, n & 255];
const u32 = (n: number) => [n >>> 24, (n >> 16) & 255, (n >> 8) & 255, n & 255];
const text = (s: string) => [...s].map((c) => c.charCodeAt(0));
const none = (n: number) => new Uint8Array(n);

function join(parts: ArrayLike<number>[]): Bytes {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

const box = (name: string, ...parts: ArrayLike<number>[]) => join([u32(8 + parts.reduce((n, p) => n + p.length, 0)), text(name), ...parts]);

/** 按起始码分开。 */
function split(b: Bytes): Bytes[] {
  const out: Bytes[] = [];
  let from = -1;
  const end = (to: number) => {
    if (from < 0) return;
    // 起始码可以多一个 0，那不是内容。
    while (to > from && b[to - 1] === 0) to--;
    if (to > from) out.push(b.subarray(from, to));
  };
  for (let i = 2; i < b.length;) {
    if (b[i]! > 1) i += 3;
    else if (b[i] === 1 && b[i - 1] === 0 && b[i - 2] === 0) {
      end(i - 2);
      from = i + 1;
      i += 3;
    } else i++;
  }
  end(b.length);
  return out;
}

/** 画面的宽和高，照 H.264 规范 7.3.2.1.1 读。写错的话画面会变形。 */
function measure(sps: Bytes): [number, number] {
  const b = [...sps].filter((v, i) => !(v === 3 && sps[i - 1] === 0 && sps[i - 2] === 0));
  let at = 32;
  const bit = () => {
    const v = ((b[at >> 3] ?? 0) >> (7 - (at & 7))) & 1;
    at++;
    return v;
  };
  const number = () => {
    let zeros = 0;
    while (!bit() && zeros < 31) zeros++;
    let v = 1;
    for (let i = 0; i < zeros; i++) v = v * 2 + bit();
    return v - 1;
  };
  const signed = () => {
    const v = number();
    return v % 2 ? (v + 1) / 2 : -v / 2;
  };
  number();
  let colour = 1;
  if ([100, 110, 122, 244, 44, 83, 86, 118, 128].includes(sps[1]!)) {
    colour = number();
    if (colour === 3) bit();
    number();
    number();
    bit();
    if (bit()) {
      for (let i = 0; i < (colour === 3 ? 12 : 8); i++) {
        if (!bit()) continue;
        for (let j = 0, last = 8, next = 8; j < (i < 6 ? 16 : 64); j++) {
          if (next) next = (last + signed() + 256) % 256;
          last = next || last;
        }
      }
    }
  }
  number();
  const order = number();
  if (order === 0) number();
  else if (order === 1) {
    bit();
    signed();
    signed();
    for (let n = number(); n > 0; n--) signed();
  }
  number();
  bit();
  const across = number() + 1;
  const down = number() + 1;
  const fields = 2 - bit();
  if (fields === 2) bit();
  bit();
  const [left = 0, right = 0, top = 0, bottom = 0] = bit() ? [number(), number(), number(), number()] : [];
  return [across * 16 - (left + right) * (colour === 1 || colour === 2 ? 2 : 1), down * 16 * fields - (top + bottom) * (colour === 1 ? 2 : 1) * fields];
}

const STRAIGHT = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000].flatMap(u32);

/** 开头的说明，时间按毫秒算。没有写总长度，浏览器就当作直播，来一帧放一帧。 */
function beginning(sps: Bytes, pps: Bytes): Bytes {
  const [w, h] = measure(sps);
  const avcC = box('avcC', [1, sps[1]!, sps[2]!, sps[3]!, 0xff, 0xe1], u16(sps.length), sps, [1], u16(pps.length), pps);
  const avc1 = box('avc1', none(6), u16(1), none(16), u16(w), u16(h), u32(0x480000), u32(0x480000), none(4), u16(1), none(32), u16(24), u16(0xffff), avcC);
  const table = box('stbl', box('stsd', none(4), u32(1), avc1), box('stts', none(8)), box('stsc', none(8)), box('stsz', none(12)), box('stco', none(8)));
  const media = box('minf', box('vmhd', u32(1), none(8)), box('dinf', box('dref', none(4), u32(1), box('url ', u32(1)))), table);
  return join([
    box('ftyp', text('isom'), u32(1), text('isomiso5avc1mp41')),
    box('moov',
      box('mvhd', none(12), u32(1000), none(4), u32(0x10000), u16(0x100), none(10), STRAIGHT, none(24), u32(2)),
      box('trak',
        box('tkhd', u32(3), none(8), u32(1), none(24), STRAIGHT, u16(w), none(2), u16(h), none(2)),
        box('mdia', box('mdhd', none(12), u32(1000), none(4), u16(0x55c4), none(2)), box('hdlr', none(8), text('vide'), none(13)), media)),
      box('mvex', box('trex', none(4), u32(1), u32(1), none(12)))),
  ]);
}

function piece(n: number, from: number, lasts: number, key: boolean, nals: Bytes[]): Bytes {
  const data = box('mdat', ...nals.flatMap((x) => [u32(x.length), x]));
  const about = (offset: number) => box('moof',
    box('mfhd', none(4), u32(n)),
    box('traf',
      box('tfhd', u32(0x20000), u32(1)),
      box('tfdt', u32(0x1000000), u32(Math.floor(from / 2 ** 32)), u32(from % 2 ** 32)),
      box('trun', u32(0x701), u32(1), u32(offset), u32(lasts), u32(data.length - 8), u32(key ? 0x2000000 : 0x1010000))));
  return join([about(about(0).length + 8), data]);
}

const Source = typeof MediaSource !== 'undefined' ? MediaSource
  : (globalThis as { ManagedMediaSource?: typeof MediaSource }).ManagedMediaSource;

export const canPlayMp4 = !!Source && typeof HTMLVideoElement !== 'undefined' && 'requestVideoFrameCallback' in HTMLVideoElement.prototype;

/** 比最新的晚这么多秒就放快一点追上去，晚得多了直接跳过去。网络不稳、放着放着断了时，留的余地会变多。 */
const SLACK = 0.08, SLACK_MAX = 0.4, JUMP = 1;
/** 一直有新的送来，画面却不动：先跳到最新的，再不行就从头来。 */
const STUCK_MS = 1000, GIVE_UP_MS = 3000;

export function throughMediaSource(codec: string, show: Show): Decoder {
  const source = new Source!();
  const address = URL.createObjectURL(source);
  const over = new AbortController();
  const video = document.createElement('video');
  video.muted = video.playsInline = true;
  // 苹果手机上没有这一句就不会开始。
  video.disableRemotePlayback = true;
  // 不在页面里，或者完全看不见的，有的手机不放。
  video.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;opacity:.01;pointer-events:none';
  document.body.append(video);

  let out: SourceBuffer | undefined;
  let failed: Error | undefined;
  let held: string | undefined;
  let waiting: Bytes[] = [];
  let known = '';
  let [count, time, before] = [0, 0, -1];
  /** 每个完整画面的时间。只能从它们那里删起，不然会把正在放的也带走。 */
  let keys: number[] = [];
  let slack = SLACK;
  let shown = performance.now();
  /** 画面最后一次动过以后，第一个送来的是什么时候。 */
  let since = 0;
  let jumped = false;
  let asking = false;

  const attempt = (f: () => void) => {
    if (failed || over.signal.aborted) return;
    try { f(); } catch (e) { failed = e instanceof Error ? e : new Error(String(e)); }
  };
  const latest = () => (out?.buffered.length ? out.buffered.end(out.buffered.length - 1) : 0);
  const begin = () => {
    asking = true;
    video.play().then(() => { [asking, held] = [false, undefined]; }, (e: Error) => {
      // 手机开着省电时，要等人碰一下才让放。
      if (e.name !== 'NotAllowedError') asking = false;
      else {
        held = '点一下屏幕开始播放';
        addEventListener('pointerup', begin, { once: true, signal: over.signal });
      }
    });
  };
  const next = () => attempt(() => {
    if (!out || out.updating) return;
    const now = video.currentTime;
    const old = keys.filter((k) => k < now - 2).at(-1);
    if (old !== undefined && old > 0) {
      keys = keys.filter((k) => k >= old);
      if (out.buffered.length && out.buffered.start(0) < old) return out.remove(0, old);
    }
    if (waiting.length) return out.appendBuffer(join(waiting.splice(0)));
    const late = latest() - now;
    if (late > JUMP) video.currentTime = latest() - SLACK;
    else video.playbackRate = late > slack ? 1.3 : 1;
    slack = Math.max(SLACK, slack * 0.998);
    if (video.paused && !asking && !document.hidden && late > 0) begin();
  });
  const each = () => {
    if (over.signal.aborted) return;
    [shown, jumped] = [performance.now(), false];
    show(video, video.videoWidth, video.videoHeight);
    video.requestVideoFrameCallback(each);
  };
  video.requestVideoFrameCallback(each);
  video.addEventListener('waiting', () => { slack = Math.min(slack * 1.5, SLACK_MAX); });
  video.addEventListener('error', () => { failed ??= new Error(video.error?.message || '播放器出错'); });
  source.addEventListener('sourceopen', () => attempt(() => {
    out = source.addSourceBuffer(`video/mp4; codecs="${codec}"`);
    out.addEventListener('updateend', next);
    next();
  }), { once: true });
  video.src = address;

  return {
    get failed() { return failed; },
    get held() { return held; },
    push: ({ key, at, data }) => attempt(() => {
      const nals = split(data);
      const kind = (n: Bytes) => n[0]! & 31;
      const [sps, pps] = [nals.find((n) => kind(n) === 7), nals.find((n) => kind(n) === 8)];
      if (sps && pps && known !== `${sps},${pps}`) {
        known = `${sps},${pps}`;
        waiting.push(beginning(sps, pps));
      }
      // 要从一个完整的画面开始。
      if (!known || (!keys.length && !key)) return;
      // 一段接一段，中间不留空，不然有的浏览器会停在那里。
      const lasts = before < 0 ? 28 : Math.min(200, Math.max(1, at - before));
      before = at;
      if (key) keys.push(time / 1000);
      waiting.push(piece(++count, time, lasts, key, nals.filter((n) => ![7, 8, 9].includes(kind(n)))));
      time += lasts;
      next();
      if (since < shown || document.hidden || held) since = performance.now();
      const still = performance.now() - since;
      if (still > GIVE_UP_MS) failed = new Error('画面卡住了');
      else if (still > STUCK_MS && !jumped && latest()) {
        jumped = true;
        video.currentTime = latest() - 0.05;
      }
    }),
    close: () => {
      over.abort();
      waiting = [];
      video.remove();
      video.removeAttribute('src');
      video.load();
      URL.revokeObjectURL(address);
    },
  };
}
