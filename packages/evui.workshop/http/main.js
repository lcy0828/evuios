// 车况与工坊主入口：全量信号、变化捕捉、收藏盯盘、功能卡工坊。
import {
  $, BODY_ACTIONS, GEAR_ZH, PACK_SCHEMA, defaultCards, el, evaluateBadge,
  formatRawValue, formatTime, normalizeButton, normalizeCard, riskBadge, toast, uid,
} from './ui.js';

const STORAGE_WATCH = 'workshop.watchlist';
const STORAGE_CARDS = 'workshop.cards';
const STORAGE_RECEIPTS = 'workshop.receipts';
const PAGE_SIZE = 50;

const state = {
  tab: 'explorer',
  vehicleState: null,
  catalog: { categories: [], signals: [] },
  helpingApps: [],
  services: [],
  prefixes: [],
  dictEntries: 0,
  totalSignals: 0,

  // Tab 1: 全量信号
  exp: { offset: 0, total: 0, items: [], readings: {}, revealed: new Set(), loading: false },

  // Tab 2: 变化捕捉
  diff: { snapshotId: null, count: 0, changed: [], busy: false },

  // Tab 3: 收藏盯盘
  watch: { names: [], readings: {}, prev: {}, changedAt: {}, revealed: new Set(), timer: null },

  // Tab 4: 功能卡工坊
  cards: [],
  receipts: {},
  cardRawReadings: {},
  cardStdReadings: {},
  busyCardBtn: null,
};

function showBanner(text, actionLabel, onAction) {
  const box = $('banner');
  if (!text) {
    box.hidden = true;
    box.replaceChildren();
    return;
  }
  box.hidden = false;
  box.replaceChildren(
    el('span', { className: 'evui-small' }, text),
    actionLabel ? el('button', { className: 'evui-btn evui-btn-primary', onclick: onAction }, actionLabel) : null,
  );
}

function updateHeader() {
  const st = state.vehicleState;
  const gearEl = $('pill-gear');
  if (!st) {
    gearEl.textContent = '挡位：离线';
    gearEl.className = 'evui-tag';
  } else {
    const g = st.gear?.value;
    gearEl.textContent = st.parked ? 'P 挡 · 已停稳' : `挡位：${GEAR_ZH[g] || '未知'}`;
    gearEl.className = `evui-tag ${st.parked ? 'evui-tag-success' : 'evui-tag-warning'}`;
  }
  $('pill-count').textContent = state.totalSignals ? `目录：${state.totalSignals} 项 · 词典 ${state.dictEntries}` : '目录：待加载';
  $('watch-badge').textContent = String(state.watch.names.length);
  $('cards-badge').textContent = String(state.cards.length);
}

function fillSelect(select, values, firstLabel) {
  const cur = select.value;
  select.replaceChildren(
    el('option', { value: '' }, firstLabel),
    ...values.map((v) => el('option', { value: v, selected: v === cur }, v)),
  );
}

// ---------------------------------------------------------------- 存储

async function loadSaved() {
  const [w, c, r] = await Promise.all([
    evuios.storage.get(STORAGE_WATCH).catch(() => null),
    evuios.storage.get(STORAGE_CARDS).catch(() => null),
    evuios.storage.get(STORAGE_RECEIPTS).catch(() => null),
  ]);
  state.watch.names = Array.isArray(w) ? [...new Set(w.filter((x) => typeof x === 'string' && x.trim()))] : [];
  state.cards = Array.isArray(c) ? c.map(normalizeCard) : defaultCards();
  state.receipts = r && typeof r === 'object' ? r : {};
  updateHeader();
}

const saveWatch = () => evuios.storage.set(STORAGE_WATCH, state.watch.names).catch(() => {});
const saveCards = () => evuios.storage.set(STORAGE_CARDS, state.cards).catch(() => {});
const saveReceipts = () => evuios.storage.set(STORAGE_RECEIPTS, state.receipts).catch(() => {});

function toggleWatch(name) {
  const idx = state.watch.names.indexOf(name);
  if (idx >= 0) {
    state.watch.names.splice(idx, 1);
    toast(`已移出盯盘：${name}`);
  } else {
    state.watch.names.unshift(name);
    toast(`已加入收藏盯盘：${name}`);
  }
  saveWatch();
  updateHeader();
  if (state.tab === 'explorer') renderExplorer();
  if (state.tab === 'diff') renderDiff();
  if (state.tab === 'watch') pollWatch();
}

// ---------------------------------------------------------------- Tab 1: 全量信号

async function loadExplorer({ refresh = false, resetOffset = false } = {}) {
  if (resetOffset) state.exp.offset = 0;
  state.exp.loading = true;
  renderExplorer();
  try {
    const opts = {
      offset: state.exp.offset,
      limit: PAGE_SIZE,
      ...(refresh && { refresh: true }),
    };
    const svc = $('exp-service').value;
    const pref = $('exp-prefix').value;
    const q = $('exp-query').value.trim();
    const valQ = $('exp-val').value.trim();
    if (svc) opts.service = svc;
    if (pref) opts.prefix = pref;
    if (q) opts.query = q;
    if (valQ) opts.value_contains = valQ;

    const res = await evuios.vehicle.raw.index(opts);
    showBanner(null);
    state.services = res.services || [];
    state.prefixes = res.prefixes || [];
    state.dictEntries = res.dict_entries || 0;
    if (!svc && !pref && !q && !valQ) state.totalSignals = res.total;
    fillSelect($('exp-service'), state.services, '全部服务');
    fillSelect($('exp-prefix'), state.prefixes, '全部前缀');
    fillSelect($('diff-service'), state.services, '全部服务（最多 1200 项）');
    fillSelect($('diff-prefix'), state.prefixes, '全部前缀');

    state.exp.total = res.total;
    state.exp.items = res.items || [];
    state.exp.readings = {};
    state.exp.loading = false;
    updateHeader();
    renderExplorer();

    const names = state.exp.items.map((x) => x.name);
    if (names.length > 0) {
      const readings = await evuios.vehicle.raw.read(names);
      state.exp.readings = readings || {};
      renderExplorer();
    }
  } catch (e) {
    state.exp.loading = false;
    renderExplorer();
    handleRawError(e, () => loadExplorer({ refresh }));
  }
}

function handleRawError(e, retry) {
  if (e?.code === 'permission_required' || e?.code === 'permission_denied') {
    showBanner('需要「读取全部原始车况」权限才能查看 6000+ 原始变量目录与读数。', '申请权限', async () => {
      await evuios.permissions.request('vehicle.raw.read');
      retry?.();
    });
  } else {
    showBanner(`读取原始车况失败：${e?.message || e}`, '重试', retry);
  }
}

