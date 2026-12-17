# ADR 0014: 内部接口的一致性、可扩展性与人体工学

- Status: accepted（核心接口收敛已落地；余下文件级拆分见 ADR 0015 修订记录）
- Date: 2026-12-15
- Related:
  [ADR 0006](0006-public-api-convergence.md)（公开面收敛到角色门面）、[ADR 0007](0007-raw-feature-retired.md)（低层边界）、[ADR 0008](0008-one-way-family-layering.md)（单向分层与
  `Engine` 接缝）、[ADR 0013](0013-public-api-experience.md)（公开 API 体验）
- Scope: `crates/rar` 的 `pub(crate)` 接口、`#[doc(hidden)] pub mod internal`
  工作区接缝、`crates/rar-cli` 的共享模块接口；**不改**受支持的公开 API、CLI
  开关、输出文案、退出码或归档字节

## Context

ADR 0013 把公开面收敛成“角色门面 + 统一的 `_with(Options)` +
命名结果类型”，方向是对的；但公开面之下的内部接口仍保留着多年增量演进的结构。CLI、N-API、examples、benches
和测试都要直接使用这些接口，所以它们的命名、状态归属和错误形状会直接决定“改一个功能要碰多少处、会不会漏一处、下一个人能不能看懂”。

下面的问题都不是风格洁癖，而是已经在源码里可见的重复定义、脆弱约定和近似同义的入口。

### 1. 选项有四套以上本体，校验散落在四处

同一个写策略在内部被反复搬运和抄写：

- 公开 builder `WriterOptions` /
  `AppendOptions`（`archive/writer/options.rs`）持有一份字段；
- `into_legacy()` 逐字段投影成
  `CreateOptions`（`options/write.rs`），其中又有一份
  `solid: bool + solid_reset`、`quick_open + quick_open_auto`、`recovery_percent + recovery_sectors`、`recovery_volumes_percent + recovery_volume_count`
  等可由布尔组合出矛盾状态的字段；
- `AppendOptions::to_settings()` 又投影成 `AppendSettings`，而 `AppendSettings`
  与 `CreateOptions` 都各自字段式地保存
  `save_ctime/save_atime/save_mtime/time_precision_seconds/...`；
- `WriterOptions` / `AppendOptions` 共享的 `WriteMetadataSettings` 与引擎里的
  `MetadataSettings` 又是两份同义字段；
- 校验因此分成
  `WriterOptions::validate`、`CreateOptions::validate`、`archive/create.rs::validate_write_options`、`validate_append_settings`、`WriteOptionFlags::{from_writer, from_create}`、`format::rar4::create::Rar4WriteOptions`、`format::rar13::create::Rar13WriteOptions`
  多处；源码注释自己都在解释“保持两个 surface 不漂移”。

每加一个成员级选项，至少要改字段、builder、两个投影、校验标志和两份 family
参数。漏一处时编译器未必报错，因为缺省值常常碰巧是合法值。

### 2. 单次操作选项混进了会话状态，回调有五套实现

- `ReadState` 里长期放着一个 `extract_options`，`read_at_index_with_options` /
  `extract_all_with` 等入口把本次调用的 `ExtractOptions`
  写回引擎状态；`format/shared/extract/members.rs::prepare_extraction`
  还要靠“先把 options 装进状态，再补扫
  catalog，因为补扫会读它们”这种顺序约定。`ReadOptions::into_extract_options()`
  又把只读限制投影成一份伪造的 `ExtractOptions`，于是 `ReadOptions` 与
  `ExtractOptions` 的语义边界靠转换函数维持。
- 进度/取消在至少五处各写一遍锁、`catch_unwind`、毒化恢复和
  `Arc<Mutex<Option<Box<...>>>>`：
  - `options/read.rs` 的 `ExtractionProgress` / `ExtractionCallback` /
    `ExtractionMemberBytes` / `ExtractionMemberBytesCallback` /
    `ProgressHooks`；
  - `archive/writer/options.rs` 的
    `WriterHooks`（总进度槽、成员进度槽、卷起点槽各自一套）；
  - `write_progress.rs` 的 `ProgressTracker`；
  - `extract_progress.rs` 的 `MemberByteCounter` 与
    `report_member_done`（参数甚至是 `&Option<ExtractionProgress>`）；
  - `recovery/mod.rs` 的 `RecoveryOptions::progress_callback`。
- 取消同时存在 `CancelToken`、`Arc<AtomicBool>`、`Option<&AtomicBool>`
  三种形状：公开 options 用 `CancelToken`，`RarArchive::cancel` 和 `Engine` 的
  `cancel_flag()` / `cancel_token()` 退回裸
  `Arc<AtomicBool>`，`recovery::RecoveryOptions::cancel_flag()`
  又是裸引用。`WriterHooks::install` 调用
  `archive.set_cancel_flag(Some(flag.into_arc()))`，`ArchiveReader::with_run_cancel_flag`
  再临时改写引擎上的同一字段。
- 写进度槽位靠 `RarArchive::progress_member` 这个裸字段和
  `with_single_member_progress_slot` / `add_batch` 末尾的
  `self.progress_member = entries.len()` 手工接力；`editor.rs`
  还要在编辑前后保存/恢复这个字段。这是一个任何新写入路径都可能忘记的隐式协议。

### 3. 内部接缝的命名与入口形状仍然历史化

- ADR 0013 已经删掉了公开面的 `_with_options`，但 `archive/ops.rs` 和
  `format/shared/extract/read.rs` 里仍是
  `read_at_index_with_options`、`read_to_writer_at_index_with_options`、`extract_at_index_with_options`、`extract_index_with_options`；后两个名字只差一个词，区别只是“是否写入外部
  report”，非常容易调错。
- 公开门面叫 `read_entry_with` / `copy_entry_to_with` /
  `extract_entry_with`，内部却叫 `read_at_index_with_options`
  等；`extract_all_with` 又是门面和引擎同名。一个动作在门面和 `format/shared`
  各有一套近义名字，读代码时需要在脑中做映射表。
- `format/shared/extract/read.rs` 只有 38 行却单独成模块，和 `members.rs`
  重复同一组 `_with_options` 入口；`extract_at_index_with_options`
  内部又只是调用 `extract_index_with_options` 并新建 report。
- `format/shared/write_ops.rs` 用 `&mut dyn Engine` 加裸 `compression_level: u8`
  分发，出现
  `add_rar4_data(cx, name, data, level, mtime, mtime_ns, None, None, None, None)`
  这种 10 个位置参数、尾部一串语义不明的
  `None`；`add_redirect_with_time_and_size` 收 `redir_type: u64`
  和拆开的时间字段，把公开面已有的 `RedirectType`/`RedirectMember`
  重新降级成原始数字。
- `CompressionLevel` 明明已经是公开值类型，却因为住在
  `archive/writer/options.rs`，按单向分层 `format` 不能引用它，只能在内部重新用
  `u8`。同类的共享词汇下沉只做了一半（`ThreadCount`、`DictionarySize` 已在
  `options`）。
- 内部还有不少 tuple
  返回：`OpenOptions::into_parts() -> (Option<Password>, ScanStrategy, Option<u8>, Option<CancelToken>)`、`progress_slot() -> Option<(Arc<Mutex<ProgressTracker>>, usize)>`、`add_batch_parallel -> RarResult<Option<()>>`、`DecodedPayload.truncated: Option<(usize, usize)>`。公开面要求“返回数据命名化”，内部调用点同样需要可读性。

### 4. 索引、令牌和归档事实没有单一所有者

- 目录本体 `RarArchive::entries: Vec<ArchiveEntry>`、令牌
  `ReadState::catalog_token`、`allocate_catalog_token()`（在
  `archive/entries.rs`）、迭代器
  `Entries::new(catalog_token, &entries)`、`EntryId::resolve(entries, token)`
  分散在多个文件；每次扫描结束都要记得 `cx.reset_catalog_token()`。`EntryId`
  的身份规则虽然写在一处，但“发布新目录 +
  轮换令牌”不是原子操作，调用顺序靠约定。
- `ArchiveEntry` 只是 `EntryMetadata`
  的内部别名（`pub type ArchiveEntry = EntryMetadata`），但
  `format`、`archive`、测试和文档全在用 `ArchiveEntry`；ADR 0013
  已经把公开名统一为 `EntryMetadata`，内部还留着一层没有收益的别名。
- `headers_encrypted` 同时存在
  `RarArchive::header_encryption`、`ReadState::header_encrypted`、`LegacyReadState::header_encrypted`
  三处，`headers_encrypted()` 调用 `probe_header_encryption`
  再拼一次；`ArchiveReader::info()` 自己从 `read_ctx` 的十余个字段手工拼
  `ArchiveInfo`/`ArchiveHealth`，`ArchiveReader` 又把其中若干字段逐个暴露成
  getter。扫描过程中的“事实”和“损坏位”都是散字段。
