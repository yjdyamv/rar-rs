# 库用法：常见任务

> 最后核对：2026-12-20 @ `be761ea7`；实现细节以源码为准。

面向 `rar-rs` crate 的使用者。

| 文档                           | 内容                  |
| ------------------------------ | --------------------- |
| [`CLI.md`](CLI.md)             | 命令行开关与退出码    |
| [`PITFALLS.md`](PITFALLS.md)   | 公开 API 的稳定性约定 |
| [`MIGRATION.md`](MIGRATION.md) | 新旧名称对照          |

## 门面与通用约定

三个门面按角色分工，共享同一个引擎：

| 门面            | 职责                                     |
| --------------- | ---------------------------------------- |
| `ArchiveReader` | 列举、读取、校验、解压                   |
| `ArchiveWriter` | 创建、追加                               |
| `ArchiveEditor` | 删除、改名、注释、设置归档来源、恢复记录 |

- 解压与读取需要 `&mut`：一次读取会推进归档内的流位置。
- 所有需要完整控制的入口都是默认方法 + `_with(Options)`；`*Options` 都是私有字段
  builder，用 `new()` / `Default` 起步再链式设置。

## 创建

```rust,no_run
use rar_rs::{ArchiveWriter, EntryWriteOptions, WriterOptions};

fn main() -> rar_rs::RarResult<()> {
    let mut writer = ArchiveWriter::create("new.rar")?;
    writer.add_bytes("hello.txt", b"hello")?;
    writer.add_path("src/")?;

    let stored = EntryWriteOptions::new();
    writer.add_bytes_with("stored.bin", &[1, 2, 3], stored)?;
    writer.finish()?;

    // 完整选项：压缩版本、固实、恢复记录、卷大小、进度/取消等
    let options = WriterOptions::new()
        .compression("v70".parse()?)
        .thread_count(rar_rs::ThreadCount::from(4));
    let mut writer = ArchiveWriter::create_with("tuned.rar", options)?;
    writer.add_bytes("payload.bin", b"data")?;
    writer.finish()?;
    Ok(())
}
```

- `WriterOptions`
  控制容器版本、固实（`solid_mode`）、恢复记录、卷大小、字典大小、元数据/时间精度与线程数；默认值对应
  CLI 默认行为。
- 版本用 `ArchiveVersion` 的 `FromStr`（如 `"v70".parse()?`）。
- 字典大小用 `DictionarySize::parse("32m")` 或
  `"32m".parse::<DictionarySize>()?`（v70 非 2 次幂用 `parse_bytes`）。
- 线程数用 `ThreadCount::from(4)`（`0` / `ThreadCount::AUTOMATIC` 表示自动）。

### 追加

`ArchiveWriter::append` 默认使用 RAR5 单卷；`append_with` 接受
`AppendOptions`，与新建共享成员级元数据、过滤器与 BLAKE2 选项：

```rust,no_run
use rar_rs::{AppendOptions, ArchiveWriter};

# fn main() -> rar_rs::RarResult<()> {
let options = AppendOptions::new()
    .save_mtime(true)
    .time_precision(rar_rs::TimePrecision::Seconds)
    .blake2(true);
let mut writer = ArchiveWriter::append_with("existing.rar", options)?;
writer.add_bytes("added.txt", b"more")?;
writer.finish()?;
# Ok(())
# }
```

容器无法表达的选项组合（例如 RAR4 上的 `blake2` /
`save_streams`）在打开追加事务时返回 `InvalidOption`，不会静默忽略。

### 批量成员与目录

```rust,no_run
use std::path::Path;
use rar_rs::{ArchiveWriter, CompressionLevel, EntryWriteOptions, WriteEntry};

# fn main() -> rar_rs::RarResult<()> {
let mut writer = ArchiveWriter::create("batch.rar")?;
let stored = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
writer.add_batch(&[
    WriteEntry::bytes("hello.txt", b"hello"),
    WriteEntry::bytes_with("stored.bin", b"zip", stored),
    WriteEntry::path_as(Path::new("src/main.rs"), "src/main.rs"),
    WriteEntry::directory(Path::new("empty")),
])?;
writer.finish()?;
# Ok(())
# }
```

- `add_path` / `WriteEntry::path*` 对目录递归加入全部子项。
- `add_directory(path)` / `add_directory_as(path, name)` /
  `WriteEntry::directory*` 只写目录头。
- `WriteEntry` 的 `bytes_with` / `path_with` / `path_as` / `path_as_with` /
  `directory_as` 构造器避免记枚举字段顺序。

