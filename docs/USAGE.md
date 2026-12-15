# 库用法：常见任务

面向 `rar-rs` crate 的使用者。命令行的开关与退出码见 [`CLI.md`](CLI.md)； 公开
API 的稳定性约定见 [`PITFALLS.md`](PITFALLS.md)。

三个门面按角色分工，共享同一个引擎：

- `ArchiveReader`：列举、读取、校验、解压。
- `ArchiveWriter`：创建、追加。
- `ArchiveEditor`：删除、改名、注释、恢复记录。

解压与读取需要 `&mut`：一次读取会推进归档内的流位置。

## 读取与解压

```rust,no_run
use rar_rs::{ArchiveReader, ExtractOptions};

fn main() -> rar_rs::RarResult<()> {
    let mut rar = ArchiveReader::open("a.rar")?;
    for entry in rar.entries() {
        println!("{} ({} bytes)", entry.name(), entry.size());
    }
    rar.extract_all_with_options("out", ExtractOptions::default())?;
    Ok(())
}
```

加密归档用 `ArchiveReader::open_with_password`，或
`OpenOptions::new().password(...)`。密码参数接受 `Password`、`String` 或 `&str`，
建议调用方持有 `Password`，避免把明文散落在多个 `String` 中。损坏的文件头可以走
`open_salvage` / `open_salvage_with_password`，它们尽量列出还能解析的成员。

## 只解压指定的成员

`extract_names` 按名字选成员；名字缺失返回 `RarError::MemberNotFound`， 重名返回
`RarError::AmbiguousMember`，两者都在写文件之前失败：

```rust,no_run
# use rar_rs::ArchiveReader;
# fn main() -> rar_rs::RarResult<()> {
let mut rar = ArchiveReader::open("a.rar")?;
let report = rar.extract_names(["docs/readme.md"], "out")?;
println!("wrote {}", report.written_count());
# Ok(())
# }
```

已经持有 `EntryId` 时用 `extract_ids_with_options`；只想读进内存用
`read_entry`，写到任意 `Write` 用 `copy_entry_to`。

## 进度与取消

进度和取消都挂在一次调用的 `ExtractOptions` 上，可复用、可并发：

```rust,no_run
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use rar_rs::{ArchiveReader, ExtractOptions};

# fn main() -> rar_rs::RarResult<()> {
let flag = Arc::new(AtomicBool::new(false));
let stop = flag.clone();
let options = ExtractOptions::default()
    .with_progress(move |done, total| {
        if done * 2 > total {
            stop.store(true, Ordering::Relaxed);
        }
    })
    .with_cancel(flag);

let mut rar = ArchiveReader::open("a.rar")?;
let result = rar.extract_all_with_options("out", options);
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

`with_member_progress` 额外给出成员序号。门面上的 `set_cancel_flag`
已弃用（仍保留给整条命令级别的取消），按次调用请优先用 `with_cancel`。

## 错误

所有入口返回 `RarError`：

- `code()` 给出稳定的 `ErrorCode`，适合分支和日志字段。
- `io_error()` 取出底层 `std::io::Error`（若有），可看 `kind()`。
- 打开/创建失败会带路径前缀，例如
  `open a.rar: I/O error: 系统找不到指定的文件。 (os error 2)`。
- 对外的错误信息是给人读的；不要按字符串匹配，匹配用 `code()`。

## 修改已有归档

编辑按事务提交：`delete_entries` / `rename_entries` 成功返回数量，
失败时归档保持原样，之前发出的 `EntryId` 全部失效。

```rust,no_run
# use rar_rs::ArchiveEditor;
# fn main() -> rar_rs::RarResult<()> {
let mut editor = ArchiveEditor::open("a.rar")?;
let id = editor.entries().next().expect("non-empty").id();
editor.rename_entries(&[(id, "new-name.txt".into())])?;
// 改名后旧 id 失效；按新名字重新取 id 再删。
let new_id = editor
    .entries_named("new-name.txt")
    .next()
    .expect("renamed")
    .id();
editor.delete_entries(&[new_id])?;
# Ok(())
# }
```

批量操作可以用 `EditPlan` 先攒计划再一次提交（`delete` / `rename` /
`set_comment`），适合需要原子性的多步修改。

## 创建

```rust,no_run
use rar_rs::{ArchiveWriter, EntryWriteOptions};

# fn main() -> rar_rs::RarResult<()> {
let mut writer = ArchiveWriter::create("new.rar")?;
writer.add_bytes("hello.txt", b"hello", EntryWriteOptions::new())?;
writer.finish()?;
# Ok(())
# }
```

`WriterOptions` 控制容器版本、固实、恢复记录、卷大小等；默认值对应 CLI
的默认行为。版本字符串可用 `ArchiveVersion` 的 `FromStr` 解析（如
`"v70".parse::<ArchiveVersion>()?`），字典大小用 `DictionarySize::parse("32m")`
或 `"32m".parse::<DictionarySize>()?`（v70 的非 2 次幂大小用
`DictionarySize::parse_bytes("6m")`），线程数通过
`ThreadCount::from(4)`（`0` / `ThreadCount::AUTOMATIC` 表示自动）。

## 加密归档

写侧设置密码；`encrypt_headers(true)` 会连文件名和目录结构一起加密：

```rust,no_run
use rar_rs::{ArchiveReader, ArchiveWriter, EntryWriteOptions, Password, WriterOptions};

