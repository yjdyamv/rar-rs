# ADR 0015 · 按功能组织模块和文件

**已采纳** · 2026-12-15，2026-12-17 修订 · [决策目录](README.md) · [原始布局、迁移顺序与修订](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0015-file-organization.md)

## 问题

`common`、`ops` 等名称无法指明职责。同一个格式在读写与恢复代码中还有不同名称，两个 CLI 二进制通过路径重复引入共享源码。目标是让维护者从操作名找到实现和测试，不改变[内部职责](0014-internal-api-experience.md)或[依赖方向](0008-one-way-family-layering.md)。

## 决定

| 范围 | 组织方式 |
| --- | --- |
| `archive` | `facade` 提供角色接口，`session` 管理生命周期，`edit` 实施格式相关变更 |
| `format` | `rar13`、`rar4`、`rar5` 各有读、写、策略入口。跨格式调用放入 `dispatch`，不再叫 `shared` |
| `codec` | 通用算法在 `primitives`，现代编解码器在 `lzss_huff`，历史方案在 `legacy` |
| `recovery` | 先区分卷内记录 `inline` 与外部恢复卷 `volumes`，再按 `rar4`、`rar5` 找实现 |
| `rar-cli` | 隐藏的库模块 `cli` 供各二进制共用，不用 `#[path]` 引入源码。随包发布不代表承诺库 API 稳定 |
| `rar-napi` | 手写 JS 与类型入口保留在包根，Rust 任务按操作划分。不要用生成文件替代手写接口 |
| 测试与脚本 | 库集成测试保留独立目标。检查、发布和本地工具分别在 `scripts/ci/checks`、`scripts/ci/release`、`scripts/dev` |

## 新增文件时

1. 按操作职责拆分，不以行数为指标。允许 `foo.rs` 配合 `foo/`；`mod.rs` 优先用于声明、重导出和本模块类型。同层同名文件应承担相同角色。
2. 文件开头说明模块用途。避免 `utils.rs`、`misc.rs` 等无法说明职责的名字。历史算法版本可以出现在文件名中，不为追求对称合并不同格式的实现。
3. 搬迁时核对测试目标、脚本、工作流、示例和文档链接。不要把纯搬迁与行为变更混在一起。

[布局测试](../../crates/rar/tests/file_layout.rs)检查生产源码开头、禁用名称、容器族入口和 CLI 路径引用。它不判断每个函数是否位于合适的模块。原方案的逐文件迁移表属于当时的计划；请用[架构地图](../ARCHITECTURE.md)查找当前路径。
