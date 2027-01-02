# ADR 0004 · 用一张版本表选择编解码器

**已采纳** · 2026-09-05，取代 [0003](0003-breaking-release-scope.md) 的决定 2 · [决策目录](README.md) · [原始记录](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0004-single-archive-version-table.md)

## 决定

写入时只指定 `WriterOptions::compression(ArchiveVersion)`。由版本推导容器族和编解码器，不再让调用者独立组合 `ArchiveFormat` 与 `CompressionVersion`。这样不会出现以 RAR4 头写入 RAR7 成员的无效配置。

| `ArchiveVersion` | 容器 | 编解码器 | 可以直接创建 |
| --- | --- | --- | --- |
| `V14` | RAR 1.3/1.4 | RAR13 | 是 |
| `V15` | RAR 1.5–4.x | RAR15 | 是 |
| `V20`、`V26` | RAR 1.5–4.x | RAR20 | 仅 `V20` |
| `V29`、`V36` | RAR 1.5–4.x | RAR29 | 仅 `V29` |
| `V50` | RAR5 | RAR5 | 是，默认 |
| `V70` | RAR5 | RAR7 | 是 |

## 后果

- 读取时保留成员实际声明的版本。`EntryMetadata::version()` 和 `ArchiveReader::container_version()` 回答不同问题，尤其不能凭单个 STORE 成员反推整个容器。
- `family()`、`codec()` 和 `is_writable()` 分别查询容器、编解码器和创建能力。创建时拒绝只读版本；编辑已有旧格式时，重编码可写出对应的基础版本。
- `V15`、`V20` 和 `V14` 写入在第一次决策后分批加入。能够创建不等于支持追加、改写或恢复。

依据：[版本表实现](../../crates/rar/src/version.rs) · [格式能力矩阵](../CAPABILITIES.md)。
