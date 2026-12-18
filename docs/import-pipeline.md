# 导入管线设计：本地转换 18 格式并入 Nexus 控制层

状态：设计定版（第一批合并：夹具随迁 + 本文档 + JS 识别冒烟）。
许可证：GPL-3.0（随仓，只做开源）。公开版铁律适用：产物与夹具不含私人账号、
令牌、私人域名、订阅原文；夹具只用通用标识（见
`test/fixtures/import-formats/README.md`）。

来源口径：AngelaClash 0.2.4 本地转换（18 格式真机夹具全过），解析逻辑在该
客户端 `Data.kt` 的 `parseSubscriptionRaw` 一族函数；格式矩阵以
2026-12-16 实查矩阵为准。Nexus 现有控制层入口为
`src/core/import-pipeline.js`（`importSource` / `importConfig` /
`inspectImport`），识别在 `src/core/sniffer.js`，订阅解析在
`src/core/subscription.js`，统一模型在 `src/core/model.js` +
`src/core/unified-config.js`。

## 1. 管线位置：本地转换只做格式，不做分流

```
订阅 URL / 文件 / 粘贴文本
        │
        ▼
① 取源        classifyImportSource + fetchSubscription（限大小/超时/重定向，
        │      URL 不许内嵌凭据）；原文进 sensitive-source 载体，
        │      只留摘要与凭据标记在可枚举模型里
        ▼
② 本地转换    格式识别（第 2 节顺序）→ 解析为统一节点模型（第 3 节）
        │      + diagnostics（未知/未映射字段明示，第 4 节）
        │      ★ 本文档管这一段。只转格式，不改分流、不加组、不选节点
        ▼
③ 覆写脚本    在统一模型之上做分流增强：分组、规则、DNS、链式、地区组、
        │      profile 开关（src/core/profile-customization.js 一族）。
        │      输入是统一模型，输出仍是统一模型；改动必须可列 diff，
        │      不许回头改节点凭据字段
        ▼
④ 内核编译    compileUnifiedConfig → 各内核适配器
               （src/adapters/mihomo|sing-box|xray/compiler.js）
               → 运行时交接（runtimeHandoff）
```

分工铁律（承 AngelaClash 定版口径）：机场订阅本身能用；本地转换 =
其它格式 → 统一节点模型；分流增强归覆写脚本/设置。② 不许偷偷做 ③ 的事
（不发明规则、不改默认组），③ 不许绕过 ② 直接啃原文（否则 18 格式每种
都要在脚本层重写一遍）。

## 2. 格式识别顺序

识别是确定性瀑布：先结构化、后行式、最后 base64 递归。每一步命中即停；
全部不命中 = 明确报 `unsupported subscription format` 并保留原文摘要，
不许静默返回空节点列表冒充成功。

| 序 | 形态 | 判据 | 产出 |
|---|---|---|---|
| 0 | 预处理 | 去 BOM、trim；UTF-8 严格解码（非法字节报错，不用 latin1 兜底）；大小上限在取源层已卡 | 文本 |
| 1 | WireGuard .conf | 同时含 `[Interface]` 与 `[Peer]` | 1 节点 |
| 2 | JSON | 首字符 `{` 或 `[` 且 JSON 解析成功。含 `outbounds` 时分流：条目带 `type`+`server_port` 或顶层 `route` → sing-box；条目带 `protocol`+`settings` 或顶层 `routing` → Xray。无 outbounds 的单节点/MASQUE 账户 JSON 走通用节点 JSON | 节点 + 组（selector/urltest 只进组，不算节点；direct/block/freedom/blackhole/dns 不算节点） |
| 3 | Clash/mihomo YAML | 含顶层 `proxies:`；或 YAML 节点列表（`- name:` + `type:`）；或单节点 YAML（顶层 name/type/server/port）。`rule-providers:` 一并提取 | 节点（全字段透传，见第 4 节）+ 组/规则段进统一配置 |
| 4 | 分享链接（逐行，可混排） | 行首 scheme ∈ `ss ssr vmess vless trojan hysteria hysteria2 hy2 tuic anytls socks socks5 http https wireguard` | 每行 1 节点；坏行进 diagnostics，不拖垮整批 |
| 5 | 客户端节点行 | 先 Quantumult X（`type=host:port, k=v, …, tag=name`，正则先行），后 Surge/Loon（`Name = type, host, port, k=v/位置参数`）。Surge 与 Loon 同形、同一解析器，格式标签由特征键判定（如 Loon 的 `tls-name`、Surge 的 `encrypt-method`），判定不了就标 `surge-loon-line`，不许硬猜 | 每行 1 节点 |
| 6 | base64 整包 | 仅当文本不含 `://` 且不含 ` = ` 时才尝试（AngelaClash 教训：分享链接/节点行做 base64 解码能"成功"解出垃圾并丢节点）。解码后从第 1 步重跑，递归深度上限 1（base64 里再套 base64 不认，报明示错误） | 同内层 |
| 7 | 未知 | 以上皆否 | 明示错误 + 原文摘要；UI 给出"未识别格式"而非空列表 |

