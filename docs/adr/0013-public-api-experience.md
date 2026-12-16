# ADR 0013: 公开 API 的一致性、可扩展性与人体工学

- Status: accepted (implemented; version bump pending)
- Date: 2026-12-15
- Related: [ADR 0002](0002-format-neutral-model-and-api-v2.md)（角色 facades /
  验证选项）、[ADR 0006](0006-public-api-convergence.md)（公开面收敛）、[ADR 0007](0007-raw-feature-retired.md)（低层面）、[ADR 0008](0008-one-way-family-layering.md)（单向分层）
- Scope: `crates/rar` 的公开表面，以及 CLI / N-API / examples / tests 的迁移

## Context

角色门面（`ArchiveReader` / `ArchiveWriter` /
`ArchiveEditor`）已经把“读写改”分开，近几轮也补上了密码类型、选项校验和常见便捷方法；但公开表面仍然带有多年增量演进的痕迹。继续逐个改名字会产生更多局部补丁，而不是一套可以长期生长的接口。

当前的人体工学问题主要有七类。

1. **同一动作有太多入口和拼法。** `open_with` 接收选项，`read_entry_with` /
   `extract_all_with` 接收选项，恢复函数又有
   `_with`、`_with_report`、`_report`、`_with_password`；用户需要记住哪一个是默认、哪一个是完整控制、哪一个是密码快捷方式。尤其
   `repair_archive_path_with` 的 `_with` 后面没有说明 with 什么。
2. **选项模型不统一。** `ExtractOptions` 是公开字段结构体，`WriterOptions` /
   `OpenOptions` / `AppendOptions` 是私有字段 builder，`FilterOptions` /
   `EncodeOptions` 又是公开字段；`AppendOptions` 还缺少 `WriterOptions`
   的多个成员级选项，导致“同一个 -ow/-os/-ai/-mc/-htb
   在新建和追加时行为不一致”这类沉默缺口。多个选项共用的限制、回调、取消、元数据策略没有共享类型，字段名和默认值开始漂移。
3. **布尔开关表达互斥策略。** 抽取选项用 `skip_existing` / `auto_rename` /
   `prompt_overwrite` / `freshen` / `update` 五个独立 bool
   表示彼此竞争的文件覆盖策略；`threads: Option<usize>` 与
   `ThreadCount`、`set_compression_threads(usize)`
   并存；`time_precision_seconds: bool` 与 `DictionarySize`
   这样的命名/值类型风格不一致。调用方可以拼出语义矛盾或部分被忽略的组合。
4. **领域类型泄漏到高层。** `ArchiveEntry` 的 `size()` / `compressed_size()` 与
   `StreamInfo` 的 `unpacked_size` / `compressed_size` 不同；`is_dir()` 在
   junction 上为 true，必须再和 `redirect()` 组合才安全；方法同时暴露
   `method`、`method_name`、`crc32`、`blake2sp_hash` 以及原始时间字段；入口有
   `ArchiveEntry` / `EntryRef` / `Entries` / `EntryMatches`
   四层，新的使用者不容易判断该看哪一层。
5. **归档级状态散落。**
   `family`、`container_version`、`is_solid`、`is_volume_set`、`is_new_numbering`、`headers_encrypted`、`has_quick_open`、`salvage_damaged`、`catalog_truncated`、`main_header_damaged`、`end_header_damaged`、`truncated_service`、`any_damaged`
   等十几项分散在 reader
   上，消费方通常只需要一份“这个归档是什么、是否完整”的摘要。
6. **恢复/修复 API 是历史堆积。** 有的返回 `bool`，有的返回
   `RepairOutcome`，有的返回 `LegacyRepair`；RAR4/RAR5
   修复由调用方自己检测容器再分派；密码变体有的通过
   `_with_password`，有的只能另开选项；错误分类还存在靠解析错误消息的
   `missing_volume_member`。对使用者而言，“修一个归档”应当是一次调用，而不是先读格式知识再做路由。
7. **回调与取消的表示不统一。** 抽取/写入/恢复各有自己的 `(done, total)`、成员
   `(index, done, total)` 回调；`ExtractOptions` 的公开别名是
   `Arc<Mutex<Option<Box<...>>>>` 的双层 `Option`；取消是裸
   `Arc<AtomicBool>`，又同时存在 `set_cancel_flag` 和
   `with_cancel`。取消、进度、选项复用和 panic 隔离的心智模型过于实现化。

另外，公开面里还留有 `#[deprecated]`
的旧名字（`is_rar5`、`is_legacy`、`uses_extra_dist`、`from_v70`、`add_redirect*`、`set_cancel_flag`
等）和 low-level 的 tuple
返回值（`find_archive_start`、`parse_dict_size`），进一步加大了“哪条路是应该用的”的判断成本。

