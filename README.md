# EvuiOS（车机应用与主题商店底座）与 `evuios-sdk` 开源套件

**开源协议**：MIT License（对社区与商业开发者 100% 友好，零 AGPL 传染）  
**核心铁律**：**1. 安全第一** · **2. 颜值第二** · **3. 流畅性第三**


---

## 完整工程架构

- `ui/`：**《EvuiOS 商店》** 纯粹应用与主题商店前端（探索应用、主题工坊、带介绍图画廊/评分/下载量/版本记录/车主评价的应用详情页、已装与更新、软件源管理）。
- `crates/evuios-daemon/`：车机核心守护进程（`:49600`），包含：
  - `privacy_guard.rs`：四层防公网暴露熔断网关（反代穿透头与跨站探测 `403` 硬拦截、热点乘客隔离、远程默认零信任封锁、10 万次 SHA-256 迭代加盐隐私密码锁与防爆破冷却）；
  - `sentry_live.rs` & `sentry_cam.rs`：`eth0` `224.0.0.155` 全车 **6 路原生 RTP H.264 零转码实时监控（含左右 B 柱盲区）**、独立抓拍相册（零写记录仪 U 盘）与标准 RFC-9110 历史事件触发前 5 秒定位回放；
  - `theme_engine.rs`：全局动态主题引擎（5 套内置车规主题 + `.evpkg` 第三方主题包，`/sdk/tesla-v12-oem.css` 实时全局联动换肤）；
  - `launcher_sync.rs`：特斯拉原车应用抽屉（`•••`）独立图标与 WebApp 描述符自动注册/卸载清理器；
  - `car_system.rs`：真实车机温度/内存/分区/U 盘遥测、限时锁车防休眠、原车热点 D-Bus 控制与可一键恢复原厂默认的原车增强事务接口；
  - `supervisor.rs`、`vehicle_bridge.rs`、`web_container.rs`、`repo_manager.rs`、`qr_pocket.rs`。
- `packages/`：官方独立 `.evpkg` 车载软件套件：
  - `evui.settings`：**《EvuiOS 设置》**（统一收口隐私密码锁、网络热点、锁车防休眠、全局外观、应用权限中心与原车增强存储）；
  - `evui.sentry-viewer`：**《哨兵记录仪 2.0》**（6 路含左右 B 柱实时监控、事件回放、抓拍相册与应用内播放偏好）；
  - `evui.theater`：**《驻车影院》**；
  - `evui.music-cockpit`：**《音乐与白噪音》**；
  - `evui.tailscale`、`evui.ota-guard`、`evui.keep-awake`。
- `crates/evpkg-spec/` & `crates/evuios-scanner/` & `crates/evuios-sandbox/`：`evpkg.json` 清单规范、Ed25519 签名验签、车机本地 5 道恶意代码静态扫描门禁（含 `G4_THEME_NO_CODE`）、`P 挡 + 0 车速` 车身联锁与隐私脱敏沙箱。
- `qtcar-bridge/`：原厂 `QtCar` Dock 桥接插件 `libEvuiOsHubView.so` 与离线 ABI 符号校验工具。
- `evuios-sdk/` & `crates/evpkg-cli/`：MIT 开源开发者套件（[DEVELOPER_GUIDE_ZH.md](./evuios-sdk/DEVELOPER_GUIDE_ZH.md)、示例应用 `community.camp-comfort`、示例主题包 `community.theme-dune` 及命令行打包签名工具 `evpkg`）。

---

## 一键编译、本地预览与实车部署

```bash
# 1. 交叉编译并产出零符号链接 nosymfollow 安全整包：dist/evuios-linux-amd64.tar.gz
./scripts/build_linux_amd64.sh

# 2. 唤醒车辆后通过 Tailscale SSH 一键无损热更新上车（零 QtCar 重启）
./scripts/deploy_to_car.sh --start
```
