# 架构与模块布局

> 最后核对：2026-12-20 @ `be761ea7`；实现细节以源码为准。

库 crate `crates/rar`（crate 名 `rar-rs`）的模块地图与设计不变量。

## 相关文档

| 文档                                             | 内容                                                                                         |
| ------------------------------------------------ | -------------------------------------------------------------------------------------------- |
| [`../README.md`](../README.md)                   | 用户面向的概览                                                                               |
| [`rar4-creation-spec.md`](rar4-creation-spec.md) | 磁盘格式权威参考：RAR4 创建；RAR5/RAR7 以源码与 `crates/rar/tests/format_parity.rs` 对拍为准 |
| [`CLI.md`](CLI.md)                               | 命令行面（含退出码表）                                                                       |
| [`PITFALLS.md`](PITFALLS.md)                     | 长期规则与地雷（本文件只写**为什么**这么分层，那条规则**是什么**在那边）                     |
| [`../PLAN.md`](../PLAN.md)                       | 工程状态与下一步（功能矩阵与限制在那边，本文件不复制）                                       |

## 术语和公开接口命名

新接口遵循以下分工。已有公开名称保留兼容，不为统一拼写而重复提供整套别名。格式差异和支持范围见[能力矩阵](CAPABILITIES.md)。

| 术语 | 使用边界 |
| --- | --- |
| Archive / Volume | 逻辑归档与组成它的单个物理卷。卷内恢复记录（RR，recovery record）和外部恢复卷（REV，`.rev`）不能互换。 |
| Entry / Member | 面向目录的公开操作优先用 Entry，包括文件、目录、链接；讨论格式、编码和数据流时用 Member。既有 `MemberNotFound` 等名称不表示另一套 ID。 |
| Block / Header | 格式块与块头；不要把整个块叫头部。快速打开记录称 Quick Open（QO）。 |
| ArchiveFamily / ArchiveVersion / Codec | `family()` 给出容器家族；`container_version()` 是归档的有效版本，未必可写；`entry.version()` 给出该条目版本，`version.codec()` 给出编解码器。V50 和 V70 共用 RAR5 容器。 |

公开名称优先完整拼写。格式代码和字段对照可保留标准缩写：SFX（自解压）、ACL（访问控制列表）、ADS（备用数据流）、KDF（密钥派生函数）。算法沿用 LZSS、PPMd 等惯用名称。

- 普通配置用名词（`password`、`scan_strategy`），清除用 `without_*`，注入回调或共享控制对象用 `with_*`，显式放宽限制用 `allow_*`。操作的默认入口与带选项的 `*_with` 成对提供。
- `is_*` / `has_*` 描述状态，`can_*` / `supports_*` 描述能力并注明检查范围。需要访问磁盘的查询应说明成本和不完整结果，不把结构检查称为完整预检。
- `EditPlan` 用动词描述修改内容，`EditOptions` 指定执行策略，`EditReport` 描述结果。`Result` 表达调用成败；报告中的计数、部分恢复和校验失败分别说明，不能推导出归档字节是否改变。
- `///` 优先写调用条件、错误、副作用和失败后可继续使用的状态。`//!` 说明模块职责及约束，`//` 解释实现选择和不变量，历史取舍放在 ADR。测试名描述断言，不沿用旧版限制。

## 1 · Workspace

| 路径                | 作用                                                                               |
| ------------------- | ---------------------------------------------------------------------------------- |
| `crates/rar`        | 库 crate `rar-rs`                                                                  |
| `crates/rar-cli`    | binary crate：`rar` / `unrar` / `rar-sfx`                                          |
| `crates/rar-napi`   | napi-rs 绑定（原生 `.node` + `wasm32-wasip1-threads`）；npm 单包 `@yjdyamv/rar-rs` |
| `fuzz/`             | cargo-fuzz 目标，独立 crate（不是 workspace 成员）                                 |
| `crates/rar/tests/` | 集成测试；归档现场生成（`support/generate.rs`），`data/` 放原始载荷                |

**纯 Rust 依赖。** 三个 crate 都不依赖外部 RAR/UNRAR 二进制；库 crate 只用纯
Rust 基础依赖（CRC / AES / HMAC / SHA / rand / zeroize，`parallel` 可选）。

**版本号一致（发布不变式）。** 必须相等的五处：三个 crate 的
`[package] version`，`crates/rar-napi/package.json` 的 `version`，以及根
`Cargo.toml` 的 `[workspace.dependencies] rar-rs` 的 `version`（不等时
`cargo package` 直接拒绝）。绑定产物（原生 `.node` 与 wasm）都出自
`rar-rs-napi`，**没有独立版本号**——「napi 版本」就是「wasm 版本」。此外发布 tag
`vX.Y.Z` 要与 `crates/rar-napi` 的 Cargo.toml 与 package.json 对齐（Release job
只校验这一处）。

改版本号还要刷新 `Cargo.lock`、`fuzz/Cargo.lock` 与
`crates/rar-napi/package-lock.json`（前两个 CI 检查都带 `--locked`）。五者一致由
`check` job 的 "Workspace versions agree" 步骤守住。**当前同为 `0.25.1`。**

## 2 · 模块地图

### 按任务找文件

| 我要改/找什么                                  | 去这里                                                      |
| ---------------------------------------------- | ----------------------------------------------------------- |
| 公开 Reader / Writer / Editor 与选项、报告类型 | `crates/rar/src/archive/facade/`                            |
| `RarArchive` 状态、构造、打开/创建/收尾        | `crates/rar/src/archive/session/`                           |
| 门面到 `format` 的调用接缝                     | `crates/rar/src/archive/session/format_ops.rs`              |
| RAR5 / RAR4 手术式编辑                         | `crates/rar/src/archive/edit/{rar5,rar4}/`                  |
| 容器族读写与策略                               | `crates/rar/src/format/{rar13,rar4,rar5}/`                  |
| 跨族打开/解码/抽取/写派发                      | `crates/rar/src/format/dispatch/{read,write}/`              |
| 现代编解码器 / legacy 编解码器 / 共享原语      | `crates/rar/src/codec/{lzss_huff,legacy,primitives}/`       |
| 内联恢复记录 / `.rev` 恢复卷                   | `crates/rar/src/recovery/{inline,volumes}/`                 |
| 共享选项与压缩值类型                           | `crates/rar/src/options/`                                   |
| 引擎 trait 与目录/状态词汇                     | `crates/rar/src/engine/`                                    |
| CLI 共享实现（隐藏 lib）                       | `crates/rar-cli/src/cli/`                                   |
| CLI 命令入口                                   | `crates/rar-cli/src/bin/rar/`                               |
| Node 手写入口/类型与 Rust 实现                 | `crates/rar-napi/{rar-rs.js,rar-rs.d.ts,src/}`              |
| 公共/内部 API 快照守卫                         | `crates/rar/tests/{public_api,internal_api,file_layout}.rs` |

### 门面与状态（顶层 + `archive/`）

#### 顶层与 `archive/`

- `lib.rs` — 公开面：角色门面 + 选项/错误/版本 + `wire` 工具箱（块信封 / varint
  / 模型结构 / 恢复构建 / 加密原语）。
- `crc32.rs` — crate 级 CRC32（`pub(crate)`）。
- `archive/facade/reader.rs` / `writer.rs` / `editor.rs` — 读 / 写 /
  改三个角色门面（共用 `EntryId::resolve` 身份约定与单一 catalog token）。
