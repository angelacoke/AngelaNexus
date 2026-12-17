# AngelaNexus 定版界面（Slint）

[English](README.md) | 简体中文

全 Rust 界面层，Slint 实现。定版形态：

- 四页 + 底栏：**首页 / 代理 / 订阅 / 设置**
- 十二生肖深色主题，只深色、无水印，默认**猴 · 橄榄**
- 舵轮图标：`assets/icon.svg`（源图），`res/drawable/ic_launcher.xml` 为矢量启动图标
- 订阅页：订阅导入入口（粘贴链接）
- **托管脚本**与**本地转换**各是各的独立开关页，互不影响：
  托管脚本管覆写与分流，本地转换管把其它格式转成 App 可用格式
- 设置页：主题选择（十二生肖网格点选）、托管脚本、本地转换、关于

## 结构

```
native/ui/
├── Cargo.toml          # 包 angelanexus-ui，cdylib + rlib
├── build.rs            # slint-build 编译 ui/main.slint
├── src/lib.rs          # 入口与回调挂接（骨架：只记状态）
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

离线构建：依赖只有 `slint` / `slint-build` 1.19。无网环境先在有网机器
`cargo vendor` 生成 vendor 目录，再按其输出写 `.cargo/config.toml`
指向本地源，之后 `cargo check --offline`。

## 未验项（如实清单）

- **连接按钮已接内核控制接口（第一里程碑）**：`src/control.rs` 拉起
  APK 内的统一内核（`lib/arm64-v8a/libmeow.so`，meow-app minimal PIE），
  把合成回环节点配置（无真实订阅、代理组无 DIRECT）写进应用私有目录，
  经回环 REST 控制接口 `/version` 探活；任何失败都置回未连接并在状态行
  说明——fail-closed、不闪退、不回落直连。代理列表与延迟读数仍为示例数据。
- **订阅导入未接管线**：导入入口与回调已就位，链接不落盘、不写日志；
  真导入（拉取、本地转换、入库）待控制层接线。
- **托管脚本 / 本地转换开关只维护本地状态**，尚未与内核的脚本引擎、
  导入管线联动，重启不持久化。
- **主题选择不持久化**，重启回默认猴 · 橄榄。
- **第一里程碑试用 APK**：`build-android-apk.sh` 为 aarch64-linux-android
  构建内核与界面，两个 `.so` 一起打进 NativeActivity APK（试用包名
  `app.angelanexus.milestone1`，minSdk 28；Skia 符号垫片在 `src/lib.rs`，
  勿删）。`native/android` 的 Gradle 应用尚未打包这两个库（其 libXray/
  libbox AAR 亦缺），那边的启动器路由仍待接。主机侧合成节点回环实证：
  `native/scripts/milestone1-loopback.py`。**尚未真机实测。**
- 桌面后端未包含：当前依赖只带 Android activity 后端，桌面运行需
  另加 winit 后端 feature。