- 索引几乎全是裸 `usize`：catalog 索引、`EntryId`
  内的索引、写批次的成员槽位、`StreamRecord::owner_index`、`current_volume_index`、长期性的
  `progress_member`。公开回调把 `usize` 的语义写在文档里（读侧是 catalog
  index，写侧是 batch position），内部调用点只能靠变量名区分。

### 5. `Engine` 能力分组是对的，但方法仍允许绕过不变量

ADR 0008 的六组能力 trait
已经让“每次调用属于哪种能力”可见，但当前实现还有三个问题：

- `EngineState` 复制了一组容器谓词 `is_rar15_to40` / `is_rar13` /
  `is_rar13_to40` / `is_rar50_plus`，与 `ArchiveVersion` 上的同名谓词和
  `ArchiveFamily` 形成三套判断；`family()` 已经存在。
- 能力 trait 暴露大量 `read_ctx_mut()` / `write_ctx_mut()` /
  `Parts.entries: &mut Vec<_>` / `set_family` / `set_volume_paths` /
  `set_sfx_offset` / `set_stream` / `set_progress_member`
  这类原始可变入口。注释说不变量由引擎维护，但任何 `format` 文件都能绕过 trait
  直接改 `cx.write_ctx_mut().solid.*`、`cx.read_ctx_mut().extract_options` 或
  `entries`，`push_entry` 等服务的唯一入口地位不是强制的。
- 读取、打开初始化、写入运行时服务全塞在同一个 `Engine` 上：打开阶段用 `set_*`
  写身份；正常操作也能调这些 setter；`VolumeOps`
  混合身份查询（`path`、`volume_paths`、`sfx_offset`）、打开写回（`set_*`）、命令（`start_next_volume`）和几何预算（`recovery_volume_reserve`、`quick_open_volume_reserve`、`volume_term`）；`WriteServices`
  混合线程、进度、取消、quick-open 记录和 solid 帧开始。`volume_term`
  这个名字来自逆向函数名，内部读者看不出它回答的是“卷尾留给 end block / RR
  的终止位置”。
- `Parts` 暴露裸 `password: Option<&str>`、`cancel: Option<&AtomicBool>`，并包含
  `read: &mut Option<Box<ReadState>>`
  等整个状态块；它是必要的借用拆分，但不应成为绕过服务层的后门。

### 6. `#[doc(hidden)] internal` 是工作区杂物抽屉

`lib.rs::internal` 现在平铺导出：

- 基准用的并行编码内部类型（`EncoderState`、`encode_chunked_mt`、`FilterSpec`、`encode_with_*_filter*`、`encode_raw`、`encode_chunked_continue`
  等）和流分析类型（`BlockStat`、`StreamAnalysis`、`TraceSymbol`、`analyze_stream`）；
- CLI 事务用的 `StagedCopy`、`StagedVolumeSet`；
- 测试过滤暂存文件用的 `is_staging_name`；
- 卷集判断用的 `rev_name_belongs_to_set`；
- `time` 模块整体。

其中
`StagedVolumeSet::create(dest, legacy_rev_owned: fn(&Path, &str, &str) -> bool)`
把 `recovery::rev3` 的卷名知识反向注入给 `fs`，为了不让 `fs` 依赖
`recovery`，只能把内部函数 `rev_name_belongs_to_set` 提升成 `internal`
导出，再让 CLI 通过 `rar_rs::internal::rev_name_belongs_to_set` 传回去。CLI
还要写 `rar_rs::internal::time::*` 这种深路径。`internal`
没有说明每个导出服务谁、哪些可以删、稳定性边界是什么，任何实现需要的类型都可以顺手
`pub use` 进来。

`fs/atomic` 里同时存在 `pub(crate) StagedFile`（`create(dest)` 给新文件）与两个
`#[doc(hidden)] pub` 类型
`StagedCopy`（复制已有文件）、`StagedVolumeSet`（卷集）；三者的
`commit(&mut self)` 都不消耗句柄，一个已提交的句柄从类型上仍可再次
`commit`/继续使用。`StagedSet::new` 还会在构造时顺便恢复中断提交，副作用藏在
`new` 里。

### 7. CLI 共享层是超大模块 + 全局状态 + 手工搬运

- `crates/rar-cli` 的 `lib.rs` 是空文档桩，三个二进制通过
  `#[path = "../../common.rs"] mod common;`
  各自把同一批共享模块编译一遍（`rar`、`unrar`、`rar-sfx` 各自形成一套
  `crate::…`）。共享模块里的 `pub fn`
  只在这三个二进制内部可见，测试只能通过跑二进制间接覆盖；为了同时服务 `rar` 和
  `unrar`，源码里散落 `#[allow(dead_code)]` 和“only the `rar` binary
  writes”的注释。
- `ops.rs` 有 2685
  行，混合打开策略、列表排版、提取编排、校验报告、诊断文案、缺失卷查找、大小限制、版本选择和归档掩码循环。`common.rs`
  1486 行、`name_policy.rs` 1611 行、`bin/rar/args.rs` 1073
  行、`bin/rar/create.rs` 1324
  行。它们不是“单文件所以不好”，而是职责边界不在模块边界上。
- 打开同一份归档有四个近名入口：`open_reader`（完整扫描失败后
  salvage）、`open_reader_for_write`（缺卷改报
  `Cannot modify volume`）、`open_reader_for_print`（缺卷时保留 salvage catalog
  并返回首个缺失卷）、`open_reader_quick`（`QuickOpenComplete` 加
  salvage）。它们共享 80%
  逻辑，差异靠注释和重试调用顺序表达；`open_reader_for_print` 返回
  `(ArchiveReader, Option<PathBuf>)`，`open_reader` 返回
  `ArchiveReader`，调用方必须记住哪个入口会吞缺卷、哪个会把
  `TRUNCATED_SERVICE`/`TRUNCATED_CATALOG` 全局静态置位。
- `ops::TRUNCATED_SERVICE`、`ops::TRUNCATED_CATALOG`、`ops::TIME_LIMIT`、`output::QUIET/SILENT/ERR`、`progress`
  的全局 `Mutex<State>`、`charset` 的全局配置共同决定控制流和输出；`finish_read`
  读取静态变量决定退出码，测试或命令之间没有显式的状态边界。
- `CliError` 的退出码映射有三个入口：`From<RarError>`、`error::open_error`，以及
  `bin/rar/main.rs::as_create_error` 事后把 exit 6 改成
  9。调用方漏用哪一个就得到错误退出码；`CliError` 还把
  `RarError::MissingVolume { member, message }` 里的成员名复制成自己的
  `missing_volume_member: Option<String>`。
- `bin/rar/args.rs` 的 `as_files_args` / `as_create_args`
  手工逐字段复制近百个字段（包括一长串显式
  `false`/`None`/`Vec::new()`）。`ops::ExtractRequest`
  的注释明确记录过“曾因为用了 `..Default::default()` 把 `-x/-n`
  掩码静默清零”，只好取消 `Default`
  并靠每个调用点写全字段来防错；这仍是靠人记性而不是靠类型。
- 大小/单位解析有四个近名函数：`parse_mdx_size`（无单位默认
  GiB）、`parse_byte_size`（无单位默认字节）、`parse_winrar_size`（大小写后缀区分
  1024/1000，无单位默认千字节）、`parse_threads`；都返回
  `Result<_, String>`，各调用点自行决定转 `CliError` 的时机和消息。
- 通配符/名称匹配至少有三份实现或包装：`selector::mask_match` /
  `name_matches`、`name_policy` 里的组件匹配与
  `member_matches`、`bin/rar/args.rs::wildcard_match`、`filters::arg_to_name` 对
  `name_policy::arg_to_name` 的薄包装，以及
  `ops::matches_filter`。它们的语义差异有历史原因（选成员 vs
  收集文件路径），但差异没有集中成可读的参数或模块。

## 设计目标

1. **一个概念只有一个所有者。**
   选项/策略、目录与身份、进度与取消、卷命名与预算、事务提交分别只有一个定义点；其它地方只借用或投影一次。
2. **策略是不可变的值，运行状态与会话状态分开。**
   选项在入口校验一次，转成内部策略值；`RarArchive`
   只保存跨调用存活的会话状态（目录、流、solid
   编解码器、待提交事务、扫描事实）；单次操作的限制、预算、报告、进度放进本次调用创建的运行上下文，不写回引擎当环境变量。
3. **让非法组合无法表达。** 互斥选择用枚举，不用两个独立
   `Option`/`bool`；不同身份的索引用内部
   newtype；事务句柄在提交时消耗自身；设置选项通过语义方法而不是可随意改的字段。
4. **一个动作一条内部主路径，命名与公开词汇对齐。**
   内部也遵守“默认行为一个短动词、带策略用
   `_with`”的规则；类型已经在签名里说明是 options 时不再加
   `_with_options`；删除近似同义的双入口；超过三个位置参数就用命名请求结构体。