歧义裁决：

- **http/https 节点链接 vs 订阅 URL**：现 JS `classifyImportSource` 把
  `https://…` 一律当订阅 URL 去抓。定版规则：显式来源类型（file/text）
  优先；裸 URL 带 userinfo 或 fragment（如夹具 `11-http.txt`）判节点
  链接；无 userinfo、无 fragment 的裸 URL 判订阅地址。抓回来的正文
  再走本瀑布，正文里出现 http 节点行按第 4 步处理。
- **别名归一**：`hy2→hysteria2`、`socks→socks5`、`ss/shadowsocks→
  shadowsocks`（现 JS 对 Clash YAML 保留 `ss` 未归一，属待修项，见
  第 7 节）、`encrypt-method/method→cipher`、`peer/sni/tls-host/
  tls-name→tls.serverName`。
- **JSON 是 YAML 子集**：先 JSON 后 YAML，避免 YAML 解析器把 JSON
  数字/布尔悄悄改型。
- **Quantumult X vmess 的 uuid 在 `password=` 字段**、Loon tuic 的
  uuid 在 `username=` 字段：按源格式语义映射，不按字段名字面映射。

## 3. 统一节点模型

以现 `src/core/model.js` `normalizeNode` 为骨架补齐协议专有字段。
字段分三层：通用层（所有协议）、传输/TLS 层、协议专有层（`extras`）。

| 字段 | 说明 |
|---|---|
| `id` / `name` / `kind` | id 稳定唯一（不拿 name 当 id 的唯一依据，同名节点靠指纹区分）；name 原样保留（含 emoji，见第 5 节） |
| `protocol` | 归一后协议名：`shadowsocks ssr vmess vless trojan hysteria hysteria2 tuic anytls socks5 http wireguard snell masque` |
| `endpoint.server` / `endpoint.port` | 主机与端口；IPv6 主机去方括号存裸地址 |
| `auth.uuid` / `auth.username` / `auth.password` / `auth.alterId` / `auth.flow` | 凭据。uuid 必须源里明示，禁止拿 id/tag/name 冒充（现模型已有此规矩） |
| `cipher` | ss/ssr/vmess 加密方法 |
| `tls.enabled` / `tls.serverName` / `tls.insecure` / `tls.alpn[]` / `tls.fingerprint` / `tls.reality{publicKey,shortId,spiderX}` | `insecure` 只能源里明示为真才置真，缺省不许放宽校验 |
| `transport.type` / `transport.path` / `transport.host` / `transport.serviceName` / `transport.headers` | ws/grpc/h2/xhttp 等；tcp 为缺省可省 |
| `udp` | 三态：true/false/null（源里没说就是 null，不替源做主） |
| `extras.*` | 协议专有：ssr 的 `protocol/protocolParam/obfs/obfsParam`；hysteria 的 `upMbps/downMbps/obfs/obfsPassword/authStr`；hysteria2 的 `obfs/obfsPassword`；tuic 的 `congestionController/reduceRtt/disableSni`；wireguard 的 `privateKey/publicKey/preSharedKey/ip/ipv6/mtu`；snell 的 `psk/version`；anytls 的填充参数等 |
| `source.format` / `source.digest` | 来源格式与原文摘要；原文只进 sensitive-source 载体，不进可枚举模型、不进日志 |
| `extensions` | 未映射字段的保真存放处（第 4 节） |