- `archive/facade/editor/resolve.rs` — 将兼容选项合入计划，再按格式把公开 `EditOp` 解析为使用目录索引的 `ResolvedEdit`。只做 ID、操作类型和单值配置检查；实际布局、锁与成员关系由格式引擎检查。
- `archive/facade/editor/run.rs` — `EditRequest` 区分借用预检与消耗计划的执行；`OperationScope` 在退出时恢复原取消令牌和进度回调。两个引擎均使用 `edit_plan(archive, edit, mode)`，`EditMode::Validate` 不进入暂存，只有 `Apply` 成功后才轮换目录 ID。
- `archive/edit/outcome.rs` — 仅围绕主归档安装或移除记录状态，不能把暂存写入、恢复卷更新或目录刷新当成主归档提交。
- `archive/mod.rs` — 薄的重导出 seam：子模块声明 + 门面/状态类型导出。
- `archive/session/mod.rs` — `RarArchive` 共享状态、`stage_file` 与
  `Drop`；构造与访问器在
  `session/open.rs`、`session/create.rs`、`session/state.rs`、`session/info.rs`
  清理（模块内部；公开面只有经 crate 根 `pub use` 的角色门面）。
- `archive/session/services.rs` — 供 `WriteEngine` trait
  实现转发的**固有行为**方法（`write_block_header`、`on_disk_header_len`、`handle_archive_encrypt_header`、`start_next_volume[_rar13]`、`reset_catalog_token`、`check_cancel`、`report_rewrite_progress`、`effective_threads`、`is_rar15_to40`/`is_rar13`/`is_rar13_to40`/`is_rar50_plus`
  等）；`archive/session/engine_impl.rs` 是它的 trait 侧接口，两者都只是接缝。
- `archive/session/lifecycle.rs` — 会话角色直接持有上下文：读取器持有读状态和编辑专用的临时写槽，创建器只持有写状态，追加器同时持有读写状态。读状态必须装箱以限制 Windows 栈占用。格式层的 `Parts` 只能借用读状态，不能替换其所有者。编辑时不授予新增成员或自动收尾权限。
- `archive/session/services.rs` — `claim_next_volume` 独占创建成功后才登记下一卷。暂存期间 `volume_paths.len()` 表示已取得的连续卷数，不是尝试写入的卷号。RAR5 分卷编辑从该范围构造安装清单，追加把同一清单交给写会话；清理临时文件不扫描目录。最终归档仍需另外识别应退役的旧卷。
- `recovery/parity.rs` — `ParityTarget::Install` 为独立恢复卷生成保留整组替换语义；`Stage` 独占创建外层事务所需的临时文件，生成失败仅删除已经取得的路径，成功时移交给写入或编辑守卫。
- `archive/session/write/finalize.rs` — `PendingInstall` 在安装成功前让会话保留数据文件的 `pending`，并接管恢复卷生成器返回的确切路径。错误或 panic 展开时立即清理，不扫描同前缀的 `.rev`；安装成功后解除清理责任，再更新会话中的最终卷路径。
- `archive/facade/operation.rs` — 读取和编辑门面通过 `OperationScope` 临时覆盖会话取消令牌，退出时恢复原值。读取和校验共用 `with_read_operation`，每次操作只构造一份 `DecodeSpec`。校验在解码前按所选成员累计预算，显式重复 ID 重复计费。提取通过 `with_extract_operation` 保留完整的提取策略。编辑进度按次隔离，读取进度随解码选项传递，写入器回调覆盖整个写入会话。
- `archive/session/lifecycle.rs` — `Session` 区分读取、创建和追加。只有创建和追加持有 `WritePhase`；只有 `Active` 允许新增成员和在 `Drop` 时自动收尾。首次写尾部记录前进入 `Attempted`，失败后也不能重试；`Aborted` 禁止提交。结束写入不会把会话变成读取器。编辑器借用暂存写上下文时仍是读取会话。
- `archive/session/write.rs` — 执行各格式收尾，关闭流后提交暂存输出。
- `archive/session/format_ops.rs` — **方法形接缝**：角色门面与 crate
  内测试仍按方法调用，这里逐条转发到 `format` 的自由函数。
- `archive/edit/rar5/` — `transaction` 根据原目录检查成员操作冲突，区分整包删除、单卷重写与分卷重建。`plan` 生成单卷块操作，`execute` 执行重写，`multivolume` 处理分卷。来源、注释和恢复记录变更属于本次编辑，不是编辑器的长期配置。
- `archive/edit/rar4/` — `RecoveryChange` 区分百分比与精确扇区数。`RepackPlan` 汇集固实重压和追加需要的成员与元数据，`VolumeRepackPlan` 补充分卷布局。
- `archive/edit/rar5/multivolume.rs` — `VolumeRewritePlan` 保存原路径、暂存路径与成员操作。编辑在重写结束后提交，追加留到关闭写入器时提交；两者共用失败清理。
- `archive/edit/rename.rs` — RAR4/RAR5 编辑共用的 rename-map
  构建：目录重命名展开到全部后代、名字规范化（尾斜杠约定），陈旧索引报
  `StaleEntryId`。
- `archive/reconstruct.rs` — 无恢复记录时 `rar r` 的成员级重建。`reconstruct_archive` / `reconstruct_archive_with` 在 `archive` 层编排读写，返回 `ReconstructReport`，不让底层 `recovery` 反向依赖归档引擎。两种策略共用按目录顺序的成员快照、解码、取消和进度逻辑。
- `archive/reconstruct/verbatim.rs` — 针对未加密头的单卷 RAR5，先核对块布局，再复制保留的块，重开临时文件验证后才提交。只有原块复制可以保留无密码时无法验证的加密成员。布局或验证不兼容时回退到解码后 STORE；取消、写入或提交失败直接返回。

#### 共享基础与底层模块

- `model/` — 格式中立模型（`entry.rs` / `chunk.rs` /
  `redirect.rs`）；`RedirectType` 的线码校验在模型内直接构造 `RarError`，因此
  `model` 向根级叶子 `error` 有一条向下边（不是向上依赖），记录在
  `docs/dependency-matrix.txt`。
- `version.rs` — `ArchiveVersion`
  单一版本表（v14–v70）；`LegacyCodec`（`pub(crate)`）折叠 legacy
  别名并做读/写/repack/密码分派。
- `options.rs` / `error.rs` — 选项与错误。
- `options/compression.rs` — `CompressionLevel` / `SolidMode` 等跨 `archive` 与
  `format` 的压缩输入值类型，由门面重导出保持公开路径不变。
- `hooks/` — 共享取消、回调槽、进度 tracker/handle 与成员字节计数（`CancelToken`
  仍由 `options` 公开重导出）；所有回调 panic 隔离与锁恢复只在这里实现一份。
- `civil_time.rs` — legacy 民用时间原语（`days_from_civil` / `civil_from_days` /
  `epoch_to_local_civil` / `local_civil_to_epoch` / `local_civil_now`）。RAR
  1.3–4.x 头字段与 CLI 的 `-ts` 用同一份实现，不再两边各存一份；模块是
  `#[doc(hidden)]` 的，经 `crate::internal::time` 使用，不算公开面。
- `fs/` — 原子暂存、有界读取、卷命名、安全路径。`fs/atomic/`
  按角色分文件：`primitives`（临时名与单文件安装）、`staged`（`StagedFile`/`StagedCopy`）、`workspace`（私有目录登记）、`lock`（安装互斥）、`journal`（提交日志协议）、`set`（提交与恢复入口）、`replay`（重放预检与执行）。`fs/windows.rs`
  是 Windows NTFS 流与创建/访问时间的 FFI 叶子——格式层只调用它，不直接碰 Win32。
