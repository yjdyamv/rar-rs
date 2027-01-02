# ADR 0003 · 集中安排破坏性变更

**已采纳，部分被取代** · 2026-09 · [决策目录](README.md) · [原始调用清单与决定](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0003-breaking-release-scope.md)

## 问题

读、写、编辑入口已经能覆盖生产调用，但包名、兼容别名和底层实现仍会让使用者依赖旧接口。逐项发布会让同一批调用者反复迁移。

## 决定与修订

| 当时的决定 | 最终处理 |
| --- | --- |
| 1. 库包从 `rar5` 改为 `rar-rs` | Rust 导入改为 `rar_rs`。内部的 `format::rar5` 仍指格式，不随包改名 |
| 2. 把容器和成员编解码版本设为两个选择项 | [0004](0004-single-archive-version-table.md) 改为一张版本表，由版本推导容器族 |
| 3. 用 `raw` 特性控制底层模块的可见性 | [0007](0007-raw-feature-retired.md) 移除 `raw` 和旧别名，仅通过 `wire` 提供选定类型与函数 |
| 4. 在使用方迁移后移除兼容入口 | [0006](0006-public-api-convergence.md) 完成迁移，`RarArchive` 不再公开 |

## 验收

先盘点 CLI、Node 绑定、示例、测试和模糊测试中的真实使用方。迁移一个职责后，分别验证下游编译、归档内容和公开路径；不能为保留旧测试而永久开放内部模块。旧版用法与现行调用见[迁移说明](../MIGRATION.md)。
