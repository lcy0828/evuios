// 画出来的东西：手机到车的那条路，二维码。

const PHONE = '<g class="thing"><rect x="28" y="58" width="66" height="132" rx="14"/><path d="M53 68h16"/><rect class="see" x="37" y="100" width="48" height="30" rx="3"/><path class="faint" d="M37 144h48M37 156h30"/></g>';
const CAR = `<g class="thing" transform="translate(364 108) scale(1.1)">
  <path d="M4 48C4 41 7 37.500 14 35.500C28 31 43 28.500 58 26.500C71 16.500 86 9 109 9C135 9 157 17 176 26.500L188 29.500C193.500 31 196 37 195.500 44C195.200 48.500 193 51 189 51H176.500A17.500 17.500 0 0 0 141.500 51H62.500A17.500 17.500 0 0 0 27.500 51H8C5 51 4 50 4 48Z"/>
  <path class="faint" d="M67 27C78 19.500 90 14.800 106 14.500V27ZM112 14.500C130 15 146 19.500 160 27H112Z"/>
  <circle cx="45" cy="52" r="12.500"/><circle cx="159" cy="52" r="12.500"/><circle class="faint" cx="45" cy="52" r="4.500"/><circle class="faint" cx="159" cy="52" r="4.500"/>
  <path class="faint" d="M9 41.500l9-2.500M190 36.500h-8"/></g>`;
const STRAIGHT = 'M108 132C190 112 276 116 354 150';
const DETOUR = 'M108 116C140 -12 312 -22 358 138';

/** 直连时路是平的，绕道中转时高高拱起，中间有一站。元素一直是这几个，换一种走法时线会自己变过去。 */
export function road(way, stop = '') {
  const far = way === 'relay' || way === 'peer_relay';
  const d = far ? DETOUR : STRAIGHT;
  return `<svg class="road ${way ? '' : 'none'} ${far ? 'far' : ''}" viewBox="0 -28 600 234" aria-hidden="true" style="--way:path('${d}')"><path class="line" d="${d}"/><circle class="go" r="5"/>${PHONE}${CAR}<g class="stop"><circle cx="229" cy="19" r="8"/><text x="229" y="-5">${String(stop).replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')}</text></g></svg>`;
}

export const car = `<svg viewBox="0 0 200 68" aria-hidden="true">${CAR.replace('transform="translate(364 108) scale(1.1)"', '')}</svg>`;

/** `rows`：一行一个字符串，1 是黑的。 */
export function qr(rows) {
  const n = rows.length;
  let d = '';
  rows.forEach((r, y) => { for (const m of r.matchAll(/1+/g)) d += `M${m.index} ${y}h${m[0].length}v1h-${m[0].length}z`; });
  return `<svg viewBox="-3 -3 ${n + 6} ${n + 6}" role="img" aria-label="二维码" shape-rendering="crispEdges"><path d="${d}"/></svg>`;
}