- `parallel.rs` — `parallel` 特性的 Rayon 池（线程数等旋钮经 `tuning`
  读取，不直接碰环境）。`compression_pool`
  是进程全局默认池，`compression_pool_scoped(threads)` 是某份归档自己的池（`0` =
  无归档级覆盖，回落到全局），成员级 MT
  一律走后者。并行实现和它加速的串行实现**同处一个文件**。池路径有两种契约，别混：
  - **成员级**（批量写、提取、校验，`add_batch_parallel` /
    `extract_all_parallel` /
    `verify_indices_parallel`）只改变"谁来算"，逐字节与串行路径相同，测试按字节比对。
  - **单个成员内部的切片 MT**（`encode_chunked_mt` /
    `encode_with_filters_mt`）不是——切片各自有界地解析（串行路径会一路下探哈希树），所以产出的流仍解出同样的字节，但通常略大，极端输入下可能明显更大——比值实测记在
    `MT_MIN_MEMBER_SIZE`（`encoder/chunked.rs`）与
    `use_mt`（`format/rar5/write/add.rs`）旁；解出的字节必须与串行一致，这才是被测试比对的部分。
  - 门有两种写法，都在调用点可见——`#[cfg(feature = "parallel")]`
    标注整个函数/`impl`/`struct`（池专属，非并行构建里不存在），或标注调用处的那一条语句；两种写法都不拆文件。`parallel.rs`
    只含池与调度原语，不含算法。
- `detect.rs` — **签名表的唯一归属**（RAR5/RAR4/RAR13 签名）与 SFX
  扫描；重新导出根级词汇 `version::ArchiveFamily` 供
  `ArchiveStart`/`find_archive_start` 使用（故有一条向下的 `detect -> version`
  边）。
- `tuning.rs` — `RAR_RS_*` 调优旋钮的进程内冻结快照（`OnceLock`
  缓存）：`codec`、`format`、`parallel`
  只经它读环境变量，保证一次操作内策略不变；它不依赖任何上层模块，是 `std::env`
  的唯一边界。

`name_policy`（`-ep` / `-x` / `-n` 的路径收集与掩码）**不在库里**，在
`crates/rar-cli/src/cli/name_policy.rs`——CLI 是它唯一的消费者。

### 引擎接缝（`engine/`）

`archive` 与 `format` **之下**的共享词汇层（`engine` 只依赖
`{codec, crypto, fs, model, options}`，绝不依赖 `archive`/`format`）：

- `engine/traits.rs` — `ReadEngine` / `WriteEngine` 能力接口与 `Parts` 拆借视图。
  - 接口按能力拆分为对象安全 trait：`EngineCore`（容器身份）、`ReadStateOps` /
    `WriteStateOps`（读/写状态块）、`CatalogOps`（成员目录）、`StreamOps`（底层流）、
    `HeaderReadOps` / `HeaderWriteOps`（存档级头加密 `-hp` 读写）、`VolumeReadOps` /
    `VolumeWriteOps`（卷集信息与卷写入/字节记账）、`ProgressCancelOps`（进度/取消）和
    `WriteServices`（并行、进度上报与单点写服务）。
  - `ReadEngine` 组合读侧能力，`WriteEngine: ReadEngine` 再组合写侧能力；两者都是
    blanket impl，族代码直接取 `cx: &mut dyn ReadEngine`（只读）或
    `cx: &mut dyn WriteEngine`。新增能力方法时不需要手工转发，只读二进制的 vtable
    也不会带入写侧方法。
  - `format` 的族内读写实现都是**自由函数**，因此 `format` 从不命名
    `RarArchive`。
  - 以下方法带**不变量**，由引擎而不是每个族写入器维护：`push_entry` /
    `clear_catalog` / `replace_catalog`（catalog 只能经引擎增删，顺序与
    payload-offset 身份不被绕过）、`bytes_written` / `add_bytes_written` /
    `current_volume_index`（卷字节记账单一入口）、`record_quick_open_entry`、`recovery_volume_reserve`
    /
    `quick_open_volume_reserve`（卷尾记录的几何预算法，族写入器把它们当不变量直接用）、`begin_solid_member`（RAR5
    链状态播种 + 成员帧开始）。
  - `Parts` 一次借出同一结构体的不相交字段（`entries` + `stream` + `read` +
    `password` +
    `cancel`），保留转换前的借用形状。引擎**行为**（`write_block_header`、`start_next_volume`、`report_progress`
    …）仍取整个 `WriteEngine`，所以 `Parts` 借用在调用服务前结束。
- `engine/state.rs` — `ReadState`/`WriteState` 及其
  `solid`/`rar4`/`compression`/`meta`/`locator`/`output` 组，加
  `PendingCommit`/`StreamRecord`。会话角色与收尾状态归 `archive/session` 管理，不暴露给格式层。
- `engine/entry.rs` / `plan.rs` / `discovery.rs` — 成员条目（公开名
  `EntryMetadata`，引擎内部别名 `ArchiveEntry`）/ `BatchEntry`、`MemberPlan`（+
  `parallel` 下的 `PreparedEntry`）与分卷发现。
- `ReadStateOps::read_ctx` / `WriteStateOps::write_ctx` — 假定调用方已处于对应模式（读写在
  `open` / `create` 入口确定）；族代码在错误模式下取状态会
  panic，这是引擎与族代码之间的内部契约，不来自用户输入。

依赖方向因此单向：`archive` → `format` → `engine`；反向命名由
`tests/architecture_boundaries.rs` 钉住（`archive/session/engine_impl.rs` 实现各能力 trait，
角色 trait 由 blanket impl 自动组合）。

### 核心子系统

- `format/rar5/` — 内部（`wire`
  导出受支持子集）：常量与词汇（`mod.rs`）、`policy.rs`（字典字段策略）、`headers/{parse,serialize,locator,quick_open,encrypt}`、`read/{mod,open,decode,solid,verify,payload}`（`payload.rs`
  是成员解码门面）、`blake2sp.rs`（标量 + AVX2／SSE2／NEON
  内核）、`sfx.rs`、`splice.rs` 与
  `write/{mod,add,add/{filters,meta},emit,stream,batch,layout,filter_policy,cipher}`。
- `format/rar4/` — 内部：老容器族。`headers/envelope.rs` 是块信封与 `-hp`
  头解密的**唯一读取器**（头解析与词汇仍在 `mod.rs`）；读路径在
  `read/{mod,decode}.rs`；写侧按角色分文件：`write/{mod,add,emit,encode,stream,batch,cbc}.rs`（与
  `format/rar5/write/` 同形）；`policy.rs` 校验写选项，`comment.rs` 管注释。
- `format/rar13/` — 内部：DOS 时代 `RE~^`
  容器。读取（旧命名分卷拼装）与创建（单卷 + `.rar/.rNN` 分卷、solid / 注释 /
  `-p`）。
- `format/dispatch/` —
  内部：跨格式派发与适配。读编排（`read/{mod,open,lookup,members/{mod,report,target},dest}` +
  每操作唯一 family match，并行抽取仅
  RAR5）、跨卷分片合并（`split_member.rs`）、legacy
  时间换算（`dos_time.rs`；civil 原语在 `crate::civil_time`，经
  `crate::internal::time` 门面使用）、跨族校验和（`legacy_checksum.rs`：RAR13
  文件头与 RAR4 分卷片段共用的 16 位滚动和）、通用 writer
  适配器（`io_adapters.rs`）、流访问（`stream_access.rs`）、格式中性成员写门面（`write/mod.rs`：`add*`
  分发 + batch + solid 链重置）、格式侧条目视图（`entry_view.rs`）。

