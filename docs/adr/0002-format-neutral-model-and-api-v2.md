# ADR 0002 · 格式中立的目录模型与角色接口

**已采纳** · 2026-09-05 · [决策目录](README.md) · [原始记录](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0002-format-neutral-model-and-api-v2.md)

## 问题

旧格式和公开接口都依赖 RAR5 头模块中的共享类型。修改一种格式会牵动其他格式，调用者还要了解一个对象当前能否读、写或修改。归档允许重名，文件名本身也不足以标识一次操作的对象。

## 决定

| 责任 | 归属 |
| --- | --- |
| 各格式共用的成员与数据分片 | 私有 [model](../../crates/rar/src/model/)，不依赖归档会话或具体格式实现 |
| 盘面块、头部解析与序列化 | 各自的格式模块。共享目录模型不意味着合并两种头格式 |
| 读取、创建和结构性编辑 | `ArchiveReader`、`ArchiveWriter`、`ArchiveEditor` 三种入口，分别约束可执行的操作 |
| 成员身份 | `EntryId` 属于产生它的目录代次。名称用于查询，偏移量不能充当稳定身份 |
| 参数 | 由领域类型与选项构造器验证，不把未经约束的底层字段直接当成用户接口 |

## 迁移与后果

先迁移 `FileHeader` 和 `DataChunk`，保留当时的重导出以验证读写字节没有变化，再逐步迁移 CLI、绑定和测试。原方案没有把会话改成公开的泛型状态机，也没有采用全部拟议的选项类型。

旧的 `rar50` 别名和过渡门面已移除。当前公开借用视图是 `Entry<'_>`。后续见[角色接口](0006-public-api-convergence.md)、[低层接口](0007-raw-feature-retired.md)和[依赖方向](0008-one-way-family-layering.md)。
