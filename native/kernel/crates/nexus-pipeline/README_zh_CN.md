# nexus-pipeline — 导入管线影子模式

[English](README.md) | 简体中文

把两个 Nexus 自有引擎接进导入管线，**不切换任何生产路径**
（合并第三批）：

1. **托管脚本**（`nexus-script`）：开启时用内置覆写脚本变换导入的
   配置。失败即 fail-closed 中止，绝不静默拿变换前配置顶替。
2. **规则匹配影子对拍**（`nexus-rule-match` 对旧 `meow-rules`）：
   变换后配置的 `rules:` 行同时装进两个引擎，调用方给的探针集
   双边分类。不一致逐条报告（两边规则序号与目标）；Nexus 的判定
   还不参与路由。

整集回退明示：Nexus 引擎以 `Unsupported` 拒绝整集（RULE-SET
provider 未供给、逻辑规则内嵌 RULE-SET、regexp2 独有构造等）时
报告写明，旧引擎继续权威；畸形规则集报 `Invalid`。
`ShadowReport::gate_passed()` 是切换门：引擎装载成功且零不一致。

## Android 构建

`rquickjs-sys` 没有 Android 预置绑定，`nexus-script` 只对
`target_os = "android"` 开 rquickjs 的 `bindgen` 特性。
2026-12-17 实测通过：
`cargo +stable build -p nexus-pipeline --target aarch64-linux-android --release`
（NDK 28 clang 作 linker/CC、设 `LIBCLANG_PATH`、
`BINDGEN_EXTRA_CLANG_ARGS="--sysroot=<ndk>/sysroot --target=aarch64-linux-android28"`）。
主机构建用预置绑定，不需要 libclang。

## 未接线 / 未验

- 还没有生产调用方：JS 控制层与 Android 应用未调用影子模式；
  热路径仍只用 `meow-rules` 路由。
- RULE-SET provider 载荷与 geo 数据由宿主经 `LoadOptions` 供给；
  托管脚本自带的 RULE-SET 引用在宿主供给前报整集回退——这是
  设计口径，报告里看得见。
- Android 只交叉编译，未真机运行。