`format/dispatch` 不是“与格式无关”，而是**派发与适配层**：跨族的 family
match（`read/mod.rs`、`write/mod.rs`）集中在这里，RAR5-only
的概念（redirect、STM/ADS、并行抽取、blake2 校验）经 `entry_view` 与 `read/*`
适配。

**多成员抽取的两个 owner。** 单次读取/抽取的策略由 `options/spec.rs` 的
`DecodeSpec` / `ExtractPlan` 显式传递，`ReadState`
不保存单次操作的选项；`format/dispatch/read/members.rs` 里的 `ExtractRun`
持有本次运行的预算、进度与报告，其 `finish_member` 按命名 `MemberOutcome`
落报告桶并应用 `error_policy`。整档路径与按 id
路径（`ArchiveReader::extract_ids_with` 经 `archive/session/format_ops.rs`
进入同一 `ExtractRun`）都必须走 `finish_member`——两条循环各自实现一遍，`Collect`
就会因为「id 列表是否恰好覆盖整档」而给出两种行为，那正是 CLI 每一次带选择器的
`x`/`e` 会踩到的分支。`ExtractionFailure::index`
在两条路径上都是**目录序号**，不是 id 列表下标。

- `codec/lzss_huff/` — **公开**：RAR5 LZSS+Huffman 编解码器。`codec/mod.rs`
  重导出整个模块（`encode*` / `decode` / `DecodeOptions` / `analyze_stream` /
  `trace_stream` / `FilterSpec` / `EncodeOptions` / `DecoderState` 与 Huffman
  常量），crate 根再重导出 `EncodeOptions` / `DecodeOptions` / `DecoderState` /
  `encode` / `decode` / `encode_chunked`（`parallel` 下 `EncoderState` /
  `encode_chunked_mt` 只在 `#[doc(hidden)] rar_rs::internal`）；`benches/`
  两者都用。`decode_standalone` 已从公开面删除，内部保留为 crate
  私有快捷路径。ADR 0003 决策 3 明确保留。
- `codec/legacy/`、`codec/primitives/` — `pub(crate)`：老代编解码器与
  PPMd；`lz.rs`（RAR20/RAR29 共享位读器、规范 Huffman、滑窗
  history）、`encode_core.rs`（LENGTH/SHORT 表、槽查找、level 表
  token）、bitstream / huffman / filters / incompressible / match_finder /
  window。
- `crypto/` — 内部（AES/KDF 原语经 `wire` 导出）：`rar5`（AES-256-CBC + KDF +
  hash-key MAC）、老族 `rar13` / `rar15` / `rar20` / `rar4`。
- `recovery/` — 内部（受支持入口在 crate 根与 `wire`
  重导出）：`inline/rar5`（内联 RR，按 `plan`/`gf16`/`encode`/`repair`/`stream`
  分文件）、`parity`（`.rev` / 重建卷的 staged 安装值）、`volumes/rar5`（RAR5
  `.rev`）、`volumes/rar4`（RAR 1.5–4.x `.rev`，GF(2^8)；同形分文件
  `trailer`/`name`/`layout`/`build`/`repair` +
  `rs8`）、`inline/rar4`（PROTECT_HEAD / NEWSUB 修复）。插入内联 RR 到 `-hp`
  卷时经 `crypto` 重新封装主头与 RR 服务头（故 `recovery` 向 `crypto`
  有一条向下边）；写 RAR4 RR 时按写入平台盖
  `host_os`（`platform::rar4_host_os()`，故另有一条 `recovery` 向 `platform`
  的边）；`RecoveryOptions` 复用 `options` 的 `Password`、`CancelToken`
  与内部进度投影（故有一条 `recovery -> options` 的向下边）。受支持入口如
  `repair_archive` /
  `repair_archive_with`、`repair_archive_bytes`、`rebuild_missing_volumes` /
  `_with`；恢复卷构建（`build_recovery_volumes_for_set`）与 inline RR
  插入（`insert_*_recovery_record`）作为格式级操作经 `wire` 导出。

三棵树默认 `pub(crate)`（2026-09 删除 `raw` feature 后永久如此）：它们是 wire
级与底层原语，不属于受支持的 API；外部真正需要的子集（块信封 + varint +
模型结构 + 恢复构建 + 加密原语）经常驻 `wire` 模块导出。理由见
[`adr/0007-raw-feature-retired.md`](adr/0007-raw-feature-retired.md)。

**写路径。** `format/rar5/write/*` 增量发射块——`cipher.rs` 处理 payload
与（可选）CBC 发射，`layout.rs` 决定字典大小并探测 STORE
回退。`archive/edit/rar5/` 是手术路径：delete / rename
字节级复制保留的块、只重发射变更的块，丢弃内联恢复记录并重建 quick-open 记录。

## 3 · 设计不变量

**分层单向。** 依赖方向 `archive` → `format` → `engine` →
底层（`codec`/`crypto`/`fs`/`model`/`options`），根级词汇
`detect`/`version`/`vint`/`civil_time`/`error` 为叶子。具体约束：

- `format` 不得命名 `archive`（族内读写全为取 `&mut dyn ReadEngine` / `&mut dyn WriteEngine` 的自由函数，旧的
  `impl RarArchive` 块已清零），也不得通过 crate 根再导出绕过（签名表在
  `detect`，`DictionarySize`/`MAX_METADATA_BYTES` 在 `options`）；
- `engine`/`codec`/`crypto`/`fs`/`model`/`options`/`detect`/`version` 等
  `format` 之下的层不得反向命名 `format`；
- `format` 的族模块之间不互相取值（`checksum`、DOS 时间、`max_packed_bytes`
  等跨族原语在 `format/dispatch`）；
- 角色门面（reader/writer/editor）不得命名
  `format`/`codec`/`crypto`/`recovery`，需要时经 `archive/session/format_ops.rs`
  的方法接缝转发；
- `recovery` 在 `format` **之上**（复用 RAR4 信封 + `REPAIR` 策略），反向禁止。
- `archive` 可以使用 `civil_time` 的带符号时间转换（`archive/mod.rs` 的
  `system_time_to_unix_parts`），避免在门面层重抄 epoch 钳制规则；因此保留
  `archive -> civil_time` 这条根级叶子边。
- 同一层内允许同级边：`codec` 只向 `options` 取过滤器策略，即
  `FilterOptions`/`FilterMode` 这对 `-mcd`/`-mce` 的 auto/disabled/forced 三态与
  delta 声道。这三态是 CLI 语义的一部分，在 `codec`
  里再抄一份枚举就会漂移，故宁可保留这条同级边；`options` 反过来只向 `crypto` 取
  KDF 强度上下限（`ENCR_PBKDF2_ITER_LOG` 作默认、`MAX_KDF_COUNT_LOG`
  作校验上限），因为校验用的界必须与派生时真正执行的界是同一条常量，在 `options`
  里重抄一个 24 就会漂移；同一个 `Password` 值的等值比较也用
  `crypto::constant_time_eq`，而不是另写一份逐字节比较。两条同级边都记在
  `docs/dependency-matrix.txt`。

以上每条都由 `tests/architecture_boundaries.rs` 在语法树层面钉住。