本 ADR 给出一套完整的目标形状，并规定今后新增能力时如何不再产生同类问题。

## 设计原则

1. **一个动作一条主路径。** 默认行为用最短名字；需要完整控制时用唯一的 options
   重载；快捷方式只保留真正高频的密码入口，而且语义与完整入口一致。
2. **选项是不可变的值。** 输入选项通过 builder
   构造，字段私有或收敛在少数固定值类型里；跨字段互斥用枚举而不是多个
   bool；新增字段不破坏调用方。
3. **返回数据是命名的结构化结果。** 不用 tuple 表达两个以上语义；返回结构体默认
   `#[non_exhaustive]` 并提供读取方法/字段；报告既能直接看结果，也能扩展。
4. **错误可操作。** 所有错误带稳定 `ErrorCode`；路径操作的 I/O 错误统一带
   `operation + path` 上下文；不在公开 API 承诺靠消息字符串判类。
5. **角色保持清楚，公共词汇共享。** Reader / Writer / Editor
   各自只做自己角色的事，但共享同一套
   `Entry`、`EntryId`、选项片段、进度/取消、报告和 id
   约定；需要跨角色重开时文档给出明确配方。
6. **低层能力不消失，但退出主叙事。** `wire` 与 `codec`
   仍是受支持的低层入口；主文档、快速开始和错误提示默认只出现门面。高层签名不命名
   wire/model 内部结构。
7. **默认安全，危险显式。**
   安全路径、资源上限、覆盖策略、密码处理都默认保守；放宽或危险行为必须通过命名清楚的选项或值类型表达。

## 命名与调用规范

目标 API 使用统一的四层命名：

| 场景             | 形状                                 | 例子                                                                                                 |
| ---------------- | ------------------------------------ | ---------------------------------------------------------------------------------------------------- |
| 默认打开/创建    | `Type::verb(args...)`                | `ArchiveReader::open(path)`、`ArchiveWriter::create(path)`、`ArchiveWriter::append(path)`            |
| 完整控制         | `Type::verb_with(args..., Options)`  | `ArchiveReader::open_with(path, OpenOptions)`、`ArchiveWriter::create_with(path, WriterOptions)`     |
| 句柄操作默认值   | `handle.verb(args...)`               | `extract_all(dest)`、`read_entry(id)`、`verify()`                                                    |
| 句柄操作完整控制 | `handle.verb_with(args..., Options)` | `extract_all_with(dest, ExtractOptions)`、`read_entry_with(id, ReadOptions)`、`verify_with(options)` |

约定细则：

- 统一使用 `_with`，**删除** `_with_options`
  这种更长的别名；从方法签名即可看出参数是选项类型。
- `_with_password`
  只保留在开门/修复等“没有别的选项时最常用”的快捷入口，且内部必须转成与完整选项相同的路径（空密码视为未设置）。
- 不再为同一能力同时提供 `bool` 返回和 report/enum
  返回。只保留有信息量的结果类型，并给结果类型提供 `is_repaired()` /
  `is_intact()` 之类读取方法。
- 关联函数/方法一律 `verb` +
  对象顺序自然排列：`extract_entry(id, dest)`、`add_bytes(name, data, options)`、`repair_archive(src, dst)`；source
  在 destination 前。
- 所有路径参数使用 `impl AsRef<Path>`；所有密码参数使用 `impl Into<Password>`。
- 公开枚举作为输入时保持可穷尽匹配；库返回的数据结构和错误保持
  `#[non_exhaustive]`。操作选项通过私有字段 + builder
  演进，因此不需要、也不应依赖字段字面量兼容；固定小值类型如保留公开字段，则明确其“加字段是
  breaking”的边界，并用 `..Default::default()` 作为文档范例。

## 核心公共类型

### `Password`、`CancelToken` 与 `Progress`

- `Password` 保持唯一密码类型：`Zeroizing`、`Debug` 打码、不可
  `Display`、常时比较；选项 builder 在写入前把空密码折叠为 `None`。
- 新增 `CancelToken`（`Clone`，内部
  `Arc<AtomicBool>`）：`CancelToken::new()`、`cancel()`、`is_cancelled()`、`reset()`、`From<Arc<AtomicBool>>`。所有长操作的选项统一使用
  `CancelToken`；`OpenOptions` / `WriterOptions` / `AppendOptions` /
  `EditOptions` / `RecoveryOptions` 在构造时安装，`ExtractOptions` /
  `ReadOptions` 可按次覆盖。句柄上不再保留可变的
  `set_cancel_flag`；需要整条命令共用取消时，把同一个 `CancelToken`
  传给打开/创建选项，默认操作沿用该令牌。这样 CLI 的 `-limt`
  仍然只安装一次，而不需要把令牌穿进每个方法。
