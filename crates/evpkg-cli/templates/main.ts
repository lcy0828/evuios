// SDK 已由 EvuiOS 自动加载，直接使用 evuios，类型见 evuios.d.ts。
const $ = (id: string) => document.getElementById(id)!;

evuios.vehicle.onChange((car) => {
  // value 为 null 表示读不到，要告诉用户，不要当成 0。
  $('soc').textContent = car.soc.value == null ? '读不到车辆状态' : `${car.soc.value}%`;
});

$('hello').addEventListener('click', () => {
  evuios.notify('你好，来自 __NAME__').catch((e: Error) => alert(e.message));
});

const count = ((await evuios.storage.get<number>('count')) ?? 0) + 1;
$('count').textContent = String(count);
await evuios.storage.set('count', count);

export {};
