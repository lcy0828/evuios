// 对着真的车机版程序，把每件事做一遍：`node api.mjs [名字里的一段]`。
import assert from 'node:assert/strict';
import { crc32, gzipSync } from 'node:zlib';
import { IMAGE, car, suite, wait } from './car.mjs';

const c = await car();
const { get, post, sh, upload } = c;
const G = '/opt/games/usr/t', U = '/mnt/usb/t';
/** 做不成的要说清楚是哪一种。 */
const no = (code, words) => (e) => { assert.equal(e.code, code, `${e.code}：${e.message} ${e.cause ? `${Date.now()} ${e.cause} ${JSON.stringify(e.cause.socket ?? null)}` : ''}`); if (words) assert.match(e.message, words); return true; };
const names = async (path) => (await get('list', { path })).entries.map((e) => e.name).sort();
const parts = () => sh(`find /opt/games /mnt -name '.evuios-part-*' 2>/dev/null`);

/** 不经过任何压缩工具，想写什么名字就写什么名字。 */
function zip(files) {
  const all = [], list = [];
  let at = 0;
  for (const { name, data = '', mode = 0o100644, flags = 0 } of files) {
    const n = Buffer.from(name), d = Buffer.from(data), sum = crc32(d);
    const head = Buffer.alloc(30), entry = Buffer.alloc(46);
    head.writeUInt32LE(0x04034B50, 0); head.writeUInt16LE(20, 4); head.writeUInt16LE(flags, 6); head.writeUInt32LE(sum, 14); head.writeUInt32LE(d.length, 18); head.writeUInt32LE(d.length, 22); head.writeUInt16LE(n.length, 26);
    entry.writeUInt32LE(0x02014B50, 0); entry.writeUInt16LE(0x0314, 4); entry.writeUInt16LE(20, 6); entry.writeUInt16LE(flags, 8); entry.writeUInt32LE(sum, 16); entry.writeUInt32LE(d.length, 20); entry.writeUInt32LE(d.length, 24); entry.writeUInt16LE(n.length, 28); entry.writeUInt32LE(mode * 65536 >>> 0, 38); entry.writeUInt32LE(at, 42);
    all.push(head, n, d); list.push(entry, n); at += 30 + n.length + d.length;
  }
  const end = Buffer.alloc(22), dir = Buffer.concat(list);
  end.writeUInt32LE(0x06054B50, 0); end.writeUInt16LE(files.length, 8); end.writeUInt16LE(files.length, 10); end.writeUInt32LE(dir.length, 12); end.writeUInt32LE(at, 16);
  return Buffer.concat([...all, dir, end]);
}

// ---------------------------------------------------------------- 没有页面开着

const switches = () => sh(`cat /proc/$(pgrep -x files)/task/*/status | awk '/ctxt/ { n += $2 } END { print n }'`).then(Number);
const alone = {
  async 没人看时不动() {
    await sh(`true`);
    await wait(500);
    const before = await switches();
    await wait(3000);
    const n = await switches() - before;
    assert.ok(n <= 3, `三秒里醒来 ${n} 次`);
  },
  async 做得久又没人看时提醒一声() {
    await sh(`mkdir -p ${G}/long && truncate -s 4G ${G}/long/很大的文件`);
    await post('job', { kind: 'zip', paths: [`${G}/long/很大的文件`], to: `${G}/long` });
    for (let i = 0; i < 400 && !c.said.some((m) => m.method === 'notify.show'); i++) await wait(50);
    assert.equal(c.said.find((m) => m.method === 'notify.show')?.params.text, '压缩 很大的文件 已完成');
    await sh(`rm -r ${G}/long`);
  },
  async 过了三十天的删掉() {
    const old = `/opt/games/usr/.evuios-trash/1-old`, now = `/opt/games/usr/.evuios-trash/2-new`;
    await sh(`for d in ${old} ${now}; do mkdir -p $d/it; echo x > $d/it/a; done; printf '{"from":"/opt/games/usr/a","at":%s}' $(( ($(date +%s) - 31 * 86400) * 1000 )) > ${old}/info.json; printf '{"from":"/opt/games/usr/a","at":%s}' $(( ($(date +%s) - 29 * 86400) * 1000 )) > ${now}/info.json; mkdir /opt/games/usr/.evuios-trash/别人放的`);
    const p = await c.page();
    for (let i = 0; i < 100 && await sh(`ls -d ${old} 2>/dev/null || true`); i++) await wait(50);
    assert.equal(await sh(`ls /opt/games/usr/.evuios-trash`), '2-new\n别人放的');
    p.close();
    await sh(`rm -r /opt/games/usr/.evuios-trash`);
  },
};

// ---------------------------------------------------------------- 有页面开着

const held = {
  async 被暂停又继续时什么都不断() {
    // 车机让所有程序停一下再继续时，正在读的会被打断一次。以前请求就这样没了回答。
    const d = `${G}/held`;
    await sh(`mkdir -p ${d} && head -c 30000000 /dev/urandom > ${d}/大 && md5sum < ${d}/大 > ${d}/sum && tar -czf ${d}/大.tar.gz -C ${d} 大`);
    const p = await c.page();
    let over = false, n = 0;
    const holds = sh(`p=$(pgrep -x files); for i in $(seq 300); do kill -STOP $p; kill -CONT $p; sleep 0.004; done`).then(() => { over = true; });
    const slowly = (parts) => new ReadableStream({ async pull(s) { if (!parts--) return s.close(); await wait(8); s.enqueue(new Uint8Array(20000)); } });
    await Promise.all([holds,
      ...Array.from({ length: 6 }, async () => { while (!over) { await get('list', { path: d }); await assert.rejects(post('new', { dir: d, name: '', folder: false }), no('bad_request')); n++; } }),
      (async () => { while (!over) { const r = await c.ask('upload', { dir: d, name: '慢慢传', clash: 'replace' }, { method: 'POST', body: slowly(20), duplex: 'half', headers: { 'content-length': '400000' } }); assert.equal(r.status, 200); } })(),
      (async () => { while (!over) for (const kind of ['copy', 'unpack']) { const j = await p.do({ kind, paths: [`${d}/大${kind === 'copy' ? '' : '.tar.gz'}`], to: '/tmp', clash: 'replace' }); assert.deepEqual([j.state, j.trouble_count], ['done', 0], j.why); await sh(`cat ${j.made[0]}${kind === 'copy' ? '' : '/大'} | md5sum | cmp - ${d}/sum && rm -r ${j.made[0]}`); } })()]);
    assert.ok(n > 50, `只问了 ${n} 次`);
    p.close();
  },
};

