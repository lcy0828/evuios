// 车况与工坊基础 DOM 工具、默认卡片模板和状态徽标求值。

export const $ = (id) => document.getElementById(id);

export function el(tag, attrs = {}, ...kids) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === false || v === null || v === undefined) continue;
    if (k === 'className') node.className = v;
    else if (k === 'textContent') node.textContent = v;
    else if (k.startsWith('on') && typeof v === 'function') node.addEventListener(k.slice(2).toLowerCase(), v);
    else if (k in node && k !== 'list' && k !== 'type' && typeof v === 'boolean') node[k] = v;
    else node.setAttribute(k, String(v));
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    node.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return node;
}

let toastTimer;
export function toast(text, level = 'info') {
  const box = $('toast');
  box.textContent = text;
  box.className = `ws-toast${level === 'warning' ? ' warn' : ''}`;
  box.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { box.hidden = true; }, 3200);
}

export const GEAR_ZH = { park: 'P 挡（已驻车）', reverse: 'R 挡', neutral: 'N 挡', drive: 'D 挡' };

export const BODY_ACTIONS = [
  { id: 'open_charge_port', label: '打开充电口', park_only: true },
  { id: 'open_frunk', label: '打开前备箱', park_only: true },
  { id: 'open_rear_trunk', label: '打开后备箱', park_only: true },
  { id: 'vent_windows', label: '车窗通风', park_only: false },
  { id: 'close_windows', label: '关闭车窗', park_only: false },
  { id: 'lock_doors', label: '锁车', park_only: true },
  { id: 'unlock_doors', label: '解锁车门', park_only: true },
];

export const PACK_SCHEMA = 'evui.workshop.cards/v1';

export function uid(prefix = 'c') {
  return `${prefix}_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 7)}`;
}

