# RAR 格式能力矩阵

最后核对：2027-01-01 @ `ff22c342`

范围是 Rust 库的 `ArchiveReader`、`ArchiveWriter`、`ArchiveEditor` 和恢复函数。表中列的是各项操作的支持范围，不保证任意组合，也不代表历史版 WinRAR 能写出或读取同样的组合。调用示例见[库用法](USAGE.md)。

## 读取与创建

[版本表](../crates/rar/src/version.rs)中的 `ArchiveFamily` 表示容器，`ArchiveVersion` 表示成员的压缩版本。RAR7（V70）仍用 RAR5 容器。三种容器都能列举、读取、校验和解压；创建都支持存储（STORE）、压缩、固实和分卷。

| 容器 | 可读成员版本 | 可选创建版本 | 创建时加密 | 代表性回归 |
| --- | --- | --- | --- | --- |
| RAR 1.3/1.4（`RE~^`） | V14 | V14 | 仅成员数据 | [rar13_multivolume_solid_and_encrypted_roundtrip](../crates/rar/tests/rar13_create.rs) |
| RAR 1.5–4.x（下称 RAR4） | V15、V20、V26、V29、V36 | V15、V20、V29 | 成员数据或连同头部加密 | [old_format_password_roundtrip_at_every_level](../crates/rar/tests/edit.rs)、[create_rar4_header_encrypted_roundtrip](../crates/rar/tests/rar4_create.rs) |
| RAR5 / RAR7（下称 RAR5） | V50、V70 | V50（默认）、V70 | 成员数据或连同头部加密 | [header_encrypted_volumes_roundtrip_a_member_wider_than_a_size_tier](../crates/rar/tests/archive_writer.rs)、[v70_forced_headers_and_roundtrip](../crates/rar/tests/streaming_edge_cases.rs) |

- V26、V36 分别用 V20、V29 的解码器。只读指不能选它们创建，不是整个容器禁止编辑。见 [read_only_versions_are_rejected_on_the_writer](../crates/rar/src/archive/facade/writer.rs)。
- [RAR 1.3/1.4](../crates/rar/src/format/rar13/policy.rs) 和 [RAR4](../crates/rar/src/format/rar4/policy.rs) 写入时单个成员的原始大小不能超过 `u32::MAX` 字节；快速打开记录（QO）和 BLAKE2sp 校验仅 RAR5 可写。见 [combined_solid_quickopen_blake2_recovery_password_roundtrip](../crates/rar/tests/rar5_roundtrip.rs)。

## 追加与编辑

RAR 1.3/1.4 只能在创建时、首个成员前设置归档注释；不支持[追加](../crates/rar/src/archive/session/open.rs)、[编辑或锁定](../crates/rar/src/archive/facade/editor.rs)。见 [rar13_append_is_rejected](../crates/rar/tests/rar13_create.rs)。下表针对未锁定的归档，分卷按完整卷集操作。

| 操作 | RAR4 | RAR5 | 代表性回归 |
| --- | --- | --- | --- |
| 追加、删除、改名 | 支持；固实归档追加或部分删除需重压，分卷追加或部分删除需重打整套 | 支持；分卷可整套重写，删除影响固实链时重压该链 | [multivolume_solid_append_repacks_the_chain](../crates/rar/src/archive/edit/rar4/tests/multivolume.rs)、[solid_multivolume_delete_recompresses_the_chain](../crates/rar/tests/archive_editor.rs) |
| 设置归档注释 | 可在创建时设置；检测到主头内嵌注释或早于 V29 的压缩成员时拒绝后改 | 创建时不能预设，`finish` 后用 `EditPlan::set_comment` | [legacy_comment_edits_are_refused_with_a_reason](../crates/rar/tests/rar4_create.rs)、[rar5_rejects_a_queued_archive_comment](../crates/rar/tests/rar13_create.rs) |
| 设置成员注释 | 支持 | 不支持 | [member_comment_set_and_cleared](../crates/rar/src/archive/edit/rar4/tests/repack.rs) |
| 保持成员位置替换内容、设置文件版本标记 | 均不支持；名称里的 `;N` 不是版本字段 | 仅单卷；不能替换目录，替换固实成员需重压所在链 | [editor_replaces_a_solid_member_in_place](../crates/rar/tests/archive_editor.rs)、[version_marking_is_not_counted_as_rename](../crates/rar/tests/archive_editor.rs) |
| 设置或清除归档来源 | 不支持 | 单卷和分卷均支持 | [multivolume_origin_policy_is_local_to_one_transaction](../crates/rar/tests/archive_editor.rs) |
| `ArchiveEditor::lock` | 支持，分卷[只改首卷主头](../crates/rar/src/archive/edit/rar4/layout.rs) | 仅单卷 | [rar5_multivolume_lock_is_refused](../crates/rar/tests/archive_editor.rs) |

- [RAR4 编辑](../crates/rar/src/archive/edit/rar4/transaction.rs)与 [RAR5 编辑](../crates/rar/src/archive/edit/rar5/transaction.rs)都会在删除全部成员时移除归档，而不是留下空包。自解压（SFX）分卷不支持追加，RAR4 也不支持[整套重打](../crates/rar/src/archive/edit/rar4/repack.rs)。
- RAR5 同一计划不能对被替换成员或待重压固实链中的成员再改名或设置版本。加密成员替换默认逐个核对密码。见 [archive_editor.rs](../crates/rar/tests/archive_editor.rs) 中的 `replacement_rejects_conflicting_header_edits_atomically` 和 `encrypted_replacement_checks_each_member_before_rewriting`。

## 修复、补卷与重建

| 操作 | 条件与结果 | 代表性回归 |
| --- | --- | --- |
| `repair_archive` 修复受损数据 | 依赖卷内恢复记录（RR）。RAR4 可按百分比或校验扇区数设置，RAR5 仅按百分比；RAR 1.3/1.4 不支持 RR | [recovery_sector_count_is_exact_and_legacy_only](../crates/rar/tests/rar4_create.rs)、[repair_archive_restores_damaged_members](../crates/rar/tests/edit.rs) |
| `rebuild_missing_volumes` 补卷 | RAR4、RAR5 分卷需要足够的外部 `.rev` 恢复卷；RAR 1.3/1.4 不支持生成恢复卷 | [legacy_build_and_rebuild_each_missing_volume](../crates/rar/tests/rar4_rev3.rs)、[rebuild_missing_volumes_from_rev_files](../crates/rar/tests/edit.rs) |
| [`reconstruct_archive`](../crates/rar/src/archive/reconstruct.rs) 抢救成员 | 不依赖 RR 或 `.rev`，另写新归档，可能丢弃损坏成员。旧格式按 RAR4 以 STORE 重写；RAR5 优先原样复制文件块，否则尝试 STORE | [reconstruct_rebuilds_a_legacy_archive_as_rar4](../crates/rar/tests/reconstruct.rs)、[reconstruct_drops_only_the_damaged_duplicate](../crates/rar/tests/reconstruct.rs) |

只有无前缀、头部未加密的 RAR5 单卷才尝试[原样复制](../crates/rar/src/archive/reconstruct/verbatim.rs)。没有可用密码时，保留下来的加密块不代表内容已通过校验。STORE 路径不保留原属性和时间戳，遇到加密头或加密成员会拒绝重建，避免写出明文。见 [reconstruct.rs](../crates/rar/tests/reconstruct.rs) 中的 `reconstruct_keeps_locked_blocks_without_a_password` 和 `reconstruct_refuses_plaintext_store_for_encrypted_archives`。