## 读取与解压

```rust,no_run
use rar_rs::{ArchiveReader, ExtractOptions, ReadOptions};

fn main() -> rar_rs::RarResult<()> {
    let mut rar = ArchiveReader::open("a.rar")?;
    for entry in rar.entries() {
        println!("{} ({} bytes, {:?})", entry.name(), entry.unpacked_size(), entry.kind());
    }
    rar.extract_all("out")?;
    rar.extract_all_with("out", ExtractOptions::default())?;

    // 读进内存用 ReadOptions（解码限制/取消/进度），不涉及落盘策略。
    let id = rar.unique_entry("docs/readme.md")?;
    let data = rar.read_entry_with(id, ReadOptions::new())?;
    println!("{} bytes", data.len());
    Ok(())
}
```

- 加密归档用 `ArchiveReader::open_with_password`，或
  `OpenOptions::new().password(...)`。密码参数接受 `Password`、`String` 或
  `&str`；建议调用方持有 `Password`，避免把明文散落在多个 `String`
  中。空密码等同于未设置。
- 损坏的文件头可以走 `open_salvage` / `open_salvage_with_password` /
  `open_salvage_with(path, SalvageOptions::new()...)`。RAR 1.3/1.4 没有坏头重同步，
  但缺卷容错目录会保留分裂成员在场的残片，`EntryMetadata::starts_in_earlier_volume()`
  标出首段在更早卷里缺失的条目。
- `ArchiveReader::info()` 返回打开时一次填充的
  `ArchiveInfo`（`family`、`version`、`solid`、`volume_set`、`headers_encrypted`、`quick_open`、`health`），读取不做
  I/O。
- `comment()`、`archive_origin()`、`recovery_record()` 会重读磁盘。`confirmed_volume_paths()` 为确认恢复卷归属可能读取全部卷；无法读取或归属不明的恢复卷会被省略。返回的是路径快照，不是完整性报告，也不能保证稍后路径仍指向同一文件。
- 若需了解哪些候选被省略，调用一次 `volume_ownership_report()`。从同一报告读取 `confirmed_paths()`、`unconfirmed_data_paths()`、`unconfirmed_recovery_paths()` 和 `diagnostics()`，避免二次扫描。`recovery_check_attempted()` 表示曾尝试发现恢复卷，不代表检查成功。卷号断档可能阻止发现后续卷，不能根据空诊断断言整套卷齐全。

### 抽取策略与成员选择

`ExtractOptions` 的覆盖、布局、链接、时间恢复和错误策略都是独立 builder 或枚举：

```rust,no_run
use rar_rs::{ArchiveReader, ExistingFilePolicy, ExtractOptions, PathLayout};

# fn main() -> rar_rs::RarResult<()> {
let mut rar = ArchiveReader::open("a.rar")?;
let options = ExtractOptions::new()
    .path_layout(PathLayout::Flat)
    .existing_files(ExistingFilePolicy::Skip)
    .set_mtime(true)
    .skip_links(true);
rar.extract_all_with("out", options)?;

// 按名字：名字缺失 -> MemberNotFound，重名 -> AmbiguousMember，都在写盘前失败。
let report = rar.extract_names(["docs/readme.md"], "out")?;
println!("wrote {} skipped {}", report.written_count(), report.skipped_count());
# Ok(())
# }
```

- 已经持有 `EntryId` 时用 `extract_ids` / `extract_ids_with`。
- 只想读进内存用 `read_entry` / `read_entry_with`，写到任意 `Write` 用
  `copy_entry_to` / `copy_entry_to_with`。
- `ExistingFilePolicy::Ask(prompt)` 把交互提交流程留给前端：提示返回
  `OverwriteChoice`；没有回答覆盖/全部覆盖时目标保持不动，`Quit` 以
  `RarError::Cancelled` 中止。
- `ReadOptions::max_memory_bytes` 和 `ExtractOptions::max_memory_bytes` 限制单个解码字典，不是整个进程的内存上限。RAR5/7 按实际分配的窗口检查，例如 6 MiB 字典需要 8 MiB 的窗口。读取 Solid 链时，回放的压缩前驱也受本次限制。
- `ArchiveReader::verify()` / `verify_with(ReadOptions)` 和 `verify_ids_with(ids, ReadOptions)` 返回 `VerificationReport`。串行和并行都会把成员读取失败（如缺少成员密码）记入 `failures()`；取消直接中止。

## 进度与取消

