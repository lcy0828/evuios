<h1 align="center">EvuiOS</h1>

<p align="center"><b>装在特斯拉中控屏上的开放应用平台</b></p>

<p align="center">
哨兵录像导出、行程记录、自动化提醒，这些原厂没做好的事，<br>
像手机一样点一下就装、不想要就卸载，不需要刷机，也不替换原厂系统。
</p>

![EvuiOS 首页](docs/images/home.webp)

## 这是什么

特斯拉的车机没有开放的应用商店，能用什么应用由官方决定。EvuiOS 就是补上这一块：

- **对车主**：中控屏的应用抽屉里会多一个 **EvuiOS** 图标，点开就能看到装好的应用，从“商店”里装更多。每个应用也有自己的图标，可以直接打开。
- **对开发者**：用网页做界面，用 WASM 插件做后台，用几行 JSON 写自动化，也可以带上现成的 Linux 程序。车窗、备箱、门锁、实时摄像头，直到 root 权限和像 Magisk 那样替换系统文件的模块，全部开放，第一次用到时由系统问车主。连首页和商店都可以换成你做的。电脑上就能开发和调试，不需要车。

它以独立程序的形式运行在原厂系统旁边，不替换原厂程序，可以随时停用或卸载。

## 我的车能用吗

需要同时满足两个条件：

1. **车机是 AMD 处理器**（俗称 MCU3）。在车上点“控制 → 软件 → 其他车辆信息”，信息娱乐处理器显示 **AMD Ryzen** 就是。
2. **你已经能打开自己的车机 root shell。** 本项目不提供获取 root 的方法。

| 车机 | 常见车型 | 支持情况 |
|---|---|---|
| AMD Ryzen（MCU3） | 2021 年起的新款 Model S / X，2022 年前后起的 Model 3 / Y | ✅ 支持，具体看下面的系统版本 |
| Intel Atom（MCU2） | 更早的 Model 3 / Y / S / X | ❌ 没有适配和测试 |
| Nvidia Tegra（MCU1） | 早期 Model S / X | ❌ 不支持 |

### 适配的系统版本

| 系统版本 | 应用商店和自带应用 | 读取挡位和车速、控制车窗等 |
|---|---|---|
| `2026.26.200.11` | 🧪 v2 已装上实车，正在试用 | 🧪 已在车上读到车况，还没有实际控制过；读不到位置 |
| 其他版本 | 🧪 AMD 车机可尝试基础模式，未逐版实测 | 原生插件停用，车辆总线只读，支持哪些信号取决于实车 |

读车况、控制车身都走车机自己的系统总线，不改动原车的程序。信号叫什么写在一份对照表里，车机升级后如果改了名，对应的功能会停用，设置里写明缺哪些。对照表可以单独更新，不用等新版 EvuiOS；第三方应用也可以自带一份，启用前由车主同意。

