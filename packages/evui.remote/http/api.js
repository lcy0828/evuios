// 和后台程序说话。`now` 是它说的最新情况，变了就告诉 `onState` 登记过的。
const base = new URL('api/', document.baseURI);
export let now = null;
export let lost = false;
const heard = new Set();
export const onState = (fn) => heard.add(fn);
const say = () => heard.forEach((fn) => fn());

export const url = (path) => new URL(path, base).href;
async function ask(path, init) {
  let r;
  try { r = await fetch(url(path), init); } catch { throw new Error('和车机断开了，请稍后再试'); }
  const v = await r.json().catch(() => null);
  if (!r.ok) throw new Error(v?.error?.message ?? '没有成功，请稍后再试');
  return v;
}
export const get = (path) => ask(path);
/** 改动后后台会把新的情况带回来。 */
export async function post(path, body = {}) {
  const v = await ask(path, { method: 'POST', body: JSON.stringify(body) });
  if (v?.ok && path !== 'relay/try') { now = await get('state'); say(); }
  else if (v?.tailscale) { now = v; say(); }
  return v;
}

let losing;
async function listen() {
  const r = await fetch(url('live'));
  if (!r.ok) throw new Error();
  const from = r.body.pipeThrough(new TextDecoderStream()).getReader();
  // 至少 20 秒会来一次，隔太久就是断了。
  let rest = '', quiet;
  const wait = () => { clearTimeout(quiet); quiet = setTimeout(() => from.cancel().catch(() => {}), 45_000); };
  try {
    for (;;) {
      wait();
      const { done, value } = await from.read();
      if (done) return;
      const all = (rest + value).split('\n');
      rest = all.pop();
      const last = all.findLast((l) => l);
      if (!last) continue;
      clearTimeout(losing); losing = null;
      lost = false;
      now = JSON.parse(last);
      say();
    }
  } finally { clearTimeout(quiet); }
}
export async function begin() {
  for (;;) {
    await listen().catch(() => {});
    losing ??= setTimeout(() => { lost = true; say(); }, 4000);
    await new Promise((r) => setTimeout(r, 1200));
  }
}