- 进度回调保持两种成熟签名：总量 `(done, total)` 和成员
  `(index, done, total)`；不新增 `ProgressEvent`
  枚举，因为闭包参数更直接、调用点更短，且事件枚举会成为额外的公共词汇负担。内部统一使用一个私有的回调槽实现，公开面只保留
  `with_progress` / `with_member_progress` 闭包构造；不再暴露
  `ExtractionProgress` / `ExtractionCallback` / `ExtractionMemberBytes` 等双层
  `Option` 别名，绑定和测试用闭包捕获自己的 `Arc` 即可。选项 `Clone`
  后仍共享同一私有槽（文档固定这条复用语义）。回调 panic
  必须隔离且不得毒化内部锁：当前 `start_progress` 的锁在用户回调 panic 时会被
  poison，后续同 sink
  的进度会静默停止，这是实施时必须先修的已知缺口，并用测试钉住。
- `CallbackOptions` 不作为独立公共概念；进度/取消通过各 `*Options` 的 `with_*`
  方法安装，内部共享一套实现，避免三份回调槽漂移。

### 选项体系

把“会不断增长的策略”与“固定小值”区分开：

- **操作选项**：`OpenOptions`、`ReadOptions`、`ExtractOptions`、`WriterOptions`、`AppendOptions`、`EditOptions`、`RecoveryOptions`。全部是私有字段
  builder，`Default` + `new()`，值 setter
  用字段名（`.password(...)`、`.thread_count(...)`、`.compression(...)`），钩子用
  `with_*`（`.with_progress(...)`、`.with_cancel(...)`、`.with_volume_start(...)`）。
- **固定小值类型**：`Password`、`CompressionLevel`、`DictionarySize`、`ThreadCount`、`CancelToken`、`SolidMode`、`ScanStrategy`、`FilterMode`、`MarkOfTheWeb`、`FilterOptions`
  可以保持字段/常量式构造，但也提供一致的 `new()` / 链式构造器，避免出现“这个能
  struct literal 那个不能”的无规则差异。
- **共享策略在内部收束，不急于扩公共类型**：
  - 读取限制（成员/总解压上限、字典上限、元数据上限、KDF 强度上限）由一份
    `pub(crate)` 投影承载；`ReadOptions` 与 `ExtractOptions` 的 builder
    暴露同名方法，但默认值保持现有安全语义：库默认仍是 4 GiB 成员 / 32 GiB
    总量（CLI 与 N-API
    显式关闭上限以保持官方流式行为），不把“默认不设上限”引入纯库
    API。`OpenOptions` 只保留打开阶段生效的 `max_kdf_strength`，不要把 payload
    限制混进打开选项造成“设置了却只在后续某条路径生效”的误解。
  - 写侧元数据策略（`ctime` / `atime` / `mtime`、精度枚举
    `TimePrecision { Nanoseconds, Seconds }`、owner、streams、attributes、blake2、`-ams`
    时间/名称）由一份 `pub(crate)` 投影承载；`WriterOptions` 和 `AppendOptions`
    暴露相同 setter，字段来源只有一处。公开面暂不增加 `MetadataOptions`
    类型，除非后续确实出现“跨调用复用同一份元数据配置”的需求；先把 builder
    方法和投影统一，减少新类型数量。
  - `ExtractOptions` 的覆盖策略改为一个枚举
    `ExistingFilePolicy { Overwrite, Skip, Rename, Ask(Arc<OverwritePrompt>), Freshen, Update }`，并明确每个分支的优先级和与
    `PathLayout`/属性策略的关系；原来
    `prompt_overwrite`+`auto_rename`、`freshen`+`update`
    这种“代码里有优先级但用户以为互斥”的组合改为不可表达。`PathLayout { Preserve, Flat }`
    取代 `flat_paths`；交互提示从 `ArchiveReader::set_overwrite_prompt`
    移入选项，删除 reader 上的可变状态。`Ask` 携带的提示闭包返回既有
    `OverwriteChoice`，CLI/NAPI 的适配器只改构造位置。
  - `AppendOptions` 补齐追加真正能生效的成员级元数据、过滤器和
    BLAKE2；每个选项是否对某容器/追加形态适用由校验层决定，不支持时返回
    `InvalidOption`，绝不静默忽略。`-ams` 这种可能在 append
    时由事务收尾处理的选项明确归属（追加事务内完成，而不是让 CLI 再开一次 editor
    做 self-rename）。
- 选项集合的 `PartialEq`
  只比较策略字段，不比较回调/取消句柄，并在类型文档中逐项列明；`same_policy_as`
  保留为显式表达。`ExistingFilePolicy::Ask` 的相等性按“都为 Ask
  且指针同一或都无”定义，不承诺闭包行为相等。

