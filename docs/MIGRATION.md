# 公开 API 迁移对照（ADR 0013）

本次发布版本为 `0.23.0`，围绕 [ADR 0013](adr/0013-public-api-experience.md)
做了一次有意的破坏性整理：

- 一次只保留一套主路径，删除旧别名。
- CLI、N-API、examples、fuzz 与测试已同步。
- 下文按模块列出旧写法 → 新写法。

## 选项与取消

| 旧写法                                                                                                               | 新写法                                                                                                                                                                                                |
| -------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ExtractOptions { skip_existing: true, .. }`                                                                         | `ExtractOptions::new().existing_files(ExistingFilePolicy::Skip)`                                                                                                                                      |
| `extract.auto_rename = true`                                                                                         | `.existing_files(ExistingFilePolicy::Rename)`                                                                                                                                                         |
| `prompt_overwrite: Some(p)`                                                                                          | `.existing_files(ExistingFilePolicy::Ask(Arc::new(p)))`                                                                                                                                               |
| `freshen` / `update` bool                                                                                            | `.existing_files(ExistingFilePolicy::Freshen / Update)`                                                                                                                                               |
| `flat_paths: true`                                                                                                   | `.path_layout(PathLayout::Flat)`                                                                                                                                                                      |
| `threads: Some(2)`                                                                                                   | `.thread_count(ThreadCount::from(2))`                                                                                                                                                                 |
| `time_precision_seconds: true`（写侧）                                                                               | `.time_precision(TimePrecision::Seconds)`                                                                                                                                                             |
| `reader.set_cancel_flag(flag)` / `writer.set_cancel_flag` / `editor.set_cancel_flag`                                 | 在 `OpenOptions` / `SalvageOptions` / `WriterOptions` / `AppendOptions` / `EditOptions` / `RecoveryOptions` 上用 `.with_cancel(token)`；按次覆盖用 `ExtractOptions` / `ReadOptions` 的 `.with_cancel` |
| `writer.set_progress_callback` / `set_member_progress_callback` / `set_volume_start_callback` / `set_progress_total` | 创建/追加前在 `WriterOptions` / `AppendOptions` 上 `.with_progress` / `.with_member_progress` / `.with_volume_start` / `.with_progress_total`                                                         |
| `ArchiveReader::set_overwrite_prompt`                                                                                | `ExistingFilePolicy::Ask`                                                                                                                                                                             |
| `ExtractionProgress` / `ExtractionCallback` / `ExtractionMemberBytes` 公开别名                                       | 已删除；用闭包捕获自己的 `Arc`                                                                                                                                                                        |
| 所有选项结构体字面量                                                                                                 | 操作选项为私有字段 builder；固定值类型（`FilterOptions`、`MarkOfTheWeb`、`Password` 等）可继续用 `..Default::default()`                                                                               |

**语义与 `CancelToken`**

- 所有 `*Options` 的 `PartialEq`
  只比较策略，不比较回调/取消句柄；`same_policy_as` 是同一语义的显式写法。
- 新增的 `CancelToken` 有 `new` / `cancel` / `is_cancelled` / `reset`，并实现
  `From<Arc<AtomicBool>>`。

## 读取、抽取与校验

| 旧写法                                                                                                            | 新写法                                                                           |
| ----------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| `read_entry_with(id, ExtractOptions)` / `copy_entry_to_with(..., ExtractOptions)` / `verify_with(ExtractOptions)` | 使用新的 `ReadOptions`                                                           |
| `verify_ids_with(ids, ExtractOptions)`                                                                            | `verify_ids_with(ids, ReadOptions)`                                              |
| 流式打印截断前缀（CLI `p`/`x -so`）的 `ExtractOptions::keep_broken(true)`                                         | `ReadOptions::allow_truncated(true)`；磁盘抽取仍用 `ExtractOptions::keep_broken` |
| `read_entry_with_options` 等历史名字                                                                              | 公开读取方法统一为默认 + `_with(Options)`                                        |

**读取限制**

- `ExtractOptions` 保留 `max_unpacked_bytes` / `max_total_unpacked_bytes` /
  `max_dict_size` / `max_kdf_strength` / `max_metadata_bytes` 等与 `ReadOptions`
  同名的 builder。
- 两者内部共享一份读取限制投影，库默认仍是 4 GiB 成员 / 32 GiB 总量。

## 成员与归档信息

| 旧写法                                                                                     | 新写法                                                                                                                                                                                                              |
| ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ArchiveEntry`（owned metadata）                                                           | `EntryMetadata`                                                                                                                                                                                                     |
| `EntryRef<'a>`（catalog view）                                                             | `Entry<'a>`                                                                                                                                                                                                         |
| `entry.size()` / `entry.compressed_size()`                                                 | `entry.unpacked_size()` / `entry.packed_size()`（旧名本版标 `#[deprecated]` 保留一版，下一 breaking 版本删除）                                                                                                      |
| `entry.is_dir()`（junction 也 true）                                                       | 仅真实目录为 true；用 `entry.kind()` 区分 `EntryKind::Directory` / `EntryKind::Redirect(RedirectType)`                                                                                                              |
| `entry.crc32()` 冒充所有校验和                                                             | `entry.checksum()` -> `Option<Checksum>`（`Crc32` / `Blake2sp` / `Rar13`）；`crc32()` / `blake2sp_hash()` 保留为便捷读取                                                                                            |
| `entry.mtime()` / `mtime_ns()` / `ctime()` / `atime()`                                     | `raw_mtime()` / `raw_mtime_ns()` / `raw_ctime()` / `raw_atime()`，或一次取 `raw_times() -> RawTimes`；规范化时间仍用 `modified_time()` / `created_time()` / `accessed_time()`                                       |
| `ArchiveMetadata`、`archive_metadata()`                                                    | `ArchiveOrigin`、`archive_origin()`                                                                                                                                                                                 |
| `WriterOptions::save_archive_metadata` / `archive_metadata_time` / `archive_metadata_base` | `save_archive_origin` / `archive_origin_time` / `archive_origin_base`                                                                                                                                               |
| 逐个读取归档状态                                                                           | 可一次取 `reader.info()` / `editor.info() -> ArchiveInfo`（纯内存快照，含 `family` / `version` / `solid` / `volume_set` / `new_numbering` / `headers_encrypted` / `quick_open` / `health`）；单字段便捷访问器仍保留 |