function renderExplorer() {
  const { items, readings, offset, total, loading, revealed } = state.exp;
  const page = Math.floor(offset / PAGE_SIZE) + 1;
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  $('exp-page').textContent = `第 ${page} / ${pages} 页`;
  $('exp-prev').disabled = loading || offset <= 0;
  $('exp-next').disabled = loading || offset + PAGE_SIZE >= total;
  $('exp-meta').textContent = loading
    ? '正在检索变量目录并批量读取当前页…'
    : `匹配 ${total} 项（当前页显示 ${items.length} 项），内置中文词典已收录 ${state.dictEntries} 项。`;

  const box = $('exp-list');
  if (loading && !items.length) {
    box.replaceChildren(el('div', { className: 'evui-empty' }, '正在加载原始变量目录…'));
    return;
  }
  if (!items.length) {
    box.replaceChildren(el('div', { className: 'evui-empty' }, '没有匹配的原始变量，可清空筛选条件或点刷新目录。'));
    return;
  }

  box.replaceChildren(...items.map((item) => {
    const r = readings[item.name];
    const fmt = formatRawValue(r, revealed);
    const watched = state.watch.names.includes(item.name);
    return el('div', { className: 'evui-item ws-sig-row' },
      el('div', { className: 'ws-sig-main evui-grow' },
        el('div', { className: 'ws-sig-head' },
          el('strong', {}, item.title_zh || item.name),
          riskBadge(item.risk),
          el('span', { className: 'evui-tag' }, item.group_zh || item.prefix),
          item.service && el('span', { className: 'evui-small evui-muted' }, item.service),
        ),
        el('div', { className: 'ws-mono evui-muted' }, item.name),
        item.note_zh && el('div', { className: 'evui-small evui-muted' }, item.note_zh),
      ),
      el('div', { className: 'ws-val-box' },
        el('span', { className: `ws-val-pill${fmt.muted ? ' muted' : ''}`, title: fmt.text }, fmt.text),
        fmt.masked && el('button', {
          className: 'evui-btn',
          onclick: async () => {
            try {
              const res = await evuios.vehicle.raw.read([item.name], true);
              state.exp.revealed.add(item.name);
              if (res[item.name]) state.exp.readings[item.name] = res[item.name];
              renderExplorer();
            } catch (err) { toast(err.message, 'warning'); }
          },
        }, '显示原文'),
        el('div', { className: 'ws-actions' },
          el('button', { className: `evui-btn${watched ? ' evui-btn-primary' : ''}`, onclick: () => toggleWatch(item.name) }, watched ? '★ 已收藏' : '☆ 收藏'),
          el('button', { className: 'evui-btn', onclick: () => openWriteDialog(item, r) }, '修改'),
          el('button', { className: 'evui-btn', onclick: () => openCardDialog(cardFromSignal(item, r)) }, '+ 建卡'),
        ),
      ),
    );
  }));
}

// ---------------------------------------------------------------- Tab 2: 变化捕捉

async function diffStart() {
  state.diff.busy = true;
  renderDiff();
  try {
    const opts = { action: 'start' };
    const svc = $('diff-service').value;
    const pref = $('diff-prefix').value;
    if (svc) opts.service = svc;
    if (pref) opts.prefix = pref;
    const res = await evuios.vehicle.raw.diff(opts);
    state.diff.snapshotId = res.snapshot_id;
    state.diff.count = res.count;
    state.diff.changed = [];
    toast(`已记录基线，共 ${res.count} 个变量`);
  } catch (e) {
    toast(`建立基线失败：${e.message}`, 'warning');
  } finally {
    state.diff.busy = false;
    renderDiff();
  }
}

async function diffCompare() {
  if (!state.diff.snapshotId) return;
  state.diff.busy = true;
  renderDiff();
  try {
    const res = await evuios.vehicle.raw.diff({ action: 'compare', snapshot_id: state.diff.snapshotId });
    state.diff.changed = res.changed || [];
    toast(state.diff.changed.length ? `捕捉到 ${state.diff.changed.length} 个变化变量` : '暂时没有变量发生变化');
  } catch (e) {
    toast(`对比失败：${e.message}`, 'warning');
  } finally {
    state.diff.busy = false;
    renderDiff();
  }
}

async function diffClear() {
  if (!state.diff.snapshotId) return;
  const sid = state.diff.snapshotId;
  state.diff.snapshotId = null;
  state.diff.count = 0;
  state.diff.changed = [];
  renderDiff();
  await evuios.vehicle.raw.diff({ action: 'clear', snapshot_id: sid }).catch(() => {});
  toast('已清空基线');
}

function renderDiff() {
  const { snapshotId, count, changed, busy } = state.diff;
  $('diff-start').disabled = busy;
  $('diff-compare').disabled = busy || !snapshotId;
  $('diff-clear').disabled = busy || !snapshotId;
  $('diff-status').textContent = busy
    ? '正在批量读取车机变量，请稍候…'
    : snapshotId
      ? `基线 ${snapshotId} 已就绪（共 ${count} 个变量）。现在去操作车机开关或功能，然后点击「对比变化」。`
      : '尚未建立基线。缩小服务或前缀范围可更快完成对比。';

  const box = $('diff-list');
  if (!snapshotId && !changed.length) {
    box.replaceChildren(el('div', { className: 'evui-empty' }, '点击「开始捕捉基线」后操作车机，即可自动定位变化的变量名。'));
    return;
  }
  if (snapshotId && !changed.length) {
    box.replaceChildren(el('div', { className: 'evui-empty' }, '还没有捕捉到变化，请先操作车机功能再点「对比变化」。'));
    return;
  }
  box.replaceChildren(...changed.map((d) => {
    const watched = state.watch.names.includes(d.name);
    const meta = { name: d.name, title_zh: d.title_zh, risk: d.risk, unit: d.unit };
    return el('div', { className: 'evui-item ws-sig-row' },
      el('div', { className: 'ws-sig-main evui-grow' },
        el('div', { className: 'ws-sig-head' }, el('strong', {}, d.title_zh || d.name), riskBadge(d.risk)),
        el('div', { className: 'ws-mono evui-muted' }, d.name),
      ),
      el('div', { className: 'ws-val-box' },
        el('div', { className: 'ws-diff-arrow' },
          el('span', { className: 'ws-val-pill muted' }, d.before ?? 'null'),
          el('span', { className: 'evui-muted' }, '→'),
          el('span', { className: 'ws-val-pill changed' }, d.after ?? 'null'),
        ),
        el('div', { className: 'ws-actions' },
          el('button', { className: `evui-btn${watched ? ' evui-btn-primary' : ''}`, onclick: () => toggleWatch(d.name) }, watched ? '★ 已收藏' : '☆ 收藏'),
          d.before !== null && el('button', { className: 'evui-btn', onclick: () => openWriteDialog(meta, { value: d.after }, d.before) }, '回写旧值'),
          el('button', { className: 'evui-btn', onclick: () => openCardDialog(cardFromSignal(meta, { value: d.after })) }, '+ 建卡'),
        ),
      ),
    );
  }));
}