校验：server 非空、port 为 1–65535 整数、协议必填凭据齐全
（如 vmess/vless/tuic 须 uuid、trojan/hysteria2/anytls 须 password）。
校验不过的节点不进模型，进 diagnostics 并写明原因；整批全坏才整批报错。

## 4. 未知字段：明示，不静默丢

三档处置，档档有痕：

1. **已映射**：进统一模型对应字段。
2. **已知但统一模型暂无对应**（如某格式的冷门开关）：原样进节点
   `extensions`（带源字段路径），导出同格式时回写；跨格式导出时
   列入丢失报告（第 6 节）。
3. **完全未知**：进 `diagnostics[]`，条目含节点名、字段名、源格式、
   处置（preserved/dropped+原因）。UI/导入报告必须能看到条数与明细，
   导入成功提示里带一句"N 个字段未识别，已保留/已丢弃"。

红线：

- Clash YAML 全字段透传是既有能力（AngelaClash 靠 raw 块、Nexus 靠
  结构化保留），迁移后不得退化为"只留认识的字段"。夹具
  `18-clash.yaml` 故意埋了 `x-example-unknown-field` 守这条。
- 未知键不许盲目赋值进节点对象：`__proto__`/`constructor` 等保护键
  与凭据字段同等对待（现 `subscription.js` 分享链接解析已有保护集，
  Rust 解析器照此口径）。
- diagnostics 与日志里凭据值一律脱敏，只留字段名不留值。

## 5. emoji 节点名与 UTF-8 规矩

机场节点名普遍带国旗 emoji 与中文，全链路 UTF-8：

- 取源按 UTF-8 严格解码；分享链接 fragment 百分号解码一次（不二次
  解码，`%2520` 不许变空格）；vmess 的 `ps`、YAML 引号串、JSON 字符串
  原样进 `name`。
- 不做 NFC/NFD 归一化改写显示名（区域指示符国旗、ZWJ 序列、变体
  选择符原样保留）；比较/去重用指纹（协议+endpoint+凭据），不靠
  name 字符串相等。
- 长度限制按码点计，不按字节截断；截断展示是 UI 的事，模型里全量保留。
- 导出 YAML/JSON 时 emoji 直接输出 UTF-8，不转 `\uXXXX` 逃逸
  （JSON 导出同理），保证用户在目标客户端看到同名。
- 夹具 `03-vmess.txt`（ps 带 🇯🇵）与 `18-clash.yaml`（name 带 🇯🇵）
  是这条的回归哨兵。

## 6. 多格式导出评估

导入 18 格式 ≠ 导出 18 格式。导出按"已有适配器 → 节点行序列化 →
全配置等价"三档评估：

| 目标 | 现状 | 评估 |
|---|---|---|
| mihomo YAML | 已有 `src/adapters/mihomo/compiler.js` | 主导出面；夹具节点应能全量编译，作回归基线 |
| sing-box JSON | 已有 `src/adapters/sing-box/compiler.js` | 可直接做导出；与夹具 `13-sing-box.json` 做往返（round-trip）对拍，字段丢失进报告 |
| Xray JSON | 已有 `src/adapters/xray/compiler.js` | 同上，与 `14-xray.json` 对拍；注意 Xray 不支持的协议（hysteria2/tuic/anytls/ssr）必须明示剔除清单，不许静默少节点 |
| Surge / Loon 节点行 | 无 | 可做**节点级**序列化（行格式简单），但协议覆盖参差（reality/tuic/anytls/wireguard 各家支持不一）、组与规则不可移植。定位：分享/迁移单节点，不承诺全配置等价 |
| Quantumult X 节点行 | 无 | 同上；vmess uuid 写回 `password=` 等源语义要对称处理 |