## 写入与编辑

| 旧写法                                                                                               | 新写法                                                                                                                                                                                                                                                          |
| ---------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `writer.add_bytes(name, data, opts)`                                                                 | `writer.add_bytes(name, data)` 或 `writer.add_bytes_with(name, data, opts)`                                                                                                                                                                                     |
| `writer.add_path(path, opts)`                                                                        | `writer.add_path(path)` 或 `writer.add_path_with(path, opts)`                                                                                                                                                                                                   |
| `writer.add_path_as(path, name, opts)`                                                               | `writer.add_path_as(path, name)` 或 `writer.add_path_as_with(path, name, opts)`                                                                                                                                                                                 |
| `writer.add_directory(path, name)`                                                                   | `writer.add_directory_as(path, name)`；basename 版本是 `writer.add_directory(path)`                                                                                                                                                                             |
| `writer.add_directory_path(path)`                                                                    | `writer.add_directory(path)`                                                                                                                                                                                                                                    |
| `writer.add_redirect_member(m)` / raw `add_redirect(name, code, target)` / `add_redirect_with_time*` | `writer.add_redirect(RedirectMember::new(name, kind, target).with_size(...).with_mtime(...))`                                                                                                                                                                   |
| `ArchiveWriter::set_archive_comment`（RAR5）                                                         | RAR5 上明确返回 `Unsupported`：完成后用 `ArchiveEditor::apply(EditPlan::new().set_comment(...))`，或用 `set_volume_comment` 改单个已有卷；RAR4 / RAR 1.3–1.4 创建路径仍支持                                                                                     |
| `WriteEntry::Path { .. }` 字段顺序记忆                                                               | 新增 `WriteEntry::bytes_with` / `path_with` / `path_as` / `path_as_with` / `directory_as`；`bytes` / `path` / `directory` 默认值不变                                                                                                                            |
| `AppendOptions::add` 缺失的成员级选项                                                                | `AppendOptions` 现与 `WriterOptions` 共享元数据投影：`save_ctime` / `save_atime` / `save_mtime` / `time_precision` / `save_owner` / `save_streams` / `ignore_attributes` / `blake2` / `filters` / `save_archive_origin`；容器无法表达的组合返回 `InvalidOption` |
| `editor.save_archive_metadata(enabled)` / `_with_time`                                               | `EditPlan::set_archive_origin(enabled)` / `set_archive_origin_with_time(enabled, time)`，或 `EditOptions::new().archive_origin(...)` 配合 `editor.apply_with(plan, options)`                                                                                    |
| `editor.delete_entries_with_progress(ids, cb)`                                                       | 构造 `EditPlan` 后 `editor.apply_with(plan, EditOptions::new().with_progress(cb))`                                                                                                                                                                              |
| `EditPlan::replace(id, data, secs, nanos)`                                                           | `EditPlan::replace(id, data, SystemTime)`；原始秒/纳秒用 `replace_raw(id, data, secs, nanos)`                                                                                                                                                                   |