// ---------------------------------------------------------------- Tab 3: 收藏盯盘

function stopWatchTimer() {
  if (state.watch.timer) {
    clearInterval(state.watch.timer);
    state.watch.timer = null;
  }
}

function startWatchTimer() {
  stopWatchTimer();
  if (state.tab !== 'watch') return;
  pollWatch();
  state.watch.timer = setInterval(() => {
    if (state.tab === 'watch' && !document.hidden) pollWatch();
  }, 1500);
}

async function pollWatch() {
  const names = state.watch.names.slice(0, 120);
  if (!names.length) {
    renderWatch();
    return;
  }
  try {
    const res = await evuios.vehicle.raw.read(names);
    const now = Date.now();
    for (const [k, r] of Object.entries(res || {})) {
      const old = state.watch.readings[k];
      if (old && old.value !== r.value) {
        state.watch.prev[k] = old.value;
        state.watch.changedAt[k] = now;
      }
      if (!state.watch.revealed.has(k) || !r.masked) {
        state.watch.readings[k] = r;
      }
    }
    renderWatch();
  } catch (e) {
    handleRawError(e, pollWatch);
  }
}

function renderWatch() {
  const box = $('watch-list');
  const names = state.watch.names;
  if (!names.length) {
    box.replaceChildren(el('div', { className: 'evui-empty' }, '还没有收藏的变量。可在「全量信号」或「变化捕捉」里点击收藏，或在上方直接输入变量名。'));
    return;
  }
  const now = Date.now();
  box.replaceChildren(...names.map((name) => {
    const r = state.watch.readings[name];
    const fmt = formatRawValue(r, state.watch.revealed);
    const changedAt = state.watch.changedAt[name];
    const fresh = changedAt && now - changedAt < 8000;
    const prevVal = state.watch.prev[name];
    const meta = { name, title_zh: r?.title_zh, risk: r?.risk || 'normal', unit: r?.unit };
    return el('div', { className: 'evui-item ws-sig-row' },
      el('div', { className: 'ws-sig-main evui-grow' },
        el('div', { className: 'ws-sig-head' }, el('strong', {}, r?.title_zh || name), riskBadge(r?.risk)),
        el('div', { className: 'ws-mono evui-muted' }, name),
        changedAt && el('div', { className: 'evui-small evui-muted' }, `最近变化 ${formatTime(changedAt)}（前值：${prevVal ?? 'null'}）`),
      ),
      el('div', { className: 'ws-val-box' },
        el('span', { className: `ws-val-pill${fmt.muted ? ' muted' : ''}${fresh ? ' changed' : ''}` }, fmt.text),
        fmt.masked && el('button', {
          className: 'evui-btn',
          onclick: async () => {
            try {
              const res = await evuios.vehicle.raw.read([name], true);
              state.watch.revealed.add(name);
              if (res[name]) state.watch.readings[name] = res[name];
              renderWatch();
            } catch (err) { toast(err.message, 'warning'); }
          },
        }, '显示原文'),
        el('div', { className: 'ws-actions' },
          el('button', { className: 'evui-btn', onclick: () => openWriteDialog(meta, r) }, '修改'),
          el('button', { className: 'evui-btn', onclick: () => openCardDialog(cardFromSignal(meta, r)) }, '+ 建卡'),
          el('button', { className: 'evui-btn', onclick: () => toggleWatch(name) }, '移出'),
        ),
      ),
    );
  }));
}

// ---------------------------------------------------------------- 修改原始变量弹窗

function openWriteDialog(item, reading, suggestedVal) {
  const dlg = $('write-dlg');
  const curVal = reading?.masked ? '' : (reading?.value ?? '');
  const input = el('input', {
    className: 'evui-input',
    value: suggestedVal !== undefined && suggestedVal !== null ? String(suggestedVal) : curVal,
    placeholder: '输入要写入的新值（如 true、false、0、1、22）',
  });
  const resultBox = el('div', { className: 'evui-small', style: 'min-height:20px' });
  const isCritical = item.risk === 'critical';
  const parked = state.vehicleState?.parked === true;

  const chips = ['true', 'false', '0', '1', '2'].map((v) =>
    el('button', { type: 'button', className: 'evui-btn', onclick: () => { input.value = v; input.focus(); } }, v));

  const submitBtn = el('button', {
    type: 'button',
    className: `evui-btn ${isCritical ? 'evui-btn-danger' : 'evui-btn-primary'}`,
    onclick: async () => {
      const val = input.value.trim();
      if (!val) {
        resultBox.textContent = '请先输入要写入的值。';
        return;
      }
      submitBtn.disabled = true;
      resultBox.textContent = '正在写入车机总线…';
      try {
        const t0 = performance.now();
        const r = await evuios.vehicle.raw.write(item.name, val);
        const ms = Math.round(performance.now() - t0);
        resultBox.textContent = `已写入（${ms}ms）：${r.prev ?? '未知'} → ${r.now ?? val}${r.ledger_tracked ? ' · 已记入恢复台账' : ''}`;
        toast(`已修改 ${item.name} = ${r.now ?? val}`);
        if (state.tab === 'explorer') loadExplorer();
        if (state.tab === 'watch') pollWatch();
        if (state.tab === 'cards') refreshCards();
      } catch (e) {
        resultBox.textContent = `写入失败：${e.message}`;
        toast(e.message, 'warning');
      } finally {
        submitBtn.disabled = false;
      }
    },
  }, isCritical ? '确认高危写入' : '写入变量');

  dlg.replaceChildren(
    el('div', { className: 'evui-stack' },
      el('div', { className: 'evui-row' },
        el('h2', { className: 'evui-heading evui-grow' }, `修改原始变量：${item.title_zh || item.name}`),
        riskBadge(item.risk),
      ),
      el('div', { className: 'ws-mono evui-muted' }, `${item.name} · 当前值：${reading?.masked ? '•••（密钥）' : (reading?.value ?? '未知')}`),
      !parked && el('div', { className: 'evui-card evui-small', style: 'border-color:var(--evui-warning)' }, '当前未确认挂入 P 挡停稳，写入将会被系统拦截。'),
      isCritical && el('div', { className: 'evui-card evui-small', style: 'border-color:var(--evui-danger)' }, '高危变量提示：需先在「设置 → 高级」开启「允许高危原始变量写入」，并且每次写入都会弹出系统红字强确认。'),
      el('div', { className: 'ws-field' },
        el('label', {}, '新值（写入前自动保存原值到恢复台账，可在「设置 → 车辆与系统 → 恢复」一键撤销）'),
        input,
      ),
      el('div', { className: 'ws-chips' }, el('span', { className: 'evui-small evui-muted', style: 'align-self:center' }, '常用值：'), ...chips),
      resultBox,
      el('div', { className: 'evui-row', style: 'justify-content:flex-end' },
        el('button', { type: 'button', className: 'evui-btn', onclick: () => dlg.close() }, '关闭'),
        submitBtn,
      ),
    ),
  );
  dlg.showModal();
}

