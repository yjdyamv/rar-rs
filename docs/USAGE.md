# Rust 使用指南

用 `cargo add rar-rs` 安装。库默认不启用并行；需要并行压缩、校验或提取时用 `cargo add rar-rs --features parallel`。本文对应仓库当前代码，已发布版本请查 [docs.rs](https://docs.rs/rar-rs/)。

| 任务 | 入口 |
| --- | --- |
| [创建、追加、分卷](#写入) | `ArchiveWriter` |
| [列目录、读内容、校验](#读取和校验) | `ArchiveReader` |
| [选择成员、设置解压策略](#提取与限额) | `ArchiveReader` + `ExtractOptions` |
| [改名、删除、替换、写注释](#编辑) | `ArchiveEditor` + `EditPlan` |
| [修复、补卷、抢救](#恢复) | `repair_archive`、`rebuild_missing_volumes`、`reconstruct_archive` |

[支持的格式](CAPABILITIES.md) · [完整示例](../crates/rar/examples/) · [旧 API 迁移](MIGRATION.md)

## 写入

`create` 新建归档，`append` 向已有归档增加成员。两者都应显式调用 **`finish()`** 并检查结果。返回的 `WriteReport` 按顺序列出数据卷，不含 `.rev`；`primary_path()` 是实际的首卷路径。以下示例假定当前目录有 `src/`，在同一目录按顺序运行。

```rust,no_run
use rar_rs::{ArchiveWriter, CompressionLevel, EntryWriteOptions, WriterOptions};

fn main() -> rar_rs::RarResult<()> {
    let options = WriterOptions::new();
    let mut writer = ArchiveWriter::create_with("backup.rar", options)?;
    writer.add_path("src/")?;
    let store = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
    writer.add_bytes_with("build.txt", b"release", store)?;
    let report = writer.finish()?;
    println!("{:?}", report.volume_paths());
    Ok(())
}
```

- `add_path` 递归添加目录，`add_directory` 只写目录项。用 `add_path_as`、`add_directory_as` 指定归档内名称。`add_batch` 接受 `WriteEntry::path`、`bytes`、`directory` 等组成的切片。
- `WriterOptions::compression` 选版本，默认为 RAR5，强制 RAR7 用 `ArchiveVersion::V70`。压缩级别是**成员**选项。`ThreadCount::AUTOMATIC` 表示自动选线程数。
- 分卷时用 `WriterOptions::new().volume_size(100 * 1024 * 1024)` 设置 100 MiB 卷长，或用 `volume_sizes` 设置多档卷长。后续打开请用返回的首卷路径。`recovery_percent` 写卷内恢复记录；`recovery_volume_count` 或 `recovery_volumes_percent` 生成外部恢复卷。

### 追加

```rust,no_run
use rar_rs::{AppendOptions, ArchiveWriter};

fn main() -> rar_rs::RarResult<()> {
    let options = AppendOptions::new().save_mtime(true);
    let mut writer = ArchiveWriter::append_with("backup.rar", options)?;
    writer.add_bytes("notes.txt", b"one more file")?;
    writer.finish()?;
    Ok(())
}
```

追加沿用原容器。RAR 1.5–4.x、RAR5/7 支持单卷与分卷；分卷要重建整套，旧格式固实档可能需要重压。RAR 1.3/1.4 和分卷自解压档不支持追加。**追加不按名称替换**，同名项可以并存。

## 读取和校验

```rust,no_run
use rar_rs::ArchiveReader;

fn main() -> rar_rs::RarResult<()> {
    let mut reader = ArchiveReader::open("backup.rar")?;
    for entry in reader.entries() {
        println!("{}: {} bytes, {:?}", entry.name(), entry.unpacked_size(), entry.kind());
    }
    let id = reader.unique_entry("notes.txt")?;
    reader.copy_entry_to(id, &mut std::io::stdout())?;
    let report = reader.verify()?;
    for failure in report.failures() {
        eprintln!("{:?}: {}", failure.entry_id(), failure.error());
    }
    Ok(())
}
```

`unique_entry` 只接受唯一匹配。找不到时返回 `MemberNotFound`，重名时返回 `AmbiguousMember`。有重名时，用 `entries_named(name)` 按目录顺序选择，再取 `id()`。`EntryId` 只在生成它的目录中有效。

| 需求 | 方法与返回值 |
| --- | --- |
| 小文件读入内存 | `read_entry(id)` 返回 `Vec<u8>` |
| 输出到任意 `Write` | `copy_entry_to`，失败前可能已输出部分数据 |
| 检查整个归档或选定成员 | `verify()`、`verify_ids(&ids)`。**`Ok(report)` 不表示每个成员通过**，还要检查 `is_ok()` 或 `failures()`。取消直接返回错误。 |
| 查看打开时的状态 | `info()` 返回内存快照。`comment()`、`archive_origin()`、`recovery_record()` 可能重新读盘。 |
| 判断目录和链接 | `kind()` 区分文件、目录与重定向；`is_dir()` 不包括 junction。`redirect()` 给出类型和目标。 |
| 检查时间和校验和 | `modified_time()` 等返回 `Option<SystemTime>`；`raw_times()` 保留原字段。`checksum()` 区分 CRC32、BLAKE2sp 和 RAR 1.3 的 16 位校验和。 |

## 提取与限额

```rust,no_run
use rar_rs::{ArchiveReader, ExistingFilePolicy, ExtractOptions};

fn main() -> rar_rs::RarResult<()> {
    let mut reader = ArchiveReader::open("backup.rar")?;
    let options = ExtractOptions::new()
        .existing_files(ExistingFilePolicy::Skip)
        .skip_links(true)
        .max_memory_bytes(Some(64 << 20))
        .max_unpacked_bytes(Some(128 << 20))
        .max_total_unpacked_bytes(Some(512 << 20));
    let report = reader.extract_all_with("out", options)?;
    println!("写入 {}，跳过 {}，失败 {}", report.written_count(),
             report.skipped_count(), report.failed_count());
    Ok(())
}
```

- 按名提取用 `extract_names`，重名或缺失在写盘前报错。按 ID 选用 `extract_ids`。平铺输出设 `path_layout(PathLayout::Flat)`，同时指定同名冲突策略。
- 提取到独立目录，保持路径保护开启。区分报告中的 `skipped()`、`refused()`、`failures()` 与 `written()`，不要仅凭成功返回删除源档。
- 只读、复制和校验用 `ReadOptions`，落盘用 `ExtractOptions`。`max_memory_bytes` 限制单个解码窗口，**不是进程内存上限**。RAR7 的 6 MiB 字典需要 8 MiB 窗口；读取固实成员时，回放的前驱也受本次限制。
- 处理不可信归档时，在打开前用 `OpenOptions::max_kdf_strength` 限制密钥派生开销。提取还可以设置 `max_disk_write_bytes`。

## 密码、进度与取消

```rust,no_run
use rar_rs::{ArchiveReader, ArchiveWriter, CancelToken, Password, ReadOptions, WriterOptions};

fn round_trip(password: &Password, cancel: CancelToken) -> rar_rs::RarResult<()> {
    let options = WriterOptions::new()
        .password(password)
        .encrypt_headers(true)
        .with_cancel(cancel.clone());
    let mut writer = ArchiveWriter::create_with("private.rar", options)?;
    writer.add_bytes("secret.txt", b"private")?;
    writer.finish()?;

    let mut reader = ArchiveReader::open_with_password("private.rar", password)?;
    let options = ReadOptions::new().with_cancel(cancel)
        .with_progress(|done, total| eprintln!("{done}/{total}"));
    let id = reader.unique_entry("secret.txt")?;
    assert_eq!(reader.read_entry_with(id, options)?, b"private");
    Ok(())
}
```

空密码视为未设置。`password` 保护成员数据，`encrypt_headers(true)` 还隐藏文件名。`Password` 在释放时清理自身缓冲区，不会清除调用者手中的字符串。

将同一个 `CancelToken` 的副本传给不同阶段，另一线程调用 `cancel()` 即可请求取消。操作返回 `RarError::Cancelled` 时，已经提取的文件可能仍在磁盘。`with_member_progress` 额外提供成员序号。克隆选项会共享回调槽，不能把它当成两套独立状态。

## 编辑

简单删除或改名可直接用 `delete_entries`、`rename_entries`。多个操作需要一起检查、提交时，用 `EditPlan`。预览用 `validate` 或 `validate_with`；预检不写盘，也不保证所有数据可解码、目录可写或恢复卷能生成。

```rust,no_run
use rar_rs::{ArchiveEditor, EditCommitState, EditOptions, EditPlan};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut editor = ArchiveEditor::open("backup.rar")?;
    let id = editor.unique_entry("notes.txt")?;
    let plan = EditPlan::new().rename(id, "readme.txt");
    editor.validate(&plan)?;
    if let Err(failure) = editor.apply_detailed(plan, EditOptions::new()) {
        match failure.state() {
            EditCommitState::NotStarted => eprintln!("未开始安装"),
            EditCommitState::Committed => eprintln!("归档已变更，重新打开核对"),
            _ => eprintln!("结果不确定，保留日志和备份，先检查磁盘"),
        }
        return Err(failure.into());
    }
    Ok(())
}
```

**成功后重新查询所有 ID。删除全部成员会移除归档并使编辑器失效。** `Uncertain` 包括安装失败但已回滚的情况；`Committed` 也可能表示已删除归档。遇到这两种状态请丢弃旧编辑器，勿直接重放计划。`apply` 和 `apply_with` 只返回普通错误，不含提交状态。

- `member_is_replaceable` 只检查结构。默认替换独立加密的 RAR5 成员要确认原密码；显式允许 `allow_replacement_password_change(true)` 后，未提供密码可能写成明文。
- `EditReport::count()` 只统计删除和改名。RAR4 分卷仅改头时按不同匹配名称计数，包含目录改名隐式展开的后代。`applied_ops()` 统计成功提交的计划操作，重复操作分别计数。只改内容或注释也能成功。
- RAR5/7 在 `finish()` 后用 `EditPlan::set_comment` 改归档注释。早期格式应在首个成员之前用 `ArchiveWriter::set_archive_comment`。RAR5/7 的来源信息用 `set_archive_origin`，不要同时通过 `EditOptions` 指定。

## 恢复

| 现场 | 操作 | 检查结果 |
| --- | --- | --- |
| 部分卷缺失，另有 `.rev` | `rebuild_missing_volumes(first)` | 核对重建路径。此操作不接受密码。 |
| 卷内有恢复记录 | `repair_archive(src, dst)` | `RepairReport` 的 `outcome` 字段区分完好、修复、记录损坏、无法恢复。内存中的 RAR5 用 `repair_archive_bytes`。 |
| 没有可用恢复记录 | `reconstruct_archive(src, dst)`，使用不同路径 | 查看 `recovered()`、`dropped()` 和 `skipped_damage()`。坏头可能使成员根本不在目录里。 |
| 先查看能识别的条目 | `ArchiveReader::open_salvage` | 目录可能不完整。`starts_in_earlier_volume()` 表示当前缺少首片。 |

`volume_ownership_report()` 可能读取所有卷。用同一报告的 `confirmed_paths()`、`unconfirmed_data_paths()`、`unconfirmed_recovery_paths()` 和 `diagnostics()` 判断归属。`recovery_check_attempted()` 不代表检查成功。扫描可能止于卷号断档，结果不是完整性保证，也不是删除授权。

抢救时，原样保留的加密块不代表明文已校验。请用正确密码重新打开并检查 `verify()`。退回 STORE 重写时不保留全部元数据，遇加密输入会拒绝而非写出明文。

## 错误与底层接口

用 `RarError::code()` 区分 `ErrorCode::NoRecoveryRecord`、`MissingVolume` 等类别，不匹配消息文本。`io_error()` 可访问系统错误，`missing_volume_member()` 可穿透上下文获取缺卷成员名。

`encode` 和 `decode` 只处理单个 RAR5/7 压缩流，不生成归档头。调用方必须保留方法、字典和原始长度；固实链还需要解码状态。

```rust
use rar_rs::{DecodeOptions, DictionarySize, EncodeOptions, decode, encode};

fn main() -> rar_rs::RarResult<()> {
    let data = b"repeat repeat repeat repeat";
    let dict = DictionarySize::from_rar5_log(3)?;
    let packed = encode(data, EncodeOptions::new(3, dict.rar5_log().unwrap()))?;
    let unpacked = decode(&packed, DecodeOptions::new(3, data.len() as u64, dict))?;
    assert_eq!(unpacked, data);
    Ok(())
}
```