**公开面分三层。** 根导出只允许两类：受支持的
API（三个门面、`options`、`error`、`version`、`codec` 的公开编解码入口）与常驻
`wire` 的低层工具；后者包含块信封、varint、模型结构、加密原语，以及恢复卷构建与
inline RR 插入（与 `wire::build_recovery_volume_file`
同类）。CLI、基准和集成测试共用的工作区事务接缝（staging 拷贝、`EncoderState`
续跑）放在 `#[doc(hidden)] rar_rs::internal`：它们 public 只是为了绕过 Rust 没有
`pub(workspace)`，不是
API，路径不承诺稳定。被多层同时需要的共享原语（`vint`）只能作为 `#[doc(hidden)]`
根模块存在，受支持路径是 `wire::vint`——挂到某一族下会迫使 `crypto`/`format`
反向依赖 `wire`。新增根导出前先判断它属于哪一层；既不是受支持 API
也不是工作区接缝的，放 `pub(crate)`。

**写入内存边界。** 路径、压缩级别和批量策略决定哪些负载会整项驻留。以下流式写入的结论不能外推到分卷重切、Solid 编辑或读回验证。

- RAR5 磁盘 STORE 项将批次分开，按原位置立即写入，不提前读入后续 STORE 文件。至多 64 KiB 的输入用一次有界读取；较大文件由 `stream.rs::write_store_file` 按不超过 1 MiB 的子范围流式写入，`HashingFile` 计算整项明文校验，`FragmentWriter` 计算非末片实际写出的字节校验。回填同长占位头后再缓存 QO，`-hp` 重加密头。`-htb` 非末片存本片的 BLAKE2sp，末片存整项校验；明文分卷也无须 STORE 临时快照。
- RAR5 并行准备按输入长度加最大留存输出长度（含加密填充）扣减每批 256 MiB 预算。超预算的借用字节项单独处理。`PreparedEntry` 借用调用方提供的明文，或接管读入、压缩或加密产生的缓冲区。这不是 RSS 限制，不含分配器余量、字典、滤镜临时区和目录。RAR4 的批量预算仍按输入量计。
- 大文件的流式压缩先写入 **spill 文件**（`SpillGuard` 管理的临时文件），同时计算明文 CRC/BLAKE2。等 packed 大小与校验和齐了才写成员头，再将临时文件流式拷入。磁盘上需要一份 packed 大小的中间文件；内存主要用于编码器状态和 I/O 缓冲。
- 内存量级：近程 tail ≤ `min(dict, near_window_max())`（默认 8 MiB）；短程 match
  finder 的 head/prev（或 BT4
  son，页按插入惰性提交）与近程窗口同阶；长程采样历史（`-mcl` 风格）≤
  `min(dict, LONG_RANGE_MAX = 128 MiB)` 字节 + 每 16 B 一个样本、≤50%
  负载的采样表。并行（`parallel` + `-mt>1`）时成员按
  `clamp(8 MiB × 线程数, 24 MiB, 64 MiB)` 切片、每片带 ≤ 8 MiB tail
  上下文；顺序路径每 4 MiB 读块立即 flush（≈ 4 MiB 读 + 1 MiB
  BufReader）；拷贝阶段 1 MiB。
- 实测（release，1 GiB 高度可压成员，默认 32 MiB 字典）：m1 顺序峰值 ≈ 130
  MB，m3/m5 顺序 ≈ 365 MB（BT4 son 数组 + 长程采样历史为主），`-mt8` m3 ≈ 840
  MB。**内存与成员大小无关，但随线程数增长。**
- 压缩发射块合并到 ≤ 4 MiB（每块独立 Huffman
  表，符号流分布漂移时提前闭合）；解析侧分块预算上限 128
  KiB（`MAX_BLOCK_SIZE`，只为价格局部化）。
- RAR5 的 `read/payload/cursor.rs::PackedInput` 按旧分片定位，每次最多读 128 KiB，处理短读、取消和非末片 CRC32/BLAKE2sp。真实 EOF 不跨到下一卷继续拼接。分卷编辑的 `VolumeReaders` 切换前关闭上一卷，重访时复核文件身份、长度、时间；路径和身份信息仍按卷数存储。
- 保留成员若负载和加密参数不变，`write/stream/retained.rs` 校验凭据并转送原盘字节，不解密再加密。`write_split_member` 从同一份 `FileHeader` 估算和发射新分片；新非末片校验按实际落盘字节回填，末片保留原成员校验。改动过的 Solid 链和服务流走各自的重写路径。转送不等于验证整项原文。
- `read/decode.rs::copy_store` 按连续字节流跨片解密，只把声明长度内的原文交给 `IntegritySink`。并行验证预读 STORE 时只保留校验结果和按需计算的摘要。压缩解码及并行提取仍可能用 `read_packed` 聚合输入。返回 `Vec` 的读取接口仍物化输出，内存编码接口（`encode()` / `encode_chunked`，ADR 0003 决策 3）仍物化输入与输出。
- RAR5 `read/solid.rs` 用 `SolidCursor` 一起保存解码器、已校验区间和字典限制。定位只查目标到已知区间之间的成员，跳过目录，遇未标记的文件则开始新链。倒序或重复请求要重放，字典上限改变或缓存窗口超出内存限制时也要重新检查前驱。推进前取走游标，全部成功才放回；重扫目录清空游标。
- RAR4 各代流式：v29 用其 LZ 流式引擎；v20
  用**窗口多块**编码器（`encode_member_windowed_streaming`，64 KiB
  一块、块间位连续、`ParseState` 续传匹配状态）；v15 与 RAR13 用
  `Unpack15Encoder::encode_member_streaming`（单一自适应流改成增量编码：滚动窗口 +
  一个读取块 + 前视，跨块续用自适应表，字节与整成员编码相同）。加密由
  `format/rar4/write/cbc.rs`
  的**范围密码发射器**分代发射，因此密码不再迫使成员进内存。大成员的校验和
  与载荷来自同一次源读取：RAR4 压缩用 `CrcReader`、STORE/回退用
  `snapshot_source_to_spill` 的复制+哈希 spill；RAR13 压缩用
  `RollingChecksumReader`、STORE/回退用 `snapshot_rar13_source_to_spill` 的
  复制+哈希 spill，成员只从 spill 发射，不再重开源路径。

**安全提取（默认开启）。** 名字清洗（拒绝 `..`、绝对路径、盘符 /
UNC、NUL；Windows 上还拒绝尾点 / 尾空格、`:` 组件与保留设备名）→
校验解析后的路径落在目标目录内（**先校验后建目录**）→ 可选单文件与总大小上限（CLI
默认和 WinRAR 一样不设上限，需要时用 `--max-unpacked` / `--max-total-unpacked`
显式收紧；库/NAPI 默认仍保留安全上限）→ 临时兄弟文件 +
完整性校验后 rename。链接目标同样过清洗与包含性校验：junction 重建为真 NTFS
挂载点，非 root 提取时剥掉文件的 set-ID 位（同官方 UnRAR）。加密成员校验 MAC'd
校验和，损坏密文必定被检出。**只有对可信归档才应放宽这些默认。**

**Solid 与 `-mt`（写路径）。** 连续压缩成员共享一个 LZ 窗口（更好的比率）。RAR5
solid 链同样走 chunk 级 MT（`encode_chunked_mt`）：窗口经共享 tail
与长距离表延续，只有解析层与顺序路径分歧（已文档化的小幅 ratio 差异）。非 solid
成员各自独立窗口，`add_batch_parallel` 只在非 solid 时启用；RAR4 老编码器的
solid 链保持串行。压缩性能的契约与已否决方向见 [`../PLAN.md`](../PLAN.md)
的「性能」段。每个成员级 MT 路径都经
`parallel::compression_pool_scoped(归档线程数)`
取池：批量波（`add_batch_parallel`）和单个成员内部的切片共用同一个池，所以归档自己的
`-mt<N>` / `WriterOptions::thread_count`
是整份归档压缩并发数的上界，不会在全局池上再叠一层；`threads = 0`
表示没有归档级覆盖，回落到进程全局默认池。