`CancelToken` 是可克隆的共享标志，可传给打开/创建/编辑/恢复选项；按次调用用
`ExtractOptions` / `ReadOptions` 的 `with_cancel` 覆盖。句柄上没有
`set_cancel_flag`：需要整条命令共用取消时，把同一个 token 传给 `OpenOptions` /
`WriterOptions` / `AppendOptions` / `EditOptions` / `RecoveryOptions`。

```rust,no_run
use rar_rs::{ArchiveReader, CancelToken, ExtractOptions};

# fn main() -> rar_rs::RarResult<()> {
let token = CancelToken::new();
let trigger = token.clone();
let options = ExtractOptions::default()
    .with_progress(move |done, total| {
        if done * 2 > total {
            trigger.cancel();
        }
    })
    .with_cancel(token);

let mut rar = ArchiveReader::open("a.rar")?;
let result = rar.extract_all_with("out", options);
// 取消返回 RarError::Cancelled；已经写出的成员留在磁盘上。
match result {
    Err(rar_rs::RarError::Cancelled) => {}
    other => {
        other?;
    }
};
# Ok(())
# }
```

- `with_member_progress` 额外给出 `(成员序号, done, member_total)`。
- 进度/取消选项 `Clone` 后共享同一回调槽，可复用同一份 options；用户回调 panic
  会被隔离并恢复锁，不会中止操作，也不会让后续进度静默停止。
- 写侧的进度/取消/卷提示钩子都通过 `WriterOptions` / `AppendOptions` 的 `with_*`
  在创建前安装。

## 错误

所有入口返回 `RarError`：

- `code()` 给出稳定的 `ErrorCode`，适合分支和日志字段；无恢复记录是
  `ErrorCode::NoRecoveryRecord`，缺卷是
  `ErrorCode::MissingVolume`，不要按消息字符串判类。
- `io_error()` 取出底层 `std::io::Error`（若有），可看
  `kind()`；路径型失败会带操作与路径上下文（如 `open a.rar: I/O error: ...`）。
- 缺卷错误是
  `RarError::MissingVolume { member, .. }`；`error.missing_volume_member()`
  可穿过 `Context` 取成员名。

## 修改已有归档

`delete_entries` / `rename_entries` 成功返回数量。成功编辑后原 `EntryId` 全部失效，需重新查询；删除全部条目会移除归档本身并使编辑器失效，即使随后在同一路径创建归档也必须重新打开。计划校验失败时原文件与 ID 不变。若发生 I/O 错误，回滚可能未完成，也可能是提交后重新打开失败。保留事务日志和备份，排除故障后重新打开并核对磁盘内容，不要盲目重放计划。

```rust,no_run
use rar_rs::{ArchiveEditor, EditOptions, EditPlan};

# fn main() -> rar_rs::RarResult<()> {
let mut editor = ArchiveEditor::open("a.rar")?;
let id = editor.entries().next().expect("non-empty").id();
editor.rename_entries(&[(id, "new-name.txt".into())])?;
let new_id = editor
    .entries_named("new-name.txt")
    .next()
    .expect("renamed")
    .id();
assert_eq!(editor.entry(new_id)?.name(), "new-name.txt");

// 需要进度或取消时用 EditPlan + apply_with。
let plan = EditPlan::new().set_comment(b"new comment".to_vec());
editor.apply_with(
    plan,
    EditOptions::new()
        .with_cancel(rar_rs::CancelToken::new())
        .with_progress(|_, _| {}),
)?;
# Ok(())
# }
```

需要在确认操作前展示错误时，可调用 `validate(&plan)` 或 `validate_with(&plan, &options)`。预检复用正式执行的计划检查，可能读取文件头和派生密钥，但不写盘、不轮换 ID、不复制替换内容。预检不验证所有数据能否解码、目标是否可写或恢复卷能否重建。执行时会重新检查；不需要预览时可直接执行。

```rust,no_run
use rar_rs::{ArchiveEditor, EditCommitState, EditOptions, EditPlan};
# fn main() -> Result<(), Box<dyn std::error::Error>> {
let mut editor = ArchiveEditor::open("a.rar")?;
let plan = EditPlan::new().rename(editor.unique_entry("a.txt")?, "b.txt");
let options = EditOptions::new();
editor.validate_with(&plan, &options)?;
if let Err(failure) = editor.apply_detailed(plan, options) {
    match failure.state() {
        EditCommitState::NotStarted => eprintln!("本次未开始安装，可排查计划和暂存错误"),
        EditCommitState::Committed => eprintln!("主归档已变更，重新打开并检查恢复卷"),
        _ => eprintln!("提交结果不确定，保留日志和备份，先检查磁盘"),
    }
    return Err(failure.into());
}
# Ok(())
# }
```