# fn main() -> rar_rs::RarResult<()> {
let password = Password::from("correct horse battery staple");
let options = WriterOptions::new()
    .password(&password)
    .encrypt_headers(true);
let mut writer = ArchiveWriter::create_with("secret.rar", options)?;
writer.add_bytes("secret.txt", b"private", EntryWriteOptions::new())?;
writer.finish()?;

let mut reader = ArchiveReader::open_with_password("secret.rar", &password)?;
let id = reader.unique_entry("secret.txt")?;
let data = reader.read_entry(id)?;
assert_eq!(data, b"private");
# Ok(())
# }
```

空密码等同于未设置密码：`WriterOptions` / `AppendOptions` / `OpenOptions` /
`SalvageOptions` 的 `password(...)` 会丢弃空字符串，可用 `Password::is_empty()`
自行判断一个已持有的密码值。

读不受信任的归档时可以给 `OpenOptions` / `ExtractOptions` 设
`max_kdf_strength` 上限，避免恶意头字段把 CPU 拖在密钥派生上。

## 元数据、时间与链接

`ArchiveMetadata` 是归档头里 `-ams` 保存的原名与创建时间；
`ArchiveEntry` 提供成员元数据及规范化后的时间访问器：

```rust,no_run
use rar_rs::ArchiveReader;

# fn main() -> rar_rs::RarResult<()> {
let mut reader = ArchiveReader::open("a.rar")?;
if let Some(metadata) = reader.archive_metadata()? {
    println!("original: {} at {:?}", metadata.name, metadata.time);
}
for entry in reader.entries() {
    println!(
        "{}: {} bytes, modified {:?}",
        entry.name(),
        entry.size(),
        entry.modified_time()
    );
    if let Some(redirect) = entry.redirect() {
        println!("  {:?} -> {}", redirect.kind, redirect.target);
    }
}
# Ok(())
# }
```

- 时间：`modified_time` / `created_time` / `accessed_time` 返回
  `Option<SystemTime>`，自动归一化 RAR 1.3–4.x 的本地民用时间；需要原始字段时
  仍可用 `mtime()` / `ctime()` / `atime()`。
- 成员还提供 `owner()` / `group()`、`blake2sp_hash()`（`-htb` 归档）和
  `is_encrypted()`（覆盖 RAR 1.3–4.x 与 RAR5 成员载荷）；归档级
  `headers_encrypted()` 覆盖 RAR4/RAR5 的 `-hp`。
- 编辑已有归档时可调用
  `ArchiveEditor::save_archive_metadata(true)`（或
  `save_archive_metadata_with_time(true, time)`）在下次重写时保存/轮换 `-ams`
  记录。
- 链接/副本成员用 `Redirect { kind, target }` 表示；写入用
  `RedirectMember::new(name, kind, target)` 加
  `ArchiveWriter::add_redirect_member`。

## 批量创建与目录成员

一次准备多个成员时用 `add_batch`；`WriteEntry` 显式区分路径、字节和目录头：

```rust,no_run
use std::path::Path;

use rar_rs::{ArchiveWriter, CompressionLevel, EntryWriteOptions, WriteEntry};

# fn main() -> rar_rs::RarResult<()> {
let mut writer = ArchiveWriter::create("batch.rar")?;
let stored = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
writer.add_batch(&[
    WriteEntry::bytes("hello.txt", b"hello"),
    WriteEntry::Path {
        path: Path::new("src/main.rs"),
        name: Some("src/main.rs"),
        options: stored,
    },
    WriteEntry::directory(Path::new("empty")),
])?;
writer.finish()?;
# Ok(())
# }
```

`WriteEntry::Path` 对目录递归加入全部子项；`WriteEntry::directory` /
`ArchiveWriter::add_directory` 只写目录头。`add_directory_path(path)` 用路径的
basename 作为归档内名字。

## 校验、修复与重建

- `ArchiveReader::verify` / `verify_ids` 校验成员并返回
  `VerificationReport`（失败成员保留在 `failures()` 中）。
- `repair_archive_path(src, dst)` 使用内联恢复记录修复 RAR5 单卷；RAR4 用
  `repair_legacy_archive_path`，带密码时用
  `repair_legacy_archive_path_with_password`。
- 没有恢复记录时，`reconstruct_archive_path(src, dst)` 解码并校验可读成员重建
  新档，`*_with_password` 处理加密归档。
- 分卷缺失时，`rebuild_missing_volumes(first_volume)` 从 `.rev` 恢复卷重建缺失
  卷；`discover_volumes(path)` 可先取得卷列表。