// ---------------------------------------------------------------- Tab 4: 功能卡工坊

function cardFromSignal(item, reading) {
  const cur = reading?.value;
  const alt = cur === 'true' ? 'false' : cur === 'false' ? 'true' : cur === '1' ? '0' : '1';
  return normalizeCard({
    id: uid('card'),
    title: item.title_zh || item.name,
    subtitle: `原始变量 ${item.name}`,
    badge: { source: 'raw', key: item.name, label: '当前', unit: item.unit || '', warn_op: 'none', warn_val: '' },
    buttons: [
      { id: uid('b'), label: `设为 ${alt}`, kind: 'raw_write', name: item.name, value: alt, style: 'primary', park_only: true, confirm: item.risk === 'critical' },
      { id: uid('b'), label: '刷新读数', kind: 'refresh', style: 'default', park_only: false, confirm: false },
    ],
  });
}

async function refreshCards() {
  const rawKeys = new Set();
  const stdByCat = new Map();
  for (const c of state.cards) {
    if (c.badge?.source === 'raw' && c.badge.key) rawKeys.add(c.badge.key);
    if (c.badge?.source === 'standard' && c.badge.key) {
      const sig = state.catalog.signals.find((s) => s.id === c.badge.key);
      const cat = c.badge.category || sig?.category || 'battery';
      if (!stdByCat.has(cat)) stdByCat.set(cat, []);
      stdByCat.get(cat).push(c.badge.key);
    }
  }
  const tasks = [];
  if (rawKeys.size > 0) {
    tasks.push(
      evuios.vehicle.raw.read([...rawKeys].slice(0, 120))
        .then((r) => { state.cardRawReadings = r || {}; })
        .catch(() => {}),
    );
  }
  for (const [cat, ids] of stdByCat.entries()) {
    tasks.push(
      evuios.vehicle.signals({ category: cat, ids })
        .then((r) => { Object.assign(state.cardStdReadings, r || {}); })
        .catch(() => {}),
    );
  }
  await Promise.allSettled(tasks);
  renderCards();
}

async function runCardButton(card, btn) {
  const key = `${card.id}:${btn.id}`;
  if (state.busyCardBtn) return;
  if (btn.park_only && state.vehicleState && !state.vehicleState.parked) {
    const msg = '此按钮要求车辆挂入 P 挡停稳后再执行';
    state.receipts[card.id] = { label: btn.label, ok: false, text: msg, at: Date.now(), ms: 0 };
    saveReceipts();
    renderCards();
    toast(msg, 'warning');
    return;
  }
  if (btn.confirm) {
    const ok = await confirmAction(`执行「${card.title} → ${btn.label}」？`, btn.kind === 'raw_write' ? `将把原始变量 ${btn.name} 设为 ${btn.value}（写入前自动记入恢复台账）。` : '确认立即执行该操作？');
    if (!ok) {
      state.receipts[card.id] = { label: btn.label, ok: false, text: '已取消', at: Date.now(), ms: 0 };
      saveReceipts();
      renderCards();
      return;
    }
  }
  state.busyCardBtn = key;
  renderCards();
  const t0 = performance.now();
  try {
    let summary = '已执行';
    if (btn.kind === 'refresh') {
      await refreshCards();
      summary = '已刷新状态读数';
    } else if (btn.kind === 'raw_write') {
      if (!btn.name) throw new Error('按钮未配置变量名');
      const r = await evuios.vehicle.raw.write(btn.name, btn.value);
      summary = `${r.prev ?? '未知'} → ${r.now ?? btn.value}${r.ledger_tracked ? '（台账可恢复）' : ''}`;
    } else if (btn.kind === 'body') {
      if (!btn.action) throw new Error('按钮未选择车身动作');
      const r = await evuios.vehicle.command(btn.action);
      summary = r.outcome === 'confirmed' ? '已确认完成' : '指令已发送';
    } else if (btn.kind === 'app_action') {
      if (!btn.action) throw new Error('按钮未选择应用动作');
      const r = await evuios.actions.run(btn.action, btn.payload ?? null);
      summary = r === null || r === undefined ? '应用已执行' : `返回：${typeof r === 'string' ? r : JSON.stringify(r)}`;
    }
    const ms = Math.round(performance.now() - t0);
    state.receipts[card.id] = { label: btn.label, ok: true, text: summary, at: Date.now(), ms };
    saveReceipts();
    toast(`${card.title}：${summary}`);
    if (btn.notify) evuios.notify(`${card.title} · ${btn.label}：${summary}`, 'info').catch(() => {});
    if (btn.kind !== 'refresh') await refreshCards();
  } catch (e) {
    const ms = Math.round(performance.now() - t0);
    const msg = e?.code === 'cancelled_by_owner' ? '你在系统弹窗中取消了操作' : (e?.message || String(e));
    state.receipts[card.id] = { label: btn.label, ok: false, text: msg, at: Date.now(), ms };
    saveReceipts();
    toast(msg, 'warning');
    if (btn.notify) evuios.notify(`${card.title} · ${btn.label} 失败：${msg}`, 'warning').catch(() => {});
  } finally {
    state.busyCardBtn = null;
    renderCards();
  }
}

function confirmAction(title, body) {
  return new Promise((resolve) => {
    const dlg = $('write-dlg');
    const done = (v) => { dlg.close(); resolve(v); };
    dlg.replaceChildren(
      el('div', { className: 'evui-stack' },
        el('h2', { className: 'evui-heading' }, title),
        el('p', { className: 'evui-muted' }, body),
        el('div', { className: 'evui-row', style: 'justify-content:flex-end' },
          el('button', { className: 'evui-btn', onclick: () => done(false) }, '取消'),
          el('button', { className: 'evui-btn evui-btn-primary', onclick: () => done(true) }, '确认执行'),
        ),
      ),
    );
    dlg.oncancel = () => resolve(false);
    dlg.showModal();
  });
}