结论：P1 先把 sing-box/Xray 导出往返对拍做进回归（适配器现成）；
P2 再做 surge/loon/quanx 节点行导出，且必须带丢失报告（哪些节点/
字段导不出、为什么）。任何导出都不许出现"导出了但少了节点且没人
知道"。

## 7. 现状冒烟与待补清单（2026-12-17 迁移时实测）

夹具在 `test/fixtures/import-formats/`（18 文件 + `manifest.json`），
回归在 `test/import-formats.test.js`，用现 JS 管线 `importConfig`
逐格式冒烟，结果钉在 manifest 的 `jsSmokeBaseline`：

- **已识别且节点数对（9）**：base64、vmess、vless、trojan、
  hysteria2、tuic、anytls、sing-box、clashyaml。
- **已识别但 0 节点（1）**：xray——`sniffer.js` 能判 xray，但节点
  提取按 `type` 键过滤，Xray 条目用 `protocol` 键，被全过滤。
- **未识别（8）**：ssr、hysteria（v1）、socks5、http、wireguard、
  surge、quantumultx、loon——现 `SHARE_PROTOCOLS` 与结构化提取
  都不覆盖，`importConfig` 抛 `unsupported subscription format`。

未识别不算失败，是 Rust 解析器的待补清单；但基线被测试钉住：
已识别格式退化会红，未识别格式开始能解析而没更新 manifest 也会红。
另两个已登记的 JS 层待修项：http 节点链接与订阅 URL 的歧义
（第 2 节裁决尚未落地）、Clash YAML 的 `ss` 协议名未归一为
`shadowsocks`。

## 8. Rust config crate 重写路径

解析逻辑后续由 Rust config crate 重写（统一内核方向的一部分），
JS 层先接夹具回归、继续管编排：

- **crate 边界**：纯解析，无网络、无文件系统。输入 UTF-8 文本
  （+ 可选来源提示），输出统一节点模型 JSON + diagnostics。
  取源、覆写脚本、内核编译、sensitive-source 载体留在 JS 控制层。
- **契约**：本目录夹具 + manifest 是金标准。Rust 解析器对 18 夹具
  必须全过（节点数、协议、关键字段、未知字段处置），再谈新格式。
  夹具只增不改语义；改期望必须同步改本文档与 manifest 基线。
- **健壮性**：解析器面对的是不可信输入（任意订阅正文），须限输入
  大小、JSON/YAML 嵌套深度、base64 解码膨胀；YAML 别名展开设上限；
  模糊测试（fuzz）以夹具为种子语料。解析失败是数据错误，不是崩溃：
  一律以 diagnostics/错误值返回，不 panic 穿过 FFI/WASM 边界。
- **迁移顺序**：先补未识别 8 格式 + xray 提取（JS 冒烟基线逐个
  翻绿），再把已识别 9 格式的解析切到 Rust 并对拍 JS 旧结果，
  最后 JS 侧只留编排。切换期双跑对拍，差异进 diagnostics 报告，
  不许悄悄换口径。
- **隐私**：crate 不打日志、不落盘；凭据只在返回值里流向控制层
  的 sensitive-source 载体。夹具与测试数据继续只用通用标识。

## 9. 验收口径

1. 18 夹具文件 + manifest 齐全，隐私扫描（通用主机/UUID/无凭据标记）
   在回归测试内自动执行。
2. `node --test test/import-formats.test.js` 绿；全仓 `npm test`
   不因本批改动新增失败。
3. Rust 解析器已交付（2026-12-17，`native/kernel/crates/nexus-import`）：
   18 夹具全 recognized、节点数/协议/未知字段处置对拍通过
   （`cargo test -p nexus-import` 5 测试绿）；JS 冒烟基线
   （manifest `jsSmokeBaseline`）保留作 JS 层回归钉，Rust 侧以
   夹具集成测试为金标准。界面导入已接此解析器；JS 控制层切换
   待双跑对拍后另行。
