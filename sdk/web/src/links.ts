//! 去别的网站：应用的窗格不能整个变成别的网站，所以点到的链接、`window.open` 和脚本里的跳转都交给 EvuiOS 打开，现成的网页不用改。
import { boot, tellShell } from './client';

/** Navigation API 里用到的部分，TypeScript 还没有它的类型。 */
interface Going extends Event { destination: { url: string }; formData: FormData | null; downloadRequest: string | null }

/** 在车里用 `open` 打开：独立窗口，按清单检查。在手机和电脑上就是一个新标签。 */
export function setUpLinks(open: (url: string) => Promise<unknown>): void {
  const native = window.open.bind(window);
  const home = new URL(boot!.home, location.href).origin;
  // 应用自己放的框里，链接照常在框里打开。
  const isPane = window.parent === window.top;
  const page = (to: string): URL | null => {
    try {
      const u = new URL(to, document.baseURI);
      return u.protocol === 'https:' || u.protocol === 'http:' ? u : null;
    } catch {
      return null;
    }
  };
  /**
   * 从远程打开时，应用和 EvuiOS 在同一个网址下。应用的页面都在 `/app/` 里，其他的是 EvuiOS 的页面，例如 `files.share` 的下载页：
   * 它放不进窗格，也只有外壳打开时才带着车主的解锁。
   */
  const isOfEvuios = (u: URL) => !!boot!.base && u.origin === location.origin && !/^\/(app|api|sdk)\//.test(u.pathname);
  const isElsewhere = (u: URL) => isOfEvuios(u) || (u.origin !== location.origin && u.origin !== home);
  /** 指的是页面里的一个框，例如 `<iframe name="player">`。 */
  const isFrame = (target: string) => !target.startsWith('_') && !!document.querySelector(`iframe[name="${CSS.escape(target)}"]`);
  const leave = (u: URL) => {
    if (isOfEvuios(u)) return tellShell('open', { url: u.href });
    const tab = boot!.in_car ? null : native(u.href, '_blank');
    if (tab) tab.opener = null;
    else void open(u.href);
  };

  window.addEventListener('click', (e) => {
    if (e.defaultPrevented || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    const a = e.composedPath().find((x): x is HTMLAnchorElement => x instanceof HTMLAnchorElement && !!x.href);
    const u = a && page(a.href);
    if (!a || !u) return;
    const target = a.target || document.querySelector('base')?.target || '_self';
    if (isFrame(target)) return;
    if (isElsewhere(u)) {
      if (target === '_self' && !isPane) return;
      e.preventDefault();
      leave(u);
    } else if (target !== '_self' && isPane && !a.hasAttribute('download')) {
      // 车里没有标签页，离开了窗格的应用页面也不能运行。
      e.preventDefault();
      location.assign(u.href);
    }
  });

  window.open = (url = '', target = '_blank', features) => {
    const u = url === '' ? null : page(String(url));
    const here = target === '_self';
    if (!u || isFrame(target) || (here && !isPane)) return native(url, target, features);
    if (isElsewhere(u)) {
      if (!boot!.in_car && !here && !isOfEvuios(u)) return native(url, target, features);
      leave(u);
    } else {
      if (here || !isPane) return native(url, target, features);
      location.assign(u.href);
    }
    return null;
  };

  // 脚本里直接跳走的，例如 `location.href = '…'`。
  if (isPane) (window as { navigation?: EventTarget }).navigation?.addEventListener('navigate', (e) => {
    const { destination, formData, downloadRequest } = e as Going;
    const u = page(destination.url);
    // 提交到别处的表单换成打开网页会丢掉内容，不替它转。
    if (!u || !isElsewhere(u) || !e.cancelable || formData || downloadRequest !== null) return;
    e.preventDefault();
    leave(u);
  });
}