function renderCards() {
  const grid = $('cards-grid');
  updateHeader();
  if (!state.cards.length) {
    grid.replaceChildren(el('div', { className: 'evui-empty' }, '还没有功能卡，点击右上角「+ 新建卡片」或「导入卡片包」开始制作。'));
    return;
  }
  const badgeCtx = {
    vehicleState: state.vehicleState,
    rawReadings: state.cardRawReadings,
    stdReadings: state.cardStdReadings,
  };
  grid.replaceChildren(...state.cards.map((card, idx) => {
    const badge = evaluateBadge(card.badge, badgeCtx);
    const rc = state.receipts[card.id];
    const btns = card.buttons.slice(0, 4);
    return el('article', { className: 'evui-card ws-card' },
      el('div', { className: 'ws-card-head' },
        el('div', { className: 'evui-grow' },
          el('strong', { style: 'font-size:18px' }, card.title),
          card.subtitle && el('div', { className: 'evui-small evui-muted' }, card.subtitle),
        ),
        badge && el('span', { className: `ws-badge ${badge.tone}`, title: badge.text }, badge.text),
      ),
      btns.length > 0 && el('div', { className: `ws-btn-grid${btns.length === 1 ? ' single' : ''}` },
        ...btns.map((b) => {
          const busy = state.busyCardBtn === `${card.id}:${b.id}`;
          const cls = b.style === 'primary' ? 'evui-btn-primary' : b.style === 'danger' ? 'evui-btn-danger' : '';
          return el('button', {
            className: `evui-btn ${cls}`,
            disabled: Boolean(state.busyCardBtn),
            onclick: () => runCardButton(card, b),
          }, busy ? '执行中…' : b.label);
        }),
      ),
      rc && el('div', { className: `ws-receipt${rc.ok ? '' : ' err'}` },
        el('div', { className: 'evui-grow' },
          el('strong', {}, `${rc.label} · ${rc.ok ? '成功' : '未完成'}`),
          ` ${rc.text}`,
          el('span', { className: 'evui-muted' }, ` (${rc.ms}ms · ${formatTime(rc.at)})`),
        ),
        el('button', {
          className: 'evui-btn-quiet evui-small',
          onclick: () => { delete state.receipts[card.id]; saveReceipts(); renderCards(); },
        }, '清除'),
      ),
      el('div', { className: 'ws-card-foot' },
        el('span', { className: 'evui-small evui-muted' }, `${btns.length} 个按钮${card.badge?.key ? ` · 绑定 ${card.badge.key}` : ''}`),
        el('div', { className: 'ws-actions' },
          idx > 0 && el('button', { className: 'evui-btn', onclick: () => moveCard(idx, -1) }, '上移'),
          idx < state.cards.length - 1 && el('button', { className: 'evui-btn', onclick: () => moveCard(idx, 1) }, '下移'),
          el('button', { className: 'evui-btn', onclick: () => openCardDialog(card, idx) }, '编辑'),
          el('button', { className: 'evui-btn', onclick: () => duplicateCard(card) }, '复制'),
          el('button', { className: 'evui-btn evui-btn-danger', onclick: () => deleteCard(idx) }, '删除'),
        ),
      ),
    );
  }));
}

function moveCard(idx, delta) {
  const next = idx + delta;
  if (next < 0 || next >= state.cards.length) return;
  const [c] = state.cards.splice(idx, 1);
  state.cards.splice(next, 0, c);
  saveCards();
  renderCards();
}

function duplicateCard(card) {
  const copy = normalizeCard({ ...JSON.parse(JSON.stringify(card)), id: uid('card'), title: `${card.title}（副本）` });
  state.cards.push(copy);
  saveCards();
  renderCards();
  toast('已复制功能卡');
}

function deleteCard(idx) {
  const [removed] = state.cards.splice(idx, 1);
  if (removed) delete state.receipts[removed.id];
  saveCards();
  saveReceipts();
  renderCards();
  toast('已删除功能卡');
}

// ---------------------------------------------------------------- 可视化 + JSON 双模式卡片编辑器