### 成员与归档信息

用一个可读的视图层替换现有四层命名：

- Reader/Editor 的 catalog 返回统一的 `Entry<'a>`（可 `Copy` 的借用视图，带
  `id()` 与所有元数据方法）；原 `EntryRef` 改名为 `Entry`，owned 元数据快照从
  `ArchiveEntry` 改名为 `EntryMetadata`。迁移期可保留旧名的 deprecated
  别名一版，但文档、示例和新增内部代码只用新名；这样 `Entry` =
  目录项视图、`EntryMetadata` = 可拥有的元数据，两个概念不再靠 `Ref` 后缀猜。
- 新增 `EntryKind { File, Directory, Redirect(RedirectType) }`，由
  `entry.kind()` 返回。`is_dir()` 只对真实目录为 true，junction/symlink
  不再落入“既是目录又是重定向”的陷阱；`redirect()` 继续返回
  `Option<Redirect>`。实施前必须审计所有现有 `is_dir()` / `is_directory_entry`
  调用点（尤其抽取目标解析和 CLI 列表），并用 junction/symlink
  回归测试钉住行为变化。
- 统一大小命名：`unpacked_size()` / `packed_size()`；`size()` /
  `compressed_size()` 作为一版 deprecated 别名保留并标出移除计划。`StreamInfo`
  使用同一对名字。
- 校验和用命名类型/方法表达：`checksum() -> Option<Checksum>`，`Checksum::Crc32(u32)`
  / `Checksum::Blake2sp([u8; 32])` / `Checksum::Rar13(u16)`；`crc32()` /
  `blake2sp_hash()` 保留为便捷读取，但不能让 RAR1.3 的 16 位滚动校验伪装成
  CRC32。
- 时间继续提供 `modified_time()` / `created_time()` /
  `accessed_time() -> Option<SystemTime>`；原始字段访问器集中到 `RawTimes`
  或明确标注 `raw_*`，不再与新访问器同权重出现。
- 归档级状态收敛为
  `ArchiveInfo`（打开/扫描时一次性填充、读取不再触碰文件）：`family`、`version`、`solid`、`volume_set`、`new_numbering`、`headers_encrypted`、`quick_open`、`health`（损坏/截断标志集合）。RAR5
  的 `headers_encrypted` 在扫描见到 `ENCR`
  块时写入状态，不再依赖清缓存后重开文件探测；这样 `reader.info()` /
  `editor.info()` 是纯内存读取且不会因文件被移走而漂移。需要磁盘重读的
  `comment()`、`archive_origin()`、`recovery_record()`
  保留为结果型方法，归为“归档详情”。
- 现有的 `ArchiveMetadata` 实际只承载 `-ams` 的原始名称/创建时间，容易和新的
  `ArchiveInfo` 混淆；改名为 `ArchiveOrigin`，方法/选项相应变成
  `archive_origin()`、`EditOp::SetArchiveOrigin`、`save_archive_origin`（`-ams`
  的 CLI 行为不变）。
- `EntryMatches::unique()` 对调用方开放；`unique_entry`
  保留为薄便捷方法，避免迭代器上出现“只能遍历不能一键取唯一”的不对称。

### 报告与结果

- `ExtractionReport` 以成员结果列表为内部真相，提供 `written()` / `skipped()` /
  `refused()` / `failures()` 等按类别迭代的便捷视图，并把 `corrected` /
  `create_corrected` / `create_refused` 收敛为带原因的结果或 `outcomes()`
  迭代，减少“七个平行 Vec 但不知道哪一个算失败”的认知负担。
- `VerificationReport`、`EditReport`、`WriteReport`、`ReconstructReport`
  保持命名结果类型，统一提供 `is_ok()` / `is_empty()` / `count`
  方法风格；所有报告 `#[non_exhaustive]`，新字段只增不改。
- 写侧事务语义保持现状：`finish()` 消耗 writer 并提交，Drop
  中止并清理；文档在方法签名处直接说明，不靠用户猜。

### 归档读取与抽取

- `ArchiveReader` 的操作统一为默认 + `_with`：
  - `read_entry(id)` / `read_entry_with(id, ReadOptions)`
  - `copy_entry_to(id, writer)` / `copy_entry_to_with(id, writer, ReadOptions)`
  - `extract_entry(id, dest)` / `extract_entry_with(id, dest, ExtractOptions)`
  - `extract_all(dest)` / `extract_all_with(dest, ExtractOptions)`
  - `extract_ids(ids, dest)` / `extract_ids_with(ids, dest, ExtractOptions)`
  - `extract_names(names, dest)` /
    `extract_names_with(names, dest, ExtractOptions)`
  - `verify()` / `verify_with(ReadOptions)`、`verify_ids(ids)` /
    `verify_ids_with(ids, ReadOptions)`