**编辑入口与取消**

- 编辑的取消/进度统一走 `EditOptions`。
- `apply(plan)` 是默认入口，`apply_with(plan, options)` 是完整控制。
- RAR 1.5–4.x 上的 `SetArchiveOrigin` 会明确报 `Unsupported`，不再静默忽略。

## 恢复、修复与重建

| 旧写法                                                                       | 新写法                                                                                                                                                                                                              |
| ---------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `repair_archive(&bytes)`（内存）                                             | `repair_archive_bytes(&bytes)`（仅 RAR5 字节）                                                                                                                                                                      |
| `repair_archive_path(src, dst) -> bool` / `repair_archive_path_report`       | `repair_archive(src, dst) -> RepairReport`（自动分派 RAR4 / RAR5）                                                                                                                                                  |
| `repair_archive_path_with` / `_with_report` / `repair_legacy_archive_path*`  | `repair_archive_with(src, dst, RecoveryOptions)`（`.password(...)` / `.with_cancel(...)` / `.with_progress(...)`）                                                                                                  |
| `LegacyRepair` / `LegacyDamagedSector`                                       | `RepairReport` / `DamagedSector`；结果看 `report.outcome`（`Intact` / `Repaired` / `RecordDamaged` / `Unrecoverable`）、`is_repaired()`、`is_intact()`、`damaged_sectors`                                           |
| `reconstruct_archive_path` / `_with_password`                                | `reconstruct_archive(src, dst)` / `reconstruct_archive_with(src, dst, RecoveryOptions)`                                                                                                                             |
| `rebuild_missing_volumes_with(first, cancel, progress)`                      | `rebuild_missing_volumes_with(first, RecoveryOptions)`；带非空密码返回 `InvalidOption`                                                                                                                              |
| 无恢复记录时匹配 `Unsupported(message)` 或解析 `missing_volume_member(&str)` | 匹配 `RarError::NoRecoveryRecord` / `ErrorCode::NoRecoveryRecord`；缺卷错误是 `RarError::MissingVolume { member, .. }` / `ErrorCode::MissingVolume`，方法 `error.missing_volume_member()` 可穿过 `Context` 取成员名 |
| `set_volume_comment` / `_with_password`                                      | 不变（不属于恢复操作，不塞进 `RecoveryOptions`）                                                                                                                                                                    |

## 低层与版本词汇

| 旧写法                                                             | 新写法                                                                                                                                               |
| ------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `decode(data, method, size, dict_log, state)`                      | `decode(data, DecodeOptions::new(method, size, dictionary))`，其余字段用结构更新                                                                     |
| `decode_standalone(data, size, dict_log, dict_bytes, variant)`     | 已从公开面删除；用 `decode` + `DecodeOptions`（`state: None` 即 standalone）                                                                         |
| `detect::ArchiveFamily::{Rar13, Rar15To40, Rar50Plus}`             | `ArchiveFamily::{Rar13To14, Rar15To40, Rar5Plus}`（定义移到 `version`，`detect::ArchiveFamily` 仍是重导出，根也有导出）                              |
| `detect::find_archive_start(..) -> Option<(ArchiveFamily, usize)>` | 返回 `Option<detect::ArchiveStart>`，读 `.family` / `.offset`                                                                                        |
| 用 `is_rar13` / `is_rar15_to40` 等历史谓词判容器                   | 优先用 `ArchiveVersion::family()` / `ArchiveVersion::codec()`；`is_rar5`、`is_legacy`、`uses_extra_dist`、`from_v70`、`has_encrypted_headers` 已删除 |
| `CompressionLevel` 只能 `try_from(u8)`                             | 也实现 `Display` 与 `FromStr`（`"4".parse::<CompressionLevel>()`）                                                                                   |
| `WriteMemberProgressCallback` 根导出                               | 已删除；写侧进度用 `WriterOptions` / `AppendOptions` 的闭包构造器                                                                                    |

**导出状态**

`docs/public-api.txt`
已刷新为本次整理后的公开面；旧名称（`ArchiveEntry`、`EntryRef`、`ArchiveMetadata`、`LegacyRepair`、`repair_archive_path*`、`reconstruct_archive_path*`、`repair_legacy_archive_path*`、`decode_standalone`
等）不再导出。