5. **能力按用途分组，结构体字段不绕过不变量。**
   打开初始化、目录发布、卷预算、写运行时、solid
   链各自有明确接口；正常操作拿不到初始化
   setter，也不能直接改目录/进度槽位/卷计数；`format`
   需要什么能力就取什么能力，不靠 `is_rar*` 布尔猜。
6. **工作区接缝少而清晰、有消费者和边界。** `rar_rs::internal`
   按用途分模块，每一项都能说出唯一消费方；不做第二套公开 API。`rar-cli`
   的共享代码也遵守同一原则。
7. **CLI 是“解析 → 请求值 → 校验 → 执行 → 结果/诊断 → 退出码”。**
   控制流状态（超时、损坏/截断警告、只读/缺卷策略）通过返回值和显式上下文传递，不藏在全局静态里；纯解析/匹配/映射函数可单测。
8. **不做过度抽象。** 不引入泛型状态机、每函数一
   trait、依赖注入框架或新的公开类型；保持 ADR 0008 的分层与 `&mut dyn Engine`
   接缝，做的是收口和去重，不是重写架构。

非目标：不改归档字节、压缩率、CLI 开关/文案/退出码；不改公开 API 签名；不把
legacy/`recovery` 做成 feature；不合并三个容器的实现；不把 `rar-cli`
做成对外承诺的库 API。

## 目标设计

### 1. 内部模块与词汇归属

分层方向保持不变：

```
archive (门面 + RarArchive 会话)
  -> format (rar13/rar4/rar5 + shared 派发)
  -> engine (Engine 能力接缝 + 目录/状态词汇)
  -> options / model / hooks / fs / crypto / codec
根级叶子: detect / version / vint / time / error / platform
recovery 在 format 之上；wire 是受支持的低层导出
```

调整两处词汇归属，消除“下层不能引用上层类型只好用裸 primitive”的根因：

- `CompressionLevel`、`SolidMode` 从 `archive/writer/options.rs` 移到
  `options`（或 `model` 中与输入策略同级的模块），`archive`
  继续重导出保持公开路径不变；`format`/`engine` 直接用类型，不再传 `u8`。
- 新建叶子模块 `hooks`（或 `progress`）：包含 `CancelToken` 的实现、通用回调槽
  `CallbackSlot`、进度 tracker/handle 和成员字节计数器。`CancelToken` 仍由
  `options` 公开重导出（公开路径不变）。这替换 `options/read.rs`
  里的原始类型别名、`write_progress.rs`、`extract_progress.rs`
  里的重复实现。依赖方向为
  `options -> hooks`、`engine -> hooks`、`format -> hooks`、`recovery -> hooks`。

### 2. 选项：公开 builder 只包一层内部策略

内部只保留规范化策略值，公开 options 是它们的薄 builder；builder 的 setter
直接改策略字段，入口只做一次 `into_policy()`/`validate()`，不再有
`into_legacy`、`to_settings`、`from_writer`/`from_create` 这类手工字段搬运。

```rust
// options 内部（示意）
pub(crate) struct WritePolicy {
    pub format: ArchiveVersion,
    pub solid: SolidPolicy,                 // Off | Continuous | PerVolume | PerExtension
    pub quick_open: QuickOpenPolicy,        // Off | Automatic | Always
    pub locator: LocatorPolicy,             // Default | EstimatedSize(u64)
    pub encryption: EncryptionPolicy,       // password, headers, kdf_strength
    pub recovery: RecoveryPolicy,           // record: RecoveryRecordChoice, volumes: RecoveryVolumesChoice
    pub volumes: VolumePolicy,              // Single | Size(u64) | Sizes(Vec<u64>), numbering
    pub dictionary: DictionaryPolicy,       // Auto | Rar5Log(u8) | Rar7Bytes(u64) | Rar4Bits(u8)
    pub member: MemberPolicy,               // times/precision, owner, streams, attributes, blake2, filters
    pub threads: Option<ThreadCount>,
}

pub(crate) enum RecoveryRecordChoice { None, Percent(u8), Sectors(u32) }
pub(crate) enum RecoveryVolumesChoice { None, Percent(u8), Count(u32) }
pub(crate) enum QuickOpenPolicy { Off, Automatic, Always }
pub(crate) struct TimePolicy {
    pub mtime: bool,
    pub ctime: bool,
    pub atime: bool,
    pub precision: TimePrecision,
}
```

- 公开 `WriterOptions` / `AppendOptions` 保留现有类型名和所有 builder
  方法，内部变成 `{ policy: WritePolicy, hooks: Hooks }` 与
  `{ policy: AppendPolicy, hooks: Hooks }`；`AppendPolicy` 复用
  `MemberPolicy`、字典/线程/卷策略，不再有 `WriteMetadataSettings` 和
  `AppendSettings`。
- `CreateOptions`、`CreateOptions::validate`、`WriteMetadataSettings`、`AppendSettings`、`WriteOptionFlags`、`Rar4WriteOptions`、`Rar13WriteOptions`
  全部消失或退化为私有借用视图；`WritePolicy::validate()`
  是所有通用规则（互斥、范围、密码/头加密、恢复卷依赖卷大小等）的唯一实现。容器能力差异由
  `format::validate_write_policy(&policy)` 做一次 `match family` 派发，family
  内部拿到 `&WritePolicy`（或只读子视图），不再从三套 flag 结构体二次映射。
- 仅内部使用的旋钮（`force_v70`、RAR4 repack 的 `demote_single_volume`、test
  seam 等）不混进用户策略：由独立参数（如 `CreateMode::Create` /
  `CreateMode::Repack(RepackShape)`）或 `#[cfg(test)]` 构造器显式传入。这样公开
  surface 不会因为内部测试需求出现“设了但某些格式忽略”的字段。
- 读取侧同样分两层：`ReadLimits` 继续作为 `ReadOptions`/`ExtractOptions`
  的共享限制投影；新增内部 `DecodeSpec`（`ReadLimits` + `allow_truncated` +
  hooks/threads）和 `ExtractPlan`（`DecodeSpec` +
  路径布局、覆盖策略、属性/时间、链接、MOTW、版本后缀、错误策略）。两者分别从
  `ReadOptions`、`ExtractOptions` 一次构造，`format` 的读取/校验核心只收
  `&DecodeSpec`，不再为了读一个成员造一份 `ExtractOptions`，也不再在 `ReadState`
  里存 `extract_options`。
- `OpenOptions`/`SalvageOptions` 投影成内部
  `OpenSpec { password, scan: ScanPlan, max_kdf_strength, cancel }`；删除
  `OpenOptions::into_parts()` 的 4 元组和门面里对字段的直接解构。

### 3. 会话状态、目录与单次运行上下文

`RarArchive` 只保留跨调用存活的会话状态：

```rust
pub(crate) struct RarArchive {
    pub(crate) identity: ArchiveIdentity,   // family/version/mode/sfx_offset/solid/volume_paths/header encryption state...
    pub(crate) facts: ArchiveFacts,         // 扫描得到的事实与 ScanHealth，一次写入，只读查询
    pub(crate) catalog: Catalog,            // entries + catalog token，唯一所有者
    pub(crate) stream: Option<Box<dyn ArchiveStream>>,
    pub(crate) read: Option<Box<ReadRuntime>>,    // solid decoder、NTFS stream records 等跨调用状态
    pub(crate) write: Option<Box<WriteSession>>,  // 校验过的 WritePolicy + 可变 WriteRuntime
    pub(crate) pending: PendingCommit,            // 暂存提交目标与清理状态（也可在 WriteSession 内）
}
```

- **目录身份单一所有者。** 新增内部 `Catalog`（放在 `engine` 或独立底层模块，使
  `engine`/`format`/`archive` 都能用；公开的
  `EntryId`/`Entry`/`Entries`/`EntryMatches` 仍是 `archive` 的视图类型，或者
  `EntryId` 的字段类型也下沉到 `engine` 后由门面重导出）：

```rust
pub(crate) struct Catalog {
    entries: Vec<EntryMetadata>,
    token: CatalogToken,
}

impl Catalog {
    /// 打开/新建时确定令牌。
    pub(crate) fn with_new_token(entries: Vec<EntryMetadata>) -> RarResult<Self>;
    /// 发布一次全新扫描：内容与令牌一起原子替换。
    pub(crate) fn publish_new_scan(&mut self, entries: Vec<EntryMetadata>) -> RarResult<()>;
    /// 补齐/重排同一成员集合（quick-open → full scan）：保留令牌，靠 payload offset 解析身份。
    pub(crate) fn complete_scan(&mut self, entries: Vec<EntryMetadata>);
    /// 写入路径唯一追加点（令牌不变）。
    pub(crate) fn push(&mut self, entry: EntryMetadata);
    pub(crate) fn view(&self) -> CatalogView<'_>;
    pub(crate) fn resolve(&self, id: EntryId) -> RarResult<CatalogIndex>;
}
```

