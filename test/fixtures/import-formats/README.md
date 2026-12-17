# Import-format fixtures（本地转换 18 格式夹具）

AngelaClash 0.2.4 本地转换的 18 种输入格式随迁至 Nexus 控制层，作为导入管线的回归契约：
JS 层先接夹具冒烟（`test/import-formats.test.js`），解析逻辑后续由 Rust config crate
重写时以本目录为金标准（golden fixtures），设计见 `docs/import-pipeline.md`。

## 规矩（公开版铁律）

- 夹具只用通用标识：`*.example.com` 主机、全零式 UUID
  （`00000000-0000-4000-8000-00000000000x`）、口令 `example-password`、
  全 A 占位密钥。**真实订阅、token、私人域名、真实节点一律不得进入本目录。**
- 每格式一文件，`manifest.json` 标期望节点数、协议、关键字段与当前 JS 冒烟基线
  （recognized / detected-no-nodes / unrecognized）。未识别不是失败，是 Rust
  解析器的待补清单；某格式开始能解析时，同一次改动里更新基线。
- 新增/修改夹具后跑隐私扫描（测试内含）并更新 manifest，缺一不算完成。

许可证：GPL-3.0（随仓）。
