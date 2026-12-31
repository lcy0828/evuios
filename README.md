<h1 align="center">EvuiOS</h1>

<p align="center"><b>装在特斯拉中控屏上的开放应用平台与原车无损定制系统</b></p>

<p align="center">
无线 CarPlay / CarLife 投屏、六路哨兵直播与远程看屏、独立 5 GHz 热点、<br>
原车共生顶栏 HUD、主题商店（自由混搭实时预览 · U 盘车衣 · 锁车音效 · 无损全局字体）、工程模式与 6000+ 车辆信号调试——<br>
默认「晨雾银 / 星夜蓝」日夜双套柔和视觉，像手机一样点一下就装、不想要就卸载，不刷机，也不改写原厂系统分区一字节。
</p>

<p align="center">
  <b>EvuiOS 主平台</b> ·
  <a href="https://github.com/lcy0828/evui-connect">evui-connect 投屏引擎</a> ·
  <a href="https://github.com/lcy0828/evuios-store">evuios-store 应用与主题商店</a>
</p>

![EvuiOS 桌面首页](docs/images/home.webp)

## 这是什么

特斯拉的车机没有开放的应用商店，系统开关与视觉界面也高度封闭。EvuiOS 以独立用户态平台的形式运行在原厂系统旁边，补齐应用生态与原车定制能力：

- **对车主**：
  - **开放应用与原车底栏融合**：中控屏应用抽屉会多出 **EvuiOS** 与你勾选的常用应用图标，支持自定义抽屉显示名称与高清图标皮肤，图标被系统清理后 5 秒内自动无感补回。
  - **手机级「主题商店」与原车无损换肤**：默认「晨雾银 ⇄ 星夜蓝」日夜成对自动切换，内置「卡片座舱 / 极简桌面 / 侧栏快切」三套实时布局；支持发现画廊、8 类单品自由混搭与左侧实时座舱预览（先试穿、点底部确认再应用）、8 步自动历史快照栈、12 套收藏方案与永不删除的「出厂初始默认」分域还原；涵盖融入原厂顶栏的状态胶囊、动态功率能量条、地图悬浮微卡、壁纸、P 挡屏保、U 盘涂装车衣、锁车音效与原车内存无损全局字体；支持手机扫码裁切直传，去售后可一键开启「进店纯净原厂模式」。
  - **脱离第三方工具箱的原生总控台**：内置工程与驻车场景模式（含 S3 休眠唤醒保持）、6000+ 原始车辆信号检索与变化捕捉、车机蓝牙 6 位配对码连接、ConnMan Wi-Fi 与 DFS 雷达信道避让、独立 Tailscale 远程组网、原车原生安装进度弹窗及一键恢复原厂台账。
- **对开发者**：
  - 支持用网页做界面、用 WASM 插件做后台、打包现成的 Linux 原生程序，或发布**零代码、免权限的纯静态外观套装**（配色、壁纸、U 盘涂装车衣、锁车音效、顶栏预设、全局字体）。
  - 12 类标准化中文车况、原始总线读写、车身控制、实时摄像头直至 `mount --bind` 内存级系统模块全部按分级权限开放，电脑上即可带模拟车完整开发调试。

## 我的车能用吗

需要同时满足两个条件：

1. **车机是 AMD 处理器**（俗称 MCU3）。在车上点「控制 → 软件 → 其他车辆信息」，信息娱乐处理器显示 **AMD Ryzen** 就是。
2. **你已经能打开自己的车机 root shell。** 本项目不提供获取 root 的方法。

| 车机 | 常见车型 | 支持情况 |
|---|---|---|
| AMD Ryzen（MCU3） | 2021 年起的新款 Model S / X，2022 年前后起的 Model 3 / Y | ✅ 支持，具体看下面的系统版本 |
| Intel Atom（MCU2） | 更早的 Model 3 / Y / S / X | ❌ 暂未适配和实车测试 |
| Nvidia Tegra（MCU1） | 早期 Model S / X | ❌ 不支持 |

