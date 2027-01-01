# 公开 API 契约（库与绑定）

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **一个动作一条主路径**：默认最短名字，完整控制用唯一的 `_with(Options)`；
  公开面不保留 `_with_options` 或 `*_with_report` 这类同义变体，也不为同一能力
  同时提供 `bool` 和 report 两种返回（`repair_archive*` 统一返回
  `RepairReport`）。`_with_password` 只留给开门（`open_with_password` /
  `open_salvage_with_password`）与卷注释这类高频快捷入口，且内部走与完整选项相同的
  路径。
- **取消与进度统一挂在选项上**：`CancelToken` 是唯一取消类型（`Clone`、共享
  `AtomicBool`、实现 `From<Arc<AtomicBool>>`）；整命令用途传给 `OpenOptions` /
  `SalvageOptions` / `WriterOptions` / `AppendOptions` / `EditOptions` /
  `RecoveryOptions`，按次覆盖用 `ExtractOptions` / `ReadOptions` 的
  `with_cancel`。句柄上不再有可变的 `set_cancel_flag`、`set_overwrite_prompt`
  或公开的 `set_*_callback` 设置器。回调 panic 必须被隔离且不得毒化内部锁：
  `hooks` 的 `CallbackSlot` / `ProgressHandle` 是唯一实现
  （`catch_unwind` + `unwrap_or_else(poisoned.into_inner())`），回归
  `api_contract::panicking_progress_callback_does_not_poison_or_abort_extraction`
  与
  `hooks::progress::tests::panicking_callback_does_not_poison_later_reports`。
- **读与抽取选项分离**：`ReadOptions` 只承载解码/内存上限、线程、取消与进度，供
  `read_entry_with` / `copy_entry_to_with` / `verify_with` / `verify_ids_with`
  复用；`ExtractOptions` 额外承载 `PathLayout`、`ExistingFilePolicy`、
  `MarkOfTheWeb`、时间/属性恢复、链接与错误策略。两者共享 `pub(crate)` 的
  `ReadLimits` / `Hooks` 投影，默认安全上限保持一致（4 GiB 成员 / 32 GiB 总量 /
  4 GiB 字典 / 64 MiB 元数据）；CLI 与 N-API 显式解除上限以保持流式行为。
- **覆盖策略不可表达矛盾组合**：`ExistingFilePolicy { Overwrite, Skip, Rename, Freshen, Update, Ask(Arc<OverwritePrompt>) }`
  取代五个互斥 bool；`Ask` 的提示
  语在选项里，`Quit` 是
  `Cancelled`，没有回答覆盖时跳过。`PathLayout { Preserve, Flat }` 取代
  `flat_paths`；`TimePrecision { Nanoseconds, Seconds }` 取代
  `time_precision_seconds`。
- **成员与归档词汇**：`Entry<'a>` 是目录视图（带 `id()`），`EntryMetadata` 是
  owned 元数据；`EntryKind { File, Directory, Redirect(RedirectType) }` 与
  `is_dir()`（只对真实目录为 true，junction/symlink 归 `Redirect`）配对；
  `Checksum` 区分 CRC32 / BLAKE2sp / RAR13；原始时间字段走 `raw_*` /
  `RawTimes`，规范化时间走 `modified_time()` / `created_time()` /
  `accessed_time()`；归档级状态一次扫描收进 `ArchiveInfo`（访问不做 I/O），
  `-ams` 原名/时间叫 `ArchiveOrigin` / `archive_origin()`。
- **恢复 API 自动分派**：`repair_archive` / `repair_archive_with` 同时处理
  RAR4/RAR5（路径），内存 RAR5 字节用 `repair_archive_bytes`；
  `reconstruct_archive` / `reconstruct_archive_with` 与
  `rebuild_missing_volumes` / `_with` 共用 `RecoveryOptions`；无恢复记录是
  `RarError::NoRecoveryRecord` / `ErrorCode::NoRecoveryRecord`，缺卷是结构化的
  `RarError::MissingVolume { member, .. }`，不再以消息字符串解析作为公开契约。
- **`ArchiveWriter` 写侧一致**：`add_path` / `add_bytes` / `add_directory`
  有默认
  选项短入口，`_with` 接 `EntryWriteOptions`；`add_directory_as` 与
  `add_redirect(RedirectMember)` 对齐命名；`WriterOptions` / `AppendOptions`
  共享
  元数据投影并在打开追加时校验容器不支持的组合（`InvalidOption`）；RAR5 的
  `set_archive_comment` 明确返回 `Unsupported`，走
  `ArchiveEditor::apply(EditPlan::set_comment(..))` 或 `set_volume_comment`。
  `EditOp::SetArchiveOrigin` 把 `-ams` 写入变成 plan 项，RAR4 不再静默忽略。