**Quick-open 写入。** `QuickOpenCatalog` 按卷保存缓存头及累计预算。新写、追加导入、编辑复制共用 `cache_quick_open_at`；换卷同时清空头和预算。预算查询不扫描目录，待写头另算。加密卷按本卷最大相对距离估计变长整数宽度，QO 服务头、数据区各自计 IV 和填充，再算 RR 上界。只有写出 QO 时才遍历缓存并计算实际相对偏移。

**Quick-open 与取消。** `open_quick` 只读主头 + QO 记录；没有 QO
时回退全扫。**QO 记录不是完整目录**：官方自动模式只缓存数据块 > 4096
字节的成员头（`-qo+ --quick-open`
才全缓存），所以目录、空文件、小文件都不在记录里，全小成员的归档干脆没有记录。因此（a）读指定成员可用
`open_quick`（要的头按构造一定在记录里）；（b）列目录必须用
`ScanStrategy::QuickOpenComplete`（CLI 的 `l`/`lb`/`lt`/`i`
走这条）：先读记录，再用只读头的扫描补全，成本仍是 O(记录 + 头) 且不读
payload，结果与全扫一致；（c）全扫描若没走到 end-of-archive
块（截断归档）就记为不完整而不反复重扫（`ReadState::catalog_complete`）；（d）补全扫描失败但
QO 目录已在时保留它以给 `l` 结果——官方也这么列损坏归档（退出码
0）。长任务通过共享 `AtomicBool` 协作取消，下一个检查点返回
`RarError::Cancelled`。

**流式修复。** `repair_archive` / `repair_archive_with`
在磁盘上修复受损归档（自动分派
RAR4/RAR5），内存里只持有恢复数据（不是整个归档），因此能修远大于 RAM
的归档；完好时不写输出，失败时不留残留。RAR5 字节的内存修复是
`repair_archive_bytes`。

**多卷提交是一个事务。** `fs::atomic::commit_files_locked` 在安装锁内写入日志、停放原件、安装暂存卷并写入提交标记。标记写入前失败则尝试回滚；若安装或回滚中断，下次写打开按标记决定回滚或收尾（`recover_interrupted_commit`，读打开不动盘）。`StagedSet::park` 可将损坏的旧式数据卷停放为 `*.bad`，回滚时还原、提交后保留。多次改名并不对并发读者提供原子视图。

**重放不能仅凭路径。** 日志 v4 绑定父目录身份、基名、随机事务号和计划全文摘要；提交标记必须匹配这份计划。Unix 和 Windows 在停放前记录原件和安装件的文件身份、长度、修改时间及全内容 SHA-256，代价是对这些文件多读一遍。`replay::Plan` 在第一项改动前核对所有落点、备份、显式停放和未安装件，区分未移动、已安装和恢复到一半。旧版日志、残缺记录、身份冲突或缺少可靠文件身份的平台均不自动重放。摘要用于检测损坏和错配，不是对外部写入者的身份认证。

**暂存目录有独立的生命周期。** CLI 和 RAR4 分卷编辑在写入第一个文件之前创建 `.rar-rs.stage`，其中包含目录身份和本次登记的随机值。CLI 递归枚举跳过有效登记，不按 `.tmp` 名称排除用户目录。安装计划登记子目录和文件，不将同名兄弟文件当成子目录内的暂存件。恢复时有未知子项则停下；只清理登记匹配的目录及计划内的文件，不递归删除遗留目录。若进程在日志发布前退出且没有完整的临时日志，需先人工确认没有活跃写入者再清理。

**候选路径不授予覆盖权限。** `archive/edit/volumes.rs` 的 `VolumeInputs` 分开保存原数据卷、确认属于原集的恢复卷、其他同名候选及输入快照。全删、改写和追加转分卷只能退役不再使用的确认输入；锁内复核输入、候选名单及目标冲突。CLI 的 `StagedVolumeSet::commit_paths` 返回实际安装的路径，数据卷在前、恢复卷在后，后续校验、日志和源清理不再猜测补零宽度。

旧式 `x.r00` 从首卷 `x.rar` 取得安装锁身份。基名达到 239 字节时，日志、写入中日志和成功标记改用完整基名的 SHA-256 和独立后缀，保留原锁名以与旧版本互斥。遇到可能共用截断标记的旧日志时拒绝自动恢复，不猜测提交决定的归属。

**安装结果决定能否重试。** `apply_detailed` 返回 `NotStarted` 只表示本次没有尝试安装。原归档未变时可排除故障并复用 ID；若其他写入者改了归档，应重新打开并重建计划。若错误携带 `Uncertain` 或 `Committed`，或成功删除了整个归档，编辑器清空目录并拒绝进一步验证、编辑和锁定；先检查磁盘，再重新打开仍存在的归档。

**安装互斥不等于会话写锁。** `fs::atomic` 按父目录和日志基名取得非阻塞 `.commit.lock`，覆盖日志发布、停放、安装、回滚及恢复。核心创建、追加和编辑的单文件安装也使用这一命名空间；已有未恢复日志时拒绝直接覆盖。追加在扫描前先恢复，扫描和捕获快照时共用临界区。编辑器打开不要求目录可写，在扫描前后核对输入；安装前先拿锁再校验，校验失败仍是 `NotStarted`。`PublicationScope` 将编辑安装锁保留到重扫和快照刷新结束，返回错误或展开时也释放。锁不覆盖编辑器整个生命周期、外部程序、不同基名的别名和 CLI 的所有外层副本提交，调用方仍须串行化写入。

Unix 在临时兄弟文件上取得 `File::try_lock` 并写完签名，再以硬链接独占发布固定锁名。发布前中断可能留下私有临时文件，但不会占用固定名；文件系统不支持硬链接时写入失败。接管遗留锁须核对签名、设备号与 inode，不自动移除签名不完整的文件。Windows 排他创建并由系统在关闭时删除。没有内核锁的目标（如 WASI Preview 1）用排他创建和析构清理；异常退出后需人工确认没有活跃写入再处理残留。锁名和日志名保留给事务层使用。

`EditSourceSnapshot` 独立保存输入路径，避免分卷写入复用会话路径时检查错文件。每次核对长度、可取得的修改时间、文件身份（Unix 设备号与 inode，Windows 卷序列号与文件索引），以及头、中、尾各 4 KiB 的采样摘要。重叠区域只读一次，每卷最多读取 12 KiB。只变更修改时间也会失效；时间不变且只在采样区外等长原地改写仍可能漏检。多卷输入另比对同名族的数据卷路径集合；确认的 REV 由 `VolumeInputs` 纳入输入快照。

`fs::volume` 将卷名语法与卷角色分开：`VolumeName` 解析基名、扩展名和编号，`Role` 根据目录内的 `.r00` 等证据识别候选。RAR4 在 ENDARC 带卷号时核对零基序号，旧式恢复卷由恢复模块判定归属。RAR13/14 存在 `set.part1.r00` 时可将 `set.part1.rar` 作为旧式首卷读取，混合命名不授权 `-da` 清理。

**格式能力与卷内状态分开。** `ContainerCapabilities` 按容器家族列出可用操作和选项，`OperationSupport` 区分已支持、尚未实现和格式不适用。计划解析和写入选项校验共用判断；有能力不代表具体成员、卷布局、密码或归档锁允许执行。