- `ReadOptions` 与 `ExtractOptions`
  分离：前者只关心解码/内存上限、取消与进度，供
  `read_entry`、`copy_entry_to`、`verify`
  共用；后者才包含落盘布局、覆盖策略、属性/时间恢复、MOTW、硬链接和文件版本名规则。不另设
  `VerifyOptions`：校验不需要路径策略，只需要
  `ReadOptions`，多一个类型只会增加学习成本。`ExtractOptions`
  内部共享同一份读取限制投影，并保留自己的 builder 方法。
- 成员选择保持“按 id / 按名字 /
  全部”三条明确路径；名字解析失败在任何写入前失败，并保留 `MemberNotFound` /
  `AmbiguousMember` 两个稳定错误类别。
- `ExtractOptions`
  的覆盖、平铺、时间恢复、文件版本、链接安全等每组策略都用独立枚举或值类型；不再通过五个
  bool 让调用方自己保证互斥。`ExistingFilePolicy` 的 `Freshen` / `Update`
  分支保留现有时间比较规则，`Skip` / `Rename` / `Ask`
  的优先级写入文档和测试；`Ask` 在没有提示回调时的行为明确为跳过，绝不静默覆盖。

### 归档创建、追加与编辑

- `ArchiveWriter` 的加成员 API
  按“来源”和“是否有显式名字”对齐，并提供常用默认值的短入口：
  - `add_path(path)` / `add_path_with(path, EntryWriteOptions)` /
    `add_path_as(path, name)` /
    `add_path_as_with(path, name, EntryWriteOptions)`
  - `add_bytes(name, data)` / `add_bytes_with(name, data, EntryWriteOptions)`
  - `add_directory(path)`（basename）/ `add_directory_as(path, name)`
  - `add_redirect(RedirectMember)`（旧 `add_redirect_member`
    收束为这个名字；旧的 raw `add_redirect(name, code, target)` 删除）
  - `add_batch(&[WriteEntry])`；`WriteEntry` 提供 `bytes` / `path` / `directory`
    以及带名字/选项的构造器，不再要求记 enum 变体字段顺序。
    这样最常见的 `writer.add_bytes("hello.txt", b"hello")` 不再被
    `EntryWriteOptions::new()` 噪声淹没；CLI/N-API
    迁移时按新签名替换，不为旧名保留第二套。
- `ArchiveWriter::set_archive_comment` 对所有可写容器生效（RAR5 在 `finish()`
  时落 CMT），`clear_archive_comment` 对称存在；用户不需要先判断“RAR5 要建完再
  open editor”。这不仅是接口修改，必须先通过 RAR5 格式对拍验证 CMT 位置不被
  quick-open/locator 破坏；若格式层验证不通过，则保留 editor 路径并在 writer
  方法上给出明确 `Unsupported` 与文档配方，不允许半生效。
- `ArchiveWriter` 暴露 `path()`（与 Reader/Editor 一致），并删除重复的
  imperative hook setter；回调全部在 `WriterOptions` / `AppendOptions`
  构造时安装（当前 CLI/N-API 的“先建 writer 再 set_*”迁移为在 options
  上安装），保持一个配置来源。
- `EditOp` 已经有具名变体；继续把归档原始信息也变成 plan
  中的一项（`SetArchiveOrigin`），删除 `ArchiveEditor::save_archive_metadata`
  的调用后副作用和 RAR4 静默忽略。编辑的取消/进度使用
  `EditOptions`，`apply(plan)` 为默认值，`apply_with(plan, EditOptions)`
  为完整控制；不再为 delete/rename 各造一套 `_with_progress`。`EditOptions` 含
  `CancelToken`、进度钩子和 `archive_origin` 写入；`OpenOptions::cancel_token`
  安装的句柄级令牌作为默认值。
- `EditPlan::replace` 的默认入口接收
  `SystemTime`（人类最常用），需要秒/纳秒原始字段时使用 `replace_raw`
  或具名字段构造，避免位置参数传错单位。

### 恢复、修复与重建

把恢复操作从散落的自由函数重组为清晰的恢复模块/分组，并统一选项和结果：

- `RecoveryOptions`（`CancelToken` + 进度钩子 +
  `Option<Password>`）作为所有恢复/重建操作的完整控制入口；默认函数内部使用
  `RecoveryOptions::new()`。`password` 只对确实可能读加密头的 `repair_archive` /
  `reconstruct_archive` 生效；`rebuild_missing_volumes_with` 收到密码时返回
  `InvalidOption` 而不是静默忽略。
