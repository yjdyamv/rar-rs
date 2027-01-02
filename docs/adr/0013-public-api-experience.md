# ADR 0013 · 统一公开 API 的调用与错误处理

**已采纳** · 2026-12-15，随 `0.23.0` 实施 · [决策目录](README.md) · [完整设计与评审](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0013-public-api-experience.md)

## 问题

[0006](0006-public-api-convergence.md) 分开了读、写、编辑，但同一任务仍有多种命名。用布尔字段组合覆盖策略会产生矛盾状态，读取需要传提取选项，部分修复结果还需要解析错误文本。公开字段也使增加新选项可能导致下游无法编译。

## 决定

| 调用者要做什么 | 接口约定 |
| --- | --- |
| 先用默认值，再调整策略 | 常用操作提供默认方法和 `*_with`。操作选项用构造器和链式方法，固定值类型可保留字面量。互斥选择用枚举 |
| 定位同名文件 | `Entry<'_>` 借用当前目录，`EntryMetadata` 保存独立信息。按 `EntryId` 操作，不拿名字代替身份 |
| 读取、校验或落盘 | 读取与校验共用 `ReadOptions`。路径、覆盖和保留残片放在 `ExtractOptions` |
| 写入和修改 | `WriterOptions`、`AppendOptions` 描述写入策略。`EditPlan` 描述变更，`EditOptions` 控制执行 |
| 报告进度或取消 | 在选项上注册闭包，`CancelToken` 的副本共享取消状态。不要通过进度回调返回值推断操作结果 |
| 判断修复结果 | 用 `RepairReport` 和 `RepairOutcome` 区分结果。失败按 `ErrorCode` 和结构化上下文处理，不依赖消息文本 |

## 迁移与约束

这次升级修订了 [0002](0002-format-neutral-model-and-api-v2.md) 的增量迁移策略。保留两套选项字段或返回值会使语义继续分叉，因此集中变更并提供[迁移对照](../MIGRATION.md)。旧设计稿中的示意签名不作为现行 API。

- [选项契约](../../crates/rar/tests/option_literals.rs)和 [API 契约](../../crates/rar/tests/api_contract.rs)验证构造方式与行为；[导出项](../public-api.txt)和[公开方法](../public-methods.txt)记录可见接口。
- 修改时同步检查 CLI、Node.js 声明、示例和独立的 `fuzz` 工作区。执行步骤见[测试指南](../testing.md#public-api-snapshots)。

当前完整例子见 [Rust 使用指南](../USAGE.md)。内部状态归属见 [0014](0014-internal-api-experience.md)。