**RAR 1.3/1.4 分卷**没有卷尾块。`format/rar13/write/` 分开入口、头部、编码、流式输入和分卷输出，`OutputState::rar13_tail_patch` 记录当前卷末片的修补位置及校验信息，不反查目录。读取时续片必须位于下一卷开头且名称匹配；救援只容忍扫描范围首尾缺片。旧式编号从 `.r99` 进到 `.s00` 时也必须连续。若成员恰好在卷尾结束、下一成员无法容纳，写入器在暂存卷内将末片标成 `SPLIT_AFTER` 并写入累计压缩数据校验和，下一卷以 `SPLIT_BEFORE` 空续片保留整成员校验和，不复制首片注释。若下一卷容不下续片和新成员，明确报错而不发布。该格式支持创建和读取，不支持追加、编辑或设置归档锁。

**卷发现与读取有不同的停止条件。** 用户显式指定的首卷不能替换成另一个扩展名或补零宽度。`format/dispatch/read/open.rs` 的 `keep_volume_prefix` 只保留格式实际消费的前缀，剩余候选列入 `ReadState::ignored_volumes`；显式指定被排除的尾卷时报错。RAR5 和 RAR4 v29 按结束块决定是否继续；没有 ENDARC 的 RAR 1.5/2.x 与 RAR 1.3/1.4 按待续成员决定。前者由 `OutputState::legacy_tail_patch` 在跨成员换卷时补 `SPLIT_AFTER` 和空续片，头加密时两片分别封装。

**SFX 属于第一卷的字节流。** `archive/session/write.rs` 的 `begin_output` 在签名前复制前缀，因此分卷预算、偏移和恢复行不依赖事后插入。RAR4 改头和分卷锁定共享 `VolumeStage`，更新 ENDARC 的卷前缀校验后再生成恢复卷。Unix 安装替换件继承原普通文件的低九位权限，不跟随目标符号链接，也不复制特殊位。

**RAR4 分卷编辑只有一个提交决定。** `VolumeStage` 在私有目录中按最终叶名暂存头改写或重排的结果，用暂存数据生成 REV，再把数据卷、恢复卷及退役路径交给一次 `commit_files_locked`。重排缩为一卷时不再生成 REV。Unix 上先同步日志和父目录，再移动原件；安装替换件前同步备份目录项。恢复时先同步提交标记的存在或缺失，再清理或回滚，日志删除持久化后才删除标记。

**重写必须消费计划中的完整数据。** RAR4 Solid 重压经校验入口读取保留成员，不能只恢复字典后就把解码结果写回。RAR5 串行复制和并行预读都拒绝短读；有界预读队列在等待工作线程前先释放接收端。RAR5 受影响的 Solid 链有两个独立窗口：原解码器仍按旧顺序解出并校验前驱，已删除或替换的旧原文直接丢弃；新编码器只消费要写出的内容。保留项复用已校验的原文 CRC32 和 BLAKE2sp，不复用旧加密会话的 MAC。

**RAR5/7 Solid 重压。** `PackedInput` 在原始分片上校验，CBC 预读与压缩块边界独立；解码器逐块更换位读取器，不重置 Huffman 表、距离缓存、过滤区间或成员起点。原文超过 4 MiB 时，`solid_repack/stream.rs` 的 `RepackSink` 按 4 MiB 窗口重编码，原文与压缩候选分别写入临时句柄。Unix 在写原文前解除文件名绑定，Windows 禁止共享并在关闭时删除。这不是加密临时存储；要预留原文、压缩候选和暂存输出所需的磁盘空间。最后按整项压缩长度决定是否回退 STORE，回退时清空输出窗口。受影响链的首个变化若为单卷路径替换，替换操作本来就独立编码，故可在一次读取中将原始前缀转送到暂存文件，同时解密和校验同一批字节；任何错误都放弃暂存。`replace_raw` 保留原共享窗口语义，不走这一优化。

**提交前失败不发布半成品。** RAR5 编辑由 `EditContext` 卸载临时写入器并撤销临时目录项。单卷的 `StagedStream` 先关闭句柄再允许暂存文件析构；分卷的 `StagedVolumeRewrite` 在失败时解除 `pending`、清除临时卷并恢复原路径。普通进度回调的 panic 仍由回调层隔离；重写内部发生展开时也执行上述清理。提交后目录刷新失败不代表磁盘已回滚。

**目录记录是可选的，语义由 CLI 决定。** `-ed`
一个目录记录都不写（属性靠成员路径重建、时间丢失），`-ed1`
只排除不含文件的目录（子树有文件的目录保留）。两者都只是「写不写目录条目」，不是过滤器。

## 4 · CLI 与测试布局

CLI crate `crates/rar-cli` 产出 `rar`、`unrar` 与 `rar-sfx`：

- `cli/mod.rs` — `#[doc(hidden)]` 共享层入口；`cli/archive_ops.rs` 持有
  `rar`/`unrar` 共享归档操作，子模块
  `archive_ops/{diagnostics,extract,list,open}.rs`
  分别负责诊断、提取/校验/打印、列表与打开。
- `cli/input.rs` / `cli/listfile.rs` / `cli/charset.rs` / `cli/password.rs` /
  `cli/secret.rs` — 输入、`@listfile`、字符集、口令与密钥。
- `cli/output.rs` / `cli/conout.rs` / `cli/progress.rs` — 输出、控制台与进度。
- `cli/parse.rs` 负责参数排序、默认值合并与命令识别；`cli/parse/{misc,sizes,switches}.rs` 分别负责共享选项、数值语法与开关归一化。
- `cli/name_policy.rs` 定义文件收集接口，`cli/name_policy/{names,matching,traversal}.rs` 分别处理名称转换、掩码筛选与目录遍历。
- `cli/cleanup.rs` 负责归档成功后清理源目录（`-df`）以及提取后删除归档集（`-da`），不在参数解析层操作文件。
- `cli/error.rs` / `cli/runtime.rs` / `cli/selector.rs` / `cli/time.rs` / `cli/attrs.rs` / `cli/priority.rs` / `cli/recycle.rs` — 退出码、运行上下文、成员选择、时间、属性、优先级与回收站。
- `cli/bootstrap.rs` — `rar`/`unrar` 共享启动管线：参数归一化、默认开关合并、
  口令解析、clap 解析、输出/字符集配置与中断处理安装；二进制差异通过钩子保留。
- `bin/rar/` — 按角色拆分（`main` / `args` / `create` / `edit` / `update` /
  `list` / `extract` / `comment` / `recovery` / `sfx` / `filters` / `links` /
  `log` / `transaction`，`tests.rs` 放二进制侧单测）；`bin/unrar.rs` 是 `unrar`
  入口，`bin/rar_sfx.rs` 是自带的控制台 SFX 自解压存根。

### `rar a/m/mf/u/f` 的共享写入计划

