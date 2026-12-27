// 只画看得见的那些行，几万个文件也滚得动。
import { h } from './ui.js';

/** 看清楚再按下，至少要这么久。 */
const GLANCE = 400;

/** `place` 说现在是哪个文件夹。 */
export function list(row, place) {
  const inner = h('div.rows'), box = h('div.list', { tabIndex: -1 }, inner);
  let items = [], tall = 62, drawn = new Map(), asked = 0;

  // 手指要落下时列表自己变了，那里换成了别的，这一下就不算：人是照着刚才的样子点的。连着点两下也不会一下进两层。
  /** 刚换过的几份，第一份是 `GLANCE` 以前就在的。 */
  const lately = [];
  const tidy = () => { while (lately.length > 1 && performance.now() - lately[1].since > GLANCE) lately.shift(); };
  const under = ({ all, at }, y) => { const it = all[Math.floor((y - inner.getBoundingClientRect().top) / tall)]; return it && [at, it.in, it.name].join('\n'); };
  let early = false;
  box.addEventListener('pointerdown', (e) => {
    tidy();
    early = lately.length > 1 && under(lately[0], e.clientY) !== under(lately.at(-1), e.clientY);
    if (early) e.stopPropagation();
  }, true);
  for (const t of ['click', 'contextmenu']) box.addEventListener(t, (e) => { if (early && (e.detail > 0 || e.pointerType)) { e.preventDefault(); e.stopPropagation(); } }, true);

  function draw() {
    asked = 0;
    const from = Math.max(0, Math.floor(box.scrollTop / tall) - 6), to = Math.min(items.length, Math.ceil((box.scrollTop + box.clientHeight) / tall) + 6);
    const next = new Map();
    for (let i = from; i < to; i++) {
      const it = items[i];
      let r = drawn.get(it);
      if (!r) { r = row(it); inner.append(r); }
      r.style.transform = `translateY(${i * tall}px)`;
      next.set(it, r);
    }
    for (const [it, r] of drawn) if (next.get(it) !== r) r.remove();
    drawn = next;
  }
  const soon = () => { asked ||= requestAnimationFrame(draw); };
  box.addEventListener('scroll', soon, { passive: true });
  new ResizeObserver(() => { measure(); soon(); }).observe(box);
  function measure() {
    tall = parseFloat(getComputedStyle(box).getPropertyValue('--row')) || 62;
    inner.style.height = `${items.length * tall}px`;
  }
  return {
    box,
    /** 换成这些。留在原来的位置，除非说了 `top`。 */
    set(all, top) {
      items = all;
      tidy();
      lately.push({ since: performance.now(), all, at: place() });
      measure();
      if (top !== undefined) box.scrollTop = top;
      for (const r of drawn.values()) r.remove();
      drawn = new Map();
      draw();
    },
    /** 只重画这些，样子变了、内容没变时用。 */
    again() { for (const r of drawn.values()) r.remove(); drawn = new Map(); draw(); },
    row: (it) => drawn.get(it),
    see(it) {
      const at = items.indexOf(it) * tall;
      if (at < 0) return;
      if (at < box.scrollTop || at + tall > box.scrollTop + box.clientHeight) box.scrollTop = at - box.clientHeight / 2 + tall / 2;
      draw();
    },
    top: () => box.scrollTop,
  };
}