- `repair_archive(src, dst)` / `repair_archive_with(src, dst, RecoveryOptions)`
  自动识别 RAR4/RAR5（含 `-hp` 密码）并返回统一
  `RepairReport { outcome: RepairOutcome, damaged_sectors: Vec<DamagedSector>, ... }`；`RepairOutcome`
  改为包含 `Intact` / `Repaired` / `RecordDamaged` 等语义的结果，不再有 `bool`
  和 `_report` 两套入口。`LegacyDamagedSector` 统一为
  `DamagedSector`（迁移期可留别名）。
- `reconstruct_archive(src, dst)` /
  `reconstruct_archive_with(src, dst, RecoveryOptions)`
  统一密码、取消、进度和报告；`rebuild_missing_volumes(first_volume)` /
  `rebuild_missing_volumes_with(first_volume, RecoveryOptions)` 保持同一模式。
- 内存修复统一命名为 `repair_archive_bytes(input)`（只处理内存 RAR5
  字节；若以后支持 legacy 再统一分派），与路径版 `repair_archive`
  明确区分，不让同名入口靠参数类型猜语义。
- `set_volume_comment` / `set_volume_comment_with_password` 不强行塞进
  `RecoveryOptions`（它不是恢复）；保留 `set_volume_comment(path, comment)`
  与唯一的 `_with_password`
  快捷方式，并在文档说明它只改被给到的卷、不重建卷集。未来若需要更多选项再为它加专用
  options，不能为统一而制造错误分组。
- 无恢复记录从通用 `Unsupported`
  细分为可判别的错误类别（`ErrorCode::NoRecoveryRecord` 或专用 `RarError`
  变体），让 CLI/库调用方无需解析文案；`wire::insert_volume_recovery_record*`
  等低层操作继续留在 `wire`，不进入主 facade 叙事；错误不再靠
  `missing_volume_member` 解析消息判断，改为结构化错误变体或明确的
  `ErrorCode::MissingVolume`。

### 错误、路径与格式工具

- `RarError` 保持 `#[non_exhaustive]` 和稳定 `ErrorCode`；路径型公开函数统一用
  `RarError::io_context_with(operation, path, source)` 包装 I/O 错误，保证
  `Display` 含路径、`code()` 仍是 `Io`、`io_error()` 仍可取底层 `io::Error`。
- 为缺失卷增加结构化表达，删除公开的 `missing_volume_member(message: &str)`
  字符串解析契约（保留内部兼容层直到旧调用方迁完）。
- `ArchiveVersion` 增加 `family()` / `codec()` 等从单一版本表派生的查询；把
  `ArchiveFamily` 移到版本词汇同一处（不再让 `detect` 独占它），并统一命名（例如
  `Rar13To14` / `Rar15To40` / `Rar5Plus`，替换 `Rar50Plus`
  这种把版本号和容器号混写的名字）；`ArchiveVersion` 的 `is_rar13`
  这类历史谓词在迁移表里一并换成 `family()`
  判断。保留一个版本表作为派生源，不新增第二套容器判定。
- `detect::find_archive_start` 返回命名结构 `ArchiveStart { family, offset }`
  而不是 `(ArchiveFamily, usize)`；`sfx_offset_of` 保留为 `ArchiveStart::offset`
  的便捷读取或直接删除并在文档给替代写法，避免两个入口语义漂移。
- `DictionarySize` 保持唯一字典值类型；`parse_dict_size` 这类返回
  `(Option<u8>, Option<u64>)` 的低层解析器只作为 CLI/N-API
  兼容转接层留在低层/兼容路径，不进入主文档。`CompressionLevel` 增加 `FromStr` /
  `Display` 与 `TryFrom<u8>` 一致，避免 CLI/库各自解析。
- `codec`
  的公开面做成对称，具体签名固定为：`DecodeOptions<'a> { method: u8, unpacked_size: u64, dict_size_log: u8, dict_size_bytes: Option<u64>, variant: ArchiveVersion, state: Option<&'a mut DecoderState> }`（`new(method, unpacked_size, dictionary)` +
  默认其余字段），`decode(data, DecodeOptions)` 为主入口；`decode_standalone`
  删除（等价于 `DecodeOptions` 默认 state
  的调用），不再保留第二套五参数签名。`EncodeOptions` 保持与 `DecodeOptions`
  对称的命名构造器；低层并行/分析入口继续只走 `internal`。现有
  benches/tests/fuzz 调用点随迁移更新。

## 模块布局与文档体验

- crate
  根保留三类入口：角色门面、核心值/选项/报告/错误类型、以及少量高频发现函数（`discover_volumes`）；恢复、codec、detect、wire
  的细节通过明确模块路径呈现。可以增加 `rar_rs::prelude::*`
  作为常用类型的单行导入，但根文档不变成一堵平铺的名称墙。
