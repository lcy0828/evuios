// SDK 由 EvuiOS 自动加载，直接使用 evuios，类型见 evuios.d.ts。
const $ = (id: string) => document.getElementById(id)!;

const ACTIONS = [
  { label: '通风', action: 'vent_windows' },
  { label: '关窗', action: 'close_windows' },
  { label: '打开充电口', action: 'open_charge_port' },
] as const;

const buttons = ACTIONS.map(({ label, action }) => {
  const b = Object.assign(document.createElement('button'), { className: 'evui-btn', textContent: label });
  b.onclick = async () => {
    try {
      // 车身动作不用先申请权限：第一次执行时系统会问车主，同意后不再问。
      const { outcome } = await evuios.vehicle.command(action);
      // `written` 只表示已发送，不能说成已完成。
      $('status').textContent = outcome === 'confirmed' ? `${label}：已完成` : `${label}：已发送，请看一眼是否动作`;
    } catch (e) {
      $('status').textContent = `${label}：${(e as Error).message}`;
    }
  };
  return b;
});
$('actions').append(...buttons);

evuios.vehicle.onChange((car) => {
  // value 为 null 表示读不到，不能当成 0 或已停车。
  $('soc').textContent = car.soc.value == null ? '电量读不到' : `电量 ${Math.round(car.soc.value)}%`;
  // 充电口、备箱和门锁只在停稳后执行，车窗随时可以。
  buttons[2].disabled = !car.parked;
  $('status').textContent = car.parked ? '' : '停稳并挂入 P 挡后可以打开充电口';
});

export {};