`reset_catalog_token`、分散的 `entries` 字段和 `CatalogOps`
上的多个变体合并成这些带语义的方法；编辑成功后的轮换也走
`publish_new_scan`/`rotate` 的显式方法。内部
`CatalogIndex(usize)`（archive-order catalog position）与
`MemberSlot(usize)`（写批次的成员位置）作为
newtype，公开回调边界再转成文档约定的 `usize`。`EntryId::resolve`
的规则实现只放在 `Catalog` 里，`Entries`/`EntryMatches` 只借用 `CatalogView`
构造。

- **归档事实一次成型。** 扫描写入内部
  `ArchiveFacts`：容器/版本、solid、卷集标志与编号、`headers_encrypted`（唯一一个布尔，RAR5
  的 `ENCR` 块和 legacy
  主头标志都由扫描器在这里汇总）、`quick_open_present`、以及
  `ScanHealth { salvage_damaged, catalog_truncated, main_header_damaged, end_header_damaged, any_member_damaged, truncated_service }`。`ArchiveReader::info()`/编辑器信息直接从这个快照投影成公开
  `ArchiveInfo`，不再逐字段拼装；删除 `probe_header_encryption` 和
  `RarArchive::header_encryption`/`read_ctx.header_encrypted`/`legacy.header_encrypted`
  三套并存字段。`any_member_damaged`
  若需要从目录推导，就作为快照计算的一部分在扫描发布时算好，而不是每次 getter
  重扫 `entries`。

- **回调/取消统一 `hooks`。** 提供：

```rust
pub(crate) struct CallbackSlot<F: ?Sized> { /* Arc<Mutex<Option<Box<F>>>> 私有 */ }
impl<F: ?Sized + Send> CallbackSlot<F> {
    pub(crate) fn install(&self, callback: Box<F>); // 或构造时替换
    pub(crate) fn call(&self, ...);                 // 内部 catch_unwind + poison 恢复
}

#[derive(Clone, Default)]
pub(crate) struct Hooks {
    pub(crate) cancel: Option<CancelToken>,
    pub(crate) progress: CallbackSlot<ProgressFn>,
    pub(crate) member_progress: CallbackSlot<MemberProgressFn>,
    // 写侧增加 volume_start/progress_total；或由 WriteHooks 包一层复用 Hooks
}

pub(crate) struct ProgressHandle(Arc<Mutex<ProgressTracker>>);
impl ProgressHandle {
    pub(crate) fn begin_batch(&mut self, total: u64);
    pub(crate) fn member_slot(&self, slot: MemberSlot) -> MemberProgress<'_>;
    pub(crate) fn report(&self, slot: MemberSlot, done: u64, total: u64);
    pub(crate) fn complete(&self, slot: MemberSlot, total: u64);
}
```

`RarArchive`/`Engine` 只保存 `Option<ProgressHandle>` 和
`Option<CancelToken>`（或 `RunHooks`）；`ProgressHandle` 封装锁和 panic
隔离，`format` 代码不再直接 `lock()` 或拿
`Arc<Mutex<...>>`。`cancel_flag()`/`cancel_token()`/裸 `Arc<AtomicBool>`
从内部接口删除，统一用 `CancelToken`（叶子处需要 `AtomicBool` 时通过
`CancelToken::as_atomic()`/`check()`）。`WriteProgress` 事件 trait 若保留用于
recovery 的内部事件，也应并入 `hooks` 的
tracker/回调体系；不再有三套不同签名但相同语义的进度实现。

- **单次运行上下文。** 读取/抽取/校验/编辑的每次调用创建局部上下文：

```rust
pub(crate) struct ExtractRun<'a> {
    spec: &'a ExtractPlan,
    budget: UnpackedSizeBudget,
    progress: Option<ProgressHandle>,
    report: ExtractionReport,
}
impl ExtractRun<'_> {
    pub(crate) fn can_extract(&self, entry: &EntryMetadata) -> RarResult<()>;
    pub(crate) fn finish_member(&mut self, index: CatalogIndex, entry: &EntryMetadata, outcome: MemberOutcome) -> RarResult<()>;
}
```

`prepare_extraction` 不再把 options 写进 `ReadState`；完整目录补扫也不依赖“先装
options”。`ExtractOptions::hooks` 只用于构造本次 `ExtractRun` 的
`Hooks`/`ProgressHandle`，克隆共享回调语义保持不变。成员结果用命名枚举表达（`Written(PathBuf)`、`Skipped(PathBuf)`、`Refused(PathBuf)`、`Corrected { path, name }`、`Directory`
等，具体集合按现有 `ExtractionReport` 的分类定义），删除 `record_member_outcome`
通过“最后一个 `written` 路径是否等于本次 path”反推成员是否落盘的逻辑；进度推进在
`ExtractRun::finish_member` 内根据 `MemberOutcome` 决定。

### 4. `Engine` 能力接缝

保留 ADR 0008 的 `Engine` 伞 trait 与 `&mut dyn Engine`
调用方式（泛型化会带来单态化噪声，且当前没有性能收益），但把能力边界重新划清：

| 目标能力 trait                          | 负责                                                                                                                                 | 不再包含                                                                |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------- |
| `ArchiveState`（原 `EngineState` 收缩） | `read_ctx`/`write_ctx`/`parts`、`family()`、`version()`、`mode()`、`facts()` 只读查询                                                | `is_rar*` 谓词、`set_family`、`reset_catalog_token`、直接公开的策略字段 |
| `CatalogOps`                            | `catalog()`、`publish_new_scan`、`complete_scan`、`push_entry`、`resolve`                                                            | `entries()` 裸切片与可变 `Parts.entries`（`CatalogView` 代替）          |
| `StreamOps`                             | 流读写访问                                                                                                                           | 打开阶段的 `set_stream`（移入 `OpenOps`）                               |
| `HeaderCryptoOps`                       | 口令/KDF/头加密状态、`handle_archive_encrypt_header`、`on_disk_header_len`、`write_block_header`                                     | 与身份事实重复的 `header_encryption` 查询                               |
| `VolumeView`                            | `path`、`volume_paths`、`sfx_offset`、卷号/卷集事实                                                                                  | 写命令与字节记账                                                        |
| `VolumeWriter`                          | `start_next_volume`、`start_next_volume_rar13`、`bytes_written`/`add_bytes_written`、`current_volume_index`、`VolumeBudget`          | 混在几何计算外的状态 setter                                             |
| `WriteRunOps`                           | `effective_threads`、`progress_handle`、`check_cancel`、`begin_solid_member`/solid 链操作、`record_quick_open_entry`                 | 裸 `progress_slot()` tuple、`cancel_flag()`、`set_progress_member`      |
| `OpenOps`（仅打开扫描使用）             | `install_family`、`install_volume_paths`、`install_sfx_offset`、`install_solid`、`install_stream`、`install_header_encryption_facts` | 正常操作拿不到这些初始化入口                                            |

- 打开扫描函数取
  `&mut dyn Opening`（`Opening: Engine + OpenOps`，对同时实现两者的类型提供总实现），普通
  `format` 函数只取 `&mut dyn Engine`；这样 setter
  不会出现在正常读写路径的补全列表里。扫描结束由
  `publish_new_scan`/事实安装一次完成。
- `is_rar13`/`is_rar15_to40`/`is_rar50_plus` 等谓词从 `Engine` 删除，统一从
  `family()`/`version()` 或 `ArchiveFamily` 上的 `is_legacy()`
  等单一方法判断；`format` 需要“这个容器是否支持某能力”时，查由版本表派生的
  `ContainerCapabilities`（例如
  quick-open/streams/locator/header-encryption/恢复记录单位），不直接拼
  `is_rar15_to40 && ...`。
- `VolumeOps` 的几何方法收成一个值对象：

```rust
pub(crate) struct VolumeBudget<'a> { /* 借用/快照当前卷策略与状态 */ }
impl VolumeBudget<'_> {
    pub(crate) fn bytes_written(&self) -> u64;
    pub(crate) fn content_limit(&self, volume_size: u64) -> u64;      // 原 volume_term，名字说明语义
    pub(crate) fn recovery_reserve(&self, prefix_len: u64) -> u64;
    pub(crate) fn quick_open_reserve(&self, pending_header: Option<u64>) -> u64;
    pub(crate) fn remaining(&self, volume_size: u64) -> u64;
}
```

family writer 只接收 `&VolumeBudget`/`&mut VolumeWriter`，卷尾预留、QO
自动判定和字节记账不再散在几个 `cx.volume_term`
调用里。`mark_quick_open_data`、`record_quick_open_entry` 与 QO 状态归
`VolumeWriter`/`WriteRunOps` 的 QO
记录器，所有发射路径仍须调用同一个记录器（PITFALLS
现有“三处打点”的契约变成类型上只有一处可打点）。