- 文档按“任务”组织：README 只展示创建/读取/抽取的最小闭环；`docs/USAGE.md`
  给每类常见任务一份可复制配方（创建、追加、只读、按名/按 id
  抽取、进度/取消、加密、编辑、恢复/重建、低层
  codec）；每个公开方法至少有一个文档示例或指向配方。
- `#[must_use]` 覆盖 builder、报告和查询；`Debug` 统一把密码显示为
  `<redacted>`、把回调显示为 installed/not
  installed；错误消息统一小写、无句尾句号、带操作和路径。
- 文档里不再教用户字符串匹配错误、手写
  `Arc<Mutex<Option<Box<...>>>>`、或自己判断 RAR4/RAR5 再选修复函数。

## 与既有 ADR / 契约的冲突处理

这份设计需要显式修订两处既有约定，不能装作与它们同时成立：

- ADR 0002 的兼容政策（“新 API 先增量存在，迁移完再弃用；暂不改 `ExtractOptions`
  字段与公开 primitive accessors”）与本设计冲突；ADR 0006
  也记录了旧门面已经移除的教训——两代 API
  并存比一次有计划的大版本更难维护。建议作为一次明确的 `0.x` breaking release
  落地（当前版本仍是 `0.22.x`），提交 `docs/` 迁移对照表；重命名方法可以保留一版
  `#[deprecated]`
  薄别名，但选项字段/返回形态不维护双轨。若需要更保守，也可以把目标拆成连续两个
  minor breaking 版本，但不允许新能力同时有两套主路径。
- `crates/rar/tests/option_literals.rs`
  目前把“输入选项可使用字段字面量”当成契约；`docs/PITFALLS.md` 的公开 API
  契约也按旧形态编写。本设计改为“操作选项私有字段
  builder、固定值类型可字面量、返回数据不可穷尽”，必须在阶段一同步改测试名/断言和
  PITFALLS，否则 CI 会直接拦住正确的改动。
- 迁移范围不只是 workspace：`fuzz/` 是独立 crate 且依赖公开
  API；`crates/rar-napi/rar-rs.d.ts` 是手写公开类型面；WASI loader
  的导出包装表、CLI 退出码映射、`crates/rar/tests/support`、benches 和
  `docs/USAGE.md` 都要随同一批迁移更新。

## 迁移与实施顺序

这是一次有意的破坏性整理，按“先语义后外观”分四阶段落地；每个阶段都同步迁移
CLI、N-API、examples、fuzz、集成测试和
`docs/public-api.txt`，并在提交信息里记录破坏点。

1. **阶段一：公共值模型与选项底座。** 引入
   `CancelToken`、修复并统一内部进度槽（含 panic 不
   poison）、读取限制/元数据策略投影、`ExistingFilePolicy`/`PathLayout`、`EntryKind`/`Checksum`、`ArchiveInfo`/`ArchiveOrigin`
   改名；`WriterOptions` / `AppendOptions` 共享元数据策略并补齐追加能力，`Ask`
   提示进入选项。此阶段先把内部投影收束成一个 owner，并修正 `option_literals` 与
   PITFALLS 的新契约。
2. **阶段二：角色门面统一。** 应用 `_with` 命名规则（删除
   `_with_options`），引入 `ReadOptions`（`verify` 复用）与
   `ExtractOptions`，迁移 `ArchiveWriter` 的默认值/options
   方法、`path()`、`add_*` 和 `set_archive_comment`；`Entry`/`EntryMetadata`
   改名与 `is_dir()` 调用点审计；`EditOp::SetArchiveOrigin` 与 `EditOptions`
   落地。RAR5 writer comment 先做格式对拍，不通过就不强行承诺。
3. **阶段三：恢复与错误收束。** 统一 `RecoveryOptions` / `RepairReport` /
   `RepairOutcome` / `DamagedSector`，自动分派
   RAR4/RAR5（含密码；`rebuild_missing_volumes_with` 拒绝密码），合并 `repair_*`
   和 `rebuild_missing_volumes*` 的重复变体；补路径 I/O
   上下文、结构化缺卷错误和无恢复记录类别；删除消息字符串解析的公开约定。
4. **阶段四：低层面和文档。** `ArchiveStart`、`ArchiveVersion::family()` 与
   `ArchiveFamily` 命名收束、对称 `DecodeOptions`、根导出收敛、deprecated
   别名删除、README/USAGE/PITFALLS 重写和 `public_api` 快照刷新；最后重写
   `option_literals`
   为“操作选项可构造、固定值类型可字面量、返回数据不可穷尽”的契约测试，CLI/N-API
   `tsc`/测试全绿。

## 验收标准

- 新用户只看 README + `docs/USAGE.md`
  可以完成创建、读取、抽取、加密、编辑、修复、重建七类任务，不需要理解 RAR4/RAR5
  内部差异或 `wire` 类型。
