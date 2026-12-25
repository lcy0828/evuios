# EvuiOS 开源插件与车规应用开发指南 (MIT License)

欢迎为 **EvuiOS** 特斯拉车机生态开发应用与系统扩展。EvuiOS 遵循 **“1. 安全第一 → 2. 原厂颜值第二 → 3. 60fps 流畅第三”** 的车规铁三角准则，所有通过 `evpkg` 打包的模块无需重启 `QtCar` 即可在 0.5 秒内完成安装上线。

---

## 1. 五分钟快速上手

```bash
# 1. 生成您的开发者 Ed25519 签名密钥对（私钥严禁提交到 Git）
evpkg keygen ./keys

# 2. 从 4 种官方模板初始化工程：offline（本地车规工具）| web（大厂网页改造）| service（带后台守护进程）| switch（纯声明式系统开关）
evpkg init community.my-car-tool ./my-workspace --template offline

# 3. 本地执行与车机完全一致的 5 道恶意代码与安全合规静态安检
evpkg lint ./my-workspace/community.my-car-tool

# 4. 打包并生成 Ed25519 数字签名 (.evpkg + .evpkg.sig.json)
evpkg pack ./my-workspace/community.my-car-tool ./dist --key ./keys/publisher.secret

# 5. 生成可托管在 GitHub Pages 或任意静态 CDN 的第三方软件源索引 (repo.json)
evpkg repo-build ./dist ./gh-pages https://yourname.github.io/evuios-repo \
  --repo-id community.yourname --repo-name "某某的特斯拉开源精选源"
```

车主只需在车机顶栏点击 **“手机扫码免打字”**，粘贴您的 `https://yourname.github.io/evuios-repo/repo.json` 即可一键订阅与在线热升级。

---

## 2. 三级权限与 5 道本地安检红线

为保护行车安全与车主隐私，车机 `evuios-daemon` 在安装每一个 `.evpkg` 前都会在隔离区强制运行 **5 道本地二次校验**：

1. **Tier 0 物理硬禁区（红牌直接阻断安装）**：
   - 严禁包含任何符号链接（特斯拉 `/opt/games` 分区启用 `nosymfollow`）或 `../` 路径穿越；
   - 严禁读取 `/var/etc/saccess`、`/var/etc/openvpn` 等原车凭证；
   - 严禁执行 `sv restart qtcar`、`mount -o remount,rw /`、`dd if=`、`mkfs` 等破坏原车进程或根分区的指令；
   - 严禁触碰转向、制动、电门、挡位切换与 Autopilot 扭矩相关的 `DataValue`。
2. **Tier 1 驻车车身舒适权限（黄牌显著披露 + 运行时 `P 挡 + 0 km/h` 双重物理联锁）**：
   - `cap.body.windows_vent`（车窗升降/露营留缝）、`cap.body.trunks_chargeport`（前后备箱/充电口）、`cap.body.door_locks`（车门锁）；
   - 必须由车主在车屏弹窗显式授权，且在非 P 挡或车速 `> 0` 时会被 `evuios-daemon` 与 `libEvuiOsHubView.so` 双重硬熔断。
3. **Tier 2 车主隐私分级脱敏与出网白名单锁**：
   - `cap.privacy.vin`、`cap.privacy.location`、`cap.privacy.usb_readonly`；
   - **铁律**：凡是同时声明 `net.internet` 与任意 Tier 2 隐私权限的应用，**必须在 `evpkg.json` 的 `egress_domains` 中锁死出网域名白名单**，否则第 4 道安检将直接红牌拦截！
   - 车主可选择 **“拒绝真实数据，返回虚拟脱敏值”**（例如虚拟 VIN `LRW00000000000000`），请勿因为拿到虚拟 VIN 而拒绝提供基础离线功能。

---

## 3. 原厂颜值规范与声明式设置 (`declarative_ui`)

- 引入 `/sdk/tesla-v12-oem.css` 即可自动适配特斯拉白天/黑夜双主题；**严禁使用 `backdrop-filter: blur(...)` 大面积毛玻璃**（会导致车机 GPU 掉帧）。
- 所有触控按钮最小高度不得低于 `52px`（主操作建议 `64px`），确保行驶中 70cm 视距盲操安全。
- 应用的配置项请直接写在 `evpkg.json` 的 `declarative_ui`（支持 `toggle`、`segment`、`readonly_status`），由 EvuiOS 设置抽屉自动渲染成 100% Tesla V12 原厂风格，并通过 `await EvuiOS.getConfig()` 读取。

---

## 4. 后台守护服务与零端口冲突规范 (`host.unix_service`)

- 声明 `host.unix_service` 的应用可将可执行文件置于 `bin/service` 或 `scripts/service.sh`。
- `evuios-daemon` 会在 Linux 内核沙箱（256MB 内存上限、15% CPU 配额、私有挂载命名空间遮蔽 `/var/etc/saccess`）中自动启动该进程，并注入环境变量：
  - `EVUIOS_SOCKET=/run/evuios/inst/<app_id>/service.sock`（前端通过 `EvuiOS.callCompanion('status')` 零端口冲突直连，**禁止硬编码抢占宿主机 TCP 端口**）；
  - `EVUIOS_DATA_DIR=/opt/games/evuios/data/<app_id>`（跨重启与跨特斯拉 OTA 持久化目录）。
- 车主锁车熄屏 30 秒后，底座会自动向您的进程组发送 `SIGSTOP` 冻结休眠以保护 16V 低压小电瓶，开门亮屏毫秒级 `SIGCONT` 唤醒。
