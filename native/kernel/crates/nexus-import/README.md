# nexus-import

Nexus 本地转换导入解析器（GPL-3.0-only）：18 格式订阅/节点文本 →
统一节点模型（mihomo 风格 proxy map），纯解析、无网络、无文件、不打日志。

口径正本：`docs/import-pipeline.md`。金标准夹具：
`test/fixtures/import-formats/`（18 文件 + manifest），集成测试逐格式
核节点数/协议；未知字段明示进 diagnostics 并保留在 `extensions`，
坏行不拖垮整批，全部不命中明示错误不返回空成功。

API：`parse_subscription(text) -> Result<ImportResult, ImportError>`；
`to_mihomo_config(nodes, mixed_port, controller_port, secret)` 生成
fail-closed 内核配置（无 DIRECT，MATCH 指 Proxy，自动优选 url-test）。