- `Parts` 保留（Rust 借用模型需要），但收缩为
  `Catalog`、`ReadRuntime`、`WriteRuntime`、`stream`、`password: Option<&Password>`、`cancel: Option<&CancelToken>`
  等真正需要同时借用的字段；不再包含会话策略或单次操作 options。对
  `ReadState`/`WriteState`
  的大字段先做分组结构（`ReadRuntime`/`WriteRuntime`/`LegacyReadRuntime`/`LocatorState`
  等）并将高风险字段私有化，提供语义方法；不追求一次性把所有字段都藏起来，优先封住目录、策略、进度槽、卷计数和事实写入。

### 5. 读 / 抽取 / 校验路径

把 `format/shared/extract/` 改名为
`format/shared/read/`（内部路径，语义是读路径而不是只有落盘抽取），按动词分文件：

```
format/shared/read/
  open.rs       // scan_full / scan_quick / scan_quick_complete / scan_salvage（统一 OpenSpec/ScanPlan）
  decode.rs     // decode_at(cx, CatalogIndex, &DecodeSpec, sink)
  extract.rs    // 落盘成员抽取核心
  verify.rs     // verify_indices / 并行批次
  dest.rs       // 目标路径、覆盖策略、时间属性、链接与 MOTW
```

- 删除 `extract/read.rs` 的 38 行重复层；`read`/`copy` 核心只有
  `decode_at`（流式到 `&mut dyn Write`），内存读取和写向调用方 `Write`
  都由同一个 decoding 核心包一层 sink，limit 校验由 `DecodeSpec` 完成。
- 统一目录索引参数为 `CatalogIndex`，不再用裸 `usize`；`validate_entry_limits`
  接收 `&DecodeSpec`，不读 `cx.read_ctx().extract_options`。
- 落盘抽取只有一条核心：`extract_members(cx, indices/selector, dest, &mut ExtractRun)`；单成员入口构造一个临时
  `ExtractRun`，批量入口复用同一个 run；删除 `extract_at_index_with_options` /
  `extract_index_with_options` 这对近名函数和 `extract_all_with`
  里重复的循环。整档与按 id 的 `Collect` 语义由 `ExtractRun::finish_member`
  单一实现保证（沿用现有“两条路径同一决策点”的契约，只是从自由函数变成 run
  的方法）。
- `format/shared`
  的其余派发改成模块名即动作：`write/add.rs`（路径/字节/目录/redirect/batch 的
  family 派发）、`write/solid.rs`（solid
  链规则单一所有者）、`write/batch.rs`（批量准备与并行波派发）、`entry_ext.rs`、`checksum.rs`、`legacy_time.rs`、`split.rs`、`stream.rs`。公共共享函数命名与公开门面一致：

| 现内部名                                                                     | 目标内部名                                                                  |
| ---------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| `read_at_index_with_options`                                                 | `decode_at_index`（写向 `Vec` sink；策略参数最后）                          |
| `read_to_writer_at_index_with_options`                                       | `copy_entry_to_index`（写向调用方 `Write`）                                 |
| `extract_at_index_with_options`                                              | `extract_entry_at`（接 `&mut ExtractRun`）                                  |
| `extract_index_with_options`                                                 | 删除，并入 `extract_entry_at`                                               |
| `extract_all_with`                                                           | `extract_all`（接 `dest, &mut ExtractRun`）                                 |
| `verify_indices_parallel`                                                    | `verify_members_parallel`，返回 `Vec<VerifiedMember>` 命名结构              |
| `open_read` / `open_read_quick` / `open_read_complete` / `open_read_salvage` | `open::scan(cx, ScanPlan)` 一个入口（私有 wrapper 可按需保留）              |
| `probe_header_encryption`                                                    | 删除，读 `ArchiveFacts::headers_encrypted`                                  |
| `add` / `add_as` / `add_directory_only`                                      | `add_path` / `add_path_as` / `add_directory`                                |
| `add_redirect_with_time_and_size`                                            | `add_redirect(cx, RedirectInput)`（用 `RedirectType` 和命名 `MemberStamp`） |

- `archive/ops.rs` 保持“门面不直接碰
  format”的接缝职责，但方法名镜像门面动词，策略参数统一放最后，不再带
  `_with_options`。`start_extraction_progress`/`record_extraction_outcome` 收进
  `ExtractRun`，`headers_encrypted` 变成纯读取。`ArchiveEntry`
  内部别名删除，统一写 `EntryMetadata`。

### 6. 写路径

- **命名成员输入。** `BatchEntry` 替换为带构造器的内部请求值，level 用
  `CompressionLevel`：

```rust
pub(crate) enum EntrySource<'a> {
    Bytes { name: &'a str, data: &'a [u8] },
    Path { path: &'a Path, name: Option<&'a str> },
    Directory { path: &'a Path, name: Option<&'a str> },
}
pub(crate) struct EntryInput<'a> {
    pub(crate) source: EntrySource<'a>,
    pub(crate) level: CompressionLevel,
}
```

`WriteEntry` 到 `EntryInput`
的转换只在门面入口一处；`add_batch`、顺序回退和并行波都用同一类型。`format`
里接收“名字、数据、时间、属性、选项”的家族写函数改为接收命名结构体（例如
`Rar4MemberInput { name, data, level, times: MemberTimes, attributes, ... }`），删除十参数/尾部连续
`None` 的位置调用；redirect 传入
`RedirectInput { kind: RedirectType, target, size, times }`，不再把类型降成
`u64` 和 `mtime, mtime_ns` 两个分离参数。

- **solid 链单一所有者。**
  `reset_solid_chain`、`reset_solid_chain_on_extension_change`、`solid_chain_is_position_derived`、`rar4_solid_dir_keeps_chain`
  和直接改 `write_ctx_mut().solid.*` 的代码收进 `format/shared/write/solid.rs`
  的 `SolidChain`/`SolidPolicy` 方法（或 `WriteSession` 的方法）；family writer
  只调用 `begin_member(name)`、`note_directory()`、`note_store()`
  等语义方法，看不到怎样清 encoder/chain_dict/last_ext 的细节。
- **写批次进度单一所有者。** `WriteSession` 的 `ProgressHandle`
  负责“单成员添加 = 一个槽位”和“batch 添加 = N 个槽位”：`add_*`
  进入时自动占槽，`add_batch` 一次预留并绑定槽位；删除
  `with_single_member_progress_slot`、`progress_member` 裸字段和
  `archive/ops.rs::add_batch` 末尾的
  `progress_member = entries.len()`。`BatchPrepareCtx` 不再手抄
  password/kdf/dict/filters/save_* 等 15 个字段，而是借用 `&WritePolicy`（或由
  policy 派生的只读 `PrepareContext`）+ 本次 wave 的
  `threads/wave_len/slot range/cancel`。
- **打开/追加入口收口。** `shell/open.rs` 中 `open_append` /
  `open_append_with_password` / `open_append_rewrite` / `open_append_options`
  合并为 `open_read(path, &OpenSpec)` 与
  `open_append(path, &AppendPolicy, mode)`；`&str` 密码参数改
  `Password`/`Option<&Password>`，内部不再构造循环空密码；仅测试用的便捷构造器放
  `#[cfg(test)]`。`RarArchive::set_cancel_flag`/`set_progress_callback`/`set_member_progress_callback`/`set_volume_start_callback`/`set_progress_total`
  不再作为可变 hook 安装器散落在 shell 上，由 `Hooks::install`/`WriteSession`
  在创建入口一次装好。

### 7. 文件系统事务、卷命名与恢复

- **事务句柄提交即消耗。**
  `StagedFile`、`StagedCopy`、`StagedSet`、`StagedVolumeSet` 的 `commit` 改成
  `pub(crate) fn commit(mut self) -> RarResult<()>`（或返回提交后的句柄），Drop
  仍是未提交时清理；已经提交的值从类型上不能再次使用。`path(&self)`
  保留给需要路径的 API，返回借用的是句柄生命周期内的暂存路径。`StagedSet::new`
  的中断恢复副作用改名成 `StagedSet::begin`（或显式 `recover` +
  `new`），名字里能看出会碰盘上的 journal。
- **卷集事务上移到能同时看到 `fs` 和 `recovery` 的层。** `StagedVolumeSet` 从
  `fs/atomic` 移到 `archive::staging`（或 `archive::transaction`），内部直接调用
  `recovery::rev3` 的卷名规则；`fs` 只保留与格式无关的单文件暂存与
  `StagedSet`/journal。这样 `StagedVolumeSet::create` 不再接收
  `legacy_rev_owned: fn(&Path, &str, &str) -> bool`，`rar_rs::internal::rev_name_belongs_to_set`
  可以删除，CLI 只需要语义化的 `StagedVolumeSet::create(dest)`。
