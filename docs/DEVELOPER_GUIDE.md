# 开发指南

写 EvuiOS 应用不需要车。电脑上有一套完整的本地平台和一辆模拟的车，改完代码会自动刷新。

每个接口的参数、返回值和错误码见 [接口参考](API.md)。

## 一个应用由什么组成

下面几块可以任意组合，至少要有一块。

| 部分 | 能做什么 | 用什么写 |
|---|---|---|
| 界面 `ui` | 车主打开应用时看到的页面 | HTML、CSS、JS 或 TypeScript，框架随意 |
| 插件 `plugin` | 页面关掉以后继续工作：记录、判断、提醒 | 能编译成 WASM 的语言，Rust 有现成 SDK |
| 原生程序 `native` | 现成的 Linux 软件、自己的服务器、要直接操作系统的功能 | 任何语言，见[原生程序](#原生程序) |
| 模块 `module` | 替换车机自带的文件、改系统设置、适配新的车机系统，停用后恢复原样 | 文件和脚本，见[修改车机系统](#修改车机系统) |
| 自动化 `automations` | “当…如果…就…”，不用写代码 | JSON |
| 主题 `theme` | 整个平台换色 | JSON |

没有页面的应用也可以。

## 开始

先准备 [Rust](https://rustup.rs)，用 TypeScript 还要 Node.js 20 以上，写插件要运行一次 `rustup target add wasm32-unknown-unknown`。

```bash
cargo install --path crates/evpkg-cli          # 装好 evpkg 命令
evpkg new community.hello --with ui,plugin     # 可选 ui、plugin、native、module、automation、theme；加 --ts 使用 TypeScript
cd hello
evpkg dev --open
```

浏览器里打开的就是车机上看到的样子。终端里还会给出一个控制面板地址，可以拨动挡位、车速、电量和摄像头。

用手机试远程访问时加 `--lan`。需要同时运行几个应用时，写上几个目录即可。

仓库里的例子：

- [`examples/community.file-viewer`](../examples/community.file-viewer)：只有一个 HTML 文件，接收其他应用交来的表格、图片和视频
- [`examples/community.places`](../examples/community.places)：只有一个 HTML 文件，向车主要一个地点，也把地点提供给其他应用
- [`examples/community.home-light`](../examples/community.home-light)：只有一个 HTML 文件，开关家里的一盏灯，天黑到家时自己打开
- [`examples/community.home-board`](../examples/community.home-board)：只有一个 HTML 文件，和家里的 MQTT 服务器一直连着，实时显示读数
- [`examples/community.camp-panel`](../examples/community.camp-panel)：TypeScript，读车辆状态、执行车身动作
- [`examples/community.theme-dune`](../examples/community.theme-dune)：主题，只有一个清单文件
- [`examples/community.big-tiles`](../examples/community.big-tiles)：代替自带的首页，列出装了哪些应用，点了就打开
- [`packages/evui.store`](../packages/evui.store)：官方商店，找应用、安装、更新
- [`packages/evui.trips`](../packages/evui.trips)：页面加 Rust 插件，后台记录行程，带测试
- [`packages/evui.automation`](../packages/evui.automation)：让车主自己编辑自动化规则
- [`packages/evui.sentry-viewer`](../packages/evui.sentry-viewer)：记录仪。页面看实时画面、回放和导出，插件把警报发给车主，见[做一个记录仪应用](#做一个记录仪应用)
- [`packages/evui.files`](../packages/evui.files)：文件和终端。页面加 Rust 写的程序，程序以最高权限运行，自己监听端口；带一台 Docker 里的假车机，在 Mac 上也能试车机版的程序

自带应用和第三方应用用的是同一套接口，没有隐藏的捷径。

## 清单 evpkg.json

```json
{
  "schema": "evuios-evpkg/v2",
  "app_id": "community.hello",
  "name": "你好",
  "version": "1.0.0",
  "author": "你的名字",
  "summary": "一句话说明做什么",
  "icon": "icon.svg",
  "platform": { "api": 1, "features": ["vehicle.body"] },
  "ui": { "entry": "index.html" },
  "permissions": {
    "required": [{ "cap": "vehicle.state", "reason": "显示电量" }],
    "optional": [{ "cap": "body.windows", "reason": "点“通风”时使用" }]
  },
  "network": { "domains": ["api.example.com"] },
  "settings": [
    { "control": "toggle", "key": "sound", "title": "提示音", "default": true }
  ],
  "store": { "description": "详细介绍", "changelog": "第一个版本" }
}
```

- `app_id` 是“发布者.应用名”，只用小写字母、数字和连字符。`evui.` 开头的留给官方。
- `icon` 用 SVG 或 PNG。SVG 会自动生成车机主屏幕要用的 PNG；图标里的文字请先转成路径。
- `category` 写分类，例如 `工具`、`生活`、`影音`，商店按它归类。
- `features` 写应用离不开的车辆功能。这台车不支持时，商店会提前说明。
- EvuiOS 不会因为车在行驶就限制应用，要不要限制由你决定。想让平台代劳，就在 `ui` 里写 `driving`：`park_only` 离开 P 挡就遮住页面、停下声音；`video_park_only` 只停下并遮住视频。
- `reason` 会原样显示给车主，写清楚用来做什么。
- `ui` 里写 `"home": true`，车主就能把它选为首页，见“做一个首页”。
- 可选权限遇到旧平台不认识时会被忽略，不影响安装。
- `accepts` 写能接收其他应用的什么内容，见下面“接收别人交来的内容”。
- `provides` 写能提供给其他应用和自动化的读数、动作和服务，见“和其他应用互相帮忙”。
- `native` 写随应用运行的程序，`cleanup` 写卸载前的收尾程序，见“原生程序”。`module` 写对车机系统的修改，见“修改车机系统”。
- `settings` 会自动出现在应用设置里，不用自己做设置页。控件有 `toggle`、`select`、`text`。密码和密钥加上 `"secret": true`，输入时显示成圆点；要填好几行的，例如名单和私钥，加上 `"multiline": true`。
- 给车主看的名字按显示的宽度算长短，英文字母和数字算半个字：应用名最多 24 个字，作者 40 个字，`summary` 60 个字，设备、读数和动作的标题 16 个字，规则的标题 60 个字，`reason` 120 个字。它们会出现在系统说的话里，所以都写成一行，不能带看不见的字符和改变文字方向的字符。应用名，还有设备、读数、动作和服务的标题里不能有“”和【】：系统用它们标出哪些字不是自己写的。应用名也不能就叫 EvuiOS。不合适时 `evpkg check` 会指出来。

运行 `evpkg check` 会按车机安装时的规则检查一遍，还会读一遍页面里的代码，不用 TypeScript 也能提前发现写错的地方：

```
! http/main.js:12:9：没有 evuios.vehicle.getState，是不是 state？
! http/main.js:20:3：evuios.vehicle.location 需要权限 location（车辆位置），evpkg.json 的 permissions 里没有写
```

- 核对功能名、参数、事件名、权限、设备编号和自己提供的读数；`evpkg dev` 每次刷新也会核对。
- 这些只是提醒，不影响安装。运行时才知道的内容它不会猜，没有提醒不等于没有问题。
- 想兼容旧版 EvuiOS，用 `if (evuios.某功能)` 或 `evuios.某功能?.()` 先判断，就不会提醒。
- 在车上调用写错时，错误信息同样会说明错在哪里；多写了不认识的参数会被忽略，并在应用日志里记一次。

## 页面

页面放在 `http/`，SDK 已自动加载，直接用全局的 `evuios`：

```js
evuios.vehicle.onChange((car) => {
  // value 为 null 表示读不到，不能当成 0，也不能当成已停车。
  soc.textContent = car.soc.value == null ? '电量读不到' : `${car.soc.value}%`;
  button.disabled = !car.parked;
});

button.onclick = async () => {
  try {
    const { outcome } = await evuios.vehicle.command('vent_windows');
    // confirmed：车辆已回应。written：只是发出去了，不要说成已完成。
    text.textContent = outcome === 'confirmed' ? '已打开' : '已发送，请看一眼车窗';
  } catch (e) {
    text.textContent = e.message;   // 已经是给车主看的中文
  }
};
```

**样式**：引入 `/sdk/v1/evuios.css`，用 `--evui-*` 变量取色，换主题和日夜切换都会自动跟上。常用的类有 `evui-page`、`evui-card`、`evui-list`、`evui-item`、`evui-btn`、`evui-switch`、`evui-title`、`evui-muted`、`evui-num`。

**车机屏幕**：可点的地方不小于 48 像素，正文不小于 16 像素。手机上也会打开你的页面，请留意窄屏。

**保存数据**：设置和小数据用 `evuios.storage`（一共 5 MB），其余用 `evuios.files`，大小和个数都不限，只看车机还有多少空间，不够时返回 `quota_exceeded`。不要用 `localStorage`，车机重启后可能丢失。

- 读写按调用的先后进行，后面的看得到前面写的，不用自己排队。
- 车主换车或重装时可以用备份恢复这些数据，你不用做任何事。恢复后页面和插件会重新启动。
- 能重新下载或算出来的内容放在 `files` 的 `cache/` 下，不会进备份。
- 不要把某一台车特有的东西（例如车架号）当成数据的主键，恢复后可能已经是另一台车。

**访问网站**：在清单里申请 `network` 权限，把域名写进 `network.domains`。之后和普通网页一样：图片、视频、字体、样式、脚本、内嵌页面都可以直接用 https 地址，对方允许跨域的接口也可以直接用 `fetch`。

对方不允许跨域时，用 `evuios.net.fetch`，由平台代为请求，用法和 `fetch` 相同：

```js
const r = await evuios.net.fetch('https://api.example.com/today', { headers: { Authorization: `Bearer ${key}` } });
const today = await r.json();
```

- 事先不知道会访问哪些网站时（订阅阅读器、播放器、浏览器），写 `"domains": ["*"]`，车主会看到“任何网站”。脚本是例外，要从别的网站加载脚本，仍然要写明域名。
- 会跟随跳转，`r.url` 是最后的网址，每一站都要是允许去的地方。想自己处理就写 `redirect: 'manual'`。
- 请求方式不限，WebDAV 的 `PROPFIND` 也可以。
- 平台不替你记 cookie。对方要求记住的在响应头 `x-set-cookie` 里，下次带不带由你决定。
- 压缩由平台处理，不用自己写 `Accept-Encoding`；网站压缩过的回答解开后长度会变，所以不带 `Content-Length`。
- 你的页面自己加载或者嵌入别的网站时，默认不告诉对方是从哪里来的。有的网站要知道才给看，例如嵌入的视频播放器，就在页面里写上 `<meta name="referrer" content="strict-origin-when-cross-origin">`。

**图片和视频**：http 网站、局域网里的 NAS 和摄像头、要自己带请求头的内容，页面自己加载不了，先换成由 EvuiOS 转发的地址：

```js
video.src = await evuios.net.mediaUrl('http://192.168.1.20:8080/film.mp4');
img.src = await evuios.devices.mediaUrl('camera', '/snapshot.jpg', { headers: { Authorization: auth } });
```

可以拖动进度；电台和监控画面这类没有尽头的也行；用播放库放 m3u8 时，把播放列表的地址换一次就够，里面的相对路径照样能用。页面关掉后地址失效，每次打开重新取一次。

**下载和上传大文件**：内容由 EvuiOS 直接存进你的文件，或者从那里发出去，不经过页面，多大都行。

```js
// 下载：断线自动接着下，存完整了才换上新的。写了 resume，这次没下完的下次接着来，EvuiOS 重新启动过也行。
await evuios.net.download(url, 'maps/europe.zip', { resume: true, signal, onProgress: (have, all) => { bar.value = have / all; } });

// 上传：整个文件，或者拼成表单。录像写 clip，不用先读出来。
await evuios.net.fetch(url, { method: 'PUT', bodyParts: [{ file: 'maps/europe.zip' }] });
await evuios.net.fetch(url, { method: 'POST', ...evuios.net.form({ title: '事故录像', video: { clip: path } }) });
```

- 和家里的 NAS 互传用 `evuios.devices.download` 和 `devices.fetch`，写法相同。
- 要看发出去多少了，`fetch` 也能写 `onProgress: (sent, all) => {…}`。插件给请求写上 `progress: '<自己起的名字>'`，听 `net.progress`。
- 对方要求分段上传时，`file` 和 `clip` 后面写 `offset` 和 `length`，一次只发一段。
- 页面关掉也会下完。回来以后，`files.list()` 的 `saving` 里是还在下的，`files.stop(path)` 停下。
- 向同一台服务器最多同时下载 16 个，其余自动排队。
- 显示和播放用 `files.url(path)`；要自己处理内容，用 `fetch(await evuios.files.url(path))` 边读边处理，不用一次放进内存。

**家里的设备，或者车主自己的服务器**，有两种办法：

| | 车主选一台：`devices` | 自己访问局域网：`network.local` |
|---|---|---|
| 适合 | 开关一盏灯，连自己的服务器 | 文件管理、影音库、路由器管理，要自己找地址或访问多台 |
| 车主做什么 | 选定是哪一台 | 第一次用到时同意“访问局域网” |
| 地址 | 你不知道，只有一个代号 | 你来填，或者让车主填 |
| 换了 Wi-Fi | 返回 `device_away`，回家自动恢复 | 照样会去连，是不是同一台要自己核对 |

能用第一种就用第一种，车主更放心，你也不用管地址变了怎么办。

**自己访问局域网**：申请 `network.local` 权限，不用写进 `network.domains`，之后 `net.fetch`、`net.mediaUrl`、`net.connect` 都能用局域网里的地址。

```js
const r = await evuios.net.fetch('http://nas.local:5000/webapi/entry.cgi?api=SYNO.API.Info');
```

- `nas`、`nas.local`、`192.168.1.20` 都可以。设备自己签发的证书也接受。
- 车机自己（`127.0.0.1`、`localhost`）和车内网络（`192.168.90.x`）的地址不能访问。

**让车主选一台**：在清单里写明想要什么，由车主选定。你只拿到一个代号，不知道地址，也看不到家里的其他设备。

```json
"permissions": { "required": [{ "cap": "devices", "reason": "开关你选定的那一盏灯" }] },
"devices": [{ "id": "light", "title": "智能开关", "find": ["_shelly._tcp"] }]
```

```js
await evuios.devices.link('light');                                 // 系统弹窗：列出附近找到的，也可以填地址
const r = await evuios.devices.fetch('light', '/relay/0?turn=on');  // 用法与 fetch 相同，支持流式读取
```

- `find` 是设备在局域网里报出的服务类型（mDNS），不写时按 `_http._tcp` 找。找不到时车主可以手动填写，也可以在手机上打开设置来填。
- 地址也可以是公网的，例如车主自己的 Home Assistant 网址，那样不在家也能用。
- 换了 Wi-Fi 会返回 `device_away`，回到家自动恢复。还没选定时返回 `device_not_linked`。
- 设备自己签发的证书由车主确认一次，以后只认这一张。
- 插件在页面关闭后还要访问，需要车主选“始终允许”，可以用 `evuios.permissions.request` 申请。
- 自己的自动化规则可以直接控制它，不需要写插件，见“自动化”。想让别的应用也能开灯，再用 `provides.actions` 提供一个动作。
- 车刚停下、还没连上 Wi-Fi 时，可以加 `{ wait_s: 60 }` 等一会儿，最多一小时。`net.fetch`、下载和保持连接也一样。
- 不说 HTTP 的设备（MQTT 服务器、OBD 盒子、打印机等）也能连，见下一段。蓝牙还不支持。

**一直连着**：读数一变就要知道，或者要边说边听时，不要反复请求，保持一个连接。返回的就是标准的 `WebSocket`，现成的库可以直接用。

```js
const s = evuios.net.connect('wss://api.example.com/live', { headers: { Authorization: `Bearer ${key}` } });   // 网站，或局域网里的地址
const s = evuios.devices.connect('hub', '/api/websocket');                                                      // 车主选定的设备
```

车会开走、会换网络，连接一定会断。用 `keepOpen` 就不用自己处理重连：

```js
const stop = evuios.keepOpen(() => evuios.devices.connect('hub', '/ws'), (s) => {
  s.onmessage = (e) => show(JSON.parse(e.data));
  s.onclose = (e) => say(s.failure?.message ?? e.reason);   // 为什么没连上，或为什么断了
});
```

- 设备不说 HTTP 时，在清单里写 `"speaks": "tcp"` 和常用端口：`{ "id": "broker", "title": "MQTT 消息服务器", "speaks": "tcp", "port": 1883 }`。用 `net.connect` 时，网址写成 `tcp://192.168.1.20:1883`，加密的写 `tls://`。这时收发的是原始字节，怎么分段没有保证，要自己攒够再处理。请设 `s.binaryType = 'arraybuffer'`。
- 每个应用最多同时 256 个连接，一条消息最大 32 MB。
- 授权是“使用时允许”时，切到后台约 5 秒后断开，正在放声音的不断。`keepOpen` 会在切回来时马上重连。
- 平台断开时的 `code`：4900 连接断了，4901 切到后台，4902 车要休眠，4903 不再允许（收回授权、更换设备、应用停止）。
- 开出 Wi-Fi 范围时往往没有任何报错。平台会自己探测，一分钟内告诉你。
- 插件里用 `net.connect`、`devices.connect`，见“插件”。

**把内容交出去**：`evuios.share.send(...)`。你只说“我有什么”，交给哪个应用、还是用手机扫码保存，由车主在系统弹窗里选。不用自己画二维码，也不用知道车上装了什么。

```js
await evuios.share.send({ type: 'text/csv', title: '本周行程', path: '行程.csv' });              // 自己的一个文件
await evuios.share.send({ type: 'evuios/place', title: '露营地', data: { name: '溪边营地', latitude: 30.21, longitude: 120.03 } });
```

车主取消时抛出 `cancelled_by_owner`，不用提示。想自己排版二维码，或一次给多个文件，用 `evuios.files.share([...])`，链接 20 分钟内有效，也可以写得更久。

**接收别人交来的内容**：在清单里写 `accepts`，页面打开时取一次。

```json
"accepts": [{ "id": "expense", "title": "记一笔报销", "types": ["text/csv", "image/*"] }]
```

```js
const item = await evuios.share.receive();   // 没有时为 null
if (item?.file) await importCsv(await (await fetch(item.file.url)).text());
```

`title` 会显示在弹窗里，写清楚交给你会发生什么。内容来自别的应用，和用户输入一样对待：用 `textContent` 显示，不要拼进 HTML。`item.file.url` 只在当前页面有效，要保留请用 `evuios.share.save(item, '账单.csv')` 存一份，多大都行。

**向别处要一样东西**：`evuios.share.ask(...)`。订餐时要一个地点，写报销时要一张照片，都不用自己做地图和相册。从别的应用、手机还是车上来，由车主在系统弹窗里选；拿到后自动回到你的页面，原来填的内容还在。

```js
const place = await evuios.share.ask({ types: ['evuios/place'], title: '收货地点' });   // place.data.latitude …
const photo = await evuios.share.ask({ types: ['image/*'], title: '发票照片' });        // fetch(photo.file.url)
```

- 车主取消时抛出 `cancelled_by_owner`，不用提示。没有应用能提供时也一样，你不会知道车上装了什么。
- **手机**：车主扫码后可以粘贴网址、输入文字，或者拍照、选文件，多大都行。让人在车上打长字之前，先想想能不能用它。
- **车现在的位置**：要的是 `evuios/place` 时可以选，只给这一次。偶尔需要一个地点，就不要申请 `location` 权限。
- 手机发来的文件只是临时存放，要保留请用 `evuios.share.save` 存一份。
- 只能在车机上用，在远程打开的页面里先看 `evuios.app.inCar`。

**提供东西给别人**：在清单里写 `gives`，页面打开时看看有没有人在等。

```json
"gives": [{ "id": "pick", "title": "在地图上选一个地点", "types": ["evuios/place"] }]
```

```js
const request = await evuios.share.request();   // 平时为 null
if (request) {
  title.textContent = `选择：${request.title}`;
  onPick = (p) => request.answer({ type: 'evuios/place', title: p.name, data: p });   // 交回后系统会关掉这个页面
}
```

顶栏由系统写明“为谁选择什么”，并带取消按钮，不用自己做。完整例子见“常用地点”。

| 类型 | 内容 |
|---|---|
| `evuios/link` | `{ url, title? }`，http 或 https 网址，也可能是局域网里的 |
| `evuios/place` | `{ name, latitude, longitude, address? }`，坐标为 WGS-84，和 `vehicle.location` 相同 |
| `text/*`、`image/*`、`video/*`、`audio/*`、`application/*` | 文字放 `data`，其余用 `path` 交文件 |
| `你的名字/种类` | 自己约定的 JSON，给自己的另一个应用或合作的开发者用 |

前两种由 EvuiOS 检查过格式，接收方可以放心读取。

**摄像头**：`evuios.camera.attach(canvas, "front")` 把画面显示到一个 `<canvas>`，中断会自动重连，超过 2.5 秒没有新画面会清空，不会停在旧画面上。车主选“始终允许”时，切到后台画面也不断，可以用 `evuios.permissions.request('camera.live', true)` 申请。谁在用摄像头，屏幕上会一直写着。

**多画面**用 `evuios.camera.grid(layout, canvases, onState)`。布局 `pillars` 显示左右 B 柱，`four` 显示前后和左右翼，`six` 显示全部。每个机位对应一个画布，所有机位共用一条视频连接。权限要求和单路相同。离开页面或切换布局前调用返回对象的 `stop()`。

```js
const view = evuios.camera.grid('pillars', {
  left_pillar: document.querySelector('#left'),
  right_pillar: document.querySelector('#right'),
}, (camera, state, error) => {
  console.log(camera, state, error?.message)
})
// 切回单侧原分辨率时先调用 view.stop()，再调用 camera.attach。
```

有独立视频通道的车型直接使用两路。需要原车按需发送画面的车型仅在已验证布局的固件上支持双侧预览，车机只将左右两格重新编码后发给页面。固件布局未知时保留单侧预览，另一侧可单独打开。

**记录仪**：`evuios.dashcam.events()` 列出 U 盘里的录像，`mediaUrl(path)` 给出能直接播放的地址。要自己处理录像内容，用 `dashcam.read(path, offset)` 一段一段地读；要留一份用 `dashcam.save(path, '收藏/1.mp4')`；要传到别处，见上面的“下载和上传大文件”。回放、行驶数据、发到手机、后台推送的写法见[做一个记录仪应用](#做一个记录仪应用)。

**打开外部网站**：普通的链接、`window.open` 和 `location.href = …` 都行，不用改代码。它们会交给 EvuiOS 在独立窗口里打开，带返回按钮，你的页面留在原处。想在代码里主动打开，用 `evuios.openExternal(url)`；想做成桌面上的图标，用 `shortcut.put`。

- 清单里写明的网站才能打开。写了 `*`，或者申请了 `network.local`，局域网里的网页也能打开，例如路由器的管理页。
- 写明的 https 网站也可以放进 `<iframe>`，不过很多网站不允许被嵌入，切走时这样的页面也会直接关掉。
- 提交到别的网站的表单不会转，请改成先请求、再打开结果。

### 切走以后

车主切到别的应用时，你的页面留在后面，回来还在原处。不用学新接口，按网页标准写就行：

```js
document.addEventListener('visibilitychange', () => {
  if (document.hidden) stopTimers();   // 看不见时别空转
});

// 音乐、播客、电台：写了这几行，切走后继续播放，屏幕下方和方向盘都能控制。
navigator.mediaSession.metadata = new MediaMetadata({ title: '歌名', artist: '歌手' });
navigator.mediaSession.setActionHandler('nexttrack', next);
navigator.mediaSession.setActionHandler('previoustrack', previous);
```

- `<audio>` 超过 20 秒就算音乐，会自动继续。短提示音不算。用 Web Audio 合成声音时，请设置 `navigator.mediaSession.playbackState = 'playing'`，否则切走后会静音。
- 视频切走就暂停。另一个应用开始放声音时，你会被暂停。
- 方向盘按键要在清单里申请 `media_keys`，其余不用写。想自己处理，再用 `media.keys.claim` 和 `media.key` 事件。
- 切走后不算“使用时”：摄像头、位置这类数据读不到，除非车主选了“始终允许”；需要问车主的动作返回 `no_display`。正在放声音的应用，局域网和选定设备的连接不断。要在后台一直做事，请用插件。
- 车机内存不多时，会从最久没看的开始关掉页面，正在放声音的除外。要紧的内容及时存进 `evuios.storage`。页面里嵌着别的网站时，切走就会关掉。

### 信号断断续续

车会换 Wi-Fi、进地库，远程打开的页面还会丢信号。大多数情况不用你处理：

- `evuios` 的接口断线后自动重发约 20 秒。同一个动作只会做一次，后备箱不会开了又关。
- 断线期间的事件，重连后按顺序补发。
- 超过 20 秒还没连上，抛出 `disconnected`，意思是“不知道做成了没有”。读取可以直接重试；会改变东西的动作，请先读一次现状，或让车主看一眼。
- 断开更久时会收到 `events.missed`。设置、授权、设备和车辆状态已经自动更新，自己的其他数据请重新读取：

```js
evuios.on('events.missed', () => refresh());
```

`evuios.net.fetch` 和 `evuios.devices.fetch` 不会自动重发，因为对方网站和设备认不出重复的请求。

不用 SDK、自己请求 `/api/v2/call` 时，请带上从 1 递增的 `seq`，重发时保持不变。

### 不同的屏幕

车主可以把两个应用并排放，这时你的页面只有半块屏幕宽，竖屏时只有一半高。窗口大小随时会变，用 CSS 按宽度排版就能适应。

同一个页面会出现在横屏、老款 Model S / X 的竖屏、后排小屏和手机上。用 CSS 按宽度排版就行，不要写死 1920×1080。公共样式里的 `evui-item`、`evui-wrap` 在手机上会自动换行；几个按钮想一直排在一起，外面包一层 `evui-row`。

在手机和电脑上远程打开时走的是普通 http，浏览器自己有些功能只给加密的网页，例如剪贴板、麦克风、`crypto.randomUUID`。用之前先看 `window.isSecureContext`；`evuios` 的接口不受影响。

要用上整块屏幕，直接用标准写法，现成的播放器和游戏不用改：

```js
await video.requestFullscreen();   // 放大一个元素
await evuios.screen.fill(true);    // 或者只收起顶栏，页面自己排版。返回 false 表示页面没有显示在屏幕上
evuios.screen.onChange((full) => { … });
```

- 车主点屏幕最上面能叫回顶栏，那里 26 像素高的一条不要放按钮。
- CSS 的 `:fullscreen` 不会生效，请改用 `.evuios-full`。`<video controls>` 自带的全屏按钮不会显示，请自己放一个按钮。

## 权限怎么问

| 提醒等级 | 什么时候问车主 | 例子 |
|---|---|---|
| 普通 | 安装时说明 | 车辆状态、网络、提醒 |
| 隐私 | 第一次使用时 | 摄像头、记录仪、位置、车架号、访问局域网、查看装了哪些应用、安装应用 |
| 动作 | 第一次使用时 | 车窗、备箱、充电口、门锁、保持唤醒、暂缓升级 |
| 最高权限 | 第一次使用时，商店里标“高权限” | 以 root 运行自带的程序，或者执行一条命令 |

没有哪一项只留给官方应用。动作直接调用即可：第一次由平台弹窗问车主，写明要做什么；同意后不再问，插件和规则在后台也能用。

- 车主可以选“每次都问我”，这时没有人看着屏幕就会返回 `no_display`。
- 充电口、备箱和门锁只在 P 挡、车速为 0 时执行，否则返回 `not_parked`。车窗不限。

页面关掉以后，插件和原生程序照样能读车辆状态、联网和发提醒。位置、摄像头这类隐私内容要先申请“始终允许”：`evuios.permissions.request('location', true)`。

既读得到隐私内容、又能联网的应用，EvuiOS 会在安装前和授权时写明这些内容可能被发送到哪里。只写真正要用的域名，车主更愿意同意。

插件和原生程序自己不能弹窗。它们第一次用到还没得到的权限时会收到 `permission_required`，EvuiOS 把这件事记下来，车主下次打开 EvuiOS 或这个应用时再问。插件在 `plugin.events` 里写上 `permission.changed`，就能收到答复，不用反复重试。

车主可以对位置和车架号选“给一个虚构的值”，这时返回值里 `fuzzy` 为 `true`，不要当成真的。

## 插件

插件没有主循环，平台每次送来一件事，处理完就返回。

```rust
mod evuios;
use evuios::*;

#[derive(Default)]
struct Hello { warned: bool }

impl Plugin for Hello {
    fn event(&mut self, host: &mut Host<Self>, event: Event) {
        if let Event::Vehicle(car) = event {
            let low = car.soc.value.is_some_and(|s| s < 20.0);
            if low && !self.warned {
                host.send("notify.show", json!({"text": "电量不到 20% 了", "level": "warning"}));
            }
            self.warned = low;
        }
    }
}
export!(Hello);
```

- 要收到的事件写在 `plugin.events` 里，能写哪些见 [接口参考](API.md#事件)，例如 `timer`、`vehicle.state.changed`、`settings.changed`、`actions.run`、`places.changed`、`dashcam.changed`、`files.progress`。
- 调用接口用 `host.call`，结果交给回调；不关心结果用 `host.send`。
- 和页面通信：`host.to_page(...)` 对应 `evuios.plugin.onMessage`，反过来是 `evuios.plugin.send` 对应 `Event::Message`。应用还带了原生程序时，它也会收到。
- 处理一件事多久都行，后面的事会排队等着。60 秒没有任何动静会当成卡住了，重新启动；要算很久的，隔一会儿写一条日志。
- 可以一次发出很多个调用，不用等上一个有结果。定时器最短 0.05 秒，最多 1000 个；车休眠时错过的，醒来只补一次。要知道“已经多久了”，数它响了几次，不要拿两个时间相减：车会睡一夜，时钟也会校准。车况有变化就送来，最多每秒 4 次。
- `host.now_ms()` 按 UTC 走。要知道车上几点，加上 `system.info` 里的 `utc_offset_s`。跨过时区、夏令时开始和结束以后它会变，用到时再问。
- 内存用多少占多少，最多 1 GB。不够就在清单里写 `"memory_mb": 4096`，这是最大的。
- 保持连接：`net.connect`、`devices.connect` 时自己起一个名字，内容从 `Event::Socket` 来，用 `host.say` 发。断了会收到 `Got::Closed`，用定时器过一会儿再连；屏幕关久了、车休眠时会断开，亮起或醒来收到 `app.resume`。一条消息最大 32 MB。
- 要随机数用 `random(&mut 数组)`。加密、`uuid` 这些库自己会通过 `getrandom` 去取，要先把它接过来。0.2 版打开 `custom` 功能，再写：`fn fill(out: &mut [u8]) -> Result<(), getrandom::Error> { evuios::random(out); Ok(()) }` 和 `getrandom::register_custom_getrandom!(fill);`。更新的版本见它自己的“Custom backend”一节。
- **屏幕关了 30 秒以后插件就暂停**，亮起时先收到 `app.resume`，错过的定时器只补一次。关着屏幕也要继续的（推送哨兵警报、一直记录读数），在清单的 `plugin` 里写 `"while_off": true`，安装时会告诉车主，车主也可以在设置里关掉“允许在后台运行”。有别的应用在等你的答复时，不写也会叫醒你。它不会让车保持唤醒，车睡着以后什么都不会运行。
- 插件会随更新和车辆休眠重启。要保留的内容存进 `storage`，在 `start` 里读回来。
- 10 分钟内出错 3 次会被停用，并通知车主。
- 测试直接用 `cargo test`，`evuios::testing` 提供假的时钟、车辆和接口回应，写法见 `evui.trips`。

**用别的语言写**

编译成不带 WASI 的 `wasm32` 模块。消息都是 UTF-8 的 JSON。

| 方向 | 名称 | 作用 |
|---|---|---|
| 导出 | `memory` | 线性内存 |
| 导出 | `evuios_alloc(len) -> ptr` | 平台借一块内存放消息 |
| 导出 | `evuios_handle(ptr, len)` | 处理一条消息，并负责释放这块内存 |
| 导入 | `evuios.send(ptr, len)` | 调用接口 |
| 导入 | `evuios.log(level, ptr, len)` | 写日志，1 普通，2 警告 |
| 导入 | `evuios.now_ms() -> i64` | 当前时间 |
| 导入 | `evuios.random(ptr, len)` | 用随机数填满这段内存 |

```text
收到  {"type":"start"}
      {"type":"event","name":"timer","data":{"id":"tick"}}
      {"type":"reply","id":"1","ok":true,"result":{…}}
      {"type":"reply","id":"1","ok":false,"error":{"code":"…","message":"…"}}
发出  {"id":"1","method":"notify.show","params":{"text":"你好"}}
```

## 做一个记录仪应用

哨兵警报、按喇叭或手动保存的片段、车一直在录的最近录像，都在车主的 U 盘里。申请 `dashcam` 权限就能用，只能看，不能改。官方的“哨兵记录仪”（[`packages/evui.sentry-viewer`](../packages/evui.sentry-viewer)）用的就是下面这些公开接口。

**回放**

```js
const [e] = await evuios.dashcam.events(1);                       // 新的在前。更早的：events(40, 最后一个的 id)
const { segment, at_s } = e.trigger ?? { segment: 0, at_s: 0 };   // 触发的时刻在第几段、第几秒
const clips = e.segments[segment].clips;                          // 一段约一分钟，每个镜头一个视频：front、back、left_repeater……
video.src = await evuios.dashcam.mediaUrl(clips.front);
video.currentTime = Math.max(0, at_s - 5);                        // 从触发前 5 秒开始

const { points } = await evuios.dashcam.telemetry(clips.front);   // 车写在录像里的车速、挡位、方向盘……
video.ontimeupdate = () => {
  const now = points.findLast((p) => p.at_s <= video.currentTime);
  label.textContent = now ? `${Math.round(now.speed)} km/h` : '';
};

evuios.dashcam.onChange((c) => { if (c.what !== 'clip') refresh(); });                      // 插上、拔掉 U 盘，或者有新的事件
const { qr_svg } = await evuios.files.share({ clips: Object.values(clips) }, '前方剐蹭');   // 手机扫码下载
```

- 只有记录、没有录像的事件，`segments` 是空的。被车加密的 `encrypted` 是 `true`，只有特斯拉自己能看，请照实告诉车主。
- 在哪里拍的属于车辆位置。没有 `location` 权限时，地名和坐标都是空的，录像文件里的坐标也会去掉，画面不变。
- 手机下载到的就是原始文件，没有位置权限时只去掉坐标。页面上有校验值，以后可以证明没有改动过。合成好的视频存进自己的 `files`，用 `paths` 一起给。
- U 盘还剩多少、每种录像占多少、有没有空文件，看 `evuios.dashcam.disk()`。

**关掉页面以后也知道**：在插件里听 `dashcam.changed`。下面这个插件，有新的哨兵警报就把截图发到车主的 ntfy：

```json
"plugin": { "module": "plugin.wasm", "events": ["dashcam.changed", "permission.changed"], "while_off": true },
"permissions": { "required": [
  { "cap": "dashcam", "reason": "有新的哨兵警报时告诉你。关掉页面以后也要看，所以要“始终允许”" },
  { "cap": "network", "reason": "把警报的截图发到你的 ntfy 频道" }
] },
"network": { "domains": ["ntfy.sh"] }
```

```rust
mod evuios;
use evuios::*;

const TO: &str = "https://ntfy.sh/车主自己起的频道名";

#[derive(Default)]
struct Guard {
    /// 告诉过车主的最后一个警报是什么时候的。`None` 是还没有看过。
    last: Option<String>,
    busy: bool,
}

impl Plugin for Guard {
    fn start(&mut self, host: &mut Host<Self>) {
        host.call("storage.get", json!({"key": "last"}), |me, host, r| {
            me.last = r.ok().and_then(|r| r["value"].as_str().map(str::to_owned));
            me.look(host);
        });
    }

    /// 插上 U 盘、有新的警报、车主刚刚同意，都从列表里找一遍：插件没有运行时发生的，只能这样补上。
    fn event(&mut self, host: &mut Host<Self>, _: Event) {
        self.look(host);
    }
}

impl Guard {
    fn look(&mut self, host: &mut Host<Self>) {
        if std::mem::replace(&mut self.busy, true) { return }
        host.call("dashcam.events", json!({"limit": 20}), |me, host, r| {
            me.busy = false;
            let Ok(r) = r else { return };                    // 没有插 U 盘，或者车主还没有同意
            let newest = r["events"].as_array().and_then(|all| all.iter().find(|e| e["kind"] == "sentry"));
            let time = newest.map_or("", |e| e["time"].as_str().unwrap_or("")).to_owned();
            if me.last.is_none() { return me.keep(host, time) } // 第一次看，原来就有的只记下来
            let Some(e) = newest.filter(|_| me.last.as_ref() < Some(&time)) else { return };
            let what = e["thumbnail"].as_str().map_or(json!({"text": "哨兵警报"}), |photo| json!({"clip": photo}));
            me.busy = true;
            host.call("net.fetch", json!({"url": TO, "method": "PUT", "body_parts": [what]}), move |me, host, r| {
                me.busy = false;
                match r {
                    Ok(r) if r["status"] == 200 => { me.keep(host, time); me.look(host) }
                    r => host.warn(&format!("没有发出去，下次有变化时再试：{r:?}")),
                }
            });
        });
    }

    fn keep(&mut self, host: &mut Host<Self>, time: String) {
        host.send("storage.set", json!({"key": "last", "value": time}));
        self.last = Some(time);
    }
}
export!(Guard);
```

- **不重复，也不漏**：已经告诉过的要记进 `storage`，插件会重启；每次都从 `dashcam.events` 里找，不只看事件带来的那一个，因为插件没在运行时发生的不会补发。第一次看到的 U 盘，原来就有的不要发。车一休眠 U 盘就断电，醒来要过一会儿才挂上：这时 `dashcam.events` 返回 `vehicle_offline`，不要当成录像都删了。
- **有应用在听，EvuiOS 才看 U 盘**，每 15 秒一次。新的警报等车把截图写完才告诉你，最多晚一分钟，所以收到时 `thumbnail` 已经能用。
- **图片和录像用 `clip` 发**，由 EvuiOS 直接从 U 盘发出去，不经过插件，多大都行。
- **哨兵警报多半在屏幕关着时发生**，所以清单里写了 `while_off`。不写的话，屏幕熄灭 30 秒后插件就暂停，等屏幕亮起来才一起收到。
- 发到哪里由车主填，存在自己的 `storage` 里。地址本身就是钥匙，页面上只显示遮住的样子。请车主用手机粘贴：`evuios.share.ask({ types: ['evuios/link'], title: '推送地址' })`。
- 发出去的东西离开了车，第一次开启前请写明会发什么、发到哪里。官方的插件还会隔一会儿重试、把短时间里的几个合成一条，可以照着写。

**在电脑上试**：把 U 盘插到电脑上，或者照着它的样子建几个文件夹，再告诉 `evpkg dev` 在哪里：

```bash
EVUIOS_TESLACAM_DIR=/Volumes/TESLADRIVE/TeslaCam evpkg dev --open
```

## 和其他应用互相帮忙

胎压盒子、车库门、香薰机、语音转文字，或者你算出来的一个数，都可以交给别的应用和车主的自动化规则使用。它们不需要认识你，也不用等新版 EvuiOS。能提供的有三种：

| | 适合 | 别人怎么用 |
|---|---|---|
| 读数 `signals` | 谁都想随时知道的一个值：胎压、门开没开 | 看现在是多少，变了会收到 |
| 动作 `actions` | 请你做一件事，或者查一样东西 | 调用一次，得到你带回去的内容 |
| 服务 `service` | 你的原生程序本来就是一台网页服务器 | 像访问网站一样请求它，不限大小，也能一直连着 |

```json
"provides": {
  "signals": [
    { "id": "front_left", "title": "左前胎压", "type": "number", "unit": "bar", "min": 0, "max": 9 },
    { "id": "door", "title": "车库门", "type": "bool", "on": "开着", "off": "关着" }
  ],
  "actions": [
    { "id": "open", "title": "打开车库门", "confirm": "every_time", "park_only": true, "caution": "请确认门口没有人和车" },
    { "id": "lamp", "title": "调灯", "input": { "type": "number", "unit": "%", "min": 0, "max": 100 }, "confirm": false },
    { "id": "find", "title": "查开门记录", "input": { "type": "json" } }
  ]
}
```

- 类型有 `bool`、`number`、`choice`（带 `options`）、`text` 和 `json`。`json` 里放什么由你和对方约定，车主看到的是“内容由应用决定”。
- 标题会出现在规则和确认窗口里，动作的标题接在“让‘你的应用’”后面读。
- `park_only` 由平台检查，不用自己判断。
- 每个读数最多 64 KB：每次变化都要告诉所有在听的应用。更大的内容用动作带回去，或者做成服务。

**要不要问车主**，由你写的 `confirm` 决定：

| 写法 | 什么时候问 |
|---|---|
| 不写 | 一个应用第一次用到你时问一次。同意后，你提供的动作和服务它都能用，在后台也不再问 |
| `false` | 不问。只用在不会伤人、不会让人意外的事情上 |
| `"every_time"` | 每次都问，没有人看着屏幕时做不了。服务不能这样写 |

车主随时可以改，在你的设置里和对方的设置里都看得到；改成“不允许”后，正在进行的也会断开。

在插件里提供最可靠，页面关掉也能用。提供动作要在 `plugin.events` 里写 `actions.run`。

```rust
fn event(&mut self, host: &mut Host<Self>, event: Event) {
    match event {
        Event::Timer(_) => host.publish(json!({"front_left": self.pressure})),   // 没变化也要定期发，5 分钟不更新会变成“不知道”
        Event::Action { run, action, value, .. } => {
            let answer = match action.as_str() {                                  // 对方一般只等 10 秒
                "lamp" => self.set_lamp(value.as_f64()).map(|()| Value::Null).map_err(|e| format!("灯没有回应：{e}")),
                "find" => Ok(self.find(&value)),                                  // 带回去的内容，什么都行
                _ => Err("这个版本还做不到".into()),
            };
            host.answer(&run, answer);
        }
        _ => {}
    }
}
```

页面里写 `evuios.actions.onRun((action, value, from) => …)`，返回的内容会带回去，抛出的错误会告诉车主；`from` 是请你帮忙的应用。页面关着时收不到。读数读不到时发 `null`，不要发 0。

**把原生程序做成服务**：清单里写了 `native.port` 的程序，再写上 `service`，别的应用就能直接请求它。

```json
"native": { "service": "native/run", "port": 8080 },
"provides": { "service": { "title": "语音转文字", "paths": ["/v1/", "/health"] } }
```

- 说什么由你们两个约定，EvuiOS 只看是谁、要去哪个网址，不看内容。现成的 HTTP 服务不用改。
- `paths` 是给别人用的网址，以 `/` 结尾的包括它下面的全部，不写就是全部。程序的管理页这类只给自己用的，就不要写进去。
- 请求头 `X-EvuiOS-From` 是对方的应用标识，对方伪造不了；没有这一项的是你自己的页面。
- `title` 接在“使用‘你的应用’的”后面读。

**使用别人的**：申请 `actions` 权限；读数另外申请 `signals`。

```js
const apps = await evuios.actions.list();                      // 谁能帮忙：动作、服务和车主让不让用
await evuios.actions.run('community.garage/lamp', 30);         // 失败时 message 可以直接显示
const found = await evuios.actions.run('community.garage/find', { since: '2026-12-01' });   // 对方带回来的内容
await evuios.actions.run('community.garage/open', null, 60);   // 门开得慢，最多等 60 秒，不写是 10 秒

// 服务：地址是 http://<应用标识>.evuios/，不加密，不写端口，也不用写进 network.domains。
const r = await evuios.net.fetch('http://community.whisper.evuios/v1/transcribe', { method: 'POST', body: audio });
const live = evuios.net.connect('ws://community.whisper.evuios/v1/live');
video.src = await evuios.net.mediaUrl('http://community.films.evuios/play/3');

const values = await evuios.signals.list();                    // 有哪些读数，附当前数值
evuios.signals.onChange((v) => { /* {'community.tires/front_left': 2.4} */ });
```

- 插件用同样的接口。普通的原生程序直接请求那个地址：`curl http://community.whisper.evuios/v1/…`；最高权限的程序要指明从 EvuiOS 走：`curl -x "$EVUIOS_API" http://community.whisper.evuios/v1/…`。
- 插件和原生程序第一次用到、又没有人看着屏幕时，得到 `permission_required`，EvuiOS 记下来以后再问，车主答复后你会收到 `permission.changed`。
- 对方没有安装、没有在运行或者没做成，是 `not_supported`、`app_failed`。想先看看有没有，用 `actions.list`。
- 返回 `timeout` 时不能当作没有执行，请让车主看一眼再决定要不要重试。

## 自动化

“什么时候、如果、就”，写在清单的 `automations` 里，不用写后台程序。页面关着、屏幕关着时也照样执行。

```json
{
  "id": "low-battery",
  "title": "停车后电量低时提醒",
  "on": { "signal": "vehicle.parked", "becomes": true },
  "if": [{ "signal": "vehicle.soc", "lt": 30 }],
  "do": [{ "call": "notify.show", "params": { "text": "电量还有 {{vehicle.soc}}%，记得充电" } }],
  "cooldown_s": 3600
}
```

EvuiOS 把规则写成一份看得懂的说明，车主启用时看到的就是它，要用的权限也在这时一次问好，以后自己执行。规则改了要重新启用。`evpkg check` 会把这份说明打印出来，先自己读一遍。

**什么时候** `on`：写一个，或者写一列，任何一个发生就开始。

| 写法 | 什么时候 |
|---|---|
| `{ "signal": "vehicle.parked", "becomes": true }` | 读数变成这个值。读数有 `vehicle.gear`、`vehicle.speed`、`vehicle.soc`、`vehicle.day_mode`、`vehicle.display_on`、`vehicle.parked`，常去的地方（例如 `place.home`），还有别的应用的读数（例如 `community.air/co2`） |
| `{ "signal": "vehicle.soc", "falls_below": 20 }` | 降到这个数以下；`rises_above` 是升到以上。三种都不写，就是有任何变化 |
| 再加上 `"for_s": 600` | 保持了这么久以后 |
| `{ "daily": "07:30", "days": ["mon", "fri"], "catch_up_s": 3600 }` | 每天，或者每周的这几天。车那时在休眠的话，`catch_up_s` 秒内醒来就补上，不写就不补 |
| `{ "every_s": 1800 }` | 每隔这么久，从启用、或者 EvuiOS 启动时算起 |
| `{ "event": "dashcam.changed" }` | 平台的一个事件，[接口参考](API.md#事件)里写着哪些可以用 |
| `{ "app_start": true }` | 打开应用时 |
| 不写 `on` | 只有你的代码用 `automation.run` 让它执行 |

**如果** `if`：全都满足才执行。看一个读数写 `signal`，看自己的设置写 `setting`，看占位符里的内容写 `value`，用 `eq`、`ne`、`lt`、`gt`、`in` 比较。看时间写 `{ "after": "22:00", "before": "06:00", "days": ["fri", "sat"] }`，跨过半夜的算在开始的那一天。用 `any`、`all`、`not` 组合。**读不到的内容，怎么比较都不满足**，放进 `not` 里也一样。

**就** `do`：一步一步做。

| 写法 | 做什么 |
|---|---|
| `{ "call": "net.fetch", "params": { … }, "as": "answer" }` | 调用一个接口。插件里能调用的，这里几乎都能用，见[接口参考](API.md)。`as` 给得到的内容起个名字，后面的步骤用 |
| `{ "wait_s": 180 }` | 等一会儿 |
| `{ "wait_until": [{ "signal": "vehicle.gear", "ne": "park" }], "timeout_s": 600 }` | 等到这些条件都满足。到时间还没有，就算没做成 |
| 任何一步加上 `"if": […]` | 不满足就跳过这一步，接着做下一步 |
| 任何一步加上 `"on_error": "continue"` | 没做成也接着做。不写时，有一步没做成，后面的都不做了。对方回答 400 以上、命令的退出码不是 0，也算没做成 |

**占位符**：`params` 和 `value` 里的文字可以写 `{{…}}`，做到那一步时换成当时的内容。

| 写法 | 换成什么 |
|---|---|
| `{{vehicle.soc}}`、`{{place.home}}`、`{{community.air/co2}}` | 读数，名字和条件里一样 |
| `{{setting.server}}` | 自己的一项设置 |
| `{{answer.json.today.high}}`、`{{answer.json.list[0].name}}` | 前面 `as` 叫 `answer` 的那一步得到的内容。请求得到的有 `status`、`text` 和 `json`；没做成又接着做的，有 `answer.error.message` |
| `{{trigger}}`、`{{trigger.event.time}}` | 让它开始的那件事带来的内容：读数的新值、事件的数据，或者 `automation.run` 给的 `value` |
| `{{now}}`、`{{now.date}}`、`{{now.time}}`、`{{now.unix}}` | 现在，按车上的时间 |
| `{{vehicle.soc\|不知道}}` | 没有内容时用竖线后面的。没有写竖线又取不到，这一步就算没做成 |

- 整段文字就是一个占位符时，类型不变：`"{{vehicle.soc}}"` 发出去的是数字 72，不是文字。
- 换进去的内容不会再当成占位符读一遍。别人的回答里写了什么，都只是内容。
- 发送数据写 `"json": { … }`，不要自己在 `body` 里拼，内容里有引号也不会坏。没写 `method` 时，带内容的用 POST，不带的用 GET。
- 占位符写在 `params` 里面的值里，不能代替整个 `params`。`body_parts` 有几段、每段是什么也要写明，这样车主才看得出会带走什么。
- `root.run` 的 `command` 里不能写占位符。放进 `args`，在命令里用 `"$1"` 取，别人的内容就变不成命令。
- 把读数发出去，或者交给别的应用，要申请这项读数的权限。只在条件里看，车主从说明里读得到，不用另外申请。

**下雨的早上提醒带伞**：

```json
{
  "id": "rain", "title": "下雨的早上提醒带伞",
  "on": { "daily": "07:30", "days": ["mon", "tue", "wed", "thu", "fri"], "catch_up_s": 3600 },
  "do": [
    { "call": "net.fetch", "params": { "url": "https://api.example.com/today?city={{setting.city}}", "wait_s": 180 }, "as": "weather" },
    { "if": [{ "value": "{{weather.json.rain}}", "eq": true }], "call": "notify.show", "params": { "text": "今天有雨，{{weather.json.high}} 度，记得带伞" } }
  ]
}
```

**到家开车库门，三分钟后还开着就关上**：

```json
{
  "id": "garage", "title": "到家开车库门",
  "on": { "signal": "place.home", "becomes": true },
  "do": [
    { "call": "devices.fetch", "params": { "id": "gate", "path": "/open", "wait_s": 180 } },
    { "wait_s": 180 },
    { "call": "devices.fetch", "params": { "id": "gate", "path": "/state" }, "as": "gate" },
    { "if": [{ "value": "{{gate.json.open}}", "eq": true }], "call": "devices.fetch", "params": { "id": "gate", "path": "/close" } }
  ],
  "cooldown_s": 600
}
```

**哨兵有新的录像，告诉自己的服务器**：

```json
{
  "id": "sentry", "title": "哨兵有新的录像时告诉我的服务器",
  "on": { "event": "dashcam.changed" },
  "if": [{ "value": "{{trigger.what}}", "eq": "event" }, { "value": "{{trigger.event.kind}}", "eq": "sentry" }],
  "do": [{ "call": "net.fetch", "params": { "url": "https://example.com/hook", "wait_s": 600, "json": { "time": "{{trigger.event.time}}", "reason": "{{trigger.event.reason}}" } } }]
}
```

**在代码里**：让用户自己编规则，或者把规则和插件配合着用。插件和程序里用同名的接口 `automation.*`。

```js
await evuios.automation.save(rule);                          // 添加或修改，写法和清单里一样，写错了会说明哪里错
await evuios.automation.enable(rule.id);                     // 系统说明内容，请车主同意；车主取消时抛出 cancelled_by_owner
const { started, reason } = await evuios.automation.run(rule.id, { from: '按钮' });   // 现在就执行，后面这个值是 {{trigger}}
for (const { rule, text, enabled } of await evuios.automation.list()) draw(rule, text, enabled);   // text 是系统写的说明
evuios.automation.onChange((r) => say(r.ok === null ? `正在${r.detail}` : r.detail));              // 开始和做完各一次
```

- 同一条规则不会同时执行两次。正在做的时候又有事件，或者又调用了 `automation.run`，就排在后面，最多 100 个，轮到时再看条件；别的触发当作没有发生。
- 车主停用了、规则改了、应用卸载了，正在做的马上停下。
- 规则不会让车保持唤醒。车休眠时什么也不做，醒来接着做，睡着的时间也算在 `wait_s` 和 `timeout_s` 里。要等很久又非做完不可的，先调用 `power.keep_awake`。
- EvuiOS 重新启动时做到一半的，不会接着做，也不会从头再做，会在执行记录里写明。重新启动期间错过的“每天”不补。
- 最多 500 条规则，一条最多 100 步。要循环、要计算、要记住上一次的，写插件。
- 车主编辑规则的界面不用自己做，自带的 [`evui.automation`](../packages/evui.automation) 就能编，其他应用提供的读数和动作会自己出现在里面。

**到家、离开公司**：用 `place.home`、`place.work`，要在清单里申请 `places` 权限。`becomes: true` 是到达，`false` 是离开。地点由车主在“设置 → 常去的地方”里保存，你只知道在不在，不知道地址。

- 刚到家时车往往还没连上 Wi-Fi，请求里写上 `wait_s`，连上了再发，最多等一小时。
- 页面里用 `evuios.places.list()` 和 `evuios.places.onChange(...)`。返回的 `here` 是 `true`、`false`，或者不知道时的 `null`。车主自己起名的地方也在里面，用它的 `signal` 写规则。
- 完整例子见 [`community.home-light`](../examples/community.home-light)，天黑到家时打开选定的灯，没有写后台程序。

## 做一个首页

打开 EvuiOS 先看到什么，由车主决定。清单里写上 `home`，你的应用就能当首页：

```json
"ui": { "entry": "index.html", "home": true },
"permissions": { "required": [{ "cap": "apps", "reason": "显示你装了哪些应用，点了就打开" }] }
```

```js
const { apps, shortcuts } = await evuios.apps.list();   // 名字、图标、有没有新版本、是不是正在放声音
await evuios.apps.open(apps[0].app_id);                 // 和车主在自带首页上点它一样
await evuios.apps.settings();                           // 系统设置，写上应用标识就直接到它的那一页
evuios.apps.onChange(draw);                             // 装了、更新了、卸载了，或者开始、停止放声音
button.hidden = await evuios.home.request();            // 请车主把你设为首页，车主也可以自己在“设置 → 外观”里选
```

- 首页占满整个屏幕，没有顶栏。最上面 26 像素不要放按钮：车主点那里会叫出系统的顶栏，里面有自带的首页和设置。
- `theme_only` 的只是一个主题，不用显示。`has_ui` 是 `false` 的没有页面，打开后看到的是它的设置。`shortcuts` 是网页图标，打开时写两个编号：`evuios.apps.open(s.app_id, s.id)`。
- 请车主卸载一个应用用 `evuios.apps.uninstall(id)`。`removable` 是 `false` 的是 EvuiOS 内置的，卸载不了，不要给它们显示“卸载”。
- 只有页面正被看着时才能打开别的应用，否则返回 `no_display`。
- 被选为首页以后，“查看和打开应用”自动改成始终允许。在那之前可能是“使用时允许”，切到后面时收不到变化，回来请重新列一遍。
- 首页打不开时，EvuiOS 换回自带的，写明原因，车主可以再试一次。在车机上 15 秒内没有加载出来，或者一分钟里重新加载超过 4 次，都算打不开。所以先把页面显示出来，再慢慢读数据。
- `evuios.exit()` 在首页上不起作用。
- 在电脑上试：运行 `evpkg dev`，到“设置 → 外观”里把它选为首页。

## 做一个商店

官方商店是一个普通应用，代码在 [`packages/evui.store`](../packages/evui.store)，用到的接口你都能用。申请 `install` 权限，就能列出和安装车主添加的软件源里的应用：

```js
const { offers, sources } = await evuios.store.list();
const r = await evuios.store.install('community.demo', { onProgress: (have, all) => { bar.value = have / all; } });
await evuios.store.addSource('https://example.com/evuios/repo.json');   // 车主没有同意时返回 null
```

也可以完全不用软件源，自己管目录。把网站写进 `network.domains`，直接从网址安装：

```js
await evuios.store.installFrom('https://example.com/apps/demo-1.2.0.evpkg', { headers: { Authorization: auth }, onProgress });
```

- 下载、核对签名、检查和安装都由 EvuiOS 做。装新应用时由系统弹窗，写明是谁做的、要哪些权限，你不用再问一遍。更新到同一个发布者的新版本不用确认。
- `installed` 是 `true` 就是装好了。`waiting` 是 `true` 表示已经下载好，可是没有人看着你的页面，正在 EvuiOS 的首页上等车主确认。两个都不是，就是车主没有同意。
- 没有装上时抛出 `install_failed`，`message` 可以直接给车主看。用 `store.stop(app_id)` 取消下载，那次安装抛出 `cancelled_by_owner`。
- `installFrom` 默认到同一个网址加 `.sig.json` 的地方取签名。网址带参数时加在 `?` 前面：`demo.evpkg?t=1` 的签名是 `demo.evpkg.sig.json?t=1`。放在别处的，用 `signature` 写明。
- 自己下载好的包用 `store.installFile(path)` 安装，签名放在旁边，同名加 `.sig.json`。换过密钥的，再放一份转移证明，同名加 `.transfer.json`。
- 几个软件源都有同一个应用时，用 `source` 写明是哪一个；更新时不用写，EvuiOS 挑最新的。
- 你看得到软件源的名字和网站，看不到完整网址，因为里面可能有车主的钥匙。移除软件源要车主自己到设置里做。

## 打包和发布

```bash
evpkg keygen keys                              # 只做一次，私钥务必备份
evpkg pack --key keys/publisher.secret         # 生成 dist/*.evpkg 和签名
evpkg repo dist --key keys/publisher.secret --name "我的软件源" --base-url https://example.com/evuios
```

把 `dist` 放到任意静态网站，车主在“商店 → 软件源”或者“设置 → 软件源”里填网址即可。GitHub Actions 的例子见 [`publish-example.yml`](publish-example.yml)。

- 平台按“应用标识＋公钥”认应用。私钥丢了，用户就收不到更新；要换密钥，先用旧私钥运行 `evpkg transfer`。
- 更新直接装上，不会因为多了权限或网站停下来等确认；新增的权限第一次用到时再问。所以新版第一次运行时，请把“还没有得到这项权限”当成正常情况处理。
- 安装包多大都行，只看车机还有多少空间；最多 20 万个文件，插件本身不超过 64 MB。`evpkg repo` 会把解开后有多大写进索引，车机放不下时在下载之前就会说明。
- 不打进包的：`src/`、`tests/`、`dist/`、带 `Cargo.toml` 的目录、`package.json` 这类工具文件、`README.md`，还有名字以 `.` 开头的。别的不想放进去，就在旁边写一个 `.evpkgignore`，一行一个：`art/` 和 `*.psd` 不管在哪一层，`/go` 和 `http/draft*.html` 从最外层算起。
- 编译出来的程序常常带着源文件的完整路径，里面有你电脑的用户名。插件不用管，`evpkg` 编译时已经换成 `~`；自己编译的程序，Rust 加 `--remap-path-prefix`，Go 加 `-trimpath`。包里还有的话，`evpkg check` 和 `evpkg pack` 会指出来。
- 打包时先放在系统的临时文件夹，那里放不下就用环境变量 `TMPDIR` 换一个地方。
- 没有签名的包只能在开发者模式安装。
- 应用用什么许可、收不收费，都由你决定。EvuiOS 本身不允许拿去卖，这不影响你的应用；会带进应用里的 SDK 和模板是 MIT 许可。
- 想上官方商店，请运行 `evpkg review dist/<包>`，保留发布者原签名，按[独立商店的上架说明](https://github.com/lcy0828/evuios-store/blob/main/CONTRIBUTING.md)提交清单。安装包和签名文件放在你自己的发布页。

### 撤下有问题的版本

已经发布的版本有问题，就在放应用包的目录里写一个 `withdrawn.json`，再运行一次 `evpkg repo`：

```json
[{ "app_id": "community.demo", "versions": ["1.2.0"], "reason": "会把位置写进公开的日志，请更新到 1.2.1" }]
```

- `versions` 不写就是全部版本。`reason` 原样显示给车主，写清楚会怎样、该怎么办。
- 从你的软件源装了它的车，下次读取软件源时（最多 12 小时）提醒车主一次，应用详情里也一直写着。应用不会被停用，要不要继续用由车主决定。
- 撤下的版本不再提供下载。这一条请一直留着，直到没有人还在用那个版本。

## 装到自己的车上

在车机“设置”里设好隐私密码，再打开开发者模式：没有签名的包也能装，而且不用在车机屏幕上再确认一次。然后：

```bash
evpkg install --host <车机地址> --passcode <隐私密码>
evpkg logs community.hello --host <车机地址> --passcode <隐私密码>
```

地址写车机的 Tailscale 地址，端口不写时是远程入口 `49601`。没有 Tailscale 时，先运行 `ssh -L 49601:127.0.0.1:49601 root@<车机地址>`，再把 `--host` 写成 `127.0.0.1`。同一个 Wi-Fi 里的普通地址会被拒绝。

## 原生程序

现成的 Linux 软件（下载器、影音服务器、内网穿透），或者要直接操作系统的功能，可以装在应用里，随 EvuiOS 一起运行。插件能做到的请用插件：它不挑系统，占用也小。

```bash
evpkg new community.hello --with ui,native     # 带一个能直接运行的例子
```

清单里写 `"native": { "service": "native/run" }`，平台负责启动、停止和出错后的重启。

### 普通和最高权限

| | 普通 | 最高权限 |
|---|---|---|
| 清单 | 只写 `service` | 再写 `"root": true`，并申请 `root` 权限 |
| 车主要做什么 | 什么也不用做 | 第一次启动前，在系统弹窗里同意 |
| 以谁的身份运行 | 每个应用一个单独的用户 | root |
| 看得到的文件 | 系统自带的程序和库、自己的安装目录（只读），自己的数据目录和 `/tmp` | 全部 |
| 网络 | 经过 EvuiOS，能去的地方和 `net.fetch` 一样 | 车机的网络，不受限制 |
| 屏幕、显卡、蓝牙、热点 | 用不了 | 可以 |

普通的够用，就不要申请最高权限：装上就能运行，商店里也不会标“高权限”。

### 编译

```bash
# Rust
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --target x86_64-unknown-linux-musl
# Go
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -o native/run .
```

- 车机是 x86-64 Linux。请静态链接，不要指望车机里有某个库。用 `sh` 写的脚本也可以；Python、Node 这类语言，要自己带上运行环境。
- 源码放在 `src/`，或者带 `Cargo.toml` 的目录里，不会打进安装包。
- `evpkg dev` 里，程序在电脑上以你自己的身份运行，没有隔离。给车机编译的程序在 Mac 上运行不了，用 `--program` 指定一个本机编译的来代替，重新编译后会自动换上：

```bash
evpkg dev --program service/target/debug/service
```

- 想在电脑上运行的就是车机版的程序，让 `--program` 指向一个脚本，由它在 Docker 里起一台假车机，写法见 [`packages/evui.files/tests/car/run.sh`](../packages/evui.files/tests/car/run.sh)。

### 启动和停止

- 程序在前台运行，日志写到标准输出和标准错误，用 `evpkg logs` 查看。
- 停止时先收到 SIGTERM，有 10 秒收尾，超时会被强制结束。它启动的其他程序也会一起结束，用 `setsid` 脱离出去的也一样：程序退出后再给它们 2 秒。所以不要指望留一个程序在后台继续跑。
- 同一个应用同一时间只运行一份，上一份完全退出后才会启动下一份。
- 退出码 `0` 表示正常停止；`3` 表示不支持这台车，不再重试；其他值会稍后重启，10 分钟内失败 6 次就停用。
- 车主可以在应用设置里关掉后台运行，程序随之停止。关着的时候 `native.control('start')` 报 `permission_denied`，`message` 里写明要先在设置里打开。屏幕熄灭时不会停，省电由程序自己负责。
- 整台车机的内存快用完时，EvuiOS 会先结束占用最多的应用，并告诉车主是哪一个。空间快用完时，页面和插件不能再保存；还在大量写文件的原生程序会被停止。

程序得到这些环境变量，工作目录是安装目录：

| 名字 | 内容 |
|---|---|
| `EVUIOS_APP_DIR` | 安装目录，包里的文件都在这里 |
| `EVUIOS_DATA_DIR` | 长期数据，`HOME` 也指向它 |
| `EVUIOS_RUNTIME_DIR` | 临时文件，每次启动前清空 |
| `EVUIOS_API` | 平台接口的地址，见“调用平台接口” |
| `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 等 | 上网的路，只有普通程序有，见“上网” |
| `PORT`、`EVUIOS_PAGE_KEY` | 清单写了 `native.port` 才有，见“页面由程序提供” |

- 包里要直接运行的文件，打包前先加上执行权限（`chmod +x`）。其余的文件从磁盘上读，不占内存，多大都行；在最高权限的程序里，大文件可能是一个链接，读起来没有区别。
- 数据目录和页面共用：`evuios.files` 的内容在 `files/` 里，`evuios.storage` 的内容在 `kv.json` 里（要改请用接口）。
- 安装包放不下的运行环境，可以第一次启动时下载到数据目录的 `cache/`。普通程序能从那里直接运行；最高权限的程序看到的是车机原来的分区，那里不能运行程序，也不能用链接，请先复制到 `EVUIOS_RUNTIME_DIR`。
- 数据目录里的文件会进备份，`cache/`、`.cache/` 和 `files/cache/` 除外，能重新下载的内容请放在那里。链接不进备份。做备份时程序会停一下。

### 调用平台接口

和插件用同样的接口，权限也一样。[接口参考](API.md)里“可用于”写着原生程序的都能用。

```bash
curl -s "$EVUIOS_API/call" -d '{"method":"notify.show","params":{"text":"下载好了"}}'
# {"id":"","ok":true,"result":{…}}

curl -sN "$EVUIOS_API/events"
# data: {"name":"vehicle.state.changed","data":{"gear":{"value":"park",…},…}}
```

- `events` 是标准的事件流（SSE），一直开着：车况、设置、授权的变化和页面发来的消息都从这里来，不用在清单里写。
- 地址里带着钥匙，每次启动都不同。不要保存，也不要交给别人。
- 系统的时区不一定跟着车走，`date` 显示的可能是 UTC。车上几点，按 `system.info` 里的 `utc_offset_s` 算。
- 程序自己不能弹窗。用到还没得到的权限时收到 `permission_required`，车主以后同意了会收到 `permission.changed`。

### 上网

普通程序没有自己的网络，只有一条经过 EvuiOS 的路，写在标准的代理环境变量里。`curl`、Go、Python、Node（22.21 以后）和多数现成的软件会自动使用。

- 能去哪里和 `net.fetch` 一样：网站写进 `network.domains`；局域网申请 `network.local`，车主要选“始终允许”。去不了时，应用日志里写着是哪个地址、为什么。
- 加密的连接直通到对方，EvuiOS 不拆开看。
- 不说 HTTP 的协议走 `ALL_PROXY`（SOCKS5）。
- 不认代理的软件上不了网，UDP 也不行，外面的设备连不进来。需要这些的，用最高权限。

### 页面由程序提供

现成的网页服务器不用改就能放进应用。清单里写上端口：

```json
"native": { "service": "native/run", "port": 8080 }
```

程序在 `127.0.0.1:8080` 上等着，应用网址里包内没有的内容都由它回答，不限大小：

```js
const list = await (await fetch('/api/list')).json();       // 程序收到 GET /api/list
const live = new WebSocket(`ws://${location.host}/live`);   // WebSocket、EventSource、上传、下载都可以
```

- `http/` 里有的文件直接给页面。`http/` 里没有入口页时，打开应用看到的就是程序的 `/`。
- `/api/v2/…` 和 `/sdk/v1/…` 是平台的，程序收不到。写了 `spa: true` 时，打开没有扩展名的网址得到的仍是入口页，数据请用 `fetch` 取。
- 普通程序的端口只在自己的网络里，不会和别的应用冲突，写 80 也行。
- 只有自己的页面能请求，别的网站和应用碰不到。它们最多能打开你的一个页面，所以 GET 请求不要改动任何东西。想让别的应用也用，见“和其他应用互相帮忙”里的服务。
- 最高权限的程序和车机共用网络，那个端口谁都能连。请核对请求头 `X-EvuiOS-Key` 等于环境变量 `EVUIOS_PAGE_KEY`，不等就拒绝。经过 EvuiOS 来的都带着它，包括别的应用的。
- cookie 照常可用。页面的安全策略（`Content-Security-Policy`、`X-Frame-Options`）以平台的为准，想要更严的写在页面的 `<meta http-equiv>` 里。
- 在手机和电脑上远程打开时，应用不在网址的根目录，也没有 cookie。地址请写成相对的（`api/list`），或者用 `evuios.app.base` 拼。
- 程序让页面跳到别的网站时，窗格里打不开，请在页面里用 `window.open`。
- 程序没有运行时，车主会看到原因和“启动”按钮。

只想让页面知道进展，不用开端口：把状态写进 `$EVUIOS_RUNTIME_DIR/status.json`（1 MB 以内，先写临时文件再改名），页面用 `evuios.native.status()` 读。`evuios.native.control('start')` 可以启动、停止（`stop`）和重启（`restart`）。

页面、插件和程序还可以互相发消息：`evuios.plugin.send(…)` 发给另外两方，`evuios.plugin.onMessage((message, from) => …)` 里的 `from` 是 `page`、`plugin` 或 `program`。

### 最高权限

```json
"native": { "service": "native/run", "root": true },
"permissions": { "required": [{ "cap": "root", "reason": "打开和关闭车机热点" }] }
```

- 第一次启动前由系统问车主。没有同意之前程序不运行，`native.status` 里的 `waiting` 是 `true`；页面调用 `native.control('start')` 会当场再问一次。
- 车主可以选“只允许这一次”，那么每次启动前都会问。在设置里收回后，程序立即停止。
- 收回和卸载不会把它改过的东西变回去，要自己收尾，见下一段。只是替换车机的文件，写成[模块](#修改车机系统)更省事，停用就恢复。

偶尔才用一次的，不用带常驻程序，直接执行一条命令，相当于安卓上的 `su -c`：

```js
const { code, stdout } = await evuios.root.run('uptime');
await evuios.root.run('"$EVUIOS_APP_DIR/bin/tool" "$1"', [name], { timeout_s: 300 });
```

- 第一次由系统问，命令原文会给车主看，所以写得让人看得懂更容易得到同意。之后不再问，插件和原生程序里也能用。
- 来自别处的内容放在参数里，不要拼进命令。
- 默认最多运行 60 秒，`timeout_s` 最长一天。输出各留开头 4 MB，更多的写进文件再读。

### 卸载前收尾

改过车机里的配置、服务或防火墙规则的应用，请带一个收尾程序，写在清单的最外层。只用 `root.run`、没有常驻程序的应用也可以写：

```json
"cleanup": "native/undo"
```

- 卸载前运行一次，最多两分钟，退出码 `0` 表示做完了。没做完也照样卸载，最后一行输出会显示给车主。
- 申请了 `root` 的，以最高权限运行，前提是车主允许过。从来没有允许过，或者已经收回的，不会运行。
- 环境变量 `EVUIOS_DELETE_DATA` 为 `1` 时，数据会一起删掉；为 `0` 时还会保留 30 天。
- 车主清空 EvuiOS，或者在电脑上卸载整个 EvuiOS 之前也会运行；更新时不运行。

## 修改车机系统

想换掉车机自带的图片、声音、配置文件，或者改一项系统设置，写一个模块。它和 Magisk 模块是一个道理：你的文件盖在车机原来的文件上面，原来的一个字节也不动，停用、卸载或者重启车机后就恢复原样。

```bash
evpkg new community.hello --with module        # 带一个能直接运行的例子
```

```json
"module": {
  "files": "module/files",
  "prepare": "module/prepare",
  "start": "module/start",
  "stop": "module/stop",
  "firmware": ["2026.26"]
},
"permissions": { "required": [{ "cap": "root", "reason": "换掉锁车时的声音" }] }
```

| 名字 | 做什么 |
|---|---|
| `files` | 一个文件夹，结构和车机的根目录一样：`module/files/usr/share/a.png` 会出现在 `/usr/share/a.png` |
| `prepare` | 盖上之前运行一次，可以改 `files` 的内容，或者当场生成 |
| `start` | 盖好以后运行一次，例如让用到这些文件的程序重新读取，或者改一项系统设置 |
| `stop` | 取下以后运行一次，把 `start` 做的事改回来 |
| `car_table` | 一份车辆对照表，见下面的[带一份车辆对照表](#带一份车辆对照表) |
| `firmware` | 适用的系统版本，写 `2026.26` 就包括 `2026.26.200`。不写就是都可以 |

都可以不写，但 `files`、`prepare`、`start`、`car_table` 至少要有一项。

### 什么时候生效

- 第一次由系统问车主，弹窗里列出要改的文件和要运行的程序。同意以后，每次 EvuiOS 启动时自动启用。应用还带着最高权限的原生程序时，同意一次两样都管。
- 应用更新时，只改了页面的，模块保持不动；改了别的，先取下再重新启用。EvuiOS 自己升级或重启时也保持不动。
- 关掉后台运行、收回权限、卸载、停止 EvuiOS，都会取下。
- 自带的原生程序等模块启用完才启动，所以它需要的文件可以由模块放好。
- `start` 里尽量不要重启车机界面：会黑屏几秒，而且车机每次重启以后都要再来一次。

### 三个脚本

- 以最高权限运行，工作目录是安装目录，退出码 `0` 表示做完了。`prepare` 和 `start` 各最多 10 分钟，`stop` 最多 1 分钟。`prepare` 或 `start` 没做完，就全部取下，原因写进日志，也告诉车主。
- 它们留在后台的程序会一起结束。要一直运行的，请用[原生程序](#原生程序)。
- 环境变量和原生程序一样有 `EVUIOS_APP_DIR`、`EVUIOS_DATA_DIR`，另外 `EVUIOS_MODULE_FILES` 是这次要盖上去的文件，`EVUIOS_FIRMWARE` 是车机系统的版本。
- 原来就有的文件，属主和权限照旧；新增的是 `0755`，要别的就在 `prepare` 里改。链接也在 `prepare` 里建。

在车上现有的文件上修改，比带一份改好的更能适应车机升级，也能和修改同一个文件的其他模块一起用：

```bash
#!/bin/bash
set -euo pipefail
mkdir -p "$EVUIOS_MODULE_FILES/etc"
{ cat /etc/hosts; echo '192.168.1.5 nas'; } >"$EVUIOS_MODULE_FILES/etc/hosts"
```

让车主在页面里挑选：把选择写进文件，再从头启用一次。

```js
await evuios.files.write('sound.txt', 'bell');                    // prepare 里读 "$EVUIOS_DATA_DIR/files/sound.txt"
const { on, reason } = await evuios.module.control('restart');    // 有了结果才返回
```

### 盖得住什么

- 替换一个已有的文件，只影响这一个文件。新增文件时，它所在的那一层文件夹会换成一个新的，原来的内容照常能看到。
- 已经在运行的程序手里还是旧文件，要让它重新打开。
- 不能让一个文件消失，可以换成空的。
- 能写的文件夹里不能新增，也用不着模块：在 `start` 里直接放进去，在 `stop` 里删掉。车机的根目录下不能新增。
- 两个模块改同一个文件时，后启用的生效，日志里会提醒。车机重启以后，按应用标识的次序启用。

### 带一份车辆对照表

特斯拉升级以后，信号可能改名，EvuiOS 要有新的对照表才能读全车况、控制备箱和门锁。官方的那份随软件源更新。你已经弄清楚了新系统，或者有官方没适配的车，可以自己带一份，不用等：

```json
"module": { "car_table": "module/car-table.json" }
```

照着 [`qtcar-bridge/car_table.json`](../qtcar-bridge/car_table.json) 写，一项 `cars` 是一种系统：

| 名字 | 是什么 |
|---|---|
| `firmware` | 系统版本，和车机 `/etc/customer-version` 里的一样，例如 `2026.26.200.11` |
| `gui`、`framework`、`qt` | 车机上 `libQtCarGUI.so`、`libQtCarUIFramework.so`、`libQtCore.so.4` 的构建编号，用 `readelf -n` 看。只有装进车机界面的组件看它们，三个都对得上才会用 |
| `view_size`、`wheel` | 界面对象有多大，方向盘按键在里面的什么位置。也只给那个组件用，弄不清按键就不写 `wheel` |
| `frame` | 应用窗口的左、上、宽、高 |
| `reads` | 每种读数是哪个信号。可以写几个名字，用第一个有的 |
| `acts` | 每个车身动作怎么做 |

`reads` 里 `gear`、`speed` 必须有，还可以有 `soc`、`day_mode`、`display`（屏幕亮着没有，0 是灭）、`blind_spot`、`latitude`、`longitude`。车速照车上的写，是英里每小时。

```json
"acts": {
  "open_rear_trunk": { "write": ["GUI_rearTrunkRequest", "Pressed"], "done": ["VAPI_doorState", "&32"] },
  "lock_doors": { "write": ["GUI_lockRequest", "Lock"] }
}
```

- `write` 是写哪个信号、写什么值。
- `done` 是哪个信号、是什么值，就算已经做到。`&32` 表示信号是一个数字，只看其中的这一位。已经做到就不再写；读不出来也不写。原车的备箱和充电口是“按一下”，开着时再按会关上，所以这几个一定要写 `done`。
- 车机里有哪些信号、现在是什么值，在车上用 `/usr/local/bin/ldvs CenterDisplay` 和 `/usr/local/bin/ldvs VehicleService` 看。

- 启用时在 `start` 之前换上，取下时在 `stop` 之前换回官方的，信号立刻按新的来。窗口和按键的位置，要等车机界面重新启动，可以在 `start` 里重启它。
- EvuiOS 停止、车机重启以后，这份表还留着：车机界面比 EvuiOS 先启动，那时就要读到它。所以不用每次都重启界面。
- 表里没有这台车的系统，模块就不启用，原因写在设置里。车机升级后也是这样。
- `view_size` 和 `wheel` 直接用在车机界面的内存上，写错会让它崩溃。界面两次没撑过 30 秒，EvuiOS 就停掉你的应用，换回官方的那份。先在自己的车上试好再发布。
- 几个应用都带了，用最后启用的那份。`module.status` 的 `car_table` 说明现在用的是不是你的。
- 能做哪些动作、哪些要停稳，写在 EvuiOS 里，对照表改不了。

### 出了问题

- 车机界面在 10 分钟里重启 3 次，或者改动之后关掉就没有再回来，EvuiOS 会取下所有模块、停掉全部应用，由车主决定什么时候恢复。反复重启时如果有应用带着车辆对照表，先只停掉它。
- 被盖住的文件，重启车机以后总会恢复；脚本自己直接改掉的不会。
- `evpkg dev` 会照常询问，但不会改动你的电脑。要在车上试：`evpkg install`，再用 `evpkg logs` 看过程。

## 常见问题

**报 `network_blocked`**：错误信息会写明是哪一种。`…没有写在 network.domains 里`：把域名加进清单。`…在局域网里，要申请 network.local 权限`：这个地址是家里的设备。`…是另一个应用，要申请 actions 权限`：这个地址是别的应用提供的服务；`没有把 … 开放给别的应用`：对方没有把那个网址写进 `paths`。网站自己转到了别的域名时，信息里会写转到了哪里，那个域名也要写进清单。

**原生程序上不了网**：先看应用日志。写着“连接 … → `network_blocked`”的，是地址没有写进清单；写着 `permission_required` 的，是车主还没有允许访问局域网。请求别的应用时，日志里写的是“使用‘…’ → …”。日志里什么也没有，说明这个软件不认代理，见“上网”。

**按钮点了没反应，报 `not_supported`**：这台车的系统版本没有对应的功能。先用 `evuios.vehicle.features()` 查，再决定显示哪些按钮。车身动作要查到具体一项，例如 `vehicle.body.open_frunk`：有的车能关窗，却开不了前备箱。在模拟车里点“只支持车窗”可以试这种情况。

**从 v1 迁移**：运行 `evpkg migrate`，会转换清单并列出要手工改的地方。

**行驶中页面或视频被遮住**：清单的 `ui` 里写了 `driving`，去掉就不会。