- 所有高频操作只有“默认方法 + `_with(Options)`”两种主入口，`_with_password`
  仅作为开门/卷注释等单密码场景的薄快捷方式；没有 `bool`/report
  双重返回，没有同义 `_with_*` 变体，没有字符串错误匹配。
- 所有操作选项为可扩展私有 builder；共享策略只有一份定义；互斥策略无法通过组合
  bool 表达；追加与新建对同一成员选项行为一致。
- 公开返回结构全部命名且 `#[non_exhaustive]`；公开输入类型可以用
  `Default`/builder 构造，常规 `cargo check`
  下不出现“未来加字段导致下游字面量爆炸”。
- 取消、进度、口令、路径错误、密码错误在 README、USAGE、rustdoc
  中有一致说明，并且有对应集成测试覆盖：取消永远中止不被收集、回调 panic
  不污染锁、空密码等于无密码、所有路径 I/O 失败都带路径上下文。
- `docs/public-api.txt`、CLI、N-API、examples、benches、fuzz
  和测试全部在同一批迁移中更新；每个阶段结束都能独立通过 fmt / clippy /
  相关测试。

## 对抗审查记录

在把提案交给人类评审前，按以下问题做了反向检查，并已把结论写回上文：

- **过度设计风险。** 初稿新增了
  `ProgressEvent`、`ReadLimits`、`MetadataOptions`、`VerifyOptions`
  等类型；这些不是使用者的任务概念，而是实现投影。修订后改为内部共享投影 + 各
  options 的 builder
  方法，不新增这些公共类型；进度保持两种直接闭包签名，避免为了“统一”引入事件枚举。
- **兼容性冲突。** 初稿直接改了 `ExtractOptions`
  公开字段、`ArchiveReader::set_cancel_flag` 和
  `set_overwrite_prompt`，但未说明与 ADR 0002 和 `option_literals`/PITFALLS
  的冲突，也未覆盖 CLI 的整命令取消场景。修订后明确一次 breaking release
  的边界，把整命令取消通过 `OpenOptions`/`WriterOptions`/`EditOptions` 的
  `CancelToken` 安装，给了 CLI 迁移路径和文档/测试同步清单。
- **看似优雅但实现有风险的承诺。** `ArchiveWriter::set_archive_comment` 对 RAR5
  的一次性支持会影响 CMT 写入位置和 quick-open/locator
  字节布局；初稿没有提验证代价。修订后加上“先对拍，不通过就明确拒绝”的前置条件。类似地，`is_dir()`
  对 junction 的语义变化要求先审计所有调用点，而不是只改文档。
- **安全默认值回退。**
  初稿把磁盘抽取的成员上限默认改为不设限，和现有“默认安全”契约冲突。修订后库默认保持
  4 GiB 成员 / 32 GiB 总量，CLI/N-API 显式关闭上限，维持 CLI
  与官方一致的行为而不削弱库默认。
- **追加能力的虚假统一。** `WriterOptions` 和 `AppendOptions`
  共享元数据投影并不能保证每个字段在所有容器/卷集 append
  上都有意义；修订后规定“不能生效的组合在校验层报 `InvalidOption`”，并说明
  `-ams` 在追加事务内收尾，避免把静默忽略换个名字继续保留。
- **恢复 API 的未决项。** 初稿留下
  `repair_archive_bytes`/`repair_archive`、`set_volume_comment` 用哪个 options
  等岔路；修订后固定内存入口为 `repair_archive_bytes`、路径入口为
  `repair_archive`，`set_volume_comment` 不硬塞进 `RecoveryOptions`，并给 `.rev`
  重建收到密码时报错。
- **命名与类型数量。** 初稿在 `ArchiveEntry` / `EntryRef` /
  `Entry`、`ArchiveMetadata` / `ArchiveInfo` 间仍有别名混用；修订后明确
  `Entry<'a>`（catalog view）与 `EntryMetadata`（owned
  metadata）、`ArchiveOrigin`（`-ams` 原名/时间）与
  `ArchiveInfo`（扫描事实），并明确迁移期只保留一版 deprecated 别名。
- **回调 panic 的真实行为。** 检查发现当前 `start_progress` 在用户回调 panic
  时会毒化回调锁，后续同 sink 进度静默停止；设计文档的“panic
  隔离”不能只写成验收口号，已列为阶段一必须先修的现状缺口。
- **还需人类拍板的取舍。** 是否接受一次 0.x breaking
  release（而非分两个版本）；`ArchiveFamily` 的具体新名字；`ExistingFilePolicy`
  是否保留 `Ask` 的 `OverwriteAll`/`Quit` 扩展语义；以及
  `ArchiveWriter::set_archive_comment` 的 RAR5
  对拍排期。这些不影响其余设计方向，但会影响版本号和迁移批次。
