# AngelaNexus 定版界面（Slint）

[English](README.md) | 简体中文

全 Rust 界面层，Slint 实现。定版形态：

- 四页 + 底栏：**首页 / 代理 / 订阅 / 设置**
- 十二生肖深色主题，只深色、无水印，默认**猴 · 橄榄**
- 舵轮图标：`assets/icon.svg`（源图），`res/drawable/ic_launcher.xml` 为矢量启动图标
- 订阅页：粘贴订阅内容 / 分享链接 / 节点行（多行）经本地转换
  解析器（`nexus-import`）导入；裸订阅 URL 明示未接抓取，
  请粘贴内容，不假装成功
- 代理页是真实导入节点列表（无示例数据）；暂无节点时明示请先导入
- **托管脚本**与**本地转换**各是各的独立开关页，互不影响：
  托管脚本管覆写与分流，本地转换管把其它格式转成 App 可用格式。
  两个开关都已真接管线并持久化（见下）
- 设置页：主题选择（十二生肖网格点选）、托管脚本、本地转换、关于

## 结构

```
native/ui/
├── Cargo.toml          # 包 angelanexus-ui，cdylib + rlib
├── build.rs            # slint-build 编译 ui/main.slint
├── src/lib.rs          # 入口、导入/连接管线与持久化
├── src/control.rs      # 内核进程 + 回环 REST 控制接口
├── ui/main.slint       # 四页 + 子页 + 主题
├── assets/icon.svg     # 舵轮图标源图
├── res/                # Android 启动图标
└── AndroidManifest.xml # 独立界面原型清单（切勿直接合并进 native/android，见下）
```

## 构建

主机侧检查（验证 Slint 编译与 Rust 挂接）：

```sh
cd native/ui
cargo check
```

Android（arm64）动态库：

```sh
rustup target add aarch64-linux-android
# 需 Android NDK，并配置 linker（.cargo/config.toml 或环境变量）
cargo build --release --target aarch64-linux-android
```

产物 `libangelanexus_ui.so` 以 `android.app.NativeActivity` 方式加载，
`android_main` 在 `src/lib.rs`。切勿把本目录的 `AndroidManifest.xml`
直接合并进 `native/android`：那边的 Gradle 应用尚未打包
`libangelanexus_ui.so`，直接合并会多出一个打不开的启动器。正式集成须先把
`.so` 打进 APK 并把既有启动器路由到 `NativeActivity`，再删除本目录清单的
LAUNCHER 声明。

离线构建：依赖为 `slint` / `slint-build` 1.19、`serde` /
`serde_json` 与仓内 path 依赖 `nexus-import` / `nexus-script`。无网环境先在有网机器
`cargo vendor` 生成 vendor 目录，再按其输出写 `.cargo/config.toml`
指向本地源，之后 `cargo check --offline`。

## 已接行为

- **导入**：粘贴内容经 `nexus_import::parse_subscription` 解析，
  结果行明示格式、节点数与 diagnostics 条数；失败明示原因且不
  覆盖已有节点。节点持久化到应用私有目录 `nodes.json`（含凭据，
  只存本机、绝不写日志），重启自动恢复。
- **本地转换关**：只接受 Clash YAML（`clashyaml`），其它格式
  明示拒绝、未导入。
- **托管脚本开**：连接前对生成配置跑
  `nexus_script::ScriptEngine::run_managed_yaml`；失败明示且不
  连接，绝不回落未变换配置。变换后控制面（混合端口、回环绑定、
  external-controller、secret）钉回本机口径，探活与选节点不受影响。
- **连接**：有导入节点时以 `nexus_import::to_mihomo_config` 生成
  的真实配置拉起内核（fail-closed：无 DIRECT、`MATCH,Proxy`）；
  手动选中节点经回环控制接口 `PUT /proxies/Proxy` 生效，未手动
  选则走自动优选（url-test）。无节点时用合成回环节点配置并在
  状态行明示。任何失败都置回未连接——不闪退、不回落直连。
- **持久化**：托管脚本/本地转换开关、主题选择、手动选中节点
  持久化到应用私有目录 `settings.json`，重启恢复。

## 未验项（如实清单）

- **订阅 URL 抓取未接**：粘贴裸 http(s) 订阅 URL 会明示
  「URL 抓取未接，请粘贴订阅内容」，不假装导入。请粘贴订阅
  内容、分享链接或节点行。
- **不显示延迟读数**：代理列表只显示协议与服务器:端口，
  未实测的数字一律不显示。
- **里程碑试用 APK**：`build-android-apk.sh` 为 aarch64-linux-android
  构建内核与界面，两个 `.so` 一起打进 NativeActivity APK（试用包名
  `app.angelanexus.milestone1`，minSdk 28，版本 0.2.0 /
  versionCode 2；Skia 符号垫片在 `src/lib.rs`，勿删）。
  `native/android` 的 Gradle 应用尚未打包这两个库（其 libXray/
  libbox AAR 亦缺），那边的启动器路由仍待接。主机侧合成节点回环
  实证：`native/scripts/milestone1-loopback.py`。**真实节点导入、
  托管脚本变换与选节点尚未真机实测**；主机侧 `cargo check` 与
  单元测试覆盖接线逻辑。
- 桌面后端未包含：当前依赖只带 Android activity 后端，桌面运行需
  另加 winit 后端 feature。
