//! 页面与外壳的配合：报到、按应用自己的要求在行驶中停下视频或声音、主题。
import { boot, fromShell, on, tellShell } from './client';
import { setUpMedia, silence, wake } from './media';
import { isFull, setUpScreen } from './screen';

/** 清单里写了 `video_park_only`。 */
function lockVideo(): void {
  let locked = false;
  const style = document.createElement('style');
  style.textContent = `html.evuios-video-locked video, html.evuios-video-locked iframe { visibility: hidden !important; }
.evuios-video-note { position: fixed; left: 50%; bottom: 24px; transform: translateX(-50%); z-index: 2147483647; padding: 12px 20px; border-radius: 12px;
  background: rgba(17,18,21,.94); color: #fff; font: 600 16px sans-serif; pointer-events: none; }`;
  const note = document.createElement('div');
  note.className = 'evuios-video-note';
  note.textContent = '行驶中不能观看视频，停车挂 P 挡后继续';
  const has = () => [...document.querySelectorAll('video, iframe')].some((e) => e.getClientRects().length > 0);
  const apply = () => {
    (document.head ?? document.documentElement).append(style);
    document.documentElement.classList.toggle('evuios-video-locked', locked);
    if (locked) document.querySelectorAll('video').forEach((v) => v.pause());
    if (locked && has()) document.body?.append(note);
    else note.remove();
  };
  document.addEventListener('play', (e) => {
    if (locked && e.target instanceof HTMLVideoElement) {
      e.target.pause();
      apply();
    }
  }, true);
  window.addEventListener('message', (e) => {
    if (fromShell(e) && e.data?.type === 'evuios:car' && locked !== e.data.driving) {
      locked = e.data.driving === true;
      // 占满屏幕的多半就是它，停下后只剩一块空白。
      if (locked && isFull() && has()) void document.exitFullscreen();
      apply();
    }
  });
  document.addEventListener('DOMContentLoaded', apply);
  // 视频可能在行驶中才显示出来。
  setInterval(() => locked && apply(), 1000);
}

/** 应用嵌在外壳的框里，浏览器把它当作第三方，没有写明 `SameSite=None` 的 cookie 不会留下。
 *  网页里的普通写法由这里补上，自带程序发来的由 EvuiOS 补上。 */
function setUpCookies(): void {
  const { get, set } = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie')!;
  Object.defineProperty(document, 'cookie', {
    configurable: true,
    enumerable: true,
    get: () => get!.call(document),
    set: (v) => set!.call(document, `${String(v).replace(/;\s*(domain|partitioned|samesite|secure)\s*(=[^;]*)?(?=;|$)/gi, '')}; SameSite=None; Secure; Partitioned`),
  });
}

function applyTheme(light: boolean): void {
  document.documentElement.dataset.theme = light ? 'light' : 'dark';
}

/** 返回 false：这个页面不该继续运行。 */
export function setUp(): boolean {
  if (!boot) return false;
  if (window.parent === window) {
    // 单独打开的应用问不了车主，改到外壳里打开。
    location.replace(`${boot.home}/open/${boot.app_id}`);
    return false;
  }
  setUpScreen();
  setUpMedia();
  if (boot.own_origin) setUpCookies();
  tellShell('hello', { session: boot.session });
  applyTheme(boot.light);
  if (boot.video_lock) lockVideo();
  // 写了 `park_only` 的由外壳遮住画面，声音也要停。
  else if (boot.driving === 'park_only') {
    let moving = false;
    window.addEventListener('message', (e) => {
      if (!fromShell(e) || e.data?.type !== 'evuios:car' || moving === e.data.driving) return;
      moving = e.data.driving === true;
      if (moving) silence();
      else wake();
    });
  }
  on('theme.changed', ({ light }) => {
    applyTheme(light);
    const href = `/sdk/v1/evuios.css?t=${Date.now()}`;
    document.querySelectorAll<HTMLLinkElement>('link[rel~="stylesheet"][href*="/sdk/v1/evuios.css"]').forEach((old) => {
      const next = document.createElement('link');
      next.rel = 'stylesheet';
      next.href = href;
      next.onload = () => old.remove();
      next.onerror = () => next.remove();
      old.after(next);
    });
  });
  on('app.suspend', silence);
  return true;
}