function openCardDialog(initialCard, editIndex = -1) {
  const dlg = $('card-dlg');
  let draft = normalizeCard(JSON.parse(JSON.stringify(initialCard || { id: uid('card'), title: '', subtitle: '', buttons: [] })));
  let mode = 'visual';
  let jsonText = JSON.stringify(draft, null, 2);
  let jsonErr = '';

  const allAppActions = state.helpingApps.flatMap((a) => (a.actions || []).map((act) => ({
    name: act.name,
    label: `${a.name} · ${act.title}`,
  })));

  function renderDialog() {
    const syncToJson = () => { jsonText = JSON.stringify(draft, null, 2); jsonErr = ''; };
    const syncFromJson = () => {
      try {
        draft = normalizeCard(JSON.parse(jsonText));
        jsonErr = '';
        return true;
      } catch (e) {
        jsonErr = `JSON 解析失败：${e.message}`;
        return false;
      }
    };

    const visualBody = () => {
      const b = draft.badge;
      const badgeExtra = [];
      if (b.source === 'raw') {
        badgeExtra.push(
          el('div', { className: 'ws-field' }, el('label', {}, '原始变量名'),
            el('input', { className: 'evui-input', value: b.key, placeholder: '如 GUI_sentryModeState', oninput: (e) => { b.key = e.target.value.trim(); } })),
          el('div', { className: 'ws-field' }, el('label', {}, '单位（可选）'),
            el('input', { className: 'evui-input', value: b.unit, placeholder: '如 %、℃、km', oninput: (e) => { b.unit = e.target.value; } })),
        );
      } else if (b.source === 'standard') {
        const sigs = state.catalog.signals || [];
        badgeExtra.push(
          el('div', { className: 'ws-field' }, el('label', {}, '12 类标准车况信号'),
            el('select', {
              className: 'evui-input',
              onchange: (e) => {
                b.key = e.target.value;
                const found = sigs.find((s) => s.id === b.key);
                if (found) { b.category = found.category; if (!b.unit && found.unit) b.unit = found.unit; }
              },
            },
              el('option', { value: '' }, '请选择标准信号'),
              ...sigs.map((s) => el('option', { value: s.id, selected: s.id === b.key }, `${s.title_zh} (${s.id})`)),
            )),
          el('div', { className: 'ws-field' }, el('label', {}, '单位（可选）'),
            el('input', { className: 'evui-input', value: b.unit, oninput: (e) => { b.unit = e.target.value; } })),
        );
      } else if (b.source === 'state') {
        badgeExtra.push(
          el('div', { className: 'ws-field' }, el('label', {}, '基础状态字段'),
            el('select', { className: 'evui-input', onchange: (e) => { b.key = e.target.value; } },
              ...[
                ['parked', '驻车状态'],
                ['gear', '当前挡位'],
                ['soc', '剩余电量 (%)'],
                ['speed', '当前车速 (km/h)'],
              ].map(([k, t]) => el('option', { value: k, selected: b.key === k }, t)),
            )),
        );
      }

      const btnNodes = draft.buttons.map((btn, i) => {
        const extra = [];
        if (btn.kind === 'raw_write') {
          extra.push(
            el('div', { className: 'ws-row-2' },
              el('div', { className: 'ws-field' }, el('label', {}, '原始变量名'),
                el('input', { className: 'evui-input', value: btn.name, placeholder: '如 GUI_sentryModeState', oninput: (e) => { btn.name = e.target.value.trim(); } })),
              el('div', { className: 'ws-field' }, el('label', {}, '写入目标值'),
                el('input', { className: 'evui-input', value: btn.value, placeholder: '如 true / false / 1', oninput: (e) => { btn.value = e.target.value; } })),
            ),
          );
        } else if (btn.kind === 'body') {
          extra.push(
            el('div', { className: 'ws-field' }, el('label', {}, '标准车身动作'),
              el('select', { className: 'evui-input', onchange: (e) => { btn.action = e.target.value; } },
                el('option', { value: '' }, '选择车身动作'),
                ...BODY_ACTIONS.map((a) => el('option', { value: a.id, selected: btn.action === a.id }, a.label)),
              )),
          );
        } else if (btn.kind === 'app_action') {
          extra.push(
            el('div', { className: 'ws-row-2' },
              el('div', { className: 'ws-field' }, el('label', {}, '其他应用动作'),
                allAppActions.length
                  ? el('select', { className: 'evui-input', onchange: (e) => { btn.action = e.target.value; } },
                      el('option', { value: '' }, '选择应用动作'),
                      ...allAppActions.map((a) => el('option', { value: a.name, selected: btn.action === a.name }, a.label)),
                    )
                  : el('input', { className: 'evui-input', value: btn.action, placeholder: '如 app.id/action_name', oninput: (e) => { btn.action = e.target.value.trim(); } })),
              el('div', { className: 'ws-field' }, el('label', {}, '附带参数（可选文字）'),
                el('input', { className: 'evui-input', value: btn.payload ?? '', oninput: (e) => { btn.payload = e.target.value || null; } })),
            ),
          );
        }

        return el('div', { className: 'ws-btn-editor' },
          el('div', { className: 'evui-row' },
            el('strong', { className: 'evui-grow' }, `按钮 ${i + 1}`),
            el('button', {
              type: 'button',
              className: 'evui-btn-quiet evui-small',
              onclick: () => { draft.buttons.splice(i, 1); renderDialog(); },
            }, '移除'),
          ),
          el('div', { className: 'ws-row-2' },
            el('div', { className: 'ws-field' }, el('label', {}, '按钮名称'),
              el('input', { className: 'evui-input', value: btn.label, oninput: (e) => { btn.label = e.target.value; } })),
            el('div', { className: 'ws-field' }, el('label', {}, '按钮类型'),
              el('select', {
                className: 'evui-input',
                onchange: (e) => {
                  btn.kind = e.target.value;
                  if (btn.kind === 'body' && !btn.action) btn.action = BODY_ACTIONS[0].id;
                  renderDialog();
                },
              },
                el('option', { value: 'raw_write', selected: btn.kind === 'raw_write' }, '写入原始变量'),
                el('option', { value: 'body', selected: btn.kind === 'body' }, '标准车身动作'),
                el('option', { value: 'app_action', selected: btn.kind === 'app_action' }, '调用其他应用动作'),
                el('option', { value: 'refresh', selected: btn.kind === 'refresh' }, '仅刷新状态徽标'),
              )),
          ),
          ...extra,
          el('div', { className: 'evui-row evui-wrap' },
            el('select', { className: 'evui-input', style: 'width:auto', onchange: (e) => { btn.style = e.target.value; } },
              el('option', { value: 'default', selected: btn.style === 'default' }, '普通样式'),
              el('option', { value: 'primary', selected: btn.style === 'primary' }, '主色高亮'),
              el('option', { value: 'danger', selected: btn.style === 'danger' }, '红色警示'),
            ),
            el('label', { className: 'evui-row evui-small' },
              el('input', { type: 'checkbox', checked: btn.park_only, onchange: (e) => { btn.park_only = e.target.checked; } }), '仅 P 挡执行'),
            el('label', { className: 'evui-row evui-small' },
              el('input', { type: 'checkbox', checked: btn.confirm, onchange: (e) => { btn.confirm = e.target.checked; } }), '执行前确认'),
            el('label', { className: 'evui-row evui-small' },
              el('input', { type: 'checkbox', checked: btn.notify, onchange: (e) => { btn.notify = e.target.checked; } }), '弹出通知'),
          ),
        );
      });

      return el('div', { className: 'evui-stack' },
        el('div', { className: 'ws-row-2' },
          el('div', { className: 'ws-field' }, el('label', {}, '卡片标题'),
            el('input', { className: 'evui-input', value: draft.title, placeholder: '例如 露营快捷面板', oninput: (e) => { draft.title = e.target.value; } })),
          el('div', { className: 'ws-field' }, el('label', {}, '说明（可选）'),
            el('input', { className: 'evui-input', value: draft.subtitle, placeholder: '一句话用途说明', oninput: (e) => { draft.subtitle = e.target.value; } })),
        ),
        el('div', { className: 'ws-btn-editor' },
          el('strong', {}, '动态状态徽标'),
          el('div', { className: 'ws-row-2' },
            el('div', { className: 'ws-field' }, el('label', {}, '数据来源'),
              el('select', {
                className: 'evui-input',
                onchange: (e) => {
                  b.source = e.target.value;
                  if (b.source === 'state' && !b.key) b.key = 'parked';
                  renderDialog();
                },
              },
                el('option', { value: 'none', selected: b.source === 'none' }, '不显示徽标'),
                el('option', { value: 'raw', selected: b.source === 'raw' }, '任意原始变量'),
                el('option', { value: 'standard', selected: b.source === 'standard' }, '12 类标准车况'),
                el('option', { value: 'state', selected: b.source === 'state' }, '基础车辆状态'),
              )),
            el('div', { className: 'ws-field' }, el('label', {}, '徽标前缀文字'),
              el('input', { className: 'evui-input', value: b.label, placeholder: '如 状态、温度', oninput: (e) => { b.label = e.target.value; } })),
          ),
          badgeExtra.length > 0 && el('div', { className: 'ws-row-2' }, ...badgeExtra),
          b.source !== 'none' && el('div', { className: 'ws-row-2' },
            el('div', { className: 'ws-field' }, el('label', {}, '告警高亮条件（可选）'),
              el('select', { className: 'evui-input', onchange: (e) => { b.warn_op = e.target.value; } },
                el('option', { value: 'none', selected: b.warn_op === 'none' }, '不告警'),
                el('option', { value: 'eq', selected: b.warn_op === 'eq' }, '等于'),
                el('option', { value: 'ne', selected: b.warn_op === 'ne' }, '不等于'),
                el('option', { value: 'lt', selected: b.warn_op === 'lt' }, '小于'),
                el('option', { value: 'gt', selected: b.warn_op === 'gt' }, '大于'),
                el('option', { value: 'contains', selected: b.warn_op === 'contains' }, '包含文字'),
              )),
            el('div', { className: 'ws-field' }, el('label', {}, '阈值/目标值'),
              el('input', { className: 'evui-input', value: b.warn_val, placeholder: '如 20 或 true', oninput: (e) => { b.warn_val = e.target.value; } })),
          ),
        ),
        el('div', { className: 'evui-row' },
          el('strong', { className: 'evui-grow' }, `操作按钮（${draft.buttons.length} / 4）`),
          draft.buttons.length < 4 && el('button', {
            type: 'button',
            className: 'evui-btn',
            onclick: () => {
              draft.buttons.push(normalizeButton({ label: `操作 ${draft.buttons.length + 1}`, kind: 'raw_write' }));
              renderDialog();
            },
          }, '+ 添加按钮'),
        ),
        ...btnNodes,
      );
    };

    const jsonBody = () => el('div', { className: 'evui-stack' },
      el('p', { className: 'evui-small evui-muted' }, '可直接编辑完整卡片 JSON；切换回可视化模式或保存时会自动校验。'),
      el('textarea', {
        className: 'evui-input ws-json',
        spellcheck: 'false',
        value: jsonText,
        oninput: (e) => { jsonText = e.target.value; },
      }),
      jsonErr && el('p', { className: 'evui-small', style: 'color:var(--evui-danger)' }, jsonErr),
    );

    dlg.replaceChildren(
      el('div', { className: 'evui-stack' },
        el('div', { className: 'evui-row evui-wrap' },
          el('h2', { className: 'evui-heading evui-grow' }, editIndex >= 0 ? '编辑功能卡' : '新建功能卡'),
          el('div', { className: 'evui-row' },
            el('button', {
              type: 'button',
              className: 'evui-tab',
              'aria-pressed': String(mode === 'visual'),
              onclick: () => { if (mode === 'json' && !syncFromJson()) return renderDialog(); mode = 'visual'; renderDialog(); },
            }, '可视化'),
            el('button', {
              type: 'button',
              className: 'evui-tab',
              'aria-pressed': String(mode === 'json'),
              onclick: () => { if (mode === 'visual') syncToJson(); mode = 'json'; renderDialog(); },
            }, 'JSON 源码'),
          ),
        ),
        mode === 'visual' ? visualBody() : jsonBody(),
        el('div', { className: 'evui-row', style: 'justify-content:flex-end' },
          el('button', { type: 'button', className: 'evui-btn', onclick: () => dlg.close() }, '取消'),
          el('button', {
            type: 'button',
            className: 'evui-btn evui-btn-primary',
            onclick: () => {
              if (mode === 'json' && !syncFromJson()) return renderDialog();
              const clean = normalizeCard(draft);
              if (!clean.title.trim()) { toast('请填写卡片标题', 'warning'); return; }
              if (editIndex >= 0) state.cards[editIndex] = clean;
              else state.cards.unshift(clean);
              saveCards();
              dlg.close();
              switchTab('cards');
              refreshCards();
              toast(editIndex >= 0 ? '卡片已更新' : '已添加到功能卡工坊');
            },
          }, '保存卡片'),
        ),
      ),
    );
  }

  renderDialog();
  dlg.showModal();
}

