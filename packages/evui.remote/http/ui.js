// 建元素、只改变了的地方、弹层、复制。
const EVENTS = ['onclick', 'onchange', 'oninput', 'onsubmit', 'onkeydown'];

/** `h('p.note', { onclick }, 文字或元素…)`。内容里的 null、false 不显示。 */
export function h(what, ...kids) {
  const [tag, ...names] = what.split('.');
  const e = document.createElement(tag || 'div');
  if (names.length) e.className = names.join(' ');
  if (kids[0] && Object.getPrototypeOf(kids[0]) === Object.prototype) {
    for (const [k, v] of Object.entries(kids.shift())) {
      if (EVENTS.includes(k)) e[k] = v;
      else if (k === 'html') e.innerHTML = v;
      else if (k === 'checked') { e.checked = v; e.toggleAttribute('checked', v); }
      else if (v === true) e.setAttribute(k, '');
      else if (v != null && v !== false) e.setAttribute(k, v);
    }
  }
  e.append(...kids.flat(9).filter((k) => k != null && k !== false && k !== ''));
  return e;
}

/** 把 `a` 变成 `b` 的样子，没变的元素原样留着：开关的动画、正在流动的线都不会从头再来。 */
export function morph(a, b) {
  if (a.nodeName !== b.nodeName || a.dataset?.key !== b.dataset?.key) { a.replaceWith(b); return; }
  if (a.nodeType === 3) { if (a.data !== b.data) a.data = b.data; return; }
  for (const { name } of [...a.attributes]) if (!b.hasAttribute(name)) a.removeAttribute(name);
  for (const { name, value } of b.attributes) if (a.getAttribute(name) !== value) a.setAttribute(name, value);
  for (const k of EVENTS) if (a[k] !== b[k]) a[k] = b[k];
  if (a.type === 'checkbox' && !a.disabled) a.checked = b.checked;
  const old = [...a.childNodes], fresh = [...b.childNodes];
  fresh.forEach((n, i) => (old[i] ? morph(old[i], n) : a.append(n)));
  old.slice(fresh.length).forEach((n) => n.remove());
}

let toastEnd;
export function toast(text) {
  document.querySelector('.toast')?.remove();
  const e = h('div.toast', { role: 'status' }, text);
  document.body.append(e);
  clearTimeout(toastEnd);
  toastEnd = setTimeout(() => e.remove(), 4000);
}

/** 做一件要等的事：等的时候按钮不能再点，没成功就说为什么。 */
export async function busy(e, work) {
  const b = e?.currentTarget ?? e;
  if (b) b.disabled = true;
  try { return await work(); } catch (x) { toast(x.message); } finally { if (b) b.disabled = false; }
}

/**
 * 从下面或中间出来的一层。`work` 收到填好的内容，抛出的错误写在按钮上面。
 * @returns 关掉以后才有结果：点了 `ok` 是 true
 */
export function sheet({ title, body, ok, work, danger }) {
  return new Promise((done) => {
    const wrong = h('p.wrong', { hidden: true });
    const go = ok && h(`button.evui-btn.${danger ? 'evui-btn-danger' : 'evui-btn-primary'}`, { type: 'submit' }, ok);
    const form = h('form', { onsubmit: async (e) => {
      e.preventDefault();
      go.disabled = true; wrong.hidden = true;
      try { await work?.(new FormData(form)); end(true); } catch (x) { wrong.textContent = x.message; wrong.hidden = false; } finally { go.disabled = false; }
    } }, h('header', h('h2', title), h('button.x', { type: 'button', 'aria-label': '关闭', onclick: () => end(false) })), body, wrong, go);
    const d = h('dialog.sheet', form);
    const end = (v) => { d.close(); d.remove(); done(v); };
    d.oncancel = (e) => { e.preventDefault(); end(false); };
    d.onclick = (e) => { if (e.target === d) end(false); };
    document.body.append(d);
    d.showModal();
  });
}

/** 普通 http 网址里没有剪贴板接口，用老办法。 */
export async function copy(text, b) {
  try { await navigator.clipboard.writeText(text); } catch {
    const t = h('textarea', { readonly: true, style: 'position:fixed;opacity:0' });
    t.value = text;
    document.body.append(t);
    t.select();
    const ok = document.execCommand('copy');
    t.remove();
    if (!ok) return toast('没有复制成功，请长按选中');
  }
  const was = b.textContent;
  b.textContent = '已复制';
  setTimeout(() => { b.textContent = was; }, 1500);
}
