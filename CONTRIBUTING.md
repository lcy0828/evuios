# 参与贡献

## 开发

```bash
cargo build
# 电脑上运行整个平台和模拟车辆
target/debug/evpkg dev packages/evui.{automation,sentry-viewer,store,trips} --official --open
# 提交前必须通过
cargo test --workspace
go test scripts/carcheck/*.go
# 改了界面或 SDK 时运行
cd tests/browser && npm ci && npm test
```

代码分层，只能从左往右依赖：

`evuios-daemon` → `evuios-apps`、`evuios-vehicle`、`evuios-plugin-host` → `evuios-policy`、`evuios-store` → `evuios-api`、`evpkg-spec`

## 提交应用与发布

- 商店客户端改动提交到本仓库的 `packages/evui.store`。社区应用上架、资料变动和下架记录提交到 [evuios-store](https://github.com/lcy0828/evuios-store)。本仓库的 `crates/evuios-store` 是本地存储库。
- 发布自带应用时先更新应用自己的版号。用 `./scripts/pack_apps.sh 输出目录` 生成已签名的公开应用包，再按[商店发布说明](https://github.com/lcy0828/evuios-store#维护者发布)核对目录。请使用与系统构建相同的 `EVUIOS_SIGNING_KEY_DIR`。
- 正式系统包读取该目录下的 `store/publisher.pub` 固定商店公钥。系统 OTA 和车辆对照表沿用系统官方签名。独立商店索引使用另一把密钥，私钥仅供本地发布使用。

## 改接口

- 接口只在 `crates/evuios-api/src/lib.rs` 登记一次，写明谁能用、需要什么权限。没有登记的接口一律拒绝。
- 改完运行 `cargo run -p evuios-api --example generate`，再到 `sdk/web` 运行 `npm run build`。类型和文档由它们生成，不要手改。
- 新增接口不改 `API_LEVEL`；改变含义或删除才要改。
- 自带应用只能用公开接口。做不到的事，先补接口。

## 改车辆信号

- 可写信号的白名单在 `crates/evuios-vehicle/src/ledger.rs` 和 `qtcar-bridge/evuios_hub_view.cpp` 各有一份，两边一起改，测试会检查是否一致。
- 要改车上的设置，必须先记下原值，能够恢复。
- 改动 `qtcar-bridge` 后，用 `qtcar-bridge/Dockerfile` 里的工具链编译一次。

## 提交前

- 涉及权限、行车限制或车辆信号的改动要有测试。
- 不要提交车架号、位置、IP 地址、密码、签名私钥，也不要提交从车机里提取的文件。
- 不要提交编造的评分、下载量或评价。操作失败要如实提示，读不到的数据要说读不到。

## 不接受的改动

攻击车内网关；绕过驾驶员监控；向服务人员隐瞒车机状态；绕过付费功能。

## 许可

- 你提交的代码按这里的 [LICENSE](LICENSE) 公开；放在 `sdk`、`examples` 和 `crates/evpkg-cli/templates` 里的按 MIT。
- 提交就表示你同意：项目方可以把它放进官方安装包，那里面有带收费会员的 EVUI 投屏；以后也可以换成别的许可证。
- 只提交自己写的，或者许可证允许这样用的代码。GPL 的代码不能放进来，它不允许再加“不能卖”这一条。

## 报告固件兼容性

在车机 root shell 运行 `bash /opt/games/usr/evuios/evuios.sh probe`，它会在当前目录保存报告，不改变车辆设置。请附上屏幕上的结果，并先去掉 IP 地址。另存的那份文件里有车机系统文件的片段，请不要公开，需要时我们会私下要。