- **恢复内部入口收口。** `recovery::legacy` 的 `repair_legacy_archive_path` /
  `_with_password` / `_with_control`、`scan_protect` / `_with_password` /
  `_tolerant` / `_file` 等带后缀的堆叠入口，统一成接收 `&RecoveryRun`（或
  `RecoverySpec { password, hooks }`）的内部核心，公开的 `repair_archive*`
  只做分派和薄包装；`legacy_rr` 私有重导出模块改成 `LegacyRecovery` 的方法或
  `legacy::recovery_record`
  命名模块。内部错误（`rar50::Error`、`Rs8Error`、`SplitMergeError`）保留类型到各自模块边界，在一个转换点映射为带稳定
  `ErrorCode` 的 `RarError`；不在内部用错误文案做分支。
- **卷命名辅助（次要但顺手）。** `fs::volume`/`engine::discovery` 的命名族保留
  Unix 原始字节和 Windows 字符串两种实现（不能为此丢非 UTF-8
  支持），但把对外接口从
  `volume_path`/`volume_path_padded`/`volume_path_rar4`/`old_numbering: bool`/`new_numbering: bool`
  收成 `VolumeLayout`/`VolumeScheme`
  枚举上的方法（`ModernPart`、`Rar4Old`、`Rar13`），调用点只传一个布局值；这是独立小步，不阻塞前几阶段。

### 8. 工作区接缝 `rar_rs::internal`

`internal` 继续存在（Rust 没有
`pub(workspace)`，本仓库的惯例就是这样），但明确它只承载“本仓库前端/测试/基准使用、不是
API、路径随时可改”的共享入口，并按下述原则整理：

```rust
#[doc(hidden)]
pub mod internal {
    /// 基准/分析：并行编码续跑、滤镜 Probe、流分析。
    pub mod codec_bench { /* EncoderState, ParallelEncode*, analyze_stream, ... */ }

    /// CLI 与测试：事务性替换归档/卷集、测试过滤暂存名。
    pub mod staging { /* StagedCopy, StagedVolumeSet, is_staging_name? */ }

    /// CLI `-ts`/`-tl` 与 legacy 时间共用。
    pub mod time { /* civil/UTC 转换函数 */ }

    /// 测试专用谓词单独标出，避免与生产接缝混在一起。
    #[cfg(any(test, feature = ...))] // 或保持 doc(hidden)，但单独子模块
    pub mod testing { pub use crate::...::is_staging_name; }
}
```

具体规则：

- 每个导出项必须有一个具名的仓内消费者（CLI / benches / tests /
  examples），并在文档注释写明消费者和契约；没有消费者的 `pub use` 删除。
- 不把格式级操作塞进 `internal`：恢复卷构建、inline RR 插入等留在受支持的
  `wire`；`internal` 只放“CLI 工作区接缝”和“基准专用内部入口”。`time`
  保持独立模块，CLI 只通过 `internal::time`
  的具名函数使用，不直接依赖其实现细节。
- 把 `StagedVolumeSet` 移出 `fs` 后，CLI 不再需要
  `rev_name_belongs_to_set`；该导出从 `internal` 删除。`internal::staging`
  的句柄遵守“commit 消耗自身”的约定。
- 新增 `docs/internal-api.txt` 快照与
  `crates/rar/tests/internal_api.rs`（或扩展现有 `public_api.rs`
  的辅助函数）列出 `internal` 的可达名称，任何新增内部导出都成为一次可审阅的
  diff；这与 `docs/public-api.txt` 的公开面快照同一思路，不把内部接口升级为
  semver 承诺。

### 9. CLI 内部接口

#### 9.1 模块职责

把 `ops.rs`/`common.rs` 按领域拆成明确模块（文件数量不重要，边界重要）：

| 目标模块             | 职责                                                                                             |
| -------------------- | ------------------------------------------------------------------------------------------------ |
| `cli/open.rs`        | 打开请求、策略表和统一 `OpenedArchive`（见下）                                                   |
| `cli/list.rs`        | `l`/`lb`/`lt`/`v` 的表格与格式化                                                                 |
| `cli/extract.rs`     | `ExtractRequest`、`ExtractLimits`、提取编排与结果摘要                                            |
| `cli/verify.rs`      | `t` 校验与失败报告                                                                               |
| `cli/print.rs`       | `p`/`-so` 输出流与截断处理                                                                       |
| `cli/diagnostics.rs` | 损坏、截断、缺卷、只读诊断的累积与退出码映射                                                     |
| `cli/archive_set.rs` | 归档掩码展开、批量遍历、空目录/源归档清理                                                        |
| `cli/options.rs`     | CLI 开关/请求值 → 库 `WriterOptions`/`AppendOptions`/`ExtractOptions`/`EditOptions` 的唯一转换点 |
| `cli/mask.rs`        | 统一的通配符/成员匹配实现（见 9.4）                                                              |
| `cli/request.rs`     | 各命令的规范化请求值（`CreateRequest`、`UpdateRequest`、`ExtractRequest` 等）                    |
| `cli/runtime.rs`     | `CliContext`：输出模式、进度器、字符集配置、超时/取消令牌、警告累积（见 9.5）                    |
| `cli/parse.rs`       | 大小/线程/日期/掩码列表解析，统一 `UsageError`（见 9.3）                                         |

`bin/rar/` 的命令文件只保留“clap 参数表 → 请求值 → 调共享执行函数 →
打印摘要”，不再自己拼 `WriterOptions` 或复制打开/重试逻辑。`unrar.rs` 复用同一组
`cli::*` 模块，不再靠 `#[allow(dead_code)]` 容忍只有 `rar` 用到的函数。

#### 9.2 打开策略与诊断：一个入口 + 数据返回

```rust
pub(crate) enum OpenPurpose { Read, CreateSource, Print, ListQuick }
pub(crate) struct OpenRequest<'a> {
    pub path: &'a Path,
    pub password: Option<&'a Password>,
    pub cancel: Option<&'a CancelToken>,
    pub purpose: OpenPurpose,
}
pub(crate) struct OpenedArchive {
    pub reader: ArchiveReader,
    pub missing_volume: Option<PathBuf>,
    pub diagnostics: ArchiveDiagnostics, // salvage/truncated/damaged 的累积，供报告与退出码
}
pub(crate) fn open_archive(request: &OpenRequest<'_>) -> CliResult<OpenedArchive>;
```

- `OpenPurpose` 的策略表集中写清“strict 失败后是否 salvage、缺卷时是否返回部分
  catalog、是否补全 QO
  catalog、哪些诊断升级为退出码”。四个旧函数合成一个实现，调用方拿到
  `OpenedArchive`；`open_reader_for_print` 的 `(ArchiveReader, Option<PathBuf>)`
  和 `ops::TRUNCATED_SERVICE`/`TRUNCATED_CATALOG` 静态位消失。`diagnostics`
  是值，随命令返回并在顶部映射退出码，避免命令中途改全局状态。
- `open_reader_quick` 这种“列表专用”规则属于 `ListQuick` 分支，调用点直接写
  `purpose: OpenPurpose::ListQuick`，语义自文档化。

#### 9.3 错误、退出码与解析错误统一

- `CliError` 携带 `cause`/`FailureSite`，把 `RarError` → 退出码做成一张表：

```rust
pub(crate) enum FailureSite { OpenRead, OpenCreate, Read, Extract, Write, Edit, Recover }
impl CliError {
    pub(crate) fn from_rar(error: RarError, site: FailureSite) -> Self;
    pub(crate) fn usage(message: impl Into<String>) -> Self; // exit 7
    pub(crate) fn silent(code: i32) -> Self;                // 已自行打印结果
}
```

`open_error` 和 `bin/rar/main.rs::as_create_error` 删除：NotFound
打开读→10、create/open-write→9、非归档→13、权限/共享冲突按
site→6/9、缺卷→6、损坏/CRC→3 等规则都在 `from_rar`
一处写并有表驱动单测。`CliError` 不再用 `missing_volume_member: Option<String>`
复制字段，直接保留结构化失败原因（`MissingVolume { member, .. }` 或 `RarError`
本身）。

- 所有命令解析/参数校验函数返回 `Result<T, UsageError>`（或
  `CliError::usage`），`String` 只留在 `Display`
  里；`common.rs`/`args.rs`/`name_policy.rs`/`filters.rs` 的解析错误统一在
  `parse` 边界转换，不再每个调用点各自映射。
- 大小解析收成一个 `parse_size(spec, syntax)`，`Syntax`
  明确区分现有四种语义：`ByteSuffix`（原 `parse_byte_size`）、`WinRarVolume`（原
  `parse_winrar_size`）、`ExtractionDict`（原 `parse_mdx_size`，无单位
  GiB）、`Rar4Dict`（`parse_dict_size_rar4`）；`parse_threads` 独立。每个现有
  `-v`、`-mdx`、`--max-unpacked`
  等行为用参数化测试钉住，名字明确后不能再“猜哪个默认单位”。