// ---------------------------------------------------------------- 卡片包导入 / 导出

function openExportDialog() {
  const dlg = $('pack-dlg');
  const picked = new Set(state.cards.map((c) => c.id));
  let shareInfo = null;
  let busy = false;

  const makePackJson = () => JSON.stringify({
    schema: PACK_SCHEMA,
    exported_at: new Date().toISOString(),
    cards: state.cards.filter((c) => picked.has(c.id)),
  }, null, 2);

  function render() {
    const qrBox = shareInfo ? el('div', { className: 'ws-qr' }) : null;
    if (qrBox && shareInfo.qr_svg) {
      // 由 EvuiOS 守护进程本地生成的二维码 SVG
      const parser = new DOMParser();
      const svg = parser.parseFromString(shareInfo.qr_svg, 'image/svg+xml').documentElement;
      if (svg && svg.nodeName.toLowerCase() === 'svg') qrBox.append(svg);
    }

    dlg.replaceChildren(
      el('div', { className: 'evui-stack' },
        el('h2', { className: 'evui-heading' }, '导出卡片包（JSON）'),
        el('p', { className: 'evui-small evui-muted' }, '勾选要导出的功能卡，可直接复制 JSON 或生成二维码供手机扫码保存。'),
        el('div', { className: 'evui-list' },
          ...state.cards.map((c) => el('label', { className: 'evui-item' },
            el('input', {
              type: 'checkbox',
              checked: picked.has(c.id),
              onchange: (e) => {
                if (e.target.checked) picked.add(c.id);
                else picked.delete(c.id);
                shareInfo = null;
                render();
              },
            }),
            el('div', { className: 'evui-grow' }, el('strong', {}, c.title), el('div', { className: 'evui-small evui-muted' }, `${c.buttons.length} 个按钮`)),
          )),
        ),
        shareInfo && el('div', { className: 'evui-card evui-row evui-wrap' },
          qrBox,
          el('div', { className: 'evui-grow evui-stack' },
            el('strong', {}, '用手机扫码下载卡片包文件'),
            el('p', { className: 'evui-small evui-muted' }, `手机和车机需在同一网络，链接 ${Math.round((shareInfo.expires_in_s || 1200) / 60)} 分钟内有效。`),
            el('div', { className: 'ws-mono evui-small' }, shareInfo.url),
          ),
        ),
        el('textarea', { className: 'evui-input ws-json', readOnly: true, value: makePackJson() }),
        el('div', { className: 'evui-row evui-wrap', style: 'justify-content:flex-end' },
          el('button', {
            type: 'button',
            className: 'evui-btn',
            disabled: busy || picked.size === 0,
            onclick: async () => {
              busy = true;
              render();
              try {
                const filePath = 'exports/workshop-cards.json';
                await evuios.files.write(filePath, makePackJson());
                shareInfo = await evuios.files.share([filePath], '车况与工坊卡片包');
                toast('已生成手机扫码下载二维码');
              } catch (e) {
                toast(`生成二维码失败：${e.message}`, 'warning');
              } finally {
                busy = false;
                render();
              }
            },
          }, busy ? '生成中…' : '扫码传到手机'),
          el('button', {
            type: 'button',
            className: 'evui-btn evui-btn-primary',
            onclick: async () => {
              try {
                await navigator.clipboard.writeText(makePackJson());
                toast('已复制卡片包 JSON');
              } catch {
                toast('请直接选中文本框内的 JSON 复制', 'warning');
              }
            },
          }, '复制 JSON'),
          el('button', { type: 'button', className: 'evui-btn', onclick: () => dlg.close() }, '关闭'),
        ),
      ),
    );
  }
  render();
  dlg.showModal();
}

