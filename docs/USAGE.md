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
`OpenOptions::new().password(...)`。损坏的文件头可以走
`open_salvage`，它尽量列出还能解析的成员。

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
的默认行为。