export function formatTime(ms) {
  if (!ms) return '';
  return new Date(ms).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

export function riskBadge(risk) {
  if (risk === 'critical') return el('span', { className: 'evui-tag ws-tag-danger' }, '高危');
  if (risk === 'secret') return el('span', { className: 'evui-tag evui-tag-warning' }, '密钥');
  return null;
}

export function formatRawValue(reading, revealedMap) {
  if (!reading) return { text: '读取中…', muted: true };
  if (reading.redacted) return { text: '<系统脱敏>', muted: true };
  if (reading.invalid) return { text: '<无效>', muted: true };
  if (reading.masked && !revealedMap?.has(reading.name)) return { text: reading.masked_preview || '•••', muted: false, masked: true };
  if (!reading.ok || reading.value === null || reading.value === undefined) return { text: '未读到', muted: true };
  const suffix = reading.unit ? (reading.unit === '%' ? '%' : ` ${reading.unit}`) : '';
  return { text: `${reading.value}${suffix}`, muted: false };
}

export function normalizeButton(b = {}) {
  const kind = ['raw_write', 'body', 'app_action', 'refresh'].includes(b.kind) ? b.kind : 'raw_write';
  return {
    id: typeof b.id === 'string' && b.id ? b.id : uid('b'),
    label: String(b.label || '执行').slice(0, 24),
    kind,
    style: ['default', 'primary', 'danger'].includes(b.style) ? b.style : 'default',
    name: typeof b.name === 'string' ? b.name.trim() : '',
    value: b.value === undefined || b.value === null ? '' : String(b.value),
    action: typeof b.action === 'string' ? b.action.trim() : '',
    payload: b.payload ?? null,
    park_only: b.park_only !== false && kind !== 'refresh',
    confirm: Boolean(b.confirm),
    notify: Boolean(b.notify),
  };
}

export function normalizeCard(c = {}) {
  const badge = c.badge && typeof c.badge === 'object' ? {
    source: ['none', 'raw', 'standard', 'state'].includes(c.badge.source) ? c.badge.source : 'none',
    key: typeof c.badge.key === 'string' ? c.badge.key.trim() : '',
    category: typeof c.badge.category === 'string' ? c.badge.category.trim() : '',
    label: typeof c.badge.label === 'string' ? c.badge.label.slice(0, 20) : '',
    unit: typeof c.badge.unit === 'string' ? c.badge.unit.slice(0, 12) : '',
    warn_op: ['none', 'eq', 'ne', 'lt', 'gt', 'contains'].includes(c.badge.warn_op) ? c.badge.warn_op : 'none',
    warn_val: c.badge.warn_val === undefined || c.badge.warn_val === null ? '' : String(c.badge.warn_val),
  } : { source: 'none', key: '', category: '', label: '', unit: '', warn_op: 'none', warn_val: '' };
  const buttons = Array.isArray(c.buttons) ? c.buttons.slice(0, 4).map(normalizeButton) : [];
  return {
    id: typeof c.id === 'string' && c.id ? c.id : uid('card'),
    title: String(c.title || '未命名卡片').slice(0, 32),
    subtitle: String(c.subtitle || '').slice(0, 80),
    badge,
    buttons,
  };
}

export function defaultCards() {
  return [
    normalizeCard({
      id: 'preset_body',
      title: '常用车身快捷控制',
      subtitle: '充电口、前备箱与车窗一键操作（需对应车身权限）',
      badge: { source: 'state', key: 'parked', label: '状态', warn_op: 'eq', warn_val: 'false' },
      buttons: [
        { id: 'b1', label: '打开充电口', kind: 'body', action: 'open_charge_port', style: 'primary', park_only: true, confirm: false },
        { id: 'b2', label: '打开前备箱', kind: 'body', action: 'open_frunk', style: 'default', park_only: true, confirm: true },
        { id: 'b3', label: '车窗通风', kind: 'body', action: 'vent_windows', style: 'default', park_only: false, confirm: false },
        { id: 'b4', label: '关闭车窗', kind: 'body', action: 'close_windows', style: 'default', park_only: false, confirm: false },
      ],
    }),
    normalizeCard({
      id: 'preset_battery',
      title: '电池与续航速览',
      subtitle: '绑定 12 类标准车况的电池剩余电量读数',
      badge: { source: 'standard', category: 'battery', key: 'soc', label: '电量', unit: '%', warn_op: 'lt', warn_val: '20' },
      buttons: [
        { id: 'b1', label: '刷新电池读数', kind: 'refresh', style: 'primary', park_only: false, confirm: false },
      ],
    }),
    normalizeCard({
      id: 'preset_raw_sentry',
      title: '哨兵状态原始变量模板',
      subtitle: '演示原始变量实时状态与 P 挡写入（自动记入恢复台账）',
      badge: { source: 'raw', key: 'VAPI_sentryMode', label: '哨兵', warn_op: 'eq', warn_val: 'true' },
      buttons: [
        { id: 'b1', label: '设为开启', kind: 'raw_write', name: 'VAPI_sentryMode', value: 'true', style: 'primary', park_only: true, confirm: false },
        { id: 'b2', label: '设为关闭', kind: 'raw_write', name: 'VAPI_sentryMode', value: 'false', style: 'default', park_only: true, confirm: false },
      ],
    }),
  ];
}

export function evaluateBadge(badge, ctx) {
  if (!badge || badge.source === 'none') return null;
  let rawVal = null;
  let display = '未读到';
  let unit = badge.unit || '';

  if (badge.source === 'state') {
    const st = ctx.vehicleState;
    if (st) {
      if (badge.key === 'parked') {
        rawVal = String(st.parked);
        display = st.parked ? '已驻车' : '行驶/未驻车';
      } else if (badge.key === 'gear') {
        rawVal = st.gear?.value ?? null;
        display = rawVal ? (GEAR_ZH[rawVal] || rawVal) : '未知';
      } else if (badge.key === 'soc') {
        rawVal = st.soc?.value ?? null;
        display = rawVal !== null ? `${rawVal}%` : '未知';
      } else if (badge.key === 'speed') {
        rawVal = st.speed?.value ?? null;
        display = rawVal !== null ? `${rawVal} km/h` : '未知';
      }
    }
  } else if (badge.source === 'raw' && badge.key) {
    const r = ctx.rawReadings[badge.key];
    if (r) {
      if (r.redacted) display = '<脱敏>';
      else if (r.masked) display = '•••';
      else if (r.ok && r.value !== null && r.value !== undefined) {
        rawVal = r.value;
        const u = unit || r.unit || '';
        display = `${r.value}${u ? (u === '%' ? '%' : ` ${u}`) : ''}`;
      }
    }
  } else if (badge.source === 'standard' && badge.key) {
    const r = ctx.stdReadings[badge.key];
    if (r) {
      if (r.reason === 'permission_denied') display = '未授权';
      else if (r.value !== null && r.value !== undefined) {
        rawVal = r.value;
        const u = unit || r.unit || '';
        const textVal = typeof r.value === 'boolean' ? (r.value ? '是' : '否') : String(r.value);
        display = `${textVal}${u ? (u === '%' ? '%' : ` ${u}`) : ''}`;
      }
    }
  }

  let tone = rawVal === null ? 'muted' : 'ok';
  if (rawVal !== null && badge.warn_op && badge.warn_op !== 'none' && badge.warn_val !== '') {
    const s = String(rawVal);
    const w = String(badge.warn_val);
    const n1 = Number(s);
    const n2 = Number(w);
    const hit =
      (badge.warn_op === 'eq' && s.toLowerCase() === w.toLowerCase()) ||
      (badge.warn_op === 'ne' && s.toLowerCase() !== w.toLowerCase()) ||
      (badge.warn_op === 'lt' && Number.isFinite(n1) && Number.isFinite(n2) && n1 < n2) ||
      (badge.warn_op === 'gt' && Number.isFinite(n1) && Number.isFinite(n2) && n1 > n2) ||
      (badge.warn_op === 'contains' && s.toLowerCase().includes(w.toLowerCase()));
    if (hit) tone = 'warn';
  }
  return { text: badge.label ? `${badge.label}：${display}` : display, tone };
}