- **低层 codec 与发现**：`DecodeOptions::new(method, unpacked_size, dictionary)`
  `decode(data, DecodeOptions)` 是唯一公开解码入口（`decode_standalone` 已删）；
  `ArchiveFamily` 与 `ArchiveVersion::family()` / `codec()` 同住 `version`，
  `detect::find_archive_start` 返回 `ArchiveStart { family, offset }`。
- **错误类别必须一路传到消费者**：库的 `ErrorCode`（19
  类）是稳定分类，**不许**在某一层被压成"参数错/一般失败"两个桶——CLI 用它映射 11
  个退出码，绑定用它填 `RarError.rarCode`。napi-rs 只能经 `napi_create_error`
  抛错，而它唯一可配的字段 `code` 被锁死为 status 串，**Rust
  侧无法挂自定义属性**；因此类别随消息走（`[rar-rs:<code>] …`，`src/error.rs` 的
  `message_with_code`），由手写入口 `rar-rs.js` 解析成
  `RarError { code, rarCode }`。契约由
  `error::tests::every_library_category_keeps_its_code_and_status` 与 JS
  `every rejection is a RarError carrying a stable rarCode` 钉住。
- **密码只有一个类型：`Password`（自擦、不可 `Display`）**：
  `CreateOptions::password`、
  `OpenOptions::password`、`WriterOptions::password`、`AppendOptions::password`
  与 `RarArchive::password` 都是 `Option<Password>`（定义在 `options.rs`，根部
  `pub use options::Password`）。内部是 `Zeroizing<String>`——`Clone`
  也擦、`Drop` 也擦；`Debug` 打印 `<redacted>`，**故意不实现
  `Display`**；`Deref<Target = str>` 只为让 `options.password.as_deref()`
  这类既有调用点继续编译，真要正文走 `expose()`（好 grep）。`PartialEq` 用
  `crypto::constant_time_eq`。空密码在选项 builder / shell 入口统一折叠为
  `None`（`Password::is_empty`），绝不能让 `Some("")` 进入加密分支。
  **新增字段或新入口时别再退回 `String`**：那等于把「随手 clone 一份、`{:?}`
  打进日志、drop 后堆里还留着」重新引进来。 argv（`-p<值>`）、调用方自己的
  `String`、绑定侧 JS 堆里的副本都在本类型之外， 文档不许承诺擦掉它们。
- **无标记的错误按 status 判类，不许一律当 internal**：绑定自己做的标量校验
  （`level`/`threads`/`volumeSize`/条目的 `kind`·`path`·`data`）抛的是裸
  `InvalidArg`，那是调用方**能修**的参数错 → `invalid_option`；只有 `internal`
  才是绑定自身的 bug（panic 防火墙）。把两者混为一谈会让消费者以为要用例上报。
- **`ExtractErrorPolicy`
  的两种语义都要在文档里说清**：`Abort`（默认＝官方）在第一个失败成员处中止并返回该错误；`Collect`
  记录进 `ExtractionReport::failures` 后继续，
  **整轮仍算成功**（是否把"部分成功"当失败由调用方判断，本层不猜）。**取消永不收集**，始终中止。绑定侧即
  `ExtractArchiveOptions.collectErrors` + `ExtractionResult.failures`。
  **两条抽取路径必须共用同一个实现**（`members.rs::record_member_outcome`），
  否则同一个 `ExtractOptions` 会因为「id 列表是否恰好覆盖整档」而给出两种行为
  ——CLI 的每一次带选择器的 `x`/`e` 都走按 id 那条，2026-09-30 修的就是它： 按 id
  路径曾经直接 `?` 抛出，`Collect` 静默退化成 `Abort`。
- **进度 sink 只借用，绝不取走**：私有的进度槽（`hooks` 的 `CallbackSlot`）是
  共享的 `Arc<Mutex<Option<Box<dyn FnMut>>>>`，抽取**不得**把调用方的闭包从槽里
  移进本轮 tracker——`ExtractOptions` 是 `Clone` 且文档承诺「克隆体报告给同一个
  回调」，取走之后第二轮静默无报告，而被清空的 `Option` 看起来只是"没装回调"。
  正确做法（`members.rs::start_progress`）：克隆槽，把槽调用**包**进本轮
  tracker，
  逐成员基线留在 tracker 里，于是复用同一 options 值的两轮各自从 0 走到自己的
  `total`。同理，`bytes_total` 是**本轮将写的成员**之和：按 id
  抽取 时是被选中的那些，否则过滤抽取永远走不到 100%。