#### 9.4 匹配/选择与参数适配去重

- 新建 `cli/mask.rs` 作为通配符/成员选择的唯一算法 owner：保留
  `selector::mask_match`/`name_matches` 测过的 WinRAR 语义（`*`
  是否跨分隔符、无分隔符时匹配 basename、Windows/Unix
  大小写、路径分隔符归一化），以显式参数或 `MaskContext`
  表达“选归档成员”与“收集路径”的差异；`name_policy`、`selector`、`bin/rar/args.rs`
  的 `wildcard_match`/`store_type_matches`、`ops::matches_filter`
  全部调用它。删除 `filters::arg_to_name` 薄包装，调用点直接用
  `name_policy::arg_to_name`。行为由现有 141 组
  `wildcard_expansion_matches_official_*` 与 `selector`/`name_policy`
  单测继续钉住，只改实现归属。
- 参数结构体避免手工 `as_files_args`/`as_create_args` 复制：把 clap
  参数表按稳定语义拆成 `#[command(flatten)]`
  的共享开关组（密码、压缩级别/格式/字典、solid、链接、时间筛选、递归/掩码、输出/日志等），每个命令的
  args 结构体由这些组组成；共享执行函数接收显式 `CreateRequest`/`FilesRequest`
  值，由 `cli/options.rs` 一处构造
  `WriterOptions`/`AppendOptions`。凡是两个命令对同一开关的 clap
  属性或语义不一致的字段（例如某些 `a` 专用开关）保持为各自的组，不强行
  flatten；禁止再写“抄 90 个字段并在尾部补一长串
  `None`/`false`”的转换。所有请求值用穷尽字段构造，不再靠
  `..Default::default()`，避免 `ExtractRequest` 掩码被静默清零那类错误。

#### 9.5 运行上下文：把控制流从静态变量里拿出来

引入 `CliContext`（普通结构体，不用 trait 抽象）：

```rust
pub(crate) struct CliContext {
    pub output: OutputSession,          // QUIET/SILENT/ERR、交互判定
    pub progress: ProgressReporter,     // 原 progress 全局 Mutex<State>
    pub charset: CharsetSession,        // 原 charset 全局配置
    pub cancel: CancelToken,            // -limt 的超时令牌（以及 timed_out 状态）
    pub diagnostics: ArchiveDiagnostics,
}
```

- `main` 解析完参数后创建 `CliContext`，命令函数签名为
  `fn cmd_x(args: &XArgs, ctx: &mut CliContext) -> CliResult<()>`。`-limt` 在
  `main` 创建令牌并启动计时线程，`ops::time_limit_token()`/`create_writer`
  里的全局注入改成 `ctx` 在打开/创建选项上统一安装；是否超时由
  `ctx.cancel`/计时状态查询，不再依赖
  `OnceLock`。`report_truncated_service`/`report_damaged` 往 `ctx.diagnostics`
  记，顶部统一算退出码。
- 这一步可以在核心库重构完成后分两小步落地：先移走影响控制流/退出码的全局（`TIME_LIMIT`、`TRUNCATED_*`、只读/缺卷结果），再移输出/进度/字符集全局。纯解析、格式化、匹配函数保持自由函数，只接收所需参数，不强迫所有函数都带
  `&CliContext`。

#### 9.6 `rar-cli` 的共享代码载体

当前三个二进制各用 `#[path]` 把 `common.rs`/`ops.rs` 等编进自己的
crate（同一份代码编译 2–3 次，测试只能靠二进制黑盒）。建议把
`crates/rar-cli/src/lib.rs` 的空文档桩改成和 `rar_rs::internal` 同型的
`#[doc(hidden)] pub mod internal` 共享层：`bin` 通过
`use rar_cli::internal as ...` 使用；docs.rs 页面不展示，文档仍声明“不是库
API”。好处是共享模块只编译一次、可以直接写单元测试、`#[allow(dead_code)]`
能按真实消费者收紧。若评审不接受 `rar-cli` 新增任何 `pub` 表面，则保留现有
`#[path]` 机制，但 `cli/*`
的模块边界与所有函数/类型设计不受影响；该项作为需拍板的实现选项列出。

## 命名对照（内部，不承诺稳定）

| 现状                                                                                                                  | 目标                                                                         | 说明                                 |
| --------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- | ------------------------------------ |
| `CreateOptions` / `AppendSettings` / `WriteMetadataSettings` / `MetadataSettings`                                     | `WritePolicy` / `MemberPolicy` / `AppendPolicy`                              | 一个策略本体，公开 builder 投影一次  |
| `solid: bool` + `solid_reset`                                                                                         | `SolidPolicy`                                                                | 互斥语义不可拼错                     |
| `quick_open` + `quick_open_auto`                                                                                      | `QuickOpenPolicy`                                                            | 同上                                 |
| `recovery_percent` / `recovery_sectors` 等成对字段                                                                    | `RecoveryRecordChoice` / `RecoveryVolumesChoice`                             | 同上                                 |
| `time_precision_seconds: bool`                                                                                        | `TimePrecision`                                                              | 唯一值类型                           |
| `ArchiveEntry`（内部别名）                                                                                            | `EntryMetadata`                                                              | 删除别名                             |
| `ReadState.extract_options`、`prepare_extraction` 装状态                                                              | `ExtractPlan` + `ExtractRun` 局部上下文                                      | 单次操作不写回引擎                   |
| `ExtractionProgress` / `ExtractionCallback` / `ExtractionMemberBytes` / `WriteMemberProgressCallback`                 | `hooks` 中的 `CallbackSlot` / `ProgressHandle`                               | 一套锁/panic 隔离/毒化恢复           |
| `Arc<AtomicBool>` / `Option<&AtomicBool>` 跨层传递                                                                    | `CancelToken`                                                                | 取消只有一种公共内部类型             |
| `progress_member` + `set_progress_member` + `progress_slot()` tuple                                                   | `ProgressHandle` + `MemberSlot`                                              | 槽位在 handle 内                     |
| `read_at_index_with_options` / `read_to_writer_at_index_with_options`                                                 | `decode_at_index` / `copy_entry_to_index`                                    | 与公开动词一致，无 `_with_options`   |
| `extract_at_index_with_options` / `extract_index_with_options`                                                        | `extract_entry_at`（接 `&mut ExtractRun`）                                   | 删除近名重复入口                     |
| `open_read` / `open_read_quick` / `open_read_complete` / `open_read_salvage`                                          | `open::scan(cx, ScanPlan)`                                                   | 一个入口 + 模式枚举                  |
| `add` / `add_as` / `add_directory_only` / `add_redirect_with_time_and_size`                                           | `add_path` / `add_path_as` / `add_directory` / `add_redirect(RedirectInput)` | 与公开门面词汇一致                   |
| `add_rar4_data(...10 个位置参数...)`                                                                                  | `Rar4MemberInput`（命名结构体）                                              | 不再有连续 `None`                    |
| `EntryIndex`/裸 `usize`                                                                                               | `CatalogIndex` / `MemberSlot`                                                | 区分索引身份                         |
| `RarArchive::header_encryption` / `read_ctx.header_encrypted` / `legacy.header_encrypted` / `probe_header_encryption` | `ArchiveFacts.headers_encrypted`                                             | 扫描写入一次                         |
| `reset_catalog_token` + 分散 `entries`/`catalog_token`                                                                | `Catalog::{publish_new_scan, complete_scan, push, resolve}`                  | 目录与身份一个所有者                 |
| `volume_term` / 散落 reserve 调用                                                                                     | `VolumeBudget::{content_limit, recovery_reserve, quick_open_reserve}`        | 名字表达语义，预算集中               |
| `open_reader` / `open_reader_for_write` / `open_reader_for_print` / `open_reader_quick`                               | `open_archive(&OpenRequest)` + `OpenPurpose`                                 | 策略表 + 数据化诊断                  |
| `CliError::from(RarError)` / `open_error` / `as_create_error`                                                         | `CliError::from_rar(error, FailureSite)`                                     | 退出码映射单一入口                   |
| `parse_mdx_size` / `parse_byte_size` / `parse_winrar_size`                                                            | `parse_size(spec, SizeSyntax)`                                               | 单位默认规则显式                     |
| `internal::rev_name_belongs_to_set`、fn 指针注入                                                                      | 删除；`StagedVolumeSet` 移到 `archive::staging`                              | 卷名知识归 recovery，不再反向注入 fs |
| `internal::*` 平铺导出                                                                                                | `internal::{codec_bench, staging, time, testing}`                            | 按用途分组 + 快照守卫                |

## 实施顺序与验证

按“先语义后外观、每步独立可验证”分五步；每一步都保持现有行为/字节/CLI
输出不变，只迁移 workspace 内的内部调用点（内部无 semver
负担，不留旧别名双轨）。