`Uncertain` 包括安装报错但回滚成功的情况，不等于一定需要修复。`Committed` 也包括成功移除归档。两种情况都应丢弃编辑器及已有 ID。`apply` 和 `apply_with` 保持原有 `RarError` 返回类型，不携带提交状态。

- `EditPlan` 支持 `delete` / `rename` / `set_file_version` / `replace`（接
  `SystemTime`）/ `replace_raw`（原始秒/纳秒）/ `set_comment` /
  `set_member_comment` / `set_recovery` / `set_recovery_sectors` /
  `set_archive_origin` / `set_archive_origin_with_time`。
- 归档来源（`-ams`）是编辑内容，优先用 `EditPlan::set_archive_origin` 或 `set_archive_origin_with_time`。兼容入口 `EditOptions::archive_origin` / `archive_origin_with_time` 不能与计划中的来源操作并用。RAR 1.5–4.x 不支持此操作。
- `member_is_replaceable` 只检查结构限制，目录和重定向条目不可原位替换。返回真不代表已通过密码、锁定状态和组合操作校验。默认替换独立加密的 RAR5 条目需确认原密码。`EditOptions::allow_replacement_password_change(true)` 允许使用编辑器当前密码重新写入，未提供密码时可能写入明文；不开启则拒绝无法确认原密码的替换。
- 用 `apply_with(...)?` 判断执行成功。`EditReport::count()` 和 `is_empty()` 依据删除和改名计数；一般只计显式改名，但 RAR4 分卷只改头时按不同的匹配名称计数，包含目录改名隐式展开的后代。只改注释、版本或内容也可能返回空计数。`applied_ops()` 统计成功提交的计划操作数（含兼容入口追加的来源操作），重复操作分别计数，不等于发生变化的条目数。

## 元数据、时间与链接

`EntryMetadata` 提供成员元数据；`Entry<'a>` 是带 `EntryId` 的目录视图：

```rust,no_run
use rar_rs::ArchiveReader;

# fn main() -> rar_rs::RarResult<()> {
let mut reader = ArchiveReader::open("a.rar")?;
if let Some(origin) = reader.archive_origin()? {
    println!("original: {} at {:?}", origin.name, origin.time);
}
for entry in reader.entries() {
    println!(
        "{}: {} bytes, kind {:?}, modified {:?}",
        entry.name(),
        entry.unpacked_size(),
        entry.kind(),
        entry.modified_time()
    );
    if let Some(checksum) = entry.checksum() {
        println!("  checksum {checksum:?}");
    }
    if let Some(redirect) = entry.redirect() {
        println!("  {:?} -> {}", redirect.kind, redirect.target);
    }
}
# Ok(())
# }
```

- `EntryKind { File, Directory, Redirect(RedirectType) }`；`is_dir()`
  只对真实目录为 true，junction/symlink 不算目录，用 `kind()` / `redirect()`
  判断。
- `Checksum { Crc32(u32), Blake2sp([u8; 32]), Rar13(u16) }`；`crc32()` /
  `blake2sp_hash()` 仍是便捷读取，不把 RAR 1.3 的 16 位滚动校验冒充 CRC32。
- 时间：规范化的 `modified_time()` / `created_time()` / `accessed_time()` 返回
  `Option<SystemTime>`，自动归一化 RAR 1.3–4.x 本地民用时间；原始头字段用
  `raw_mtime()` / `raw_mtime_ns()` / `raw_ctime()` / `raw_atime()` 或
  `entry.raw_times() -> RawTimes`。
- 成员还提供 `owner()` / `group()`、`is_encrypted()`；归档级
  `headers_encrypted()` 覆盖 RAR4/RAR5 的 `-hp`，`info().headers_encrypted`
  是扫描缓存。
- 链接/副本成员用 `Redirect { kind, target }` 表示；写入用
  `RedirectMember::new(name, kind, target).with_size(...).with_mtime(...)` 加
  `ArchiveWriter::add_redirect`。

## 加密归档

写侧设置密码；`encrypt_headers(true)` 会连文件名和目录结构一起加密：

