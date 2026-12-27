//! 占满屏幕。浏览器自带的全屏会盖住系统弹窗，也叫不回顶栏，所以由外壳来做，标准写法也转到这里。
import { emit, fromShell, tellShell } from './client';

/** 外壳说了算：没有显示在屏幕上的应用不能全屏。 */
let full = false;
let shown: Element | null = null;
const waiting: ((ok: boolean) => void)[] = [];

export const isFull = (): boolean => full;

/** 收起顶栏，用上整块屏幕。返回实际结果，应用没有显示在屏幕上时为 false。车主点屏幕顶部能叫回顶栏。 */
export function fill(on: boolean): Promise<boolean> {
  return new Promise((done) => {
    waiting.push(done);
    tellShell('screen', { full: on });
  });
}

const CSS = `.evuios-full { position: fixed !important; inset: 0 !important; width: 100% !important; height: 100% !important; max-width: none !important; max-height: none !important;
  min-width: 0 !important; min-height: 0 !important; margin: 0 !important; box-sizing: border-box !important; transform: none !important; z-index: 2147483646; }
.evuios-full::backdrop { background: #000; }
video.evuios-full, canvas.evuios-full, img.evuios-full { object-fit: contain; }
:where(.evuios-full) { border: 0; padding: 0; background: transparent; color: inherit; overflow: hidden; }`;

function put(el: Element | null): void {
  if (el === shown) return;
  const old = shown;
  shown = el;
  if (old) {
    old.classList.remove('evuios-full');
    if (old.getAttribute('popover') === 'manual') old.removeAttribute('popover');
  }
  // 整个页面本来就占满。其他元素放到最上层，不受父元素的变形和裁剪影响。
  if (el && el !== document.documentElement && el !== document.body) {
    el.classList.add('evuios-full');
    if (el instanceof HTMLElement && !el.hasAttribute('popover') && !(el instanceof HTMLDialogElement)) {
      el.setAttribute('popover', 'manual');
      try { el.showPopover(); } catch { el.removeAttribute('popover'); }
    }
  }
  const on = el ?? old;
  for (const name of ['fullscreenchange', 'webkitfullscreenchange']) (on?.isConnected ? on : document).dispatchEvent(new Event(name, { bubbles: true }));
}

/** 让现成的播放器和游戏不用改就能全屏。 */
function standard(): void {
  const enter = async function (this: Element): Promise<void> {
    if (!this.isConnected) throw new TypeError('元素不在页面里');
    if (await fill(true)) return put(this);
    this.dispatchEvent(new Event('fullscreenerror', { bubbles: true }));
    throw new TypeError('应用没有显示在屏幕上，不能全屏');
  };
  const leave = async (): Promise<void> => {
    put(null);
    await fill(false);
  };
  const set = (o: object, name: string, d: PropertyDescriptor) => Object.defineProperty(o, name, { configurable: true, ...d });
  for (const n of ['requestFullscreen', 'webkitRequestFullscreen', 'webkitRequestFullScreen']) set(Element.prototype, n, { value: enter, writable: true });
  set(HTMLVideoElement.prototype, 'webkitEnterFullscreen', { value: enter, writable: true });
  for (const n of ['exitFullscreen', 'webkitExitFullscreen', 'webkitCancelFullScreen']) set(document, n, { value: leave, writable: true });
  for (const n of ['fullscreenElement', 'webkitFullscreenElement', 'webkitCurrentFullScreenElement']) set(document, n, { get: () => shown });
  for (const n of ['fullscreenEnabled', 'webkitFullscreenEnabled']) set(document, n, { get: () => true });
  for (const n of ['fullscreen', 'webkitIsFullScreen']) set(document, n, { get: () => !!shown });
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && shown) void leave();
  });
}

export function setUpScreen(): void {
  const style = document.createElement('style');
  style.textContent = CSS;
  (document.head ?? document.documentElement).append(style);
  standard();
  window.addEventListener('message', (e) => {
    if (!fromShell(e) || e.data?.type !== 'evuios:screen') return;
    const changed = full !== !!e.data.full;
    full = !!e.data.full;
    if (e.data.answer) waiting.shift()?.(full);
    if (!full) put(null);
    if (changed) emit('screen.changed', { full });
  });
}
