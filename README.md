<h1 align="center">EvuiOS</h1>

<p align="center"><b>装在特斯拉中控屏上的第三方应用商店</b></p>

<p align="center">
给车机装上影院、音乐、哨兵实时画面、主题这些原厂没有的应用，<br>
像手机一样点一下就装、不想要就卸载，不需要刷机，也不替换原厂系统。
</p>

![EvuiOS 应用商店运行在特斯拉中控屏上的界面](docs/images/store.webp)

## 这是什么

特斯拉的车机没有开放的应用商店，能用什么应用由官方决定。EvuiOS 就是补上这一块：

- **对车主**：中控屏的应用抽屉里会多一个 **EvuiOS** 图标，点开就是应用商店。每个装好的应用都有自己的图标，可以直接打开。
- **对开发者**：会写网页就能写车机应用。SDK 可以读取挡位、车速、电量，也能在车主授权后控制车窗和充电口。

它以独立程序的形式运行在原厂系统旁边，不替换原厂程序，可以随时停用或卸载。

## 我的车能用吗

需要同时满足两个条件：

1. **车机是 AMD 处理器**（俗称 MCU3）。在车上点“控制 → 软件 → 其他车辆信息”，信息娱乐处理器显示 **AMD Ryzen** 就是。
2. **你已经能用 root 通过 SSH 登录自己的车机。** 本项目不提供获取 root 的方法。

| 车机 | 常见车型 | 支持情况 |
|---|---|---|
| AMD Ryzen（MCU3） | 2021 年起的新款 Model S / X，2022 年前后起的 Model 3 / Y | ✅ 支持，具体看下面的系统版本 |
| Intel Atom（MCU2） | 更早的 Model 3 / Y / S / X | ❌ 没有适配和测试 |
| Nvidia Tegra（MCU1） | 早期 Model S / X | ❌ 不支持 |

### 适配的系统版本

| 系统版本 | 应用商店和自带应用 | 读取挡位和车速、控制车窗等 |
|---|---|---|
| `2026.26.200` | ✅ 已在实车上运行，部分应用仍在验证 | ❌ 不可用 |
| `2026.26.300.12` | 🧪 按此版本开发，尚未实车验证 | 🧪 按此版本开发，尚未实车验证 |
| 其他版本 | ❔ 未测试 | ❌ 不可用 |

读取车辆信号要用到一个与系统版本严格对应的插件。版本对不上时，插件会自动停用，不会强行加载，商店等其他功能照常使用。

你在别的版本上试过？欢迎[提交结果](https://github.com/lcy0828/evuios/issues)，请不要附上车架号和位置信息。

## 长什么样

<table>
<tr>
<td width="50%"><img src="docs/images/theater.webp" alt="驻车影院"><br><b>驻车影院</b>：常用视频网站入口，也能播放视频直链</td>
<td width="50%"><img src="docs/images/music.webp" alt="音乐与白噪音"><br><b>音乐与白噪音</b>：午休白噪音在本地合成，不耗流量</td>
</tr>
<tr>
<td><img src="docs/images/themes.webp" alt="主题工坊"><br><b>主题工坊</b>：5 套内置主题，还能装第三方主题</td>
<td><img src="docs/images/theme-light.webp" alt="浅色主题"><br><b>全局换肤</b>：换一次，商店和所有应用一起变</td>
</tr>
</table>

截图来自电脑上的本地预览，与车机显示的是同一套界面。

## 自带哪些应用

| 应用 | 能做什么 | 什么时候用 |
|---|---|---|
| 🎬 驻车影院 | 打开哔哩哔哩、抖音、爱奇艺、腾讯视频、YouTube，播放视频直链 | 停车时 |
| 🎵 音乐与白噪音 | 打开网易云音乐、QQ 音乐、喜马拉雅，离线播放白噪音 | 随时 |
| 📹 哨兵记录仪 | 查看 6 路车外摄像头的实时画面，抓拍，回放哨兵事件 | 停车时 |
| 🗺️ 高德地图 | 高德网页版的快捷入口，不是原生导航 | 随时 |
| ⚙️ EvuiOS 设置 | 隐私密码、远程访问、热点、锁车防休眠、主题、应用权限 | 随时 |
| 📱 EVUI 互联 | CarPlay / CarLife+ 的入口。投屏程序不在本仓库中，需要另行部署 | 随时 |
| ⛺ 露营快捷面板 | 车窗留缝、解锁充电口，也是给开发者的示例 | 停车时 |

## 怎么安装

**第一个安装包正在准备，还没有发布。** 发布后会放在 [Releases](https://github.com/lcy0828/evuios/releases) 页面，由安装脚本自动检查车机、上传和启动，不需要自己编译。

目前车机重启后不会自动启动 EvuiOS，需要从电脑上再启动一次。

## 没有车也能先试

在 macOS 或 Linux 电脑上装好 [Rust](https://rustup.rs)（1.88 或更新版本），然后：

```bash
git clone https://github.com/lcy0828/evuios.git && cd evuios
./scripts/preview_local.sh
```

用浏览器打开 <http://127.0.0.1:49600/>，看到的就是上面的界面。再开一个终端运行 `./scripts/simulate_car.py`，可以模拟一辆车：输入 `d` 挂 D 挡，`speed 60` 设置车速，`p` 回到 P 挡。

摄像头画面、热点、防休眠这些依赖真车的功能，在电脑上不可用。

## 写一个自己的应用

一个应用就是一个网页加一份清单文件：

```bash
cargo build --release -p evpkg-cli
export PATH="$PWD/target/release:$PATH"

evpkg keygen ./keys                                   # 生成你的签名密钥，请妥善保管
evpkg init community.my-app . --template offline      # 创建工程
evpkg lint ./community.my-app                         # 检查
evpkg pack ./community.my-app ./dist --key ./keys/publisher.secret
```

- [开发者手册](evuios-sdk/DEVELOPER_GUIDE_ZH.md)
- [示例应用：露营快捷面板](evuios-sdk/examples/community.camp-comfort)
- [示例主题：沙丘琥珀金](evuios-sdk/examples/community.theme-dune)

<details>
<summary><b>代码结构</b></summary>

| 目录 | 内容 |
|---|---|
| `ui` | 应用商店界面 |
| `packages` | 自带应用 |
| `crates/evuios-daemon` | 车机上的后台程序（Rust），提供界面、安装应用、管理权限 |
| `crates/evuios-sandbox`、`crates/evuios-scanner` | 权限判断，安装前的安全检查 |
| `crates/evpkg-spec`、`crates/evpkg-cli` | 应用包格式和打包工具 |
| `qtcar-bridge` | 读取车辆信号的插件（C++） |
| `evuios-sdk` | 前端 SDK、示例和开发者手册 |

</details>

## 使用前请注意

- 项目处于**早期测试阶段**，适合愿意折腾的车主和开发者，不建议装在家人日常使用的车上。
- **不要在行驶中操作或观看视频。** 软件里的行车限制不能代替驾驶员的判断。
- 修改车机可能影响保修和保险，风险由你自己承担。

## 许可与声明

代码以 [MIT](LICENSE-MIT) 许可开源。

本项目是非官方的社区项目，与 Tesla, Inc. 没有任何关系，也未获其授权或认可。Tesla、Model S、Model 3、Model X、Model Y 是 Tesla, Inc. 的商标，其他产品名称归各自所有者。