### 适配的系统版本

| 系统版本 | 应用平台、投屏、热点与无损换肤 | 车况总线、方向盘按键与车身控制 |
|---|---|---|
| `2026.26.200.11` | ✅ 已装车运行（投屏、5 GHz 热点、哨兵六路直播与商店均已实测） | ✅ 原生桥接插件 `libEvuiOsHubView.so` 与系统 D-Bus 双通道融合已接通 |
| 其他 AMD 版本 | 🧪 可尝试基础模式，安装前先用 `check` 核验构建标识 | 未匹配原生库 Build ID 时自动退回安全基础模式，车辆总线只读，不注入 `QtCar` |

读车况、控制车身走车机自身的进程桥接与系统总线，所有对工程模式或原始变量的写入都会先记录原值到持久化恢复台账，随时可在设置里一键还原；原车全局字体与界面模块均走内存 `mount --bind` 覆盖层并受 90 秒连续崩溃自动卸载看门狗保护，双滚轮重启或卸载即可彻底恢复原厂状态。

你在别的固件版本上试过？欢迎[提交结果](https://github.com/lcy0828/evuios/issues)，请勿附上车架号、密钥或位置信息。

## 长什么样

<table>
<tr>
<td width="50%"><img src="docs/images/home-zen.webp" alt="极简桌面布局"><br><b>极简桌面</b>：顶部轻胶囊状态条 + 居中大图标阵 + 底部轻 Dock，极简留白不打扰</td>
<td width="50%"><img src="docs/images/home-rail.webp" alt="侧栏快切布局"><br><b>侧栏快切</b>：左侧 78px 常驻毛玻璃全局切换栏（桌面/投屏/哨兵/远程/商店/设置一步直切）+ 2×2 高频磁贴</td>
</tr>
<tr>
<td><img src="docs/images/home-night.webp" alt="星夜蓝夜间模式"><br><b>星夜蓝（夜间自动联动）</b>：随原车日夜大灯自动在「晨雾银 ⇄ 星夜蓝」之间无感切换，夜间行车柔和不刺眼</td>
<td><img src="docs/images/appearance.webp" alt="主题商店"><br><b>主题商店</b>：发现套装、单品试穿、自由混搭实时预览，支持 8 步历史快照、分域精准还原与「进店纯净原厂模式」</td>
</tr>
<tr>
<td><img src="docs/images/car-skin.webp" alt="原车涂装与无损换肤"><br><b>原车涂装与无损换肤</b>：定制 U 盘涂装车衣（玩具箱涂装车间选用）、自动备份原音的锁车音效、内存无损全局字体与原车抽屉图标</td>
<td><img src="docs/images/car-controls.webp" alt="车辆与工程总控"><br><b>车辆与工程模式总控</b>：服务模式（标准 / Plus）、赛道、牵引、展车、副驾行车娱乐与临时工厂模式，支持休眠唤醒自动保持</td>
</tr>
<tr>
<td><img src="docs/images/signals.webp" alt="6000+ 原始信号与车况"><br><b>6000+ 原始变量与 12 类车况</b>：覆盖六大服务的中文词典检索、动作前后变化捕捉与收藏盯盘，修改自动记入恢复台账</td>
<td><img src="docs/images/network.webp" alt="5 GHz 热点、Wi-Fi 与蓝牙"><br><b>5 GHz 热点、Wi-Fi 与蓝牙</b>：独立 5 GHz 热点共享车机流量、雷达信道冲突检测与一键避让、6 位配对码蓝牙联动无线 CarPlay</td>
</tr>
<tr>
<td><img src="docs/images/sentry.webp" alt="哨兵记录仪"><br><b>哨兵记录仪</b>：含左右 B 柱盲区的全车六路 H.264 实时画面、单排极简工具栏一键开关哨兵、事件回放与多镜头合成导出</td>
<td><img src="docs/images/remote.webp" alt="独立远程连接"><br><b>独立远程连接</b>：内置用户态 Tailscale 扫码组网（支持 P2P 直连与自建 DERP / Peer Relay 检测）、双 SSH 入口与远程看车机屏</td>
</tr>
<tr>
<td colspan="2"><img src="docs/images/store.webp" alt="应用与主题商店"><br><b>应用与主题商店</b>：顶部单排「应用 / 主题 / 更新 / 软件源」分栏浏览，并与独立「主题商店」互通直达（配色/壁纸/车衣/字体/锁车音免权限一键获取）</td>
</tr>
</table>

截图由本地平台配合车辆模拟器按 16:10 车机分辨率实机渲染，界面与车机一致。

## 自带哪些应用与系统组件

| 组件 | 能做什么 |
|---|---|
| **EVUI 投屏**（`evui.connect`） | 原生支持无线 CarPlay、CarLife / CarWith 与 EVUI 投屏，复用车机 5 GHz 热点，AMD VA-API 硬解直出中控屏，支持方向盘切歌/通话、滚轮调导航音量与顶栏导航路线胶囊（源码见 [evui-connect](https://github.com/lcy0828/evui-connect)） |
| **哨兵记录仪**（`evui.sentry-viewer`） | 前/后/左右翼子板/左右 B 柱六路实时画面与无损抓拍；驻车远程开关原车哨兵；回放哨兵高光片段并多镜头合成导出到手机；异常警报推送与 U 盘健康检查 |
| **独立远程**（`evui.remote`） | 独立于车机系统的用户态 Tailscale 节点、双 SSH 入口（Tailscale `22` + 自定义端口 `49602`）、手机与电脑低延迟查看车机屏幕（车内顶栏强制常驻远程查看红标提醒） |
| **独立 5 GHz 车机热点**（`evui.hotspot`） | 动态探测无线射频并发能力，自建 5 GHz 高速热点并支持隔离共享车机蜂窝 SIM 流量，投屏与乘客设备共用，首页与顶栏快捷面板可一键开关 |
| **设置（系统总控台）** | 统管 **车辆与工程**（10 项工程/场景模式、唤醒保持、OTA 升级状态与暂存清理、6000+ 原始信号、12 类中文车况、中控截屏、一键恢复原厂）、**网络与设备**（Wi-Fi / 雷达信道避让、蓝牙配对、音量、四层防公网暴露隐私密码锁）、**外观与主题**（直达独立「主题商店」管理配色/布局/顶栏微卡/车衣/锁车音/全局字体与 8 步历史还原）、**应用权限、按日分组使用记录与加密备份** |
| **应用与外观商店**（`evui.store`） | 浏览、安装与更新应用及免权限纯静态外观套装（内置示例 `evui.theme-cyber` 赛博赛道套装），支持添加第三方 Ed25519 签名软件源 |
| **文件和终端**（`evui.files`） | 浏览与管理车机及 U 盘文件、手机无线传音乐或素材、网页端 Root 终端；需要最高权限，不预先安装，按需在商店获取 |
| **自动化 / 行程记录**（可选） | 规则自动化（`evui.automation`）与行驶/驻车能耗记录导出（`evui.trips`）默认隐藏以保持桌面精简，可在「设置 → 高级与关于 → 显示已隐藏的自带应用」随时开启 |

EVUI 投屏、车机热点、独立远程与设置是核心系统组件；哨兵记录仪和商店可按需卸载，所有带界面的应用均可在设置里自由开关「是否在原车底部应用栏显示独立图标」。EVUI 投屏车机端源码独立公开在 [evui-connect](https://github.com/lcy0828/evui-connect) 仓库中，官方安装包已内置，本地也可通过 `EVUIOS_CONNECT_DIR` 一并交叉编译打包；EVUI 手机端与云端服务不公开源码。

## 应用上架与更新

[EvuiOS 应用商店仓库](https://github.com/lcy0828/evuios-store) 维护上架清单、社区审核、下架记录和应用包发布。商店客户端及公开的自带应用与外观包源码位于本仓库 [`packages`](packages) 目录。[申请上架](https://github.com/lcy0828/evuios-store/blob/main/CONTRIBUTING.md) 时可保留自己的代码仓库和发布者签名密钥。

车主在「商店 → 更新」里更新应用，在「设置 → 高级与关于」里检查并升级 EvuiOS 系统。安装包内置核心应用的离线签名副本。

## 怎么安装

**[下载 EvuiOS 测试版](https://dl.evui.cn/)** · [详细安装、远程配对与回退说明](docs/INSTALL.md)。请将车辆停稳挂入 **P 挡**，在车机 root shell 里运行（首次安装、升级、重启后恢复均使用同一条命令）：

```bash
curl -fsSL https://dl.evui.cn/install.sh | bash
```

若只想先检测车机固件与原生库兼容性（不写入也不启动服务），将末尾 `bash` 换为 `bash -s -- check`。安装脚本会核对官方系统索引 Ed25519 签名、归档包 SHA-256、车机固件版本以及 `QtCarGUI` / `QtCarUIFramework` / `QtCore` 三个原生库的 GNU Build ID。

车机整机重启后，持久化分区 `/opt/games/usr/evuios` 中的应用、设置、恢复台账和应用数据均完整保留。**为保障安全，EvuiOS 默认不写入开机自启**，车机重启后在 shell 运行 `bash /opt/games/usr/evuios/evuios.sh start` 即可秒级恢复运行，详见[重启后怎么恢复](docs/INSTALL.md#日常使用)。

## 没有车也能先试

在 macOS 或 Linux 电脑上装好 [Rust](https://rustup.rs)（1.88 或更新版本），然后：

```bash
git clone https://github.com/lcy0828/evuios.git && cd evuios
rustup target add wasm32-unknown-unknown
cargo run -p evpkg-cli -- dev packages/evui.{sentry-viewer,store,theme-cyber} examples/community.theme-dune --official --open
```

浏览器会自动打开完整桌面、设置总控台与主题商店，同时本地还会启动模拟车辆控制面板（可实时拨动挡位、车速、电量、胎压、日夜大灯、模拟 Wi-Fi DFS 信道与蓝牙 6 位配对码确认，以及六路模拟摄像头画面）。

5 GHz 物理热点、蓝牙硬件栈与 `mount --bind` 实车挂载等依赖车机 Linux 内核的功能在本地会自动切换为安全模拟预览；携带 Linux 原生程序的「文件和终端」可在 Docker 中体验，见[它的说明](packages/evui.files/README.md)。

## 写一个自己的应用或外观主题包

```bash
cargo install --path crates/evpkg-cli
evpkg new community.hello --with ui,plugin     # 加 --ts 使用 TypeScript
cd hello && evpkg dev --open                   # 保存即自动热重载
```

如果你只想制作一套**配色主题、16:10 壁纸、U 盘涂装车衣 PNG、全局字体、顶栏预设或锁车音效**，无需编写任何一行代码——参考 [`packages/evui.theme-cyber`](packages/evui.theme-cyber) 编写声明式 `evpkg.json` 并放入静态资源文件即可打包签名，安全扫描器会自动识别为**免权限纯静态外观包**。

- [开发指南](docs/DEVELOPER_GUIDE.md)：从新建项目、权限申请到打包签名发布
- [接口参考](docs/API.md)：所有 Web / 插件接口的参数、返回值和错误码
- [`examples`](examples) & [`packages/evui.theme-cyber`](packages/evui.theme-cyber)：TypeScript 应用、自定义首页、自动化规则与赛博赛道外观套装示例

<details>
<summary><b>代码结构</b></summary>

| 目录 | 内容 |
|---|---|
| `packages`、`examples` | 官方自带应用、赛博赛道外观套装示例与社区开发模板 |
| `ui` | 桌面外壳（含驻车全屏屏保）、可编排轻仪表首页、系统设置总控台、手机扫码裁切直传页 |
| `sdk/web`、`sdk/rust` | 网页端 JavaScript/TypeScript SDK 与 WASM 插件 Rust SDK |
| `crates/evuios-daemon` | 车机核心守护进程（含四层防公网暴露网关、无损换肤引擎 `car_skin`、独立 X11 穿透顶栏与共生 HUD `statusbar_x11`、统一座舱车况/天线 GNSS 与音频焦点仲裁 `vehicle_feed` / `audio_focus`、持久 D-Bus 蓝牙与 Wi-Fi 资源管理、工程模式与 S3 唤醒维持引擎、车机应用栏图标自愈 `launcher`） |
| `crates/evuios-api`、`crates/evpkg-spec` | 接口登记表、`.evpkg` 清单与声明式外观套装规范 |
| `crates/evuios-policy`、`crates/evuios-vehicle` | 分级权限与敏感车况字段脱敏、12 类中文车况注册表、6000+ 原始信号与改动恢复台账 |
| `crates/evuios-apps`、`crates/evuios-scanner`、`crates/evuios-store` | 安装与回滚、静态安全扫描门禁（含纯静态外观包零代码与二进制格式核验）、签名源同步 |
| `crates/evuios-plugin-host` | WASM 插件与原生子进程沙箱宿主 |
| `crates/evpkg-cli` | 开发者命令行工具 `evpkg`（新建、本地模拟联调、打包、签名与上架审查） |
| `qtcar-bridge` | 车辆信号对照表；C++ `QtCar` 原车桥接插件（双通道车况/控制、方向盘按键与滚轮、主动安全告警、非安全装饰组件内存级显隐微调） |

</details>

## 使用前请注意

- 项目处于**测试阶段**，适合了解车机系统的车主和开发者，不建议装在家人日常独立使用的车上。
- **严禁在行驶中分心操作中控屏或观看视频。** 原车顶栏、悬浮 HUD 微卡与装饰组件微调已在 C++ 与 Rust 双重硬编码锁定避开左上角车速、挡位、告警灯及倒车/盲区影像安全禁区；涉及行车娱乐等地域法规差异的开关由车主在驻车时自行判断并承担全部责任。
- 修改车机软件可能影响车辆保修和保险条款，所有风险由使用者自行承担。送修或借车前可在外观设置一键开启「进店纯净原厂模式」，或在「车辆与工程 → 一键恢复原厂默认」撤销全部修改。

## 许可与声明

车机端源码全部公开，包括本仓库（系统守护进程、X11 顶栏 HUD、无损换肤引擎、设置、车机热点、独立远程、商店、哨兵记录仪和开发工具）以及独立仓库 [evui-connect](https://github.com/lcy0828/evui-connect)（EVUI / 无线 CarPlay / CarLife 车机投屏端）：

- 可以自己免费使用、修改，也可以免费分发给他人。
- **禁止出售**，也禁止用于任何收费产品、付费代装或商业活动。
- 修改后再分发时，必须附上完整源码，并保留原有版权与许可声明。

**你基于 EvuiOS 开发的第三方应用与外观包不受上述非商业限制**，采用何种许可证、是否收费均由开发者自行决定。随应用分发的 SDK、模板与示例代码均采用 [MIT](sdk/LICENSE) 许可。

具体条款以 [LICENSE](LICENSE) 原文为准（因包含非商业限制，属于“源码公开 / Source-Available”，并非严格定义下的 OSI 开源许可证）。EVUI 手机端 App 与云端服务不在公开范围内，保留所有权利。

本项目是非官方的社区项目，与 Tesla, Inc. 没有任何关联，也未获其授权或认可。Tesla、Model S、Model 3、Model X、Model Y、Cybertruck 等名称均为 Tesla, Inc. 的商标，其他产品名称归各自所有者。
