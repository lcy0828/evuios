//! 声音和可见性。切到别的应用后，页面不会马上关掉：正在放的声音继续，其他的安静下来。
//! 全部沿用网页标准：`visibilitychange`、`<audio>`、`navigator.mediaSession`，现成的播放器不用改。
import { appListens, boot, call, fromShell, on, tellShell } from './client';

/** 短于这个长度的是提示音，不算在放音乐。 */
const MUSIC_S = 20;
const active = new Set<HTMLMediaElement>();
let last: HTMLMediaElement | undefined;
const contexts = new Set<AudioContext>();
const stopped = new Set<AudioContext>();
const handlers = new Map<string, MediaSessionActionHandler>();
const session = navigator.mediaSession as MediaSession | undefined;
let seen = true;
let claimed = false;
let told = '';

const isMusic = (m: HTMLMediaElement) => !m.paused && !m.muted && (m instanceof HTMLVideoElement || m.loop || !Number.isFinite(m.duration) || m.duration >= MUSIC_S);
const isPlaying = () => session?.playbackState === 'playing' || [...active].some(isMusic);

function report(): void {
  const playing = isPlaying();
  const can = [handlers.has('previoustrack') && 'prev', handlers.has('nexttrack') && 'next'].filter(Boolean);
  const { title = '', artist = '' } = session?.metadata ?? {};
  const now = JSON.stringify({ playing, title, artist, can });
  if (now === told || (!told && !playing)) return;
  told = now;
  tellShell('media', { playing, title, artist, can });
  // 写了标准的媒体按键处理，又申请过权限的，方向盘按键直接可用。
  if (playing && !claimed && boot?.media_keys && handlers.size) {
    claimed = true;
    call('media.keys.claim', { active: true }).catch(() => {
      // 刚切走时系统可能还不知道这里在放声音，过一会儿再试一次。
      setTimeout(() => { claimed = false; told = ''; if (isPlaying()) report(); }, 2000);
    });
  }
}

function watch(m: HTMLMediaElement): void {
  if (active.has(m)) return;
  active.add(m);
  last = m;
  const stop = () => {
    if (!m.paused && !m.ended) return report();
    active.delete(m);
    for (const e of ['pause', 'ended', 'emptied']) m.removeEventListener(e, stop);
    m.removeEventListener('playing', report);
    report();
  };
  for (const e of ['pause', 'ended', 'emptied']) m.addEventListener(e, stop);
  m.addEventListener('playing', report);
  report();
}

/** 系统或方向盘要求的动作。优先用应用自己的处理。 */
function act(action: string): void {
  const name = ({ prev: 'previoustrack', next: 'nexttrack' } as Record<string, string>)[action] ?? action;
  const own = handlers.get(name);
  if (own) own({ action: name as MediaSessionAction });
  else if (action === 'play') void last?.play().catch(() => {});
  if (action === 'pause') {
    for (const m of [...active]) if (isMusic(m)) m.pause();
    if (session?.playbackState === 'playing') { quiet(); session.playbackState = 'paused'; }
  } else if (action === 'play' && wake() && session?.playbackState === 'paused') session.playbackState = 'playing';
  report();
}
function quiet(): void {
  for (const c of contexts) if (c.state === 'running') { stopped.add(c); void c.suspend(); }
}
function wake(): boolean {
  const any = stopped.size > 0;
  for (const c of stopped) if (c.state === 'suspended') void c.resume();
  stopped.clear();
  return any;
}

function show(on: boolean): void {
  const changed = seen !== on;
  seen = on;
  if (changed) document.dispatchEvent(new Event('visibilitychange', { bubbles: true }));
  if (on) {
    if (changed) wake();
    return;
  }
  // 看不见的视频没有意义，也不该在后面出声。网页音频只有说明自己在播放时才继续。
  const videos = [...document.querySelectorAll('video')].filter((v) => !v.paused);
  videos.forEach((v) => v.pause());
  if (session && videos.length && ![...active].some(isMusic)) session.playbackState = 'paused';
  if (session?.playbackState !== 'playing') quiet();
  // 嵌入的其他网站管不住，留着就可能关不掉声音。
  tellShell('hidden', { keep: isPlaying() || !document.querySelector('iframe') });
  report();
}

/** 让标准写法有我们要的含义，页面自己的赋值照常生效。 */
function tap(proto: object, name: string, after: () => void): void {
  const d = Object.getOwnPropertyDescriptor(proto, name);
  if (!d?.set) return;
  Object.defineProperty(proto, name, { ...d, set(v) { d.set!.call(this, v); after(); } });
}

export function setUpMedia(): void {
  const real = Object.getOwnPropertyDescriptor(Document.prototype, 'visibilityState');
  const state = () => (seen ? real?.get?.call(document) ?? 'visible' : 'hidden');
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: state });
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => state() === 'hidden' });

  const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function (this: HTMLMediaElement) {
    const r = play.call(this);
    r.then(() => watch(this), () => {});
    return r;
  };
  document.addEventListener('playing', (e) => e.target instanceof HTMLMediaElement && watch(e.target), true);

  const names = ['AudioContext', 'webkitAudioContext'] as const;
  const w = window as unknown as Record<string, typeof AudioContext | undefined>;
  const Real = w.AudioContext;
  if (Real) {
    class Watched extends Real {
      constructor(o?: AudioContextOptions) {
        super(o);
        contexts.add(this);
        this.addEventListener('statechange', () => this.state === 'closed' && contexts.delete(this));
      }
    }
    Object.defineProperty(Watched, 'name', { value: 'AudioContext' });
    for (const n of names) if (w[n]) w[n] = Watched;
  }

  if (session) {
    const set = session.setActionHandler.bind(session);
    session.setActionHandler = (action, fn) => {
      if (fn) handlers.set(action, fn); else handlers.delete(action);
      set(action, fn);
      report();
    };
    tap(MediaSession.prototype, 'playbackState', report);
    tap(MediaSession.prototype, 'metadata', report);
  }

  window.addEventListener('message', (e) => {
    if (!fromShell(e)) return;
    if (e.data?.type === 'evuios:visible') show(!!e.data.visible);
    else if (e.data?.type === 'evuios:control') act(String(e.data.action));
  });
  on('media.key', ({ key }) => {
    // 应用自己处理按键时，不替它再做一遍。
    if (claimed && !appListens('media.key')) act(key === 'play_pause' ? (isPlaying() ? 'pause' : 'play') : key);
  });
}

/** 行车或暂停应用时，所有声音都停。 */
export function silence(): void {
  document.querySelectorAll<HTMLMediaElement>('video, audio').forEach((m) => m.pause());
  act('pause');
  quiet();
}
export { wake };
