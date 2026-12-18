# jniLibs 暂存目录

本目录只放构建时暂存拷入的 native 库，`.so` 本身不入仓（见 `.gitignore`）。

## 暂存来源

Slint 界面与统一内核的产物（由 `native/ui` 一侧构建产出）：

- `libangelanexus_ui.so` — Slint 界面，NativeActivity 加载
  （清单 meta-data `android.app.lib_name=angelanexus_ui`）
- `libmeow.so` — 统一内核（PIE 可执行文件，界面从 nativeLibraryDir exec 拉起）
- `libc++_shared.so` — 上述两者的 C++ 运行时依赖

构建时在 `native/android` 执行 `assembleDebug` 并给出产物目录，三件 `.so`
即由 `stageNexusNativeLibs` 任务拷到本目录的 `arm64-v8a/` 下：

- Gradle 属性：`-PnexusNativeLibsDir=<产物目录>`
- 或环境变量：`NEXUS_NATIVE_LIBS_DIR=<产物目录>`

两者均未给时暂存任务跳过、不报错，打出的包不含上述 `.so`。
给出了目录但三件不齐时构建直接报错，避免打出路由进 NativeActivity
却加载失败的包。暂存只支持 `arm64-v8a`（产物现状）。

注意：暂存拷入的 `.so` 会留在本目录；之后不带属性构建仍会打包旧暂存件，
要回到无 Slint 界面的包，手动删掉 `arm64-v8a/` 下的 `.so`。

## 启动路由口径

启动器始终只有 Compose 的 `MainActivity` 一个（清单不声明第二个 LAUNCHER）。
`MainActivity` 启动时检查 `nativeLibraryDir`：

- `libangelanexus_ui.so` 与 `libmeow.so` 均存在 → 跳
  `android.app.NativeActivity`（Slint 界面）并 `finish()` 自身；
- 任一不存在 → 走原有 Compose 界面，行为不变。

清单 `application` 上 `android:extractNativeLibs="true"` 是路由与内核
exec 的前提：`.so` 必须解压到 `nativeLibraryDir`，仅留在 APK 内时
既检测不到、也无法 exec 拉起内核。
