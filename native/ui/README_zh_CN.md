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

- **未接内核 / 控制接口**：连接按钮、代理列表、延迟读数均为界面骨架与
  示例数据，回调只记状态变化（`src/lib.rs`），不驱动真实代理。
- **订阅导入未接管线**：导入入口与回调已就位，链接不落盘、不写日志；
  真导入（拉取、本地转换、入库）待控制层接线。
- **托管脚本 / 本地转换开关只维护本地状态**，尚未与内核的脚本引擎、
  导入管线联动，重启不持久化。
- **主题选择不持久化**，重启回默认猴 · 橄榄。
- **Android APK 未在本变更中重打包实测**：原型阶段已验证 Slint +
  femtovg 在真机可开（Skia 符号垫片在 `src/lib.rs`，勿删）；
  本目录迁入后只做主机侧 `cargo check`，真机验收待合并后整包验证。
- 桌面后端未包含：当前依赖只带 Android activity 后端，桌面运行需
  另加 winit 后端 feature。
