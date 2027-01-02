# 迁移指南

[当前 Rust 用法](USAGE.md) · [公开方法](public-methods.txt) · [CLI](CLI.md) · [Node.js](../crates/rar-napi/README.md)

## 从 0.25.1 升级到 0.26.0

以下适用于仓库代码。已发布版本的接口请查 [docs.rs](https://docs.rs/rar-rs/) 和对应版本的包声明。

| 使用场景 | 需要检查的地方 |
| --- | --- |
| 编辑失败后重试 | 需要区分是否安装过文件时改用 `apply_detailed`。状态为 `Uncertain` 或 `Committed` 时重新打开并核对，不要重放旧计划。成功删除全部成员后编辑器失效。 |
| 根据结果删除文件 | `volume_ownership_report()` 区分确认卷、候选卷和诊断。已确认不等于完整，报告也不授权后续删除。`WriteReport` 不列出 `.rev`。 |
| 读取不可信数据 | `ReadOptions` 和 `ExtractOptions` 的 `max_memory_bytes` 限制实际解码窗口，不同于 `max_dict_size`。CLI 的 `-limm`、`-limd` 超限返回 15。 |
| 自动写入脚本 | `a/m/mf/u/f` 共用筛选和名称策略。`-si` 只归档输入流。用 `-p` 保护新增和替换数据；`-hp` 无法保护完整归档时拒绝发布。`-dw` 不受支持。 |
| 持续更新分卷 | 不用短尾卷决定新卷长。CLI 省略 `-rv` 时继承确认的恢复卷数量。遇到未确认邻卷或引用冲突时先检查原件。 |
| 自动清理 | `-df`、`-da`、移动命令会核对内容、实际输出和身份。清理报错时归档可能已经安装，先核对结果。旧 v1–v3 提交日志需要人工处理。 |
| Node 进度 | 首选 `event => …`。只有 `callback.length >= 2` 才按 `(null, event)` 调用；默认参数或包装器可能改变 `length`。 |
| Node 校验 | `testArchive` 保留 `[checked, failed]`。要区分同名成员，改用 `verifyArchive`，检查 `failures` 中的 `index`、`name` 和 `code`。 |

## 从 0.23.0 之前的 Rust API 迁移

[ADR 0013](adr/0013-public-api-experience.md) 整理了选项、错误和返回类型。默认操作与带选项的 `*_with` 配对。用 `new()` 和链式方法构造选项，不依赖内部字段。

### 选项与取消

| 旧写法 | 现在使用 |
| --- | --- |
| `skip_existing`、`auto_rename`、`freshen`、`update` | `existing_files(ExistingFilePolicy::Skip)` 或 `Rename`、`Freshen`、`Update` |
| `prompt_overwrite`、`set_overwrite_prompt` | `existing_files(ExistingFilePolicy::Ask(Arc::new(prompt)))` |
| `flat_paths`、`threads` | `path_layout(PathLayout::Flat)`、`thread_count(ThreadCount::from(2))` |
| `time_precision_seconds` | `time_precision(TimePrecision::Seconds)` |
| `set_cancel_flag` | 在打开或操作选项上用 `with_cancel(token)`；`CancelToken` 可从 `Arc<AtomicBool>` 构造 |
| 写入器设置进度和分卷回调 | 创建或追加前在选项上用 `with_progress`、`with_member_progress`、`with_progress_total` 和 `with_volume_start` |
| 进度回调类型别名 | 传闭包；需要共享状态时由闭包捕获 |

支持 `same_policy_as` 的选项比较策略而非回调或取消句柄。`CancelToken` 的副本共享状态，`reset()` 同样影响其他持有者。

### 读取与目录

| 旧写法 | 现在使用 |
| --- | --- |
| 读取、复制和校验传 `ExtractOptions` | `read_entry_with`、`copy_entry_to_with`、`verify_with` 和 `verify_ids_with` 接受 `ReadOptions`。落盘继续用 `ExtractOptions`。 |
| `keep_broken(true)` 读取截断前缀 | `ReadOptions::allow_truncated(true)`；落盘仍用 `keep_broken` |
| `ArchiveEntry`、`EntryRef<'a>` | `EntryMetadata`、`Entry<'a>` |
| `size()`、`compressed_size()` | `unpacked_size()`、`packed_size()` |
| 以 `is_dir()` 判断 junction | `kind()` 区分目录与 `EntryKind::Redirect` |
| 只读 `crc32()` | `checksum()` 可区分 CRC32、BLAKE2sp、RAR 1.3 校验和 |
| `mtime()`、`mtime_ns()`、`ctime()`、`atime()` | 加 `raw_` 前缀或调用 `raw_times()`；规范化时间用 `modified_time()`、`created_time()`、`accessed_time()` |
| `ArchiveMetadata`、`archive_metadata()` | `ArchiveOrigin`、`archive_origin()`；归档状态快照另用 `info()` |

### 写入与编辑

| 旧写法 | 现在使用 |
| --- | --- |
| `add_bytes`、`add_path`、`add_path_as` 的最后一个选项参数 | 默认值省略该参数；显式选项改用相应 `*_with` |
| `add_directory(path, name)`、`add_directory_path(path)` | `add_directory_as(path, name)`、`add_directory(path)` |
| `add_redirect_member`、数字类型码和独立的时间参数 | `add_redirect(RedirectMember::new(name, kind, target).with_size(size))`，时间用 `with_modified_time` |
| 手写 `WriteEntry` 变体 | `bytes`、`path`、`directory` 和对应的 `*_as`、`*_with` 构造器，见[方法表](public-methods.txt) |
| RAR5 上调用 `writer.set_archive_comment` | 在 `finish()` 后用 `EditPlan::set_comment`，或用 `set_volume_comment` 修改已有卷 |
| `save_archive_metadata`、`archive_metadata_time`、`archive_metadata_base` | 将 `metadata` 换成 `origin`。编辑时用 `EditPlan::set_archive_origin` 或 `set_archive_origin_with_time` |
| `delete_entries_with_progress` | 构建 `EditPlan`，用 `apply_with(plan, EditOptions::new().with_progress(cb))` |
| `EditPlan::replace(id, data, secs, nanos)` | `replace(id, data, SystemTime)` 或 `replace_raw(id, data, secs, nanos)` |

### 恢复与底层接口

| 旧写法 | 现在使用 |
| --- | --- |
| `repair_archive(&bytes)` | `repair_archive_bytes(&bytes)`，仅 RAR5 系列 |
| `repair_archive_path*`、`repair_legacy_archive_path*` | `repair_archive(src, dst)` 或 `repair_archive_with(src, dst, options)` |
| `LegacyRepair`、`LegacyDamagedSector` | `RepairReport`、`DamagedSector`；检查 `report.outcome` |
| `reconstruct_archive_path*` | `reconstruct_archive` 或 `reconstruct_archive_with` |
| `rebuild_missing_volumes_with(first, cancel, progress)` | `rebuild_missing_volumes_with(first, options)`，`RecoveryOptions` 不能带非空密码 |
| 匹配错误文本 | `error.code()`、`ErrorCode::NoRecoveryRecord`、`ErrorCode::MissingVolume` 和 `error.missing_volume_member()` |
| `decode(data, method, size, dict_log, state)`、`decode_standalone` | `decode(data, DecodeOptions::new(method, size, dictionary))`，独立流不传状态 |
| `ArchiveFamily::Rar13`、`Rar50Plus` | `Rar13To14`、`Rar5Plus`。用 `ArchiveVersion::family()` 和 `codec()` 分别判断容器和编解码器 |
| `detect::find_archive_start` 返回二元组 | 现在返回 `Option<detect::ArchiveStart>`，取 `.family` 和 `.offset` |
