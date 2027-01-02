# 格式能力矩阵

新建默认用 **RAR5**。需要 RAR7 的字典或距离表时选 `V70`，与旧软件交换文件时再选旧格式。RAR7 仍用 RAR5 容器。以下是 [Rust 接口](USAGE.md) 的能力，组合限制见下文；[CLI](CLI.md) 可以通过重建实现部分额外操作。

## 读取与创建

| 容器 | 可读成员 | 可选写入版本 | `rar a` | 加密 |
| --- | --- | --- | --- | --- |
| RAR 1.3/1.4 | V14 | V14 | `-ma13`、`-ma14` | 仅数据 |
| RAR 1.5–4.x（RAR4） | V15、V20、V26、V29、V36 | V15、V20、V29 | `-ma15`、`-ma2`、`-ma4` | 数据，可加密头 |
| RAR5/7 | V50、V70 | V50、V70 | `-ma5`、`-ma7` | 数据，可加密头 |

三族均可列举、读取、校验、解压，均可写 STORE、压缩、固实与分卷。RAR 1.3–4.x 写入时，单个成员原始大小不能超过 `u32::MAX` 字节。快速打开（QO）和 BLAKE2sp 仅 RAR5/7 可写。

[版本表](../crates/rar/src/version.rs) 区分容器 `ArchiveFamily` 与成员版本 `ArchiveVersion`。V26、V36 分别用 V20、V29 解码器；不能指定它们创建新档，不等于禁止编辑所在容器。

## 追加与编辑

**RAR 1.3/1.4 不支持追加、编辑或锁定**，只能在创建时、首个成员之前设置归档注释。以下针对未锁定的完整归档。

| 操作 | RAR4 | RAR5/7 |
| --- | --- | --- |
| 追加、删除、改名 | 支持。固实档追加或部分删除可能重压，分卷追加或部分删除需重建整套 | 支持。可重建分卷，删除影响固实链时重压该链 |
| 设置归档注释 | 可在创建时设置。存在主头内嵌注释或早于 V29 的压缩成员时拒绝后改 | 在 `finish()` 后用 `EditPlan::set_comment`，不能在 `ArchiveWriter` 上预设 |
| 设置成员注释 | 支持 | 不支持 |
| 原位替换、版本标记 | 不支持。名称中的 `;N` 不是版本字段 | 仅单卷。不能原位替换目录、重定向项 |
| 设置或清除归档来源 | 不支持 | 单卷和分卷均支持 |
| `ArchiveEditor::lock` | 支持，分卷只改首卷主头 | 仅单卷 |

- 删除全部成员会移除归档。分卷自解压档不能追加，RAR4 分卷自解压档也不能整套重打。
- RAR5/7 同一计划不能对替换项或待重压固实链中的成员再改名或设置版本。加密成员替换默认逐个核对密码。硬链接或副本的目标必须能唯一解析，不能只删除仍被引用的目标。

## 修复、补卷与重建

| 需求 | 接口 | 前提与限制 |
| --- | --- | --- |
| 修复数据 | `repair_archive` | 需要卷内恢复记录（RR）。RAR4 可按百分比或扇区数设置，RAR5/7 按百分比。 |
| 补回缺卷 | `rebuild_missing_volumes` | 需要足够的匹配 `.rev`。生成旧格式恢复卷要求可读的卷尾和合适的卷长，见 [CLI 限制](CLI.md#volumes-and-recovery)。 |
| 尽量抢救 | `reconstruct_archive` | 不依赖 RR 或 `.rev`。另写新档，可能丢失损坏成员。旧格式重写为 RAR4 STORE，RAR5/7 优先原样复制文件块。 |

RAR 1.3/1.4 不支持 RR 或 `.rev`。只有无前缀、头部未加密的 RAR5/7 单卷才尝试原样复制。没有密码时，保留加密块不代表明文已验证。退回 STORE 时不保留原属性和时间戳；有加密头或加密成员则拒绝重写。

## 回归用例

[早期格式](../crates/rar/tests/rar13_create.rs) · [RAR4](../crates/rar/tests/rar4_create.rs) · [RAR5](../crates/rar/tests/rar5_roundtrip.rs) · [RAR7](../crates/rar/tests/streaming_edge_cases.rs) · [编辑](../crates/rar/tests/archive_editor.rs) · [补卷](../crates/rar/tests/rar4_rev3.rs) · [抢救](../crates/rar/tests/reconstruct.rs)
