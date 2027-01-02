# ADR 0006 · 公开接口按读、写和编辑分工

**已采纳** · 2026-09-12，2026-09-17 修订 · [决策目录](README.md) · [原始记录](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0006-public-api-convergence.md)

## 决定

旧的 `RarArchive` 同时暴露读写能力，调用者很难辨认操作当前是否有效。完成[角色拆分](0002-format-neutral-model-and-api-v2.md)后，公开接口只提供与当前任务对应的操作，不再把内部会话作为另一套可选入口。

| 入口 | 责任 |
| --- | --- |
| `ArchiveReader` | 目录、注释、读取、校验和提取 |
| `ArchiveWriter`、`WriterOptions` | 创建与追加，显式 `finish()` 处理收尾错误 |
| `ArchiveEditor`、`EditPlan` | 用当前目录的成员 ID 构造修改计划并提交 |

## 修订与迁移

最初保留 `rar_rs::archive::RarArchive` 供兼容性测试使用，后来把剩余集成测试迁到角色接口，关闭这条路径。`CreateOptions` 也不再是公开构造入口。内部仍需调用的类型不使用全局弃用警告，否则大量豁免会掩盖真正的外部兼容问题。

CLI、绑定、示例和模糊测试都使用相同的角色划分。后续的选项、取消和报告约定见 [0013](0013-public-api-experience.md)。真实调用示例见 [Rust 指南](../USAGE.md)。