1. **选择输入。** 五个写命令共用 `CreateArgs`，`a -u/-f` 只改变选择方式。`bin/rar/create.rs` 区分 `Inputs::Stream` 与 `Inputs::Disk`；流标签只参与目录匹配，不作为磁盘路径。仅未指定输入时展开默认通配符。大小、时间等筛选在 `update.rs` 分配同名槽位之前完成；进入时间比较的旧文件即使跳过也消耗对应槽位。`Target::inspect` 通过 `PreparedVolumeSet::prepare` 在同一把安装锁下先恢复再发现，取得目录与可替换卷快照或新建目标的候选名单，早于通配符展开。发布时复核候选名单，单卷和不同编号的分卷不能因输出文件名不重叠而同时新建成功。锁不跨越源文件读取和压缩。无变更与仅列出重复文件不复制归档。
2. **准备写入。** `bin/rar/write.rs` 的 `WritePlan` 统一驱动五个命令。`write/members.rs` 负责链接转换、排序、批量写入和清理名单；`write/policy.rs` 从原容器读取代际、编号、非尾卷长度和已确认的恢复卷数。无显式 `-rv` 时沿用行数，不把上一次取整后的比例当作用户设置。`internal::staging::WriteFormat` 在变更成员前校验 `WriterOptions`。`slots::plan` 基于选择时的只读目录安排保留、删除、轮换和替换，`WriteFormat::begin` 用同一个 `ArchiveReader` 解析成员 ID。新写会话只接收所需的目录和解码状态，不接管源归档的安装权限。`write/protection.rs` 区分头保护与本批负载保护。明文头升级必须重建且不得丢失要保留的旧成员；原位替换通过内部写入选项显式加密，不把 Rust 编辑器的读取凭据当作转换请求。其他命令在合并默认参数前将 `-hp` 解释为读取凭据，不改变已有头保护。
   - `write/sources.rs` 在第一次读取内容前采集各路径的访问时间，避免取证或读取另一个硬链接改变 `-tsa` 的值。`-tsp` 的源时间恢复另按文件身份检查。RAR4/5 通过 `dispatch::write::extra_times` 共用采集结果。
   - RAR5 的串行、批量和路径替换共享 `MetadataSettings` 和 `FileMetadata::capture`。`IncomingFile` 只在计划中保存路径、压缩级别和文件身份等元数据，不留打开的句柄或内容。执行到对应槽位时重新打开，复核身份、长度和修改时间，Unix 还检查状态变更时间。属性、探测、压缩和回退 STORE 使用同一文件句柄，写完再查句柄和路径。STORE 流式写入，压缩输入达到 64 MiB 后分块并使用临时文件。此检查不能代替删除前的内容取证；公共 `replace_raw` 仍拥有调用方提供的字节。NTFS 流是文件头外的服务块；Windows 请求 `-os` 时走路径写入器，不能移动的固定槽位拒绝。
3. **生成并校验。** `Target::publish` 通过 `PreparedVolumeSet::stage_output` 在同一文件系统新建空私有目录并沿用归档叶名。原数据卷和 REV 留在原处，仍受发布快照保护。
   - RAR5 单卷复用编辑计划，直接复制未变块、重压受影响的 Solid 链；分卷按原成员顺序重新切分。旧格式非 Solid 单卷按成员块范围复制，分卷与 Solid 走 `write_members`。保留项、替换项和新增项写到同一输出，最后按卷完成 QO、RR 和尾块，不再先封档再追加。
   - 旧格式同名槽位重排、已有归档转 SFX、`-ams` 在收卷后需要纠正首卷名、`-k` 锁定仍可能另行改写。`Batch::finalize` 在这些操作后按最终卷表和字节生成 REV，执行请求的 `-t` 并设置归档时间。要求加密时，即使没有 `-t` 也要重新扫描最终归档，用替换槽位、追加顺序和旧格式重排映射定位每项负载。`headers_encrypted()` 只表示见过加密头；要求头保护时，逐卷扫描确认的连续受保护卷数还须等于最终数据卷数。
4. **发布后清理。** `StagedVolumeSet::commit_written` 和 `commit_tracked` 对照私有目录检查清单，拒绝漏卷、重卷与意外文件。安装锁下再次检查原卷快照及替换权限，再以同一份事务日志安装数据卷和恢复卷。只有成功返回的 `Published` 才能驱动结果日志和源清理。日志失败不撤销归档，也不继续删除源。

### 写入时的成员身份与分卷上限

- **版本与同名槽位。** `slots::current` 在分配同名序号前排除历史版本，物理槽位仍包含历史。`edit::version_plan` 一次扫描收集请求的版本链，只在链内排序。旧格式的 `name;N` 和 RAR5 的 VERSION 字段均按原 ID 轮换，不用改名后的字符串重新定位。
- **引用。** `archive/references.rs` 按目录顺序解析硬链接和文件复制，分别记住直接目标与最终数据成员。测试子集也在完整目录内解析，不递归展开长链。`archive/edit/rar5/references.rs` 对照编辑后的名字和保留集合检查原 ID，单卷和分卷都使用同一份目标与逻辑长度更新。新生成的引用在发布前单独校验，不要求用户另加 `-t`。
- **卷上限。** `write/policy.rs` 的 `Layout` 和核心编辑器共用 `archive/edit/volumes.rs::inherited_limits`，按顺序继承非尾卷长度。短尾卷不能作为上限。若尾卷比前一卷大，说明该位置至少容纳过现有字节，仅该位置另留 16 字节服务记录预算，之后仍重复最后一个非尾卷上限。

### 删除授权与完整性

- **编辑快照不能授权删除。** `fs/evidence.rs` 的 `FileProof` 分别记录文件身份、类型、普通文件长度和修改时间、链接文本及普通文件全量 SHA-256。目录增删子项会改变时间和大小，因此只认目录身份和类型。跟随文件链接读取时，链接与目标分开核对；目录链接不授权删除后代。Unix `-tsp` 在恢复访问时间前核对打开的句柄，不按旧路径直接改时间。
- **删除源。** `write/sources.rs` 在选择后对待删除输入取证。`write/members.rs` 核对暂存目录中的名称、类型、同名序号和引用目标，将预期摘要绑定到实际负载的 `EntryId`。`write/verify.rs` 在没有 `-t` 时只读回对应负载；有 `-t` 时在全档校验中同时计算指定槽位的摘要。两条路径都要求实际解出的内容与选择时一致。缺失、解码失败、只有引用而无负载均不等于空文件。`commit_tracked` 在暂存目录中计算各卷摘要，安装后仍持锁核对身份。结果日志完成后重新取得同一发布锁，复核已发布卷与待删除源，再按文件、最深目录到最浅目录的顺序清理。普通非删除写入不走这条取证路径。
- **删除归档。** `rar` 和 `unrar` 共用 `ArchiveCleanup`，在发布锁内打开归档并记录确认卷。提取时 `WriteReceipt` 从输出句柄取身份并对实际写出的字节计算摘要，重定向与目录则记录物化结果。提取报告按目录索引保留实际落点，不改变公开的文件写出数。要求至少写出一个文件或链接，并覆盖全部成员；任何遗漏、跳过或诊断失败均不删除。日志后重新加锁，先核验全部输出及原卷；实际被成员覆盖的同路径卷作为输出保护，不作为删除目标。
- **并发边界。** 不跨压缩、解压、覆盖询问或结果日志持锁。锁只排斥按同一命名空间提交的协作者。整批预检失败不开始删除；逐项复核与系统删除调用之间仍有竞争窗口，删除多项并非原子操作。

### 绑定与测试

Node 绑定：`crates/rar-napi/src/tasks.rs` 保留任务导出、进度和取消等共享逻辑，`tasks/{read,write,edit,extract,recovery}.rs` 按操作组织异步任务。

测试：`crates/rar/tests/`（`rar5_roundtrip`、`format_assertions`、`edit`、`official_interop`、`rar4_*`、`rar13_*`、`cancel_flag`、`quick_open_listing`
等；官方 rar/unrar 由 `SA_OFFICIAL_RAR` / `SA_OFFICIAL_UNRAR` 门控，legacy
归档由 `.cache/winrar/` 里的官方工具现场生成，见
`support/generate.rs`）；`crates/rar-cli/tests/cli_behavior/` 与
`winrar_interop/`（按域拆分 + `support`，后者需本机 WinRAR）。怎么跑、耗时与坑见
[`testing.md`](testing.md)；fuzz 目标见
[`../fuzz/README.md`](../fuzz/README.md)；CI 见
[`.github/workflows/CI.yml`](../.github/workflows/CI.yml)。