你在别的版本上试过？欢迎[提交结果](https://github.com/lcy0828/evuios/issues)，请不要附上车架号和位置信息。

## 长什么样

<table>
<tr>
<td width="50%"><img src="docs/images/sentry.webp" alt="哨兵记录仪"><br><b>哨兵记录仪</b>：六路实时画面，回放和导出事故片段</td>
<td width="50%"><img src="docs/images/trips.webp" alt="行程记录"><br><b>行程记录</b>：每次行驶和停车掉电，扫码导出表格</td>
</tr>
<tr>
<td><img src="docs/images/automation.webp" alt="自动化"><br><b>自动化</b>：每条规则都写成一句看得懂的话</td>
<td><img src="docs/images/light.webp" alt="浅色主题"><br><b>全局换肤</b>：换一次，首页和所有应用一起变</td>
</tr>
</table>

截图来自电脑上的本地平台，车辆数据和摄像头画面是模拟的，界面与车机上相同。

## 自带哪些应用

| 应用 | 能做什么 |
|---|---|
| EVUI 投屏 | 车机原生支持 EVUI、无线 CarPlay 与 CarLife / CarWith 投屏，复用车机 5 GHz 热点，画面直出中控屏（源码见 [evui-connect](https://github.com/lcy0828/evui-connect)） |
| 车机热点 | 车机自建 5 GHz 热点并支持隔离共享车机蜂窝 SIM 流量，投屏与乘客设备共用（位于设置里） |
| 设置 | 每个应用的权限，隐私密码、备份、外观；还有热点、防休眠、暂缓升级这些车机上的开关 |
| 设置里的自动化 | “晚上停好就关窗”“到家打开家里的灯”，自己设置规则，也能请求网站、请其他应用帮忙 |
| 设置里的行程记录 | 自动记录每次行驶的里程、用电，以及每次停车掉了多少电；导出表格用来报销。车上读不到车况时先不显示 |
| 哨兵记录仪 | 六路车外实时画面和抓拍；回放哨兵事件；多镜头合成导出到手机；把警报推送到手机；检查 U 盘状态 |
| 商店 | 找应用、安装、更新，添加别人的软件源 |
| 文件和终端 | 看、改、复制车上和 U 盘里的文件，从手机放几首歌进来，也能直接执行命令；手机和电脑上也能打开。不预先装上，在商店里 |

EVUI 投屏、设置和设置里的内置页是 EvuiOS 的一部分，不能卸载；哨兵记录仪和商店可以，卸载以后不会自己装回来。“文件和终端”要最高权限，又不是每个人都用得上，所以放在商店里，要用时自己装。除了设置，它们用的都是和第三方一样的公开接口。EVUI 投屏的车机端源码独立公开在 [evui-connect](https://github.com/lcy0828/evui-connect) 仓库中，官方安装包内置它，也可在本地通过 `EVUIOS_CONNECT_DIR` 一起编译打包；EVUI 手机端与云端服务不公开源码。

## 应用上架与更新

[EvuiOS 应用商店仓库](https://github.com/lcy0828/evuios-store) 维护上架清单、社区审核、下架记录和应用包发布。商店客户端及公开的自带应用源码仍在 [packages](packages)。[申请上架](https://github.com/lcy0828/evuios-store/blob/main/CONTRIBUTING.md) 时可保留自己的代码仓库和签名。

车主在「商店 → 更新」里更新应用，在「设置 → 高级」里升级 EvuiOS。安装包保留自带应用的离线副本。

## 怎么安装

**[下载 EvuiOS 测试版](https://dl.evui.cn/)** · [安装与回退说明](docs/INSTALL.md)。请停稳挂 P 挡，在车机 root shell 里运行。首次安装、升级、重启恢复都用同一条命令。

```bash
curl -fsSL https://dl.evui.cn/install.sh | bash
```

先检测兼容性可将最后的 `bash` 换为 `bash -s -- check`。脚本核对官方系统索引签名、包的 SHA-256、固件和三个原生库的构建标识。原生模式下投屏和热点默认以 root 权限运行。基础模式首次安装需要单独授权，升级保留已有权限。

车机系统重启后，已装应用、设置和已保存的数据通常还在。**目前 EvuiOS 不会随车机开机启动**，在车机 shell 运行 `bash /opt/games/usr/evuios/evuios.sh start` 即可，无需重装。详见[重启后怎么恢复](docs/INSTALL.md#重启后怎么恢复)。

## 没有车也能先试

在 macOS 或 Linux 电脑上装好 [Rust](https://rustup.rs)（1.88 或更新版本），然后：

```bash
git clone https://github.com/lcy0828/evuios.git && cd evuios
rustup target add wasm32-unknown-unknown
cargo run -p evpkg-cli -- dev packages/evui.{automation,sentry-viewer,store,trips} examples/community.theme-dune --official --open
```

浏览器会自动打开整个平台。终端里还会给出一辆模拟车的控制面板，可以拨动挡位、车速、电量和摄像头。

热点、防休眠这些依赖真车的功能，在电脑上不可用。“文件和终端”带着给车机编译的程序，要在 Docker 里试，见[它的说明](packages/evui.files/README.md)。

## 写一个自己的应用

```bash
cargo install --path crates/evpkg-cli
evpkg new community.hello --with ui,plugin     # 加 --ts 使用 TypeScript
cd hello && evpkg dev --open                   # 改完自动刷新
```

- [开发指南](docs/DEVELOPER_GUIDE.md)：从新建到发布
- [接口参考](docs/API.md)：每个接口的参数、返回值和错误码
- [`examples`](examples)：TypeScript 应用、自动化规则、代替自带首页的应用、主题

<details>
<summary><b>代码结构</b></summary>

| 目录 | 内容 |
|---|---|
| `packages`、`examples` | 自带应用、示例 |
| `ui` | 首页、设置、应用外壳 |
| `sdk/web`、`sdk/rust` | 网页 SDK 和插件 SDK |
| `crates/evuios-daemon` | 车机上的后台程序，也负责启动和隔离应用自带的程序 |
| `crates/evuios-api`、`crates/evpkg-spec` | 接口登记表、应用包格式 |
| `crates/evuios-policy`、`crates/evuios-vehicle` | 权限判断、车辆信号和改动恢复 |
| `crates/evuios-apps`、`crates/evuios-scanner`、`crates/evuios-store` | 安装与更新、安装前检查、存储 |
| `crates/evuios-plugin-host` | 运行 WASM 插件 |
| `crates/evpkg-cli` | 开发工具 `evpkg` |
| `qtcar-bridge` | 车辆对照表；可选的车机界面组件（C++），能多读到方向盘按键 |

</details>

## 使用前请注意

- 项目处于**早期测试阶段**，适合愿意折腾的车主和开发者，不建议装在家人日常使用的车上。
- **不要在行驶中操作或观看视频。** EvuiOS 不会因为车在行驶就限制应用，由驾驶员自己判断。
- 修改车机可能影响保修和保险，风险由你自己承担。

## 许可与声明

车机端源码全部公开，包括本仓库（系统底层、设置、车机热点、商店、哨兵记录仪和开发工具）以及独立仓库 [evui-connect](https://github.com/lcy0828/evui-connect)（EVUI / 无线 CarPlay / CarLife 车机投屏端）：

- 可以自己用，可以随意改，也可以免费转给别人。
- **不能拿去卖**，也不能用在收费的产品或者商业活动里。
- 改过以后再给别人，要附上完整的源码，并保留版权和许可说明。

**你自己做的应用不受这些限制**，用什么许可、收不收费都由你决定。会带进应用里的 SDK 和模板，还有示例，都是 [MIT](sdk/LICENSE) 许可。

以 [LICENSE](LICENSE) 的原文为准。因为不允许销售，它是“源码公开”，不算严格意义上的开源许可证。EVUI 手机端 App 与云端服务不在公开范围内，保留所有权利。

本项目是非官方的社区项目，与 Tesla, Inc. 没有任何关系，也未获其授权或认可。Tesla、Model S、Model 3、Model X、Model Y 是 Tesla, Inc. 的商标，其他产品名称归各自所有者。