1. **底座值类型与 hooks。** 把 `CompressionLevel`/`SolidMode` 下沉到
   `options`；新增 `hooks` 模块，替换五套进度/取消实现；`CancelToken`
   统一所有内部取消接口；统一回调 panic 隔离与毒化恢复，补一条复用 options
   的回归测试。验证：`cancel_flag`、`archive_writer`/`archive_reader`、`public_api`、option
   单测。
2. **目录/事实/打开边界。** 引入 `Catalog` +
   `CatalogIndex`/`MemberSlot`、`ArchiveFacts`/`ScanHealth`、`OpenOps`；删除
   `ArchiveEntry` 别名、`reset_catalog_token`、`probe_header_encryption`、三处
   header-encrypted 字段和
   `OpenOptions::into_parts`。验证：`archive_reader`、`quick_open_listing`、`hostile_headers`、`corruption`、`cancel_flag`、`format_assertions`。
3. **策略/会话与读写操作收口。** 落地
   `WritePolicy`/`MemberPolicy`/`AppendPolicy`、`DecodeSpec`/`ExtractPlan`、单一校验与单一
   family 能力派发；实现 `ExtractRun`/`WriteSession`/`Hooks`；删 `CreateOptions`
   等重复投影和所有 `_with_options`/近名入口；命名写输入结构体、solid
   链所有者、`VolumeBudget`；`format/shared/extract` → `format/shared/read`
   与文件拆分。验证：全量
   `format_parity`、`rar4_*`、`rar13_*`、`rar50_roundtrip`、`archive_editor`/`archive_writer`/`archive_reader`、`rewrite_tests`、`recovery_commit_atomicity`、`structured_recovery_mutations`、`verify_consistency`；CLI
   的 `cli_behavior` 与 `winrar_interop`（有 WinRAR 时）不改变任何断言输出。
4. **工作区接缝与 CLI。** 整理 `internal` 子模块与快照测试；`StagedVolumeSet`
   上移、事务句柄 `commit(self)`、删除 `rev_name_belongs_to_set`
   注入；恢复内部入口收口；按 9.1–9.5 拆
   `rar-cli`（先控制流/退出码/打开/请求/匹配，再 `CliContext`；`rar-cli` hidden
   lib 与否则按评审决定）。验证：`cli_behavior` 全组、`rar_napi`
   build/tsc/mjs、examples/benches 编译、fuzz crate
   `cargo check`、`scripts/ci-lint.sh`。
5. **文档与守卫。** 更新
   `ARCHITECTURE.md`、`PITFALLS.md`（把新不变量写成可检查条款）、`dependency-matrix.txt`；在
   `crates/rar/tests/architecture_boundaries.rs` 增补守护：例如 `engine`
   状态不含单次操作 options 字段、非 `hooks` 模块不得出现 `Arc<AtomicBool>`
   取消字段或新的 `Arc<Mutex<Option<Box<...>>>>` 回调别名、`format` 不得绕过
   `Catalog` 改目录/卷计数/solid
   链字段（按能落地的最小颗粒度做语法级检查）、`internal` 导出与
   `docs/internal-api.txt` 一致、CLI
   退出码映射表由表驱动测试覆盖。刷新文档“最后核对”锚点。

## 验收标准

- 选项：写/读/抽取/打开各只有一份内部策略本体；公开 builder
  只投影一次；通用校验和 family 能力校验各只有一处；不存在
  `solid: bool + solid_reset`、成对恢复选项、`time_precision_seconds: bool`
  这类可表达矛盾的内部字段。
- 会话：`RarArchive` 不含单次操作的 `ReadOptions`/`ExtractOptions`；没有
  `extract_options` 这种“调用前先写入引擎”的 ambient 状态；目录与令牌由
  `Catalog` 原子发布；归档事实（包括头加密）只由扫描写入一次。
- 回调/取消：进度回调、成员进度、取消只有 `hooks` 一套实现和一种取消类型；回调
  panic 不影响后续进度；`format`/`archive`/`recovery` 不直接持有
  `Arc<Mutex<...ProgressTracker...>>` 或裸 `Arc<AtomicBool>`。
- 接缝：`archive/ops.rs` 与 `format/shared` 的入口与公开动词一一对应；不存在
  `_with_options` 或只差一个词的重复抽取入口；索引参数都是
  `CatalogIndex`/`MemberSlot`；超过三个位置参数的内部函数都用命名请求结构体。
- `Engine`：打开初始化 setter 只在
  `OpenOps`；正常操作无法直接改目录、卷预算/计数、进度槽或策略；`volume_term`
  等不透明名字被语义化的能力方法取代；`format` 不再用 `is_rar*` 猜能力。
- 工作区/CLI：`internal`
  按用途分模块且每个导出有具名消费者和快照；`internal::rev_name_belongs_to_set`
  与函数指针注入消失；`Staged*::commit` 消耗句柄；CLI
  打开、退出码映射、大小解析、通配符匹配和参数→请求转换各只有一处；控制流诊断/超时不再依赖跨模块静态变量；`rar-cli`
  共享代码只编译一份（若采用 hidden lib 方案）。
- 行为：公开受支持 API
  的可见签名/语义不变（除内部类型自然消失，不出现公开破坏）；所有归档输出逐字节/逐字段对拍、CLI
  行为与退出码测试、示例、N-API 类型闸门和 fuzz
  编译全部通过；新增/迁移的架构边界测试与内部导出快照通过。

## 对抗审查与取舍

- **过度设计风险。** 初稿容易把每个能力拆成更细的 trait、把每个索引都 newtype
  化、给 CLI 造抽象运行时接口。修订后坚持：保持 `&mut dyn Engine` 单伞与
  `Parts`；只引入 `CatalogIndex`/`MemberSlot`
  两个真正会混用的索引类型；`CliContext` 是普通结构体而非
  trait；策略值只服务内部，不新增公开
  `ReadLimits`/`MetadataOptions`/`ProgressEvent`；CLI
  的纯解析/匹配函数继续是自由函数。
- **兼容性。** 内部接口没有 semver 约束，但这次不动公开 API：公开
  `WriterOptions`/`AppendOptions`/`ReadOptions`/`ExtractOptions`/`OpenOptions`/`RecoveryOptions`
  的 builder 与结果类型保持原签名；`internal` 的路径变化只影响仓内
  CLI/benches/tests，同一批迁移；`wire` 的受支持入口不动。CLI
  的开关、输出文案和退出码必须逐字节/逐断言保持，`as_create_error`/`open_error`/静态诊断位的迁移用现有回归和新增表驱动测试共同钉住。
- **真实风险：一次性改动过大。** 策略/会话收口会碰 `format` 与 `archive`
  大量调用点。按上面的五步落地；阶段 2/3 内部可以保留临时适配函数（仅限
  `pub(crate)`，在阶段结束前删除），但不在同一提交改行为或格式字节；每个阶段跑对应测试目标而不是全量长跑。
- **`CliContext` 的投入产出。**
  输出/进度/字符集全局的完全注入会碰所有命令文件，收益主要是可测试与防顺序依赖；影响退出码/诊断的全局（`TIME_LIMIT`、`TRUNCATED_*`）优先处理，其余可在阶段
  4
  后段单独推进。若时间有限，先完成控制流数据化与退出码单入口，不牺牲核心库收口。
- **`rar-cli` hidden lib 的取舍。** 把空 lib 目标变成
  `#[doc(hidden)] pub mod internal` 会多出 crate
  内部的公开符号（虽不承诺、文档隐藏、和 `rar_rs::internal`
  同型），换来共享层只编译一次和可直测。评审若认为 `rar-cli`
  必须保持“零库表面”，就保留 `#[path]`
  包含机制，只做模块拆分与函数设计；该项不阻塞其它设计。
- **不宜统一的差异。** RAR13/RAR4/RAR5 的格式差异、legacy 的 Unix
  原始字节卷名实现、`wire` 的低层受支持面都保留；不把 CLI
  参数解析做成一套通用框架，不把 `StagedSet` 的 journal 细节抽象成
  trait，不为了“看起来对称”给 `set_volume_comment` 之类单点操作硬塞进
  `RecoveryOptions`。
- **需要评审拍板的事项。**
  1. 是否接受内部 `format/shared/extract` 改名为
     `format/shared/read`（纯内部路径变更，便于词汇一致）。
  2. `CatalogIndex`/`MemberSlot` 进入 `engine` 内部词汇（不公开），以及把
     `EntryId` 的目录解析核心下沉到 `engine`/由门面重导出是否可接受。
  3. `rar-cli` 采用 hidden lib 共享层，还是保留 `#[path]` 包含机制。
  4. `CliContext`
     是一次做到输出/进度/字符集全注入，还是先只做控制流/退出码相关（建议后者作为本轮最低要求）。
  5. 卷命名 `VolumeScheme`/`VolumeLayout`
     收口是否纳入本轮（建议作为独立收尾，不阻塞前四步）。