let page;
const together = {
  async 只有自己的页面能用() {
    const at = `http://127.0.0.1:${c.port}/api/list?path=/`;
    const status = async (headers) => (await fetch(at, { headers })).status;
    assert.deepEqual([await status({}), await status({ 'X-EvuiOS-Key': 'x' }), await status({ ...c.headers, 'X-EvuiOS-From': 'other' }), await status(c.headers)], [403, 403, 403, 200]);
    for (const [route, q, code] of [['job', {}, 'not_found'], ['nothing', {}, 'not_found'], ['list', { path: 'etc' }, 'bad_request'], ['list', {}, 'bad_request'], ['list', { path: '/不在' }, 'not_found']]) await assert.rejects(get(route, q), no(code));
    await assert.rejects(post('job', { kind: 'copy' }), no('bad_request'));
    await assert.rejects(c.ws('live', {}).then(() => fetch(at.replace('list?path=/', 'live'), { headers: c.headers })).then((r) => { if (r.status === 400) throw Object.assign(new Error(), { code: 'ok' }); }), no('ok'));
  },
  async 列出各种东西() {
    const d = `${G}/list`;
    await sh(`mkdir -p ${d}/夹 && cd ${d} && printf 12345 > 五.txt && chmod 750 五.txt && ln -s 夹 通 && ln -s 没有 断 && mkfifo 管 && printf x > "$(printf '\\xc4\\xe3.txt')" && touch -d '2026-12-24 21:40:01' 五.txt`);
    const { entries, users, trash, locked } = await get('list', { path: d });
    const of = (n) => entries.find((e) => e.name === n);
    assert.deepEqual([of('夹').kind, of('通').kind, of('通').to, of('断').kind, of('断').lost, of('管').kind, of('五.txt').size, of('五.txt').mode, of('五.txt').at], ['dir', 'dir', '夹', 'link', true, 'pipe', 5, 0o750, Date.parse('2026-12-24T21:40:01Z')]);
    assert.deepEqual([users[0], trash, locked], ['root', true, null]);
    // 老电脑写的名字也能改。
    const odd = entries.find((e) => e.name.endsWith('.txt') && e.name !== '五.txt').name;
    const { path } = await post('rename', { path: `${d}/${odd}`, name: '你.txt' });
    assert.deepEqual([path, await sh(`cat ${d}/你.txt`)], [`${d}/你.txt`, 'x']);
    const i = await get('info', { path: `${d}/通` });
    assert.deepEqual([i.real, i.entry.to], [`${d}/夹`, '夹']);
  },
  async 新建和改名() {
    const d = `${G}/new`;
    await sh(`mkdir -p ${d}`);
    await post('new', { dir: d, name: ' 文件夹 ', folder: true });
    await post('new', { dir: d, name: 'a.txt', folder: false });
    await assert.rejects(post('new', { dir: d, name: 'a.txt', folder: false }), no('exists'));
    await assert.rejects(post('new', { dir: d, name: '文件夹', folder: true }), no('exists'));
    for (const name of ['', '..', 'a/b', '长'.repeat(86)]) await assert.rejects(post('new', { dir: d, name, folder: false }), no('bad_request'));
    await assert.rejects(post('rename', { path: `${d}/a.txt`, name: '文件夹' }), no('exists', /已经有“文件夹”/));
    await assert.rejects(post('rename', { path: `${d}/不在`, name: 'b' }), no('not_found'));
    await post('rename', { path: `${d}/a.txt`, name: 'A.txt' });
    assert.deepEqual(await names(d), ['A.txt', '文件夹']);
    await post('mode', { paths: [`${d}/A.txt`], mode: 0o755 });
    assert.equal(await sh(`stat -c %a ${d}/A.txt`), '755');
  },
  async 只读的和要保护的() {
    const d = `${G}/ro`;
    await sh(`mkdir -p ${d}/in && mount -t tmpfs tmpfs ${d}/in && echo 1 > ${d}/in/a && mount -o remount,ro ${d}/in`);
    const l = await get('list', { path: `${d}/in` });
    assert.match(l.locked, /只读/);
    assert.equal(l.trash, false);
    await assert.rejects(post('new', { dir: `${d}/in`, name: 'b', folder: false }), no('read_only'));
    await assert.rejects(upload({ dir: `${d}/in`, name: 'b' }, 'x'), no('read_only'));
    await assert.rejects(post('job', { kind: 'copy', paths: ['/etc/passwd'], to: `${d}/in` }), no('read_only'));
    const j = await page.do({ kind: 'delete', paths: [`${d}/in/a`] });
    assert.deepEqual([j.state, /只读/.test(j.why)], ['failed', true]);
    for (const kind of ['delete', 'trash', 'move']) {
      for (const p of ['/', '/etc', '/opt/games', '/opt/games/usr', '/mnt/usb', `${d}/in`, d, c.own, `${c.own}/data/evui.files`]) await assert.rejects(post('job', { kind, paths: [p], to: '/tmp' }), no('guarded'), `${kind} ${p}`);
    }
    await assert.rejects(post('rename', { path: '/opt/games', name: 'x' }), no('guarded'));
    await sh(`umount ${d}/in`);
  },
  async 复制() {
    const d = `${G}/copy`;
    await sh(`mkdir -p ${d}/从/里/空 ${d}/到 && cd ${d}/从 && echo 一 > a.txt && chmod 640 a.txt && chown 1000:1000 a.txt && ln -s /etc/passwd 链 && ln -s 没有 断 && head -c 3000000 /dev/urandom > 里/大 && touch -d '2020-01-02 03:04:05' a.txt 里`);
    let j = await page.do({ kind: 'copy', paths: [`${d}/从`], to: `${d}/到` });
    assert.deepEqual([j.state, j.troubles, j.items, j.all_items, j.bytes, j.all_bytes, j.made], ['done', [], 7, 7, 3000004, 3000004, [`${d}/到/从`]]);
    const look = `find . -printf '%p %y %m %U %l %s %TY%Tm%Td%TH%TM\\n' | sort; md5sum 里/大`;
    // 链接还是链接，时间、权限和主人都在。
    assert.equal(await sh(`cd ${d}/到/从 && ${look.replace('%TM', '%TM')}`).then((t) => t.replace(/^\. .*$/m, '')), await sh(`cd ${d}/从 && ${look}`).then((t) => t.replace(/^\. .*$/m, '')));
    await assert.rejects(post('job', { kind: 'copy', paths: [`${d}/从`], to: `${d}/从/里` }), no('bad_request', /它自己里面/));
    // 同名的三种办法。
    await sh(`echo 新 > ${d}/从/a.txt; echo 只在那边 > ${d}/到/从/别的`);
    assert.deepEqual((await post('clash', { names: ['从', '没有'], to: `${d}/到` })).clash, ['从']);
    j = await page.do({ kind: 'copy', paths: [`${d}/从`], to: `${d}/到`, clash: 'both' });
    assert.deepEqual(j.made, [`${d}/到/从 (2)`]);
    await page.do({ kind: 'copy', paths: [`${d}/从`], to: `${d}/到`, clash: 'skip' });
    assert.equal(await sh(`cat ${d}/到/从/a.txt`), '一');
    await page.do({ kind: 'copy', paths: [`${d}/从`], to: `${d}/到`, clash: 'replace' });
    assert.equal(await sh(`cat ${d}/到/从/a.txt ${d}/到/从/别的`), '新\n只在那边');
    // 放回原处是再来一份，不是把自己写没了。
    j = await page.do({ kind: 'copy', paths: [`${d}/从/a.txt`], to: `${d}/从`, clash: 'replace' });
    assert.equal(await sh(`cat "${d}/从/a.txt" "${d}/从/a (2).txt"`), '新\n新');
    // 一个是文件夹，一个是文件。
    await sh(`mkdir -p ${d}/乱/x && mkdir ${d}/乱2 && touch ${d}/乱2/x && echo 好 > ${d}/乱/y`);
    j = await page.do({ kind: 'copy', paths: [`${d}/乱/x`, `${d}/乱/y`], to: `${d}/乱2`, clash: 'replace' });
    assert.deepEqual([j.state, j.trouble_count, await sh(`cat ${d}/乱2/y`)], ['done', 1, '好']);
  },
  async 移动() {
    const d = `${G}/move`, u = `${U}/move`;
    await sh(`mkdir -p ${d}/夹/里 ${d}/到 ${u} && cd ${d}/夹 && echo 1 > a && ln -s a 链 && head -c 5000000 /dev/urandom > 里/b && md5sum < 里/b > ${d}/sum`);
    let j = await page.do({ kind: 'move', paths: [`${d}/夹`], to: `${d}/到` });
    assert.deepEqual([j.state, j.items, j.all_items, j.bytes, await names(d)], ['done', 1, 1, 0, ['sum', '到']]);
    // 到另一个磁盘：全部到了才删掉原来的。
    j = await page.do({ kind: 'move', paths: [`${d}/到/夹`], to: u });
    assert.deepEqual([j.state, j.trouble_count, j.items, j.all_items, await names(`${d}/到`)], ['done', 0, 5, 5, []]);
    assert.equal(await sh(`cd ${u}/夹 && md5sum < 里/b | diff - ${d}/sum && readlink 链`), 'a');
    // 同名的文件夹合在一起，撞上的文件换掉。
    await sh(`mkdir -p ${u}/two/夹/里 && echo 2 > ${u}/two/夹/a && echo 3 > ${u}/two/夹/里/c`);
    j = await page.do({ kind: 'move', paths: [`${u}/two/夹`], to: u, clash: 'replace' });
    assert.deepEqual([j.state, await names(`${u}/two`), await names(`${u}/夹/里`), await sh(`cat ${u}/夹/a`)], ['done', [], ['b', 'c'], '2']);
    j = await page.do({ kind: 'move', paths: [`${u}/夹`], to: u });
    assert.deepEqual([j.state, await names(u)], ['done', ['two', '夹']]);
  },
  async 磁盘没有反应时别的照常() {
    const d = `${G}/ice`, at = '/media/ice';
    await sh(`mkdir -p ${d} ${at} && truncate -s 40M ${d}/img && mkfs.ext4 -q ${d}/img && mount -o loop ${d}/img ${at} && head -c 8000000 /dev/urandom > ${d}/a && fsfreeze -f ${at}`);
    let id;
    try {
      ({ id } = await post('job', { kind: 'copy', paths: [`${d}/a`], to: at }));
      await wait(400);
      // 那一件卡在那里，新开的页面、别的文件夹和别的事都不等它。
      const begun = Date.now(), p = await c.page();
      assert.deepEqual(await names(d), ['a', 'img']);
      assert.equal((await p.do({ kind: 'copy', paths: [`${d}/a`], to: d })).state, 'done');
      assert.ok(Date.now() - begun < 3000 && !['done', 'failed'].includes(p.jobs.get(id).state), p.jobs.get(id).state);
      p.close();
    } finally { await sh(`fsfreeze -u ${at}`); }
    assert.equal((await page.over(id)).state, 'done');
    await sh(`umount ${at} && rm -r ${d}`);
  },
  async 做事的时候打开别的页面() {
    // 一边报进度、一边有页面打开，曾经会互相等着，整个程序就不动了。
    const d = `${G}/many`;
    await sh(`mkdir -p ${d}/从 ${d}/到 && cd ${d}/从 && head -c 4000000 /dev/zero | split -a 4 -b 1000 -`);
    let over = false, n = 0;
    const doing = (async () => { for (const clash of ['both', 'replace', 'both']) assert.equal((await page.do({ kind: 'copy', paths: [`${d}/从`], to: `${d}/到`, clash })).state, 'done'); })().finally(() => { over = true; });
    await Promise.all([doing, ...Array.from({ length: 6 }, async () => { while (!over) { const p = await c.page(); n++; p.close(); } })]);
    assert.ok(n > 30, `只打开了 ${n} 次`);
    await sh(`rm -r ${d}`);
  },
  async 写不进去时原来的还在() {
    // 看着有 64 MB，其实只装得下 6 MB。坏了的 U 盘就是这样：写的时候不说，过一会儿才知道。
    const d = `${G}/bad`, at = '/media/bad', on = `mount -o loop,utf8 /mnt/small/bad.img ${at}`;
    await sh(`mkdir -p ${d}/夹 /mnt/small ${at} && mount -t tmpfs -o size=6m none /mnt/small && cp --sparse=always /share/fat.img /mnt/small/bad.img && ${on} && cd ${d}/夹 && for i in $(seq 6); do head -c 2000000 /dev/urandom > $i; done && md5sum * > ../sum`);
    const j = await page.do({ kind: 'move', paths: [`${d}/夹`], to: at });
    // 拔下来再插上，看真的写进去的是哪些。
    await sh(`umount ${at}; ${on}`);
    // 每一个不是还在原处，就是好好地在那边。
    assert.equal(await sh(`mkdir -p ${d}/夹; while read -r sum n; do for p in ${d}/夹/$n ${at}/夹/$n; do [ "$(md5sum 2>/dev/null < $p | cut -d' ' -f1)" = $sum ] && continue 2; done; echo "$n 没有了"; done < ${d}/sum 2>/dev/null`), '');
    assert.deepEqual([j.state, /(读写出错|空间不够了).*没搬过去的都还在原处/.test(j.why)], ['failed', true], j.why);
    // 解压也一样：没有写进去就不说做完了。
    await sh(`cd ${d} && mkdir 大 && for i in $(seq 6); do head -c 2000000 /dev/urandom > 大/$i; done && tar -cf 大.tar 大 && umount ${at}; cp --sparse=always /share/fat.img /mnt/small/bad.img && ${on}`);
    const k = await page.do({ kind: 'unpack', paths: [`${d}/大.tar`], to: at });
    assert.deepEqual([k.state, k.made], ['failed', []], k.why);
    await sh(`umount ${at}; umount /mnt/small; rm -r ${d}`);
  },
  async 有程序在写的留在原处() {
    const d = `${G}/busy`, u = `${U}/busy`;
    // 行车记录就是这样：一个一直在变长，一个开着、刚好没有在写。
    await sh(`mkdir -p ${d}/夹 ${u} && cd ${d}/夹 && echo 写完了 > 旧 && (exec 3>> 开着 4>> 变长; echo 一 >&3; touch ../在写; while [ -e ../在写 ]; do head -c 1000 /dev/zero >&4; sleep 0.02; done; echo 二 >&3) > /dev/null 2>&1 & until [ -s ${d}/夹/变长 ]; do sleep 0.02; done`);
    const j = await page.do({ kind: 'move', paths: [`${d}/夹`], to: u });
    assert.deepEqual([j.state, j.trouble_count, j.troubles.map((t) => [t.name, t.why]).sort()], ['done', 2, [['变长', '还有程序在写它，所以原来的也留着'], ['开着', '还有程序在写它，所以原来的也留着']].sort()]);
    await sh(`rm ${d}/在写; sleep 0.2`);
    assert.deepEqual([await names(`${d}/夹`), await sh(`cat ${d}/夹/开着 ${u}/夹/旧`)], [['变长', '开着'].sort(), '一\n二\n写完了']);
  },
  async 同一个地方的两个名字() {
    const d = `${G}/same`;
    await sh(`mkdir -p ${d}/夹 /mnt/same && echo 只有一份 > ${d}/夹/a && mount --bind ${d}/夹 /mnt/same`);
    for (const clash of ['replace', 'both', 'skip']) await page.do({ kind: 'move', paths: [`${d}/夹/a`], to: '/mnt/same', clash });
    assert.equal(await sh(`umount /mnt/same; cat ${d}/夹/a`), '只有一份');
  },
  async 不让跟着走的链接() {
    // 车上的磁盘多数是这样挂上的：链接看得到指向哪里，系统不带你过去。
    const at = '/mnt/links';
    await sh(`mkdir -p ${G} ${at} && mount -t tmpfs none ${at} && mkdir -p ${at}/真的/里 && echo 内容 > ${at}/真的/a.txt && ln -s 真的 ${at}/夹 && ln -s 夹/a.txt ${at}/文 && ln -s 没有 ${at}/断 && ln -s 绕 ${at}/绕 && mount -o remount,nosymfollow ${at}`);
    assert.equal(await sh(`cat ${at}/文 2>&1 | grep -c symbolic`), '1');
    const l = await get('list', { path: at });
    assert.deepEqual(l.entries.map((e) => [e.name, e.kind, e.to, !!e.lost]).sort(), [['夹', 'dir', '真的', false], ['文', 'file', '夹/a.txt', false], ['断', 'link', '没有', true], ['绕', 'link', '绕', true], ['真的', 'dir', undefined, false]].sort());
    // 走进去以后，说的是真正的位置。
    const i = await get('list', { path: `${at}/夹` });
    assert.deepEqual([i.path, i.entries.map((e) => e.name).sort(), i.locked], [`${at}/真的`, ['a.txt', '里'], null]);
    assert.equal((await get('text', { path: `${at}/文` })).text, '内容\n');
    assert.equal(await (await c.ask('raw', { path: `${at}/文`, as: 'download' })).text(), '内容\n');
    await post('new', { dir: `${at}/夹`, name: 'b', folder: false });
    await post('rename', { path: `${at}/夹/b`, name: 'c' });
    await post('mode', { paths: [`${at}/文`], mode: 0o600 });
    await upload({ dir: `${at}/夹`, name: 'd' }, '上传');
    assert.equal(await sh(`cd ${at}/真的 && ls && cat d && stat -c %a a.txt`), 'a.txt\nc\nd\n里\n上传600');
    const j = await page.do({ kind: 'copy', paths: [`${at}/夹/a.txt`, `${at}/文`], to: `${at}/夹/里` });
    assert.deepEqual([j.state, j.trouble_count, await sh(`cat ${at}/真的/里/a.txt; readlink ${at}/真的/里/文`)], ['done', 0, '内容\n夹/a.txt']);
    assert.equal((await page.do({ kind: 'zip', paths: [`${at}/夹`], to: G })).state, 'done');
    assert.ok((await get('peek', { path: `${G}/夹.zip` })).entries.some((e) => e.name === '夹/a.txt'));
    const o = await page.do({ kind: 'out', paths: [`${at}/文`, `${at}/夹`] });
    assert.deepEqual([o.state, o.made.map((p) => p.split('/').pop())], ['done', ['文', '夹.zip']]);
    await assert.rejects(get('list', { path: `${at}/绕` }), no('failed', /绕成了圈/));
    await sh(`umount ${at}`);
  },
  async 正在运行的不让删() {
    const d = `${G}/tool`;
    await sh(`mkdir -p ${d}/bin && cp /bin/sleep ${d}/bin/tool && (${d}/bin/tool 300 > /dev/null 2>&1 & echo $! > /tmp/tool)`);
    for (const p of [d, `${d}/bin`, `${d}/bin/tool`]) await assert.rejects(post('job', { kind: 'trash', paths: [p] }), no('guarded', /正在运行/), p);
    await sh(`kill $(cat /tmp/tool); sleep 0.1`);
    assert.equal((await page.do({ kind: 'trash', paths: [d] })).state, 'done');
  },
  async 位置和真车一样() {
    const p = (await get('list', { path: '/opt/games' }));
    assert.match(p.locked, /只读/);
    await page.until('位置', () => page.places?.some((x) => x.kind === 'disk'));
    const disk = page.places.find((x) => x.kind === 'disk');
    assert.deepEqual([disk.path, disk.ro], ['/opt/games/usr', false]);
  },
  async 删除只删自己的() {
    const d = `${G}/del`;
    await sh(`mkdir -p ${d}/夹/{1,2}/{a,b}/c ${d}/外面 ${d}/夹/挂 && echo 留 > ${d}/外面/x && ln -s ../外面 ${d}/夹/链 && for i in $(seq 200); do echo > ${d}/夹/1/a/$i; done`);
    let j = await page.do({ kind: 'delete', paths: [`${d}/夹/链`] });
    assert.deepEqual([j.state, await sh(`cat ${d}/外面/x`)], ['done', '留']);
    await sh(`ln -s ../外面 ${d}/夹/链`);
    j = await page.do({ kind: 'delete', paths: [`${d}/夹`] });
    assert.deepEqual([j.state, j.items, j.all_items, await names(d), await sh(`cat ${d}/外面/x`)], ['done', 213, 213, ['外面'], '留']);
    j = await page.do({ kind: 'delete', paths: [`${d}/没有了`] });
    assert.deepEqual([j.state, j.troubles[0].why], ['done', '已经不在了']);
  },
  async 回收站() {
    const d = `${G}/trash`, u = `${U}/trash`;
    await sh(`mkdir -p ${d}/夹 ${u} /tmp/t && echo 1 > ${d}/夹/a && echo 2 > ${d}/b && echo 3 > ${u}/c && echo 4 > /tmp/t/d`);
    let j = await page.do({ kind: 'trash', paths: [`${d}/夹`, `${d}/b`, `${u}/c`] });
    assert.deepEqual([j.state, j.items, await names(d), await names(u)], ['done', 3, [], []]);
    // 各自留在自己的磁盘上，所以多大都是一下子的事。
    assert.ok(j.made[0].startsWith('/opt/games/usr/.evuios-trash/') && j.made[2].startsWith('/mnt/usb/.evuios-trash/'));
    assert.equal(await sh(`stat -c %a /opt/games/usr/.evuios-trash`), '700');
    const kept = (await get('trash')).kept.filter((k) => j.made.includes(k.path));
    assert.deepEqual(kept.map((k) => [k.entry.name, k.from]).sort(), [['b', d], ['c', u], ['夹', d]].sort());
    // 里面的能看，不能再放一次。
    assert.deepEqual(await names(kept.find((k) => k.entry.name === '夹').it), ['a']);
    assert.equal((await get('list', { path: '/opt/games/usr/.evuios-trash' })).trash, false);
    // 原来的位置被占了就换个名字，原来的文件夹没了就建回来。
    await sh(`echo 新 > ${d}/b && rmdir ${u}`);
    j = await page.do({ kind: 'restore', paths: j.made });
    assert.deepEqual([j.state, j.trouble_count, await names(d), await names(u), await sh(`cat ${d}/b "${d}/b (2)" ${d}/夹/a`)], ['done', 0, ['b', 'b (2)', '夹'], ['c'], '新\n2\n1']);
    await assert.rejects(post('job', { kind: 'restore', paths: [`${d}/b`] }), no('not_found'));
    assert.equal((await get('list', { path: '/tmp/t' })).trash, false);
    j = await page.do({ kind: 'trash', paths: ['/tmp/t/d'] });
    assert.match(j.troubles[0].why, /没有回收站/);
    j = await page.do({ kind: 'trash', paths: [`${d}/夹`] });
    j = await page.do({ kind: 'delete', paths: j.made });
    assert.deepEqual([j.state, (await get('trash')).kept.some((k) => k.from === d)], ['done', false]);
  },
  async 随时能停() {
    const d = `${G}/stop`, u = `${U}/stop`;
    await sh(`mkdir -p ${d} ${u} && truncate -s 6G ${d}/大`);
    for (const [kind, to] of [['copy', u], ['move', u], ['zip', d]]) {
      const { id } = await post('job', { kind, paths: [`${d}/大`], to });
      await page.until('开始', () => page.jobs.get(id)?.bytes > 0);
      await post('job/stop', { id });
      const begun = Date.now(), j = await page.over(id);
      assert.deepEqual([j.state, Date.now() - begun < 1500, await names(d), await names(u)], ['stopped', true, ['大'], []], kind);
    }
    const { id } = page.jobs.get(Math.max(...page.jobs.keys()));
    await post('job/forget', { id });
    await sh(`rm -r ${d}`);
  },
  async 空间不够() {
    const d = `${G}/small`;
    await sh(`mkdir -p ${d}/盘 && mount -t tmpfs -o size=70m tmpfs ${d}/盘 && head -c 80000000 /dev/zero > ${d}/大 && head -c 1000 /dev/urandom > ${d}/小 && tar -czf ${d}/大.tar.gz -C ${d} 大 && gzip -k ${d}/大`);
    let j = await page.do({ kind: 'copy', paths: [`${d}/大`], to: `${d}/盘` });
    assert.deepEqual([j.state, /空间不够：要 76\.3 MB，只剩 70\.0 MB/.test(j.why)], ['failed', true], j.why);
    assert.equal((await page.do({ kind: 'copy', paths: [`${d}/小`], to: `${d}/盘` })).state, 'done');
    await page.do({ kind: 'zip', paths: [`${d}/大`], to: d });
    for (const n of ['大.tar.gz', '大.gz', '大.zip']) {
      j = await page.do({ kind: 'unpack', paths: [`${d}/${n}`], to: `${d}/盘` });
      assert.deepEqual([j.state, /空间/.test(j.why), await names(`${d}/盘`)], ['failed', true, ['小']], `${n} ${j.why}`);
    }
    await assert.rejects(upload({ dir: `${d}/盘`, name: 'x' }, Buffer.alloc(75e6)), no('no_space'));
    await sh(`umount ${d}/盘 && rm -r ${d}`);
  },
  async 压缩再解开() {
    const d = `${G}/zip`;
    await sh(`mkdir -p ${d}/夹/{空,里} ${d}/出 && cd ${d}/夹 && echo 你好 > 里/字.txt && printf '#!/bin/sh\\necho 行' > 跑.sh && chmod 755 跑.sh && head -c 2000000 /dev/zero > 零.jpg && ln -s . 自己 && ln -s ../夹 ${d}/绕 && touch -d '2024-05-06 07:08:10' 里/字.txt`);
    let j = await page.do({ kind: 'zip', paths: [`${d}/夹`], to: d });
    assert.deepEqual([j.state, j.troubles, j.made], ['done', [], [`${d}/夹.zip`]]);
    const seen = await get('peek', { path: `${d}/夹.zip` });
    assert.deepEqual(seen.entries.map((e) => e.name).sort(), ['夹', '夹/跑.sh', '夹/里', '夹/里/字.txt', '夹/零.jpg', '夹/空', '夹/自己'].sort());
    // 里面只有一个同名的文件夹，就不再套一层。
    j = await page.do({ kind: 'unpack', paths: [`${d}/夹.zip`], to: `${d}/出` });
    assert.deepEqual([j.state, j.made], ['done', [`${d}/出/夹`]]);
    assert.deepEqual([await names(`${d}/出`), await names(`${d}/出/夹`)], [['夹'], ['跑.sh', '里', '零.jpg', '空'].sort()]);
    assert.equal(await sh(`cd ${d}/出/夹 && ./跑.sh && cat 里/字.txt && diff -r 里 ${d}/夹/里 && cmp 零.jpg ${d}/夹/零.jpg`), '行\n你好');
    j = await page.do({ kind: 'unpack', paths: [`${d}/夹.zip`], to: `${d}/出` });
    assert.deepEqual([j.made, await names(`${d}/出/夹 (2)`)], [[`${d}/出/夹 (2)`], ['跑.sh', '里', '零.jpg', '空'].sort()]);
    // 一个链接通向正在写压缩包的地方，不能把自己也装进去。
    await sh(`mkdir ${d}/圈 && ln -s . ${d}/圈/x && echo 1 > ${d}/圈/a`);
    j = await page.do({ kind: 'zip', paths: [`${d}/圈/x`, `${d}/圈/a`], to: `${d}/圈` });
    assert.deepEqual([j.state, j.made, (await get('peek', { path: j.made[0] })).entries.map((e) => e.name).sort()], ['done', [`${d}/圈/圈.zip`], ['a', 'x', 'x/a', 'x/x']]);
  },
  async 别人的压缩包() {
    const d = `${G}/theirs`;
    await sh(`mkdir -p ${d}/出 ${d}/A ${d}/B/out && cd ${d} && ln -s ${d} A/out && echo 坏 > B/out/pwn && tar -cf 绕.tar -C A out && tar -rf 绕.tar -C B out/pwn && echo 坏 > evil && tar -cPf 上.tar --transform 's,^evil,../evil2,' evil && cp evil su && chmod 6755 su && tar -czf su.tgz su && head -c 3000000 /dev/urandom > r && tar -czf 好.tar.gz r && head -c 1500000 好.tar.gz > 断.tar.gz && tar -cf r.tar r && head -c 1500000 r.tar > 断.tar && gzip -c r | head -c 1000000 > 断.gz`);
    const put = (name, files) => upload({ dir: d, name }, files instanceof Buffer ? files : zip(files));
    const gbk = Buffer.from([0xD5, 0xD5, 0xC6, 0xAC, 0x2F, 0xD2, 0xBB, 0x2E, 0x74, 0x78, 0x74]);
    await put('老电脑.zip', [{ name: gbk, data: '一' }]);
    await put('windows.zip', [{ name: 'a\\b\\c.txt', data: '1' }, { name: 'a\\d\\' }]);
    await put('逃.zip', [{ name: '../../逃出去', data: 'x' }, { name: '/opt/games/t/绝对', data: '在里面' }, { name: '链', data: '/etc', mode: 0o120777 }, { name: '链/x', data: '1' }, { name: '好.txt', data: '好' }]);
    await put('密码.zip', [{ name: 'a', data: 'x'.repeat(20), flags: 1 }]);
    await put('坏.zip', zip([{ name: 'a', data: 'x'.repeat(5000) }]).subarray(0, 3000));
    await put('假.zip', Buffer.from('不是压缩包，只是叫这个名字'));
    const go = async (n) => { const j = await page.do({ kind: 'unpack', paths: [`${d}/${n}`], to: `${d}/出` }); return [j.state, j.why ?? j.troubles.map((t) => t.why).join('；'), j.made[0] ? await sh(`cd "${j.made[0]}" 2>/dev/null && find . -mindepth 1 -printf '%P\\n' | sort | tr '\\n' ' ' || echo 单个`) : null]; };
    assert.deepEqual(await go('老电脑.zip'), ['done', '', '照片 照片/一.txt']);
    assert.deepEqual(await go('windows.zip'), ['done', '', 'a a/b a/b/c.txt a/d']);
    assert.deepEqual(await go('逃.zip'), ['done', '要放到文件夹外面，没有解开；是一个链接，没有解开', '好.txt 链 链/x opt opt/games opt/games/t opt/games/t/绝对'.split(' ').sort().join(' ')].map((v, i) => (i === 2 ? v.split(' ').sort().join(' ') : v)));
    const [s, why, left] = await go('绕.tar');
    assert.deepEqual([s, why, left], ['done', '要放到文件夹外面，没有解开', 'out']);
    assert.deepEqual((await go('上.tar')).slice(0, 2), ['done', '要放到文件夹外面，没有解开']);
    await go('su.tgz');
    assert.equal(await sh(`stat -c %a ${d}/出/su/su`), '755');
    for (const n of ['断.tar.gz', '断.tar', '断.gz', '坏.zip']) assert.deepEqual(await go(n), ['failed', '压缩包坏了，或者没有下载完整', null], n);
    assert.match((await go('密码.zip'))[1], /有密码/);
    assert.match((await go('假.zip'))[1], /打不开/);
    // 什么也没有漏到外面，也没有留下一半的。
    assert.equal(await sh(`ls -d ${d}/pwn ${d}/evil2 ${G}/逃出去 /opt/games/usr/逃出去 /opt/games/逃出去 ${d}/出/断* ${d}/出/坏 2>/dev/null || true`), '');
    // 名字要排成大家熟悉的样子。
    assert.deepEqual((await get('peek', { path: `${d}/老电脑.zip` })).entries, [{ name: '照片/一.txt', size: 3, kind: 'file' }]);
    await assert.rejects(get('peek', { path: `${d}/假.zip` }), no('bad_request'));
    await assert.rejects(get('peek', { path: `${d}/坏.zip` }), no('bad_request', /坏了/));
  },
  async 很大的压缩包也马上能看() {
    const d = `${G}/peek`;
    // 小的在前面，后面跟着 40 GB 的零。压缩以后只有几十 MB，解一遍却要很久。
    const head = (name, size) => { const h = Buffer.alloc(512); h.write(name, 0); h.write('0000644\0' + '0000000\0'.repeat(2) + size.toString(8).padStart(11, '0') + '\0' + '00000000000\0' + '        0', 100); h.write('ustar\x0000', 257, 'latin1'); h.write([...h].reduce((a, b) => a + b, 0).toString(8).padStart(6, '0') + '\0 ', 148); return h; };
    const zero = gzipSync(Buffer.alloc(2 ** 26), { level: 9 }), big = [head('大', 120 * 2 ** 26)];
    await sh(`mkdir -p ${d}`);
    await upload({ dir: d, name: '大.tar.gz' }, Buffer.concat([gzipSync(Buffer.concat([head('小', 2), Buffer.from('1\n'.padEnd(512, '\0')), ...big])), ...Array(120).fill(zero), ...Array(4).fill([gzipSync(big[0]), ...Array(120).fill(zero)]).flat(), gzipSync(Buffer.alloc(1024))]));
    const begun = Date.now(), { entries, more } = await get('peek', { path: `${d}/大.tar.gz` });
    assert.ok(Date.now() - begun < 4500 && more && entries[0].name === '小', `${Date.now() - begun} ${JSON.stringify(entries)} ${more}`);
    await sh(`rm -r ${d}`);
  },
  async 看原始的文件() {
    const d = `${G}/raw`;
    await sh(`mkdir -p ${d} && cd ${d} && printf 0123456789 > 视频.mp4 && echo '<script>' > a.html && echo '<svg/>' > a.svg && mkfifo 管`);
    const ask = (name, headers = {}, q = {}) => c.ask('raw', { path: `${d}/${name}`, ...q }, { headers });
    let r = await ask('视频.mp4');
    const tag = r.headers.get('etag');
    assert.deepEqual([r.status, r.headers.get('content-type'), r.headers.get('content-disposition'), await r.text()], [200, 'video/mp4', null, '0123456789']);
    r = await ask('视频.mp4', { Range: 'bytes=2-4' });
    assert.deepEqual([r.status, r.headers.get('content-range'), await r.text()], [206, 'bytes 2-4/10', '234']);
    assert.equal((await ask('视频.mp4', { Range: 'bytes=99-' })).status, 416);
    assert.equal((await ask('视频.mp4', { 'If-None-Match': tag })).status, 304);
    assert.equal((await ask('视频.mp4', { Range: 'bytes=2-4', 'If-Range': '"x"' })).status, 200);
    // 能运行的东西只能存下来。
    for (const n of ['a.html', 'a.svg']) { r = await ask(n); assert.deepEqual([r.headers.get('content-type'), r.headers.get('content-disposition'), r.headers.get('x-content-type-options')], ['application/octet-stream', `attachment; filename*=UTF-8''${n}`, 'nosniff']); }
    r = await ask('视频.mp4', {}, { as: 'download' });
    assert.equal(r.headers.get('content-disposition'), `attachment; filename*=UTF-8''${encodeURIComponent('视频.mp4')}`);
    assert.deepEqual([(await ask('管')).status, (await ask('')).status, (await ask('没有')).status], [400, 400, 404]);
    // 系统现编的没有大小，也要有内容。
    assert.match(await (await c.ask('raw', { path: '/proc/version' })).text(), /Linux/);
  },
  async 传进来() {
    const d = `${G}/up`;
    await sh(`mkdir -p ${d}/夹`);
    const body = Buffer.alloc(3e6, '特斯拉');
    assert.equal((await upload({ dir: d, name: '照片 1.jpg' }, body)).path, `${d}/照片 1.jpg`);
    assert.deepEqual([await sh(`stat -c '%s %a' "${d}/照片 1.jpg"`), (await upload({ dir: d, name: '照片 1.jpg' }, 'x')).path], ['3000000 644', `${d}/照片 1 (2).jpg`]);
    assert.equal((await upload({ dir: d, name: '照片 1.jpg', clash: 'skip' }, 'y')).path, null);
    assert.equal((await upload({ dir: d, name: '照片 1.jpg', clash: 'replace' }, 'z')).path, `${d}/照片 1.jpg`);
    assert.equal((await upload({ dir: d, name: '夹', clash: 'replace' }, 'z')).path, `${d}/夹 (2)`);
    assert.equal(await sh(`cat "${d}/照片 1.jpg"`), 'z');
    assert.equal((await upload({ dir: d, name: '空' }, '')).path, `${d}/空`);
    await assert.rejects(upload({ dir: d, name: 'a/b' }, 'x'), no('bad_request'));
    await assert.rejects(upload({ dir: `${d}/没有`, name: 'a' }, 'x'), no('not_found'));
    // 传到一半断了，什么也不留下。
    const stop = new AbortController();
    const slow = new ReadableStream({ async start(q) { q.enqueue(Buffer.alloc(1e6)); await wait(300); stop.abort(); } });
    await assert.rejects(c.ask('upload', { dir: d, name: '断' }, { method: 'POST', body: slow, duplex: 'half', signal: stop.signal, headers: { 'Content-Length': '9000000' } }));
    await wait(300);
    assert.equal(await sh(`ls -A ${d} | grep -c -e 断 -e part || true`), '0');
  },
  async 文字() {
    const d = `${G}/text`;
    await sh(`mkdir -p ${d} && cd ${d} && printf 'a=1\\r\\nb=2\\r\\n' > w.ini && ln -s w.ini l && seq 400000 > 日志 && head -c 5000 /dev/urandom > 乱`);
    const t = await get('text', { path: `${d}/l` });
    assert.deepEqual([t.text, t.encoding, t.crlf, t.whole], ['a=1\r\nb=2\r\n', 'UTF-8', true, true]);
    const { mark } = await post('save', { path: `${d}/l`, text: 'a=1\nb=3\n', encoding: t.encoding, crlf: t.crlf, mark: t.mark });
    assert.equal(await sh(`od -c ${d}/w.ini | head -1; readlink ${d}/l`), '0000000   a   =   1  \\r  \\n   b   =   3  \\r  \\n\nw.ini');
    await assert.rejects(post('save', { path: `${d}/l`, text: '', encoding: 'UTF-8', crlf: false, mark: t.mark }), no('changed'));
    await post('save', { path: `${d}/l`, text: 'x', encoding: 'UTF-8', crlf: false, mark });
    const end = await get('text', { path: `${d}/日志`, from: 'end' });
    assert.deepEqual([end.whole, end.end, end.text.endsWith('\n399999\n400000\n'), /^\d+\n/.test(end.text)], [false, true, true, true]);
    assert.equal((await get('text', { path: `${d}/乱` })).text, null);
    assert.match((await get('text', { path: '/proc/meminfo' })).text, /MemTotal/);
    await assert.rejects(get('text', { path: '/etc' }), no('bad_request'));
  },
  async 搜索和大小() {
    const d = `${G}/walk`;
    await sh(`mkdir -p ${d}/{一,二/三} && cd ${d} && head -c 1000 /dev/zero > 二/三/Sentry-01.mp4 && head -c 500 /dev/zero > 二/x && echo > 一/sentry.log`);
    const found = (await c.lines('search', { path: d, q: 'SENTRY' })).filter((l) => l.found).map((l) => [l.found.name, l.in]);
    assert.deepEqual(found.sort(), [['Sentry-01.mp4', `${d}/二/三`], ['sentry.log', `${d}/一`]].sort());
    assert.deepEqual((await c.lines('sizes', { path: d })).filter((l) => l.sure).map((l) => [l.name, l.size, l.files]).sort(), [['一', 1, 1], ['二', 1500, 2]].sort());
    // 走开了就不再找。
    const stop = new AbortController();
    c.ask('search', { path: '/', q: '找不到的东西' }, { signal: stop.signal }).catch(() => {});
    await wait(100);
    stop.abort();
  },
  async 有变化马上知道() {
    const d = `${G}/watch`;
    await sh(`mkdir -p ${d}/别处`);
    const p = await c.page(), heard = () => p.said.filter((m) => m.changed).map((m) => m.changed);
    await p.look(d);
    await wait(100);
    await sh(`echo 1 > ${d}/别处/a; for i in $(seq 300); do echo > ${d}/$i; done`);
    await p.until('变化', heard().length ? () => true : () => heard().length);
    await wait(900);
    assert.ok(heard().every((x) => x === d) && heard().length <= 6, JSON.stringify(heard()));
    const n = heard().length;
    await p.look(`${d}/别处`);
    await wait(100);
    await sh(`echo > ${d}/x; echo > ${d}/别处/b`);
    await p.until('另一处的变化', () => heard().length > n);
    assert.equal(heard().at(-1), `${d}/别处`);
    p.close();
  },
  async 没有事也隔几秒出一声() {
    const p = await c.page(), n = p.said.length;
    await p.until('出一声', () => p.said.slice(n).some((m) => !Object.keys(m).length), 9000);
    p.close();
  },
  async 刚读完就变了也知道() {
    const d = `${G}/between`, p = await c.page(), heard = () => p.said.filter((m) => m.changed).map((m) => m.changed);
    await sh(`mkdir -p ${d}/里面 ${d}/一直看着 && ln -s ${d}/里面 ${d}/链接`);
    const read = async (path) => (await c.get('list', { path })).mark;
    // 从读完到开始看，中间变过的说一声，没变过的不说。
    let mark = await read(d);
    await sh(`echo > ${d}/a`);
    p.watch([d, mark]);
    await p.until('中间变过', () => heard().length === 1);
    await p.look(d);
    await wait(500);
    assert.equal(heard().length, 1);
    // 看以前就没有了，也说一声。
    mark = await read(`${d}/一直看着`);
    await sh(`rmdir ${d}/一直看着`);
    p.watch([`${d}/一直看着`, mark]);
    await p.until('已经没有了', () => heard().at(-1) === `${d}/一直看着`);
    // 从链接进去的，用它自己的叫法说。
    await p.look(`${d}/链接`);
    await wait(100);
    let n = heard().length;
    await sh(`echo > ${d}/里面/b`);
    await p.until('链接里面变了', () => heard().length > n);
    assert.equal(heard().at(-1), `${d}/链接`);
    // 删掉又重新建的，再读一遍以后接着看。
    await wait(400);
    n = heard().length;
    await sh(`rm -rf ${d}/里面 && mkdir ${d}/里面`);
    await p.until('删掉了', () => heard().length > n);
    await p.look(`${d}/链接`);
    await wait(700);
    n = heard().length;
    await sh(`echo > ${d}/里面/c`);
    await p.until('重新建的也看着', () => heard().length > n);
    // 每次看都不一样的地方，不会没完没了地说。
    n = heard().length;
    for (let i = 0; i < 3; i++) p.watch(['/proc', `不一样 ${i}`]);
    await wait(500);
    assert.equal(heard().length, n + 1);
    p.close();
  },
  async U盘插上和拔掉() {
    const at = '/mnt/media', d = `${G}/usb`;
    const drive = () => page.places.find((p) => p.path === at);
    await sh(`mkdir -p ${at} ${d} /dev/disk/by-label && cp --sparse=always /share/fat.img /root/fat.img && mount -o loop,utf8 /root/fat.img ${at} && ln -sf $(grep ' ${at} ' /proc/self/mountinfo | grep -o '/dev/loop[0-9]*') '/dev/disk/by-label/MY\\x20MUSIC'`);
    await page.until('U 盘', drive);
    // 名字是格式化时起的，系统可能晚一点才登记好。
    await sh(`mount -o remount ${at}; mkdir -p /mnt/x && mount -t tmpfs tmpfs /mnt/x && umount /mnt/x`);
    await page.until('U 盘的名字', () => drive()?.name === 'U 盘 · MY MUSIC');
    // 没有主人和权限的磁盘上，照样能复制、能放进回收站。
    await sh(`mkdir -p ${d}/夹 && echo 1 > ${d}/夹/a && chmod 600 ${d}/夹/a && touch -d '2024-02-03 04:05:06' ${d}/夹/a && echo 2 > '${d}/问?.txt'`);
    let j = await page.do({ kind: 'copy', paths: [`${d}/夹`, `${d}/问?.txt`], to: at });
    assert.deepEqual([j.state, j.trouble_count, /不能有/.test(j.troubles[0].why), await sh(`stat -c %y ${at}/夹/a`)], ['done', 1, true, '2024-02-03 04:05:06.000000000 +0000'], JSON.stringify(j.troubles));
    await post('rename', { path: `${at}/夹/a`, name: 'A' });
    assert.deepEqual(await names(`${at}/夹`), ['A']);
    j = await page.do({ kind: 'trash', paths: [`${at}/夹`] });
    assert.ok(j.made[0].startsWith(`${at}/.evuios-trash/`));
    await page.do({ kind: 'restore', paths: j.made });
    assert.ok((await names(at)).includes('夹'));
    await sh(`umount -l ${at}`);
    await page.until('拔掉', () => !drive());
  },
  async 终端() {
    const { id } = await post('term/new', { cwd: '/etc' });
    const screen = async (cols, rows) => {
      const s = await c.ws('term', { id, cols, rows }), t = { s, text: '', said: [], n: 0, type: (x) => s.send(new TextEncoder().encode(x)) };
      s.onmessage = (e) => { if (typeof e.data === 'string') t.said.push(JSON.parse(e.data)); else { t.text += new TextDecoder().decode(e.data); t.n += e.data.byteLength; s.send(JSON.stringify({ seen: t.n })); } };
      s.onclose = () => { t.closed = true; };
      t.until = async (re) => { for (let i = 0; i < 400; i++) { if (re.test(t.text)) return; await wait(20); } throw new Error(`终端里没有出现 ${re}：${t.text.slice(-300)}`); };
      return t;
    };
    const a = await screen(100, 30);
    a.type('echo "<$COLUMNS $LINES $TERM $PWD $(date +%z)>"; env | grep -c -e EVUIOS -e PORT\r');
    await a.until(/<100 30 xterm-256color \/etc \+0800>\r\n0\r\n/);
    a.type('sleep 60\r'); await wait(300); a.type('\x03'); await wait(100);
    a.type("printf '\\e[?1049h'; read x; printf '\\e[?1049l'; echo 好了\r"); await wait(300);
    // 第二块屏幕看到一样的东西，大小跟着最后用的那块。
    const b = await screen(60, 20);
    await page.until('大小', () => a.said.at(-1)?.size?.[0] === 60 && a.said.at(-1).yours === false);
    await b.until(/\x1b\[\?1049h/);
    b.type('\r'); await a.until(/好了/); await b.until(/好了/);
    b.s.close();
    await page.until('大小还回来', () => a.said.at(-1).size?.[0] === 60 && a.said.at(-1).yours === true);
    a.type('cd /tmp; sleep 30\r');
    await page.until('在做什么', () => page.terms?.find((t) => t.id === id)?.busy === 'sleep' && page.terms.find((t) => t.id === id).cwd === '/tmp');
    a.type('\x03'); await wait(100); a.type('exit 7\r');
    await page.until('结束', () => a.closed);
    assert.deepEqual(a.said.at(-1), { exit: 7 });
    await assert.rejects(c.ws('term', { id, cols: 1, rows: 1 }));
    // 打开时就要运行的，等它准备好再敲进去。
    const run = await post('term/new', { cwd: G, run: 'echo "[$(pwd)]"' }), s = await c.ws('term', { id: run.id, cols: 80, rows: 24 });
    let text = ''; s.onmessage = (e) => { if (typeof e.data !== 'string') text += new TextDecoder().decode(e.data); };
    await page.until('自动运行', () => text.includes(`[${G}]`));
    await post('term/close', { id: run.id });
    await page.until('关掉', () => !page.terms.some((t) => t.id === run.id));
  },
};

// ---------------------------------------------------------------- 顺序：没人看、一起做、收尾

const only = process.argv[2];
let bad = 0;
try {
  for (const [n, f] of Object.entries(alone)) if (!only || n.includes(only)) bad += await suite({ [n]: f }, only);
  page = await c.page();
  bad += await suite(together, only);
  bad += await suite(held, only);
  bad += await suite({ async 没有留下写了一半的文件() { assert.equal(await parts(), ''); } }, only);
  bad += await suite({
    async 收到停止时收拾干净() {
      await sh(`mkdir -p ${G}/end ${U}/end && truncate -s 6G ${G}/end/大`);
      await post('term/new', { run: 'sleep 100' });
      const { id } = await post('job', { kind: 'copy', paths: [`${G}/end/大`], to: `${U}/end` });
      await page.until('开始', () => page.jobs.get(id)?.bytes > 0);
      const { execFileSync } = await import('node:child_process');
      const begun = Date.now(), d = (...a) => execFileSync('docker', a, { encoding: 'utf8' }).trim();
      d('stop', '-t', '9', c.name);
      assert.deepEqual([Date.now() - begun < 7000, d('inspect', '-f', '{{.State.ExitCode}}', c.name)], [true, '0'], `${Date.now() - begun} 毫秒`);
      assert.equal(d('run', '--rm', '--network', 'none', '--platform', 'linux/amd64', '--volumes-from', c.name, IMAGE, 'find', '/mnt/usb/t/end', '-type', 'f'), '');
    },
  }, only);
} catch (e) { bad++; console.log(e); } finally { await c.stop(); }
process.exit(bad ? 1 : 0);