```rust,no_run
use rar_rs::{ArchiveReader, ArchiveWriter, Password, WriterOptions};

# fn main() -> rar_rs::RarResult<()> {
let password = Password::from("correct horse battery staple");
let options = WriterOptions::new()
    .password(&password)
    .encrypt_headers(true);
let mut writer = ArchiveWriter::create_with("secret.rar", options)?;
writer.add_bytes("secret.txt", b"private")?;
writer.finish()?;

let mut reader = ArchiveReader::open_with_password("secret.rar", &password)?;
let id = reader.unique_entry("secret.txt")?;
let data = reader.read_entry(id)?;
assert_eq!(data, b"private");
# Ok(())
# }
```

- `Password` 是唯一密码类型（自擦、`Debug` 打码、不可 `Display`、常时比较）。
- 空密码在 `OpenOptions` / `SalvageOptions` / `WriterOptions` / `AppendOptions`
  / `RecoveryOptions` 的 `password(...)` 中统一折叠为未设置。
- 读不受信任的归档时可在 `OpenOptions` 设 `max_kdf_strength`，或在
  `ExtractOptions` / `ReadOptions` 设读取上限。

## 归档注释

RAR 1.3/1.4 与 RAR 1.5/2.x 的注释写在主头内，创建时通过
`ArchiveWriter::set_archive_comment` 排队；RAR5/RAR4 3.0+
的注释推荐在完成后通过编辑器写入：

```rust,no_run
# use rar_rs::{ArchiveEditor, EditPlan};
# fn main() -> rar_rs::RarResult<()> {
let mut editor = ArchiveEditor::open("a.rar")?;
editor
    .apply(EditPlan::new().set_comment(b"archive comment\n".to_vec()))?;
# Ok(())
# }
```

- `ArchiveWriter::set_archive_comment` 在 RAR5 上返回
  `Unsupported`（不会半生效）。
- 单个已有卷可用 `set_volume_comment(path, comment)`（带密码用
  `set_volume_comment_with_password`）。

## 校验、修复与重建

- `repair_archive(src, dst)` 自动识别 RAR 1.5–4.x 与 RAR5/RAR7，返回统一的
  `RepairReport`（`outcome`、`damaged_sectors`、`is_repaired()` /
  `is_intact()`）。`repair_archive_with(src, dst, RecoveryOptions)`
  支持密码、取消与进度；例如
  `RecoveryOptions::new().password(pw).with_progress(...)`。
- 内存里的 RAR5 字节修复用 `repair_archive_bytes(input)`。
- 没有恢复记录时，用 `reconstruct_archive(src, dst)` 或 `reconstruct_archive_with(src, dst, options)` 重建到不同路径。适合原块复制的 RAR5 归档可以保留压缩和加密；没有正确密码时，`recovered()` 中的加密块不代表明文已通过校验。需要时用正确密码打开新档并检查 `verify()` 返回的失败列表。
- 无法原块复制时，STORE 策略保留目录并将可解码文件以未压缩方式重写。若存在加密头或加密成员，即使提供密码也会返回 `Unsupported`，不输出明文副本。`dropped()` 只列出已识别但丢弃的条目；另查 `skipped_damage()`，损坏的头可能让条目根本没有进入目录。
- 分卷缺失时，`rebuild_missing_volumes(first_volume)` /
  `rebuild_missing_volumes_with(first_volume, RecoveryOptions)` 从 `.rev`
  恢复卷重建缺失卷；`discover_volumes(path)`
  可先取得卷列表。重建卷不接受密码（非空 `password` 返回 `InvalidOption`）。
- 无恢复记录返回 `RarError::NoRecoveryRecord`；需要区分时可匹配
  `ErrorCode::NoRecoveryRecord`。

## 低层 codec

单个 RAR5/RAR7 成员的压缩/解压是对称的选项类型：

```rust,no_run
use rar_rs::{DecodeOptions, DictionarySize, EncodeOptions, decode, encode};

# fn main() -> rar_rs::RarResult<()> {
let data = b"repeat repeat repeat repeat";
let dict = DictionarySize::from_rar5_log(3)?;
let packed = encode(data, EncodeOptions::new(3, dict.rar5_log().unwrap()))?;
let unpacked = decode(&packed, DecodeOptions::new(3, data.len() as u64, dict))?;
assert_eq!(unpacked, data);
# Ok(())
# }
```

`DecodeOptions` 的另两个字段 `variant`（`ArchiveVersion::V50` / `V70`）与
`state`（固实链的 `&mut DecoderState`）用结构更新设置；旧五参数 `decode` 与
`decode_standalone` 已删除。`detect::find_archive_start` 返回
`ArchiveStart { family, offset }`，`ArchiveVersion::family()` / `codec()`
是容器与编解码族的查询入口。