function openImportDialog() {
  const dlg = $('pack-dlg');
  let rawText = '';
  let preview = null;
  let picked = new Set();
  let parseErr = '';

  const parseInput = (text) => {
    rawText = text;
    parseErr = '';
    preview = null;
    picked = new Set();
    if (!text.trim()) return;
    try {
      const obj = JSON.parse(text);
      const list = Array.isArray(obj) ? obj : Array.isArray(obj?.cards) ? obj.cards : obj?.title ? [obj] : null;
      if (!list || !list.length) throw new Error('未找到有效的 cards 列表');
      preview = list.map((c) => normalizeCard({ ...c, id: uid('card') }));
      preview.forEach((c) => picked.add(c.id));
    } catch (e) {
      parseErr = `解析失败：${e.message}`;
    }
  };

  function render() {
    const fileInput = el('input', {
      type: 'file',
      accept: '.json,application/json',
      onchange: async (e) => {
        const f = e.target.files?.[0];
        if (!f) return;
        parseInput(await f.text());
        render();
      },
    });

    dlg.replaceChildren(
      el('div', { className: 'evui-stack' },
        el('h2', { className: 'evui-heading' }, '导入卡片包（JSON）'),
        el('p', { className: 'evui-small evui-muted' }, '导入前会预览每张卡片的按钮操作，你可勾选需要的卡片再导入；任何原始变量写入仍受车机 P 挡与系统确认保护。'),
        el('div', { className: 'evui-row evui-wrap' }, fileInput),
        el('textarea', {
          className: 'evui-input ws-json',
          style: 'min-height:150px',
          placeholder: '粘贴 evui.workshop.cards/v1 卡片包 JSON，或点击上方选择本地 .json 文件…',
          value: rawText,
          oninput: (e) => { parseInput(e.target.value); render(); },
        }),
        parseErr && el('p', { className: 'evui-small', style: 'color:var(--evui-danger)' }, parseErr),
        preview && el('div', { className: 'evui-stack' },
          el('strong', {}, `预览（已选 ${picked.size} / ${preview.length} 张）`),
          el('div', { className: 'evui-list' },
            ...preview.map((c) => {
              const hasRawWrite = c.buttons.some((b) => b.kind === 'raw_write');
              return el('label', { className: 'evui-item' },
                el('input', {
                  type: 'checkbox',
                  checked: picked.has(c.id),
                  onchange: (e) => {
                    if (e.target.checked) picked.add(c.id);
                    else picked.delete(c.id);
                    render();
                  },
                }),
                el('div', { className: 'evui-grow' },
                  el('div', { className: 'ws-sig-head' },
                    el('strong', {}, c.title),
                    hasRawWrite && el('span', { className: 'evui-tag evui-tag-warning' }, '含原始变量写入'),
                  ),
                  el('div', { className: 'evui-small evui-muted' },
                    `${c.buttons.map((b) => `${b.label}(${b.kind === 'raw_write' ? `${b.name}=${b.value}` : b.action || b.kind})`).join(' · ') || '仅状态展示'}`),
                ),
              );
            }),
          ),
        ),
        el('div', { className: 'evui-row', style: 'justify-content:flex-end' },
          el('button', { type: 'button', className: 'evui-btn', onclick: () => dlg.close() }, '取消'),
          el('button', {
            type: 'button',
            className: 'evui-btn evui-btn-primary',
            disabled: !preview || picked.size === 0,
            onclick: () => {
              const chosen = preview.filter((c) => picked.has(c.id));
              state.cards = [...chosen, ...state.cards];
              saveCards();
              dlg.close();
              refreshCards();
              toast(`已导入 ${chosen.length} 张功能卡`);
            },
          }, `确认导入（${picked.size}）`),
        ),
      ),
    );
  }
  render();
  dlg.showModal();
}

// ---------------------------------------------------------------- Tab 切换与初始化

function switchTab(next) {
  state.tab = next;
  for (const btn of document.querySelectorAll('.ws-tabs .evui-tab')) {
    btn.setAttribute('aria-pressed', String(btn.dataset.tab === next));
  }
  for (const name of ['explorer', 'diff', 'watch', 'cards']) {
    $(`panel-${name}`).hidden = name !== next;
  }
  stopWatchTimer();
  if (next === 'watch') startWatchTimer();
  if (next === 'cards') refreshCards();
  if (next === 'diff') renderDiff();
}

for (const btn of document.querySelectorAll('.ws-tabs .evui-tab')) {
  btn.addEventListener('click', () => switchTab(btn.dataset.tab));
}

$('exp-search').addEventListener('click', () => loadExplorer({ resetOffset: true }));
$('exp-refresh').addEventListener('click', () => loadExplorer({ refresh: true, resetOffset: true }));
$('exp-service').addEventListener('change', () => loadExplorer({ resetOffset: true }));
$('exp-prefix').addEventListener('change', () => loadExplorer({ resetOffset: true }));
$('exp-query').addEventListener('keydown', (e) => { if (e.key === 'Enter') loadExplorer({ resetOffset: true }); });
$('exp-val').addEventListener('keydown', (e) => { if (e.key === 'Enter') loadExplorer({ resetOffset: true }); });
$('exp-prev').addEventListener('click', () => { state.exp.offset = Math.max(0, state.exp.offset - PAGE_SIZE); loadExplorer(); });
$('exp-next').addEventListener('click', () => { state.exp.offset += PAGE_SIZE; loadExplorer(); });

$('diff-start').addEventListener('click', diffStart);
$('diff-compare').addEventListener('click', diffCompare);
$('diff-clear').addEventListener('click', diffClear);

$('watch-add-btn').addEventListener('click', () => {
  const name = $('watch-add-input').value.trim();
  if (!name) return;
  if (!state.watch.names.includes(name)) {
    state.watch.names.unshift(name);
    saveWatch();
  }
  $('watch-add-input').value = '';
  updateHeader();
  pollWatch();
});
$('watch-poll-btn').addEventListener('click', pollWatch);

$('cards-refresh').addEventListener('click', refreshCards);
$('cards-new').addEventListener('click', () => openCardDialog());
$('cards-export').addEventListener('click', openExportDialog);
$('cards-import').addEventListener('click', openImportDialog);

evuios.vehicle.onChange((s) => {
  state.vehicleState = s;
  updateHeader();
  if (state.tab === 'cards') renderCards();
});
evuios.on('permission.changed', () => {
  if (state.tab === 'explorer') loadExplorer();
  if (state.tab === 'cards') refreshCards();
});

async function boot() {
  await loadSaved();
  const [st, cat, acts] = await Promise.allSettled([
    evuios.vehicle.state(),
    evuios.vehicle.catalog(),
    evuios.actions.list(),
  ]);
  if (st.status === 'fulfilled') state.vehicleState = st.value;
  if (cat.status === 'fulfilled') state.catalog = cat.value;
  if (acts.status === 'fulfilled') state.helpingApps = acts.value || [];
  updateHeader();
  await loadExplorer();
}

boot();
