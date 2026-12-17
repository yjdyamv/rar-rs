# ADR 0015: 文件组织与命名（按功能导航）

- Status: accepted（核心搬迁已落地；2026-12-17 列出余下结构性拆分见本文修订记录）
- Date: 2026-12-15
- Related:
  [ADR 0014](0014-internal-api-experience.md)（内部接口设计，本文承接其中尚未落地的模块改名）、[ADR 0008](0008-one-way-family-layering.md)（单向分层与
  `Engine`）、[ADR 0013](0013-public-api-experience.md)（公开 API
  体验）、[ADR 0006](0006-public-api-convergence.md)（角色门面）
- Scope: 整个仓库的目录、文件名、文件内容归属、测试/脚本/绑定布局；**不改**公开
  API 的可见路径与语义、归档字节、CLI 开关/输出/退出码、分层方向与 `Engine` 接缝

## Context

项目已经完成公开 API 收敛（ADR 0013）并正在推进内部接口收敛（ADR
0014），但**文件放在哪里、叫什么名字**仍然按历史增量生长：同一个词指代不同东西，同一个职责在不同
family
用不同名字，几个目录承担了“什么都能放”的角色。结果不是代码难懂，而是**人要先知道历史才找得到文件**。

下面的问题都能在当前树里直接看到，不是风格偏好。

### 1. 同名不同义，搜索和补全先把人绊住

| 名字                                                                   | 当前所在位置                                                                                                 | 实际职责                                                                              | 问题                                                                                                                                  |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `engine.rs` / `engine/`                                                | `src/engine/`、`archive/engine.rs`、`format/rar5/write/engine.rs`、`format/shared/engine.rs`                 | 共享词汇层 / `Engine` trait 的固有方法 / RAR5 载荷流与 CBC 发射器 / 写路径 I/O 适配器 | 四个互不相关的“engine”，搜索 `engine.rs` 要逐个打开才知道                                                                             |
| `ctx.rs`                                                               | `engine/ctx.rs`、`archive/ctx.rs`                                                                            | 能力 trait 定义 / trait 的 `impl`                                                     | `ctx` 不说明内容；一个定义、一个实现却同名                                                                                            |
| `create.rs`                                                            | `archive/create.rs`、`archive/shell/create.rs`、`format/{rar4,rar5,rar13}/create.rs`                         | 写生命周期收尾 / 构造器 / 容器能力校验                                                | “create” 同时表示“构造对象”“关闭归档”“校验选项”三件事                                                                                 |
| `common` / `shared` / `ops`                                            | `rar-cli/src/{common,ops}.rs`、`codec/common/`、`format/shared/`                                             | CLI 共享杂项 / 编码器底层原语 / 跨 family 派发与适配                                  | 都是“别的地方不好放就放这里”的名字，无法从目录名判断里面有什么                                                                        |
| `shell.rs` + `shell/`                                                  | `archive/shell.rs` 及 `shell/{open,create,state,meta}.rs`                                                    | `RarArchive` 私有会话对象的状态、构造与清理                                           | `shell` 是比喻，不说明自己就是会话（session）                                                                                         |
| `transaction/` 与 `rar4_edit/`                                         | `archive/transaction/`、`archive/rar4_edit/`                                                                 | RAR5 手术式编辑 / RAR4 手术式编辑                                                     | 两个同级 family 的编辑实现，一边按机制命名、一边按 family 命名                                                                        |
| `extract` 与 `read`                                                    | `format/rar5/extract/`、`format/shared/extract/`、`format/rar4/{extract,read}.rs`、`format/rar13/extract.rs` | 扫描/解码/校验/抽取的整个读路径                                                       | “抽取”目录其实包含打开、目录构建、解码、校验；`rar4` 同时有 `extract.rs` 和 `read.rs`，含义相近；`rar13` 读叫 `extract`、写叫 `write` |
| `rar50` / `rev50` / `rev3` / `legacy`                                  | `recovery/{rar50,rev50,rev3,legacy}.rs`                                                                      | RAR5 内联 RR / RAR5 `.rev` / RAR4 `.rev` / RAR4 内联 RR                               | 四处四种命名法（`50`、`3`、`legacy`），与 `format/rar5` / `format/rar4` 对不上                                                        |
| `values.rs`、`io_util.rs`、`time.rs` vs `format/shared/legacy_time.rs` | 根级 / `format/shared/`                                                                                      | 共享输入值类型 / 9 行 I/O 循环 / 民用时间数学 vs DOS 时间字段                         | `values` 没说是什么值；`util` 是杂物抽屉名；两个 `time` 层次不清                                                                      |
| `ops.rs`                                                               | `rar-cli/src/ops.rs`、`archive/ops.rs`、`format/shared/write_ops.rs`                                         | CLI 归档操作 / 门面到 `format` 的转发 seam / 写操作派发                               | 同名 `ops` 分属三层；`write_ops` 里还混着成员添加与 solid 链状态管理                                                                  |

### 2. 目录边界与内容错位

- `archive/` 把**公开门面**（`reader.rs` / `writer.rs` / `editor.rs` /
  `entries.rs`）和**私有 `RarArchive`
  引擎**（`shell/`、`engine.rs`、`ctx.rs`、`create.rs`）以及**编辑工作流**（`transaction/`、`rar4_edit/`）平铺在同一层，找“门面入口”和找“会话状态”要走同一条目录。
- `format/` 三个 family 的读写文件名不对称：`rar4` 的头部解析在 1335 行的
  `mod.rs` 里，`rar5` 有 `headers/`，`rar13` 全部在 `mod.rs`；`rar5` 的写路径有
  `add.rs`、`emit.rs`、`stream.rs`、`batch.rs`、`layout.rs`、`engine.rs`，`rar4`
  有
  `member.rs`、`emit.rs`、`encode.rs`、`stream.rs`、`batch.rs`、`cbc.rs`，同一个角色换了名字。
- 38 行的 `format/shared/extract/read.rs` 只是一层转发；`format/shared/mod.rs`
  自己带两份系统 ANSI 编解码逻辑（与 family 无关但与 format 派发也无关）。
- `format/shared` 虽然叫 shared，实际是**跨 family 派发与共享适配层**；把它叫
  `shared`/`common` 会让人误以为“与格式无关的工具”。

### 3. 共享层与可测试性

- `crates/rar-cli/src/lib.rs` 只是 docs.rs 用的空文档桩；`rar` / `unrar` 各自用
  `#[path = "../../xxx.rs"]` 把 20 个共享模块各编一遍，`rar_sfx` 也 `#[path]`
  引入其中几个。共享代码只能写 `pub` +
  `#[allow(dead_code)]`，共享模块的单元测试随每个二进制重复编译，测试其他行为只能跑二进制黑盒。
- `crates/rar-napi`
  根目录同时放**手写入口**（`rar-rs.js`、`rar-rs.d.ts`、`wasi-path-map.cjs`）、**生成物**（`binding.js`、`binding.d.ts`）和构建配置；名字靠
  `rar-rs.*` vs `binding.*`
  约定区分，新协作者需要先读注释才知道哪些能改、哪些会被覆盖。

### 4. 测试、脚本、文档的导航成本

- `crates/rar/tests/` 顶层平铺 42 个 `.rs` 文件，其中有
  `rewrite_tests`（`_tests` 后缀冗余）、`rar50_roundtrip`（`rar50`
  不是仓库统一叫法）、`winrar_generation`（其实是工具缓存/能力矩阵，不是生成器）、`format_parity`
  与 `format_assertions`
  名字相近却分属对拍与字节断言。所有文件各自是一个测试二进制，链接成本高，按域筛选只能靠
  `cargo test --test <单个名字>`。
- `crates/rar-cli/tests/cli_behavior/` 有
  `basics`、`fixes`、`operations`、`parity`、`parity2`、`gap_volume_edit`、`switches`
  等按过程/顺序命名的文件；`parity2` 是编号而不是主题。
- `scripts/` 根下混着 CI 入口 `ci-lint.sh`、下载工具 `fetch_winrar.py`、fixture
  脚本，`ci/` 里同时是检查、发布流水线脚本和脚本自测，`wsl/` 是本地 Linux
  门禁与安装脚本；按“我要改发布脚本 / 我要改 CI 检查 / 我要在本地跑
  Linux”找文件没有稳定的目录落点。

## 设计原则与命名规范

### 原则

1. **目录是功能区，文件名是角色。**
   先回答“这是哪一块能力”（归档会话、某容器族读写、恢复卷、CLI
   输出……），再回答“在这块里承担什么角色”（`open` / `read` / `write` / `plan` /
   `execute` / `state` /
   `catalog`……）。目录名用领域名词，文件名用具体名词或动词，不靠层级缩写。
2. **一个概念只有一个家。**
   同一件事的实现、类型定义、校验规则、常量和测试只在一个目录里有
   owner；别处只引用或重导出。同一层语义下复用的角色词应表示同一角色（例如
   `read/` 都是读路径，`headers/` 都是线格式头）；不同职责复用同一 stem
   时必须加限定词区分（例如 solid 的读侧链、写侧策略、编辑侧重压分别用
   `read/solid.rs`、`dispatch/write/solid.rs`、`edit/rar5/solid_repack.rs`）。
3. **名字说清内容，不靠历史解释。** 禁止用
   `common`、`shared`、`util`、`helpers`、`misc`、`values`、`ops`、`ctx`、`shell`
   这类不说明对象的词做文件名或目录名，也不再让 `engine.rs`
   在四个无关职责里复用；需要跨 family 的东西按其真实角色命名（本文用
   `dispatch`、`primitives`、`adapters` 等）。
4. **默认按 family 对称。** `rar13`/`rar4`/`rar5`（RAR7 属于 `rar5`
   family）在同一角色上使用相同文件名；某 family 没这个能力是内容差异（由
   `policy.rs` 拒绝或在文档标明），不是换一套文件命名法的理由。
5. **模块根只做门面。** `lib.rs`、`mod.rs`
   只放模块文档、`mod`/`pub use`、极少量模块级常量；业务逻辑放在有名字的角色文件里。模块根不再成为“顺手塞进去”的地方。
6. **目录深度服务于定位，不服务于抽象。** 需要多个角色文件才建子目录；只有 1
   个文件的职责不强行建目录；文件按职责拆，不按行数硬切。单个文件超过约 800
   行是“该检查是否混了两个职责”的信号，不是 CI 门槛。接受 Rust 2018 的
   `foo.rs` + `foo/` 共存布局（入口/类型放 `foo.rs`，子角色放 `foo/`，如
   `archive/session/write.rs` + `write/`、`format/rar5/write/add.rs` +
   `add/`），不为凑出 `mod.rs` 再套一层目录。
7. **公开路径只由 `lib.rs` 决定。** 内部目录/文件名可以自由移动，公开面始终经
   crate 根、`wire`、`codec`、`internal` 固定出口；纯搬迁提交必须让
   `docs/public-api.txt` 零 diff。
8. **搬迁与语义重构分开。** 先做可机械审查的 `git mv` + 引用更新，再做 ADR 0014
   里尚未完成的内容拆分/接口收敛；每个提交只做一类变化，便于 `git diff -M`
   审查和回退。

### 命名规则

| 类别        | 规则                                                                                                                                                                                                                                | 正例                                                                                                     | 反例（现状）                                                                        |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| 目录        | 领域/能力名词；family 目录用统一容器名                                                                                                                                                                                              | `format/rar5/`、`recovery/volumes/rar5/`、`archive/edit/rar4/`                                           | `format/shared/`、`archive/shell/`、`codec/modern/`                                 |
| 角色文件    | 用明确的动作或对象名；角色词表固定                                                                                                                                                                                                  | `read/{open,decode,solid,verify}.rs`、`write/{add,emit,stream,batch}.rs`、`headers/{parse,serialize}.rs` | `engine.rs`、`ctx.rs`、`write_ops.rs`、`transaction/edit.rs`                        |
| 能力校验    | family 统一的写选项校验/能力拒绝                                                                                                                                                                                                    | `format/rar4/policy.rs`、`format/rar5/policy.rs`                                                         | `format/rar4/create.rs`（内容其实是校验）                                           |
| 版本词汇    | 容器、恢复与 crypto 新路径统一用容器族名 `rar13`、`rar4`、`rar5`；**例外**：`crypto/rar15.rs`、`crypto/rar20.rs` 是跨容器族复用的历史加密方案名，保留代际名，与 codec 同理（codec 保留按 `unp_ver` 代际的 `rar15`/`rar20`/`rar29`） | `recovery/volumes/rar5.rs`、`crypto/rar5.rs`、`codec/legacy/rar29/`                                      | `rar50`、`rev50`、`rev3`、`rar30`、`parity2`                                        |
| 禁止的 stem | `common`、`shared`、`util`、`utils`、`helpers`、`misc`、`values`、`ops`、`ctx`、`shell`、`engine.rs`（顶层 `engine/` 目录及其 `mod.rs` 除外）                                                                                       | `io_adapters.rs`、`dispatch/`、`primitives/`、`session/`、`services.rs`                                  | `io_util.rs`、`values.rs`、`archive/engine.rs`、`rar5/write/engine.rs`              |
| 测试文件    | 以契约/行为/领域命名；不加 `_tests`，不用 `basics`/`fixes`/`parity2`/`gap_*` /编号                                                                                                                                                  | `cli_behavior/extract.rs`、`rar4_attributes.rs`                                                          | `rewrite_tests.rs`、`parity2.rs`、`gap_volume_edit.rs`                              |
| 模块文档    | 每个生产 `.rs` 文件开头有实质 `//!`，第一行说“这是什么角色”；本次搬迁/新增的文件必须满足，存量按子树逐步补齐（`main.rs`/`build.rs`/生成文件除外）                                                                                   | 本文目标树里的每个文件                                                                                   | `archive/shell/{create,meta,state}.rs`、`format/rar5/headers/mod.rs` 目前无模块文档 |

### 拆分/合并与测试位置

- 一个文件只承担一个可命名职责；同时出现“格式解析 + 写校验 +
  测试工具”时应拆到对应角色文件。小文件若只剩单一转发且没有独立测试面，合并回调用方或作为明确命名的
  seam（如 `archive/session/format_ops.rs`）集中。
- 目录的 `mod.rs` / 文件级 `mod.rs` 不写业务函数、大型
  `impl`、测试主体；只做声明、文档与重导出。类型自身的小型
  `impl`（如访问器/`From`）可随类型声明的角色文件放置，不为满足规则硬拆文件。
- 模块私有单元测试优先与被测文件同目录，小规模放文件底部
  `#[cfg(test)] mod tests`；规模大（超过约 300 行或跨多个子模块）放同目录
  `tests.rs` 或 `tests/` 子目录，不把测试拆到顶层 `tests/` 冒充集成测试。
- 跨模块/公共 API/对拍/语料测试放 crate 的 `tests/`，保持一文件一
  target（不聚合，见下文）。测试文件只描述“契约主题”，不按实现阶段或修复批次命名。
- `docs/adr/`
  里的历史路径是当时点记录，不随搬迁回改；当前文档（`ARCHITECTURE`、`PITFALLS`、`testing`、`ci.md`
  等）必须跟路径一起改。

### 与 ADR 0014 的关系

ADR 0014 已经决定了不少**内容级**拆分（`format/shared/read`
落位、`format/shared/write` 拆 `add`/`solid`/`batch`、CLI 的 `cli/*`
领域模块、`internal` 按用途分组、`StagedVolumeSet` 上移、CLI 隐藏 lib
等）。本文不重新设计那些接口，只规定它们的**目录落点和命名**：ADR 0014
里的路径以本文目标树为准（例如 `format/shared/extract` 在本文变为
`format/dispatch/read`，`format/shared/write_ops.rs` 变为
`format/dispatch/write/{add,batch,solid}.rs`）。两者冲突时，目录/命名按本文，内容/接口语义按
ADR 0014。

## 目标布局

### 1. 仓库与 workspace

```
.
├── crates/
│   ├── rar/                 # 库 crate（package 名 rar-rs）
│   ├── rar-cli/             # 二进制 crate（rar / unrar / rar-sfx）
│   └── rar-napi/            # 绑定 crate（package 名 rar-rs-napi）
├── fuzz/                    # 独立 fuzz crate（targets 按攻击面命名，seeds 作为工具 bin）
├── scripts/                 # CI / 发布 / 本地开发 / fixture（见下）
├── docs/                    # 长期文档、ADR、快照
├── LICENSES/                # 根许可文本
└── README.md, CONTEXT.md, PLAN.md, AGENTS.md, SECURITY.md, ...
```

- crate
  目录名保持现状（`crates/rar`、`crates/rar-cli`、`crates/rar-napi`），不重命名目录。
- 根目录的 `README.md` / `CONTEXT.md` / `PLAN.md` / `AGENTS.md`
  是对外与代理入口，保持在根；不把文档再套一层目录。
- `fuzz/fuzz_targets/`
  只放攻击面入口（`parse`/`crypto`/`recovery`/`rev`/`legacy`/`write`/`rewrite`）；`seeds`
  是写语料的工具而不是 fuzz 目标，移到 `fuzz/src/bin/seeds.rs`（或改名
  `generate-seeds`），共享种子/变异辅助继续只留 `fuzz/src/lib.rs` +
  `fuzz/fuzz_targets/` 之外的一个 helper 模块，所有 target 用同一份。

### 2. 库 crate：`crates/rar/src/`

顶层按依赖方向与词汇归属保持这些目录/叶子，每个目录只负责一件事：

```
src/
├── lib.rs                   # 唯一公开路径出口：文档、mod 声明、pub use
├── wire.rs                  # 受支持的低层出口（仅 re-export）
│
├── archive/                 # 归档会话、公开角色门面、编辑工作流（见 2.1）
├── format/                  # 容器 family 与跨 family 派发（见 2.2）
├── engine/                  # 引擎接缝 + 会话状态/目录/条目词汇（见 2.3）
├── codec/                   # 编解码器（见 2.4）
├── recovery/                # 恢复记录与恢复卷（见 2.5）
├── crypto/                  # 加密原语（rar13.rs / rar15.rs / rar20.rs / rar4.rs / rar5.rs + range.rs）
├── fs/                      # 原子暂存、卷命名、安全路径、Windows FFI（atomic/ + safe_path/volume/windows）
├── hooks/                   # 取消、回调槽、进度、成员字节计数
├── model/                   # 格式中立领域模型（entry/chunk/redirect）
├── options/                 # options/mod.rs + 公开选项 builder 与内部策略（read/extract/write/dictionary/password/plans/compression）
├── internal/                # #[doc(hidden)] 工作区接缝：codec_bench / recovery / staging / testing / time
│
├── detect.rs                # 签名表与 SFX 扫描
├── version.rs               # ArchiveVersion 单一版本表
├── error.rs                 # RarError / ErrorCode
├── platform.rs              # 宿主平台元数据风格
├── civil_time.rs            # 民用时间原语（原 time.rs；internal::time 仍是导出别名）
├── vint.rs                  # RAR5 varint（doc(hidden)，受支持路径 wire::vint）
├── crc32.rs                 # 共享 CRC-32
├── tuning.rs                # RAR_RS_* 冻结快照
├── parallel.rs              # Rayon 池与调度原语
└── io.rs                    # 跨层 std::io 原语（原 io_util.rs，仅 read_up_to）
```

- `values.rs` 消失：`CompressionLevel`/`SolidMode` 按 ADR 0014 下沉到
  `options/compression.rs`，`archive` 继续重导出保持公开路径不变。
- 顶层叶子文件名本身就是概念；不再出现 `io_util`、`values` 这种占位名。

#### 2.1 `archive/`：门面 / 会话 / 编辑分开放

```
archive/
├── mod.rs                   # 薄重导出（facade + engine 的公开视图类型）
├── facade/                  # 公开角色 API 的类型与视图；不碰容器字节
│   ├── mod.rs
│   ├── reader.rs            # ArchiveReader / Verification*
│   ├── writer.rs            # ArchiveWriter
│   ├── writer/
│   │   ├── entry.rs         # EntryWriteOptions / WriteEntry / WriteReport
│   │   └── options.rs       # WriterOptions / AppendOptions（公开 builder）
│   ├── editor.rs            # ArchiveEditor / EditOp / EditOptions / EditPlan / EditReport
│   ├── entries.rs           # Entry / Entries / EntryMatches（EntryId 由 engine 重导出）
│   ├── info.rs              # ArchiveInfo / ArchiveHealth / ArchiveOrigin（原 metadata.rs）
│   └── open_options.rs      # OpenOptions / SalvageOptions / ScanStrategy / RecoveryRecord
├── session/                 # 私有 RarArchive 会话对象：状态、构造、生命周期、Engine 实现
│   ├── mod.rs               # RarArchive 结构体 + Drop
│   ├── open.rs              # 打开/追加构造器与访问器（原 shell/open.rs）
│   ├── create.rs            # 创建构造器（原 shell/create.rs）
│   ├── state.rs             # 会话状态读写（原 shell/state.rs）
│   ├── info.rs              # 信息/健康快照投影（原 shell/meta.rs）
│   ├── engine_impl.rs       # impl EngineState/CatalogOps/...（原 ctx.rs）
│   ├── services.rs          # Engine trait 转发的固有服务方法（原 engine.rs）
│   ├── format_ops.rs        # 方法形转发 seam：门面动词 → format 自由函数（原 ops.rs）
│   └── write.rs             # 写生命周期收尾（原 create.rs）
│       ├── finalize.rs      # RAR5 收尾：QO/RR、locator、暂存卷提交、卷尾补齐
│       └── legacy.rs        # RAR13/RAR4 写生命周期
├── edit/                    # 既有归档的编辑工作流（按 family 对称）
│   ├── mod.rs               # EditPlan/RewriteOp/共享编辑值与分派
│   ├── rename.rs            # RAR4/RAR5 共用 rename-map 构建
│   ├── volume_comment.rs    # set_volume_comment*（单卷注释编辑）
│   ├── rar4/                # 原 rar4_edit/
│   │   ├── mod.rs
│   │   ├── transaction.rs   # 原 engine.rs：追加前奏 + 合并编辑事务
│   │   ├── layout.rs        # 主头与块布局扫描
│   │   ├── headers.rs       # FILE_HEAD 重写/改名/去注释
│   │   ├── comment.rs       # 归档注释读取
│   │   └── repack.rs        # solid 整档重打包
│   └── rar5/                # 原 transaction/
│       ├── mod.rs
│       ├── apply.rs         # 原 edit.rs：编辑入口、注释访问与锁定检查
│       ├── plan.rs          # 原 plan.rs：重写计划遍历
│       ├── execute.rs       # 计划执行与拷贝管线
│       ├── header.rs        # 主头重建与 locator/record 辅助
│       ├── multivolume.rs   # 多卷重切与 .rev 重建
│       └── solid_repack.rs  # 整档重压与 solid 链读写（ChunkReader seam；区别于读/写侧 solid）
├── reconstruct.rs           # 无恢复记录时的成员级重建入口
└── volume_set.rs            # StagedVolumeSet（原 staging.rs；命名与 type 一致）
```

- 找公开 API：`archive/facade/`；找 `RarArchive`
  状态与生命周期：`archive/session/`；找“删/改名/注释怎么改归档”：`archive/edit/{rar4,rar5}/`。三块不再混在同一目录层级。
- `archive/mod.rs` 仍可 `pub use` facade 类型给 crate 根，所有外部可见路径不变。
- `format_ops.rs` 是唯一允许“只有转发”的明确
  seam，因为架构边界要求门面不直接命名 `format`/`codec`/`crypto`。

#### 2.2 `format/`：family 对称 + `dispatch` 承接跨族派发

```
format/
├── mod.rs                   # family 声明 + 极薄重导出；无 ANSI 编解码逻辑
├── legacy_names.rs          # 原 mod.rs 里的 decode/encode_system_ansi（RAR13/RAR4 名字编码）
├── policy.rs                # 跨 family 的写策略/容器能力派发（match family 一次）
├── rar13/
│   ├── mod.rs               # 声明与极薄重导出
│   ├── headers.rs           # 原 mod.rs 的常量 + Volume 解析
│   ├── read.rs              # 原 extract.rs：卷扫描与分片合并
│   ├── write.rs             # 容器写
│   └── policy.rs            # 原 create.rs：RAR13 写选项校验
├── rar4/
│   ├── mod.rs               # RAR4 词汇/常量 + 薄重导出
│   ├── comment.rs           # 归档/成员注释线格式
│   ├── policy.rs            # 原 create.rs：RAR4 写选项校验
│   ├── headers/
│   │   ├── mod.rs
│   │   ├── parse.rs         # 原 mod.rs 的扫描/文件头解析/名字解码/注释定位
│   │   └── envelope.rs      # 块信封与 -hp 头解密唯一读取器
│   ├── read/
│   │   ├── mod.rs           # 原 extract.rs：卷扫描、成员解码驱动、solid 链、校验
│   │   └── decode.rs        # 原 read.rs：成员字节流解码/解密/CRC
│   └── write/               # 与 rar5 同角色命名
│       ├── mod.rs
│       ├── add.rs           # 原 member.rs：文件/内存/目录成员入口与 solid 记账
│       ├── encode.rs
│       ├── emit.rs
│       ├── stream.rs
│       ├── batch.rs
│       └── cbc.rs
├── rar5/
│   ├── mod.rs               # 常量与词汇
│   ├── policy.rs            # 原 create.rs：字典字段映射
│   ├── blake2sp.rs
│   ├── sfx.rs
│   ├── splice.rs
│   ├── headers/
│   │   ├── mod.rs
│   │   ├── parse.rs
│   │   ├── serialize.rs
│   │   ├── locator.rs
│   │   ├── quick_open.rs
│   │   └── encrypt.rs
│   ├── read/                # 原 extract/ + 读侧解码归属（解耦 extract 名称）
│   │   ├── mod.rs
│   │   ├── open.rs          # 扫描、quick-open 解析、CatalogBuilder
│   │   ├── payload.rs       # 原 payload.rs：ChunkReader / read_packed / decode_member 解码门面
│   │   ├── decode.rs        # 原 extract/decode.rs：packed 装配与成员解码（含 STM 流读取）
│   │   ├── solid.rs
│   │   └── verify.rs
│   └── write/
│       ├── mod.rs
│       ├── add.rs
│       ├── add/
│       │   ├── filters.rs
│       │   └── meta.rs
│       ├── emit.rs
│       ├── stream.rs
│       ├── batch.rs
│       ├── layout.rs
│       ├── filter_policy.rs
│       └── cipher.rs        # 原 engine.rs：明文/密文载荷流与 CBC 范围发射器
└── dispatch/                # 原 shared/：跨 family 的唯一派发与适配层
    ├── mod.rs
    ├── entry_view.rs        # 原 entry_ext.rs：EntryMetadata 上的格式侧访问器
    ├── legacy_checksum.rs   # 原 checksum.rs：RAR13/RAR4 共享校验
    ├── dos_time.rs          # 原 legacy_time.rs：DOS 日期时间字段打包
    ├── split_member.rs      # 原 split.rs：跨卷分片合并
    ├── stream_access.rs     # 原 stream.rs：流借用/长度/跳过数据区
    ├── io_adapters.rs       # 原 engine.rs：CountingWriter/ProgressWriter/CRC sink/SpillGuard
    ├── read/                # 原 shared/extract → 按 ADR 0014 改为 read/
    │   ├── mod.rs           # 读路径派发 + 目录/分片上限常量
    │   ├── open.rs          # 打开与签名校验派发
    │   ├── decode.rs        # decode_entry_at / decode_entry_to
    │   ├── extract.rs       # 原 members.rs：整档/按成员抽取、ExtractRun
    │   ├── verify.rs        # 校验批次
    │   └── dest.rs          # 目标路径/覆盖/时间属性/链接/MOTW
    └── write/               # 原 shared/write_ops.rs → 按 ADR 0014 拆
        ├── mod.rs
        ├── add.rs           # 成员添加派发（path/bytes/directory/redirect）
        ├── batch.rs         # 批量准备与并行波派发
        └── solid.rs         # solid 链策略唯一所有者
```

- `rar13`/`rar4`/`rar5` 读入口统一叫
  `read`（文件或目录按大小决定），入口语义统一叫 `headers` + `policy` +
  `write`；RAR5 的 `extract/` 与 RAR4 的 `extract.rs`/`read.rs` 双入口成为历史。
- `format/dispatch` 明确自己不是“与格式无关”，而是**派发 + 适配**：跨族 family
  match 集中在
  `dispatch/read`、`dispatch/write`；跨族共享原语按内容命名放在同层。
- 文件名不再出现四个互不相关的 `engine.rs`，也不再用 `common` / `shared` /
  `extract` 表示“别的地方不好放”或“整个读路径”。

#### 2.3 `engine/`（共享词汇层，不改分层方向）

```
engine/
├── mod.rs                   # 声明与重导出
├── traits.rs                # 原 ctx.rs：Engine 能力 trait 族 + Parts
├── catalog.rs               # Catalog + EntryId
├── state.rs                 # ReadState / WriteState 及分组状态
├── entry.rs                 # EntryMetadata / EntryKind / Checksum / StreamInfo / RawTimes
├── batch.rs                 # BatchEntry / PreparedEntry / BatchPrepareCtx（从 entry.rs 拆出）
├── plan.rs                  # MemberPlan
└── discovery.rs             # 卷集发现
```

#### 2.4 `codec/`

```
codec/
├── mod.rs                   # 只保留公开 codec 出口（lzss_huff + 受支持入口）
├── primitives/              # 原 common/：bitstream, filters, huffman, incompressible, match_finder, window
├── lzss_huff/               # 原 modern/lzss_huff（去掉多余的 modern 层；公开路径 codec::lzss_huff 不变）
│   ├── mod.rs               # 共享词汇/类型
│   ├── decode.rs
│   ├── encode.rs
│   ├── decoder/             # api.rs（原 engine.rs：公开解码入口）, symbols.rs, tables.rs, analysis.rs
│   └── encoder/             # mod.rs, chunked.rs, emit.rs, filter.rs, profile.rs,
│                            # parse/{mod,block,collect,optimal,optimal/*}.rs
└── legacy/                  # 按 codec 代际对称：<代>/ 下 decoder.rs + encoder.rs（或 encoder/）
    ├── mod.rs
    ├── lz.rs                # RAR20/RAR29 共享 LZ 核心
    ├── encode_core.rs       # 共享 slot/level 表与 token 生成
    ├── ppmd.rs
    ├── rarvm.rs
    ├── rar15_tables.rs
    ├── rar15/{decoder.rs, encoder.rs}
    ├── rar20/{decoder.rs, encoder.rs}
    └── rar29/{decoder.rs, encoder/{mod.rs, block.rs, filters.rs, match_search.rs, ppmd_encode.rs, tokenize.rs}}
```

- `codec::common` 改称 `primitives`：它确实是各 codec
  共用的位流/Huffman/匹配器/滤镜原语；`modern` 这一层没有第二个现代
  codec，去掉后目录与公开模块名 `lzss_huff` 对齐。
- 编码器/解码器在每一代同列，不再出现 `rar15_encoder.rs` 与 `rar29_encoder/`
  目录混排。
- 公开面 `codec` / `codec::lzss_huff` 的名字与子路径保持；仅内部
  `crate::codec::modern::...` 引用更新。

#### 2.5 `recovery/`：先按操作，再按 family

```
recovery/
├── mod.rs                   # RecoveryOptions + repair_archive/rebuild 入口分派
├── parity.rs                # 恢复卷/重建卷的 staged 安装生命周期
├── inline/                  # 内联恢复记录（RR / Protect+）
│   ├── mod.rs
│   ├── rar4.rs              # 原 legacy.rs：RAR1.5–4.x NEWSUB RR 修复/扫描
│   └── rar5/                # 原 rar50/
│       ├── mod.rs
│       ├── insert.rs        # 原 recovery/inline.rs：向已有卷插入 RR
│       ├── plan.rs
│       ├── gf16.rs
│       ├── encode.rs
│       ├── repair.rs
│       └── stream.rs
└── volumes/                 # .rev 恢复卷（REV5 / legacy rev3）
    ├── mod.rs
    ├── rar5.rs              # 原 rev50.rs：REV5 容器
    └── rar4/                # 原 rev3/
        ├── mod.rs
        ├── build.rs
        ├── layout.rs
        ├── name.rs
        ├── repair.rs
        ├── rs8.rs
        └── trailer.rs
```

- “我要改 RAR5 内联 RR” 落 `recovery/inline/rar5/`；“我要改 RAR4 `.rev`
  命名/布局” 落 `recovery/volumes/rar4/`。不再需要知道 `rar50`/`rev50`/`rev3`
  这些缩写各指什么。

#### 2.6 关键改名对照（当前 → 目标）

| 当前路径                                                                                 | 目标路径                                                                                    | 说明                                                        |
| ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| `src/archive/{reader,writer,editor,entries,metadata,open_options}.rs`、`archive/writer/` | `src/archive/facade/...`（`metadata.rs` → `info.rs`）                                       | 公开门面与会话/编辑分离                                     |
| `src/archive/shell.rs`、`shell/`                                                         | `src/archive/session/mod.rs`、`session/{open,create,state,info}.rs`                         | `shell` → `session`                                         |
| `src/archive/ctx.rs` / `engine.rs` / `ops.rs`                                            | `session/{engine_impl,services,format_ops}.rs`                                              | 同一会话角色的实现/服务/seam                                |
| `src/archive/create.rs`、`create/`                                                       | `session/write.rs`、`session/write/{finalize,legacy}.rs`                                    | 写生命周期不与构造器撞名                                    |
| `src/archive/transaction/`、`rar4_edit/`                                                 | `edit/rar5/`、`edit/rar4/`                                                                  | 两个 family 的编辑对称                                      |
| `src/archive/staging.rs`                                                                 | `src/archive/volume_set.rs`                                                                 | 类型名 `StagedVolumeSet`                                    |
| `src/format/shared/`                                                                     | `src/format/dispatch/`（其内文件按 2.2）                                                    | 派发/适配直说                                               |
| `src/format/rar4/{extract,read}.rs`                                                      | `format/rar4/read/{mod,decode}.rs`                                                          | 读路径单入口                                                |
| `src/format/rar5/extract/`                                                               | `format/rar5/read/`                                                                         | extract 只指落盘动作                                        |
| `src/format/rar{4,5,13}/create.rs`                                                       | `format/rar*/policy.rs`                                                                     | 内容是容器能力校验                                          |
| `src/format/rar5/write/engine.rs`、`shared/engine.rs`                                    | `rar5/write/cipher.rs`、`dispatch/io_adapters.rs`                                           | 消灭重复 `engine.rs`                                        |
| `src/archive/transaction/edit.rs`                                                        | `archive/edit/rar5/apply.rs`                                                                | 编辑入口与 `plan.rs` 职责分开命名                           |
| `src/engine/ctx.rs`、`src/engine/entry.rs` 中 batch 部分                                 | `engine/traits.rs`、`engine/batch.rs`                                                       | 角色名直说                                                  |
| `src/codec/common/`、`codec/modern/lzss_huff/`                                           | `codec/primitives/`、`codec/lzss_huff/`                                                     | 底层原语/公开 codec；`decoder/engine.rs` → `decoder/api.rs` |
| `src/codec/legacy/{rar15,rar20,rar29}.rs` 及 `*_encoder*`                                | `codec/legacy/rar{15,20,29}/{decoder,encoder...}`                                           | 每代对称                                                    |
| `src/recovery/{rar50,rev50,rev3,legacy.rs,inline.rs}`                                    | `recovery/{inline/rar5,inline/rar4.rs,volumes/rar5.rs,volumes/rar4/,inline/rar5/insert.rs}` | 按操作 × family                                             |
| `src/time.rs`、`format/shared/legacy_time.rs`、`checksum.rs`、`split.rs`                 | `civil_time.rs`、`format/dispatch/{dos_time,legacy_checksum,split_member}.rs`               | 名字说明是哪套时间/校验                                     |
| `src/crypto/{rar30,rar50}.rs`                                                            | `src/crypto/{rar4,rar5}.rs`                                                                 | 加密代际按容器族命名，与 `format/rar4`、`format/rar5` 对齐  |
| `src/io_util.rs`、`src/values.rs`                                                        | `src/io.rs`；`values.rs` 拆入 `options/compression.rs`                                      | 去占位名                                                    |

### 3. CLI crate：`crates/rar-cli/`

```
crates/rar-cli/src/
├── lib.rs                   # 唯一文档入口 + `#[doc(hidden)] pub mod cli`（共享层只编译一次）
├── cli/                     # 三个二进制共用的实现（原 src/*.rs 与 ops/）
│   ├── mod.rs
│   ├── runtime.rs           # CliContext：取消/超时、输出模式、诊断、计时
│   ├── error.rs             # CliError / FailureSite / 退出码映射表
│   ├── open.rs              # OpenPurpose / OpenRequest / OpenedArchive
│   ├── diagnostics.rs       # ArchiveDiagnostics 与 finish_* 退出码策略
│   ├── extract.rs           # 抽取/校验/打印编排（按 ADR 0014 再拆 verify/print）
│   ├── list.rs              # l / v / lt 表格渲染
│   ├── options.rs           # 开关/请求值 → 库 Options 的唯一转换点
│   ├── parse.rs             # 大小/线程/日期/开关值解析（唯一语法表）
│   ├── request.rs           # 各命令规范化请求值（CreateRequest / ExtractRequest…）
│   ├── mask.rs              # 通配符/成员匹配唯一算法（原 selector.rs 与 name_policy 的匹配底层）
│   ├── name_policy.rs       # 路径收集与 -ep/-x/-n/-ap/-cl/-cu 策略（调用 mask.rs）
│   ├── input/               # 输入与文本：input.rs, listfile.rs, charset.rs, password.rs, secret.rs
│   ├── output/              # 输出与进度：output.rs, conout.rs, progress.rs
│   ├── time.rs              # -ts/-tl 日期格式化与解析（复用库 civil_time）
│   ├── attrs.rs             # DOS 属性掩码
│   ├── priority.rs          # -ri 优先级/睡眠
│   └── recycle.rs           # -dr 回收站
└── bin/
    ├── rar/
    │   ├── main.rs          # 解析 → 建 CliContext → 调 cmd_*
    │   ├── args.rs          # clap 参数表与共享 flatten 组（按 ADR 0014 收 field 复制）
    │   ├── create.rs        # a（以及共享创建请求的入口）
    │   ├── update.rs        # u / f / m / mf
    │   ├── edit.rs          # d / rn / ch
    │   ├── extract.rs       # x / e / p
    │   ├── list.rs          # l / lb / lt / v / vt / i / t / info
    │   ├── comment.rs       # c / cw / cf
    │   ├── recovery.rs      # k / rr / rv / r / rc
    │   ├── sfx.rs           # s / s-
    │   ├── filters.rs       # -ts/-ta/-tb/-tn/-in/-x/-n 等时间/大小/掩码过滤
    │   ├── links.rs         # -ol / -oh
    │   ├── log.rs           # -log
    │   └── transaction.rs   # 事务性替换（调用库 internal::staging）
    ├── unrar.rs             # unrar 入口（薄：构造同款 clap + 调 cli::*）
    └── rar_sfx.rs           # 控制台 SFX 存根（自包含）
```

- 三个二进制不再各自 `#[path = "../xxx.rs"]` 编译同一批共享模块；`cli` 通过
  `rar-cli` 自己的隐藏 lib 暴露给 `bin/`（ADR 0014 §9.6
  推荐方案），共享模块只编译一次、可直接单测、`#[allow(dead_code)]`
  按真实消费者收紧。`lib.rs` 不提供对外承诺的 API，文档明确它是仓库内部共享层。
- `bin/rar/` 的命令文件名与 clap 子命令/命令组对齐（`a` 在
  `create.rs`、`u/f/m/mf` 在 `update.rs`……），`args.rs`
  只做参数表；打开/提取/列表/诊断逻辑全在 `cli/`，`unrar.rs` 不再复制一份或留
  `dead_code` 补丁。
- `cli/input` 与 `cli/output` 只收纳同主题小文件，避免 20+
  个文件平铺；移动后按领域名即可定位，不需要记文件名。

### 4. Node 绑定 crate：`crates/rar-napi/`

```
crates/rar-napi/
├── Cargo.toml, build.rs, package.json, package-lock.json, tsconfig.json, README.md
├── src/                     # napi-rs Rust 实现（lib / error / options / tasks / guard）
├── rar-rs.js                # 手写入口：包装 binding.js、RarError 水合
├── rar-rs.d.ts              # 手写公开类型/函数签名
├── browser.js               # WASI/浏览器入口
├── wasi-path-map.cjs        # 由 patch-wasi-loader.mjs 引用
├── scripts/patch-wasi-loader.mjs
├── __test__/                # index.test.mjs / types.test-d.ts / wasi-path-map.test.mjs
├── binding.js / binding.d.ts / *.node   # napi build 生成物（gitignore）
└── rar-rs-napi.wasi.* / wasm32 产物      # 构建生成物
```

- 手写文件与生成物靠 `rar-rs.*`（手写）vs
  `binding.*`（生成）命名约定区分，均留在 crate 根；本次不移动手写 JS
  入口。README 标明哪些可改、哪些会被生成器覆盖。
- 错误码目前手抄在 `src/error.rs`、`rar-rs.js`、`rar-rs.d.ts`
  三处；增加一条一致性测试（或从 Rust 生成 d.ts 的常量清单），防止继续漂移。

### 5. 测试布局

库集成测试保持**一个测试文件一个 target**（不聚合；Cargo 自动发现，无需
`[[test]]` 条目），只做必要的文件改名；共享 `support/` 与 `data/` 不参与 target
发现：

```
crates/rar/tests/
├── support/                 # mod.rs / corpus.rs / generate.rs / structured.rs（共享 harness）
├── data/                    # 两份原始载荷（登记在 THIRD_PARTY_LICENSES.md）
├── public_api.rs, internal_api.rs, api_contract.rs, option_literals.rs
├── architecture_boundaries.rs, dependency_matrix.rs, file_layout.rs
├── rar13_create.rs, rar13_read.rs
├── rar4_create.rs, rar4_read.rs, rar4_attributes.rs, rar4_edge_cases.rs, rar4_rev3.rs, rar_vm_filters.rs
├── rar5_roundtrip.rs        # 原 rar50_roundtrip.rs
├── rar5_edge_cases.rs, quick_open_listing.rs
├── format_parity.rs, format_assertions.rs, official_interop.rs, winrar_matrix.rs  # 原 winrar_generation.rs
├── archive_reader.rs, archive_writer.rs, archive_editor.rs, overwrite_prompt.rs
├── reconstruct.rs, edit.rs  # 原 rewrite_tests.rs
├── volume_discovery.rs, volume_size_budget.rs, volume_resize.rs
├── recovery_commit_atomicity.rs, structured_recovery_mutations.rs
├── streaming_edge_cases.rs, parallel_edge_cases.rs, large_paths.rs
├── write_symlink_alias.rs, write_symlink_cycle.rs, cancel_flag.rs
└── corruption.rs, hostile_headers.rs, robustness.rs, verify_consistency.rs
```

- 不再有
  `rewrite_tests.rs`/`rar50_roundtrip.rs`/`winrar_generation.rs`/`parity2`/`gap_*`
  这类名字；测试名直接描述契约主题。重命名保持 `cargo test --test <target>`
  的现有用法，只更新旧 target 名的引用。
- 需要官方工具的套件仍由环境变量门控，文件名/模块文档标出 `SA_OFFICIAL_*` /
  `SA_REQUIRE_*`，不再靠名字猜；`support/generate.rs` 的生成物不入库。

CLI 测试：

```
crates/rar-cli/tests/
├── cli_behavior/            # target 名保持 cli_behavior
│   ├── main.rs
│   ├── commands/{create,update,edit,extract,list,recovery,sfx}.rs
│   ├── switches/{argv,switches,config,input,filters,timestamps,formats,compression}.rs
│   ├── ordering.rs, parity.rs, regressions.rs, legacy.rs, volumes.rs
│   ├── archive_mask.rs, volume_base_name.rs     # 原顶层 archive_mask.rs / volume_bare_name.rs 并入
│   └── support.rs
├── winrar_interop/          # 保留显式门控按域拆分：compression, filters, large, links,
│                            # member_selection, misc, rar13, rar4_create, rar4_edit,
│                            # recovery, scenarios, solid, streaming, streams, timestamps,
│                            # v70, volumes, winrar_created, support
└── (无其它顶层单文件)
```

- 原
  `cli_behavior/{basics,fixes,operations,gap_volume_edit,parity,parity2,main}.rs`
  按 `commands/` + `switches/` + 主题文件归位；`parity`/`parity2`
  的内容拆进其真实主题（覆盖/输出/顺序等），不保留编号文件。
- `winrar_interop/` 名称清晰，保留原名与目录，只做文件内命名与必要缺省整理（如
  `rar13.rs`、`rar4_create.rs`、`v70.rs` 是明确格式范围，可保留）。

### 6. 脚本、fuzz、文档

```
scripts/
├── ci-lint.sh               # 唯一的本地静态门禁入口（保持不变；内部调用下面脚本）
├── ci/
│   ├── checks/              # check-host-paths.sh, check-crate-licenses.sh, check-versions.sh,
│   │                        # clippy-feature-matrix.sh, run-actionlint.sh, test-generated-corpus.sh
│   └── release/             # build-matrix.js, collect-release-assets.sh, release-notes.sh,
│                            # publish-crates.sh, publish-npm.sh, install-musl-toolchain.sh,
│                            # test-release-scripts.sh（发布脚本自测与它们同组）
├── dev/                     # fetch_winrar.py, gen-x86-fixture.sh, winrar-profile/, wsl/
└── fixtures/                # dense-x86-corpus.rs（fixture 源，现场生成）
```

- 三个目录对应三个稳定问题：“CI 检查/发布流水线是什么”（`scripts/ci`，文件名以
  `check-`/`test-`/动词开头，脚本自测与发布脚本同组）、“我本机怎么准备语料/Linux
  环境/取样”（`scripts/dev`）、“fixture
  怎么生成”（`scripts/fixtures`）。`scripts/ci-lint.sh` 作为文档化的单入口保留在
  `scripts/` 根，避免所有 AGENTS/CI 文档改入口路径。
- 搬动 `scripts/ci` 内文件时必须同步
  `.github/workflows/CI.yml`、`scripts/ci-lint.sh`、`docs/ci.md`、`docs/testing.md`、`fuzz/README.md`、`AGENTS.md`
  的引用；`scripts/ci/release/test-release-scripts.sh` 要继续覆盖路径变更（含
  workflow 中字符串）。

文档目录保持现有扁平结构（长期文档都不深埋），只明确归属与导航入口：

- `docs/README.md` 仍是指南针；新增本文后在 ADR 列表标 `proposed`，实施完成改为
  accepted 并把最终路径写回 `ARCHITECTURE.md`。
- `docs/ARCHITECTURE.md`
  的「模块地图」在实施后改成**先任务导航表，再目录树**（表见下一节），并与
  `CONTEXT.md`（术语）、`PITFALLS.md`（规则地雷）、`PLAN.md`（下一步）、`testing.md`（怎么跑）保持既有单一来源分工，不新建重叠的
  “文件说明大全”。
- `docs/dependency-matrix.txt`、`public-api.txt`、`internal-api.txt`
  仍由测试生成快照；目录改名后只允许预期的行/路径变化，公开面快照必须零 diff。
- ADR 文件的历史决策段落只增不改（历史路径留在当时点决策里），仅允许更新
  `Status`
  与在文末追加「修订记录/addendum」；当前实现文档里的路径引用随迁移更新。

## 文件导航表（目标形态）

实施后 `docs/ARCHITECTURE.md`
开头维护同表，按“我要做什么”直达目录/文件（下表是目标形态；实施前当前路径仍以
`docs/ARCHITECTURE.md` 现状为准）：

| 我要改/找什么                                  | 去这里                                                                                                                                  |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| 公开 Reader / Writer / Editor 的入口、报告类型 | `src/archive/facade/{reader,writer,editor}.rs`                                                                                          |
| 选项 builder 与内部策略（写/读/抽取/打开）     | `src/options/`（`write.rs` / `read.rs` / `extract.rs` / `plans.rs`）                                                                    |
| `RarArchive` 状态、构造、关闭与 Drop 清理      | `src/archive/session/`                                                                                                                  |
| 门面到 `format` 的调用接缝                     | `src/archive/session/format_ops.rs`                                                                                                     |
| RAR5 手术式编辑（删/改名/注释/多卷重写）       | `src/archive/edit/rar5/`                                                                                                                |
| RAR4 手术式编辑（含 solid repack）             | `src/archive/edit/rar4/`                                                                                                                |
| 无恢复记录的归档重建                           | `src/archive/reconstruct.rs`                                                                                                            |
| 创建归档的收尾（QO/RR/locator/卷尾）           | `src/archive/session/write/finalize.rs`（RAR5）、`write/legacy.rs`（旧族）                                                              |
| RAR5 头/尾线格式（块、locator、QO、ENCR）      | `src/format/rar5/headers/`                                                                                                              |
| RAR5 读路径（扫描/解码/solid/校验）            | `src/format/rar5/read/`                                                                                                                 |
| RAR5 写路径（添加成员/发射/分卷/流式/并行）    | `src/format/rar5/write/`                                                                                                                |
| RAR4 信封与 `-hp` 头解密                       | `src/format/rar4/headers/envelope.rs`                                                                                                   |
| RAR4 成员解码/solid 链                         | `src/format/rar4/read/`                                                                                                                 |
| RAR4 写路径                                    | `src/format/rar4/write/`                                                                                                                |
| RAR13 读写                                     | `src/format/rar13/{read,write}.rs`                                                                                                      |
| 跨 family 的打开/解码/抽取/校验派发            | `src/format/dispatch/read/`                                                                                                             |
| 跨 family 写操作派发与 solid 链                | `src/format/dispatch/write/`                                                                                                            |
| 成员添加的选项校验/能力拒绝                    | `src/format/policy.rs` 与 `format/rar*/policy.rs`                                                                                       |
| Engine 能力 trait 与目录/状态词汇              | `src/engine/{traits,catalog,state,entry,batch}.rs`                                                                                      |
| 现代编解码器（RAR5/RAR7）                      | `src/codec/lzss_huff/`                                                                                                                  |
| legacy 编解码器（RAR1.5/2.x/3-4.x）            | `src/codec/legacy/rar{15,20,29}/`                                                                                                       |
| 共享位流/Huffman/匹配器/滤镜原语               | `src/codec/primitives/`                                                                                                                 |
| 内联恢复记录（RAR5/RAR4）                      | `src/recovery/inline/rar5/`、`inline/rar4.rs`                                                                                           |
| `.rev` 恢复卷（RAR5/RAR4）                     | `src/recovery/volumes/rar5.rs`、`volumes/rar4/`                                                                                         |
| 原子文件/卷集提交与 journal                    | `src/fs/atomic/`、`src/archive/volume_set.rs`                                                                                           |
| 取消/回调/进度                                 | `src/hooks/`                                                                                                                            |
| CLI 开关解析、请求值转换                       | `src/bin/rar/args.rs`、`src/cli/{parse,options,request}.rs`                                                                             |
| CLI 打开策略与诊断/退出码                      | `src/cli/{open,diagnostics}.rs`、`src/cli/error.rs`                                                                                     |
| CLI 提取/列表/校验/打印                        | `src/cli/{extract,list}.rs`（后续按 ADR 0014 拆 `verify.rs`/`print.rs`）                                                                |
| `rar x/e/p` 等命令入口                         | `src/bin/rar/{extract,list,update,edit,create,recovery}.rs`                                                                             |
| `unrar` 入口                                   | `src/bin/unrar.rs`（共享逻辑全在 `src/cli/`）                                                                                           |
| Node 手写入口/类型/错误水合                    | `crates/rar-napi/{rar-rs.js,rar-rs.d.ts}`                                                                                               |
| Node Rust 侧 task/option/guard                 | `crates/rar-napi/src/`                                                                                                                  |
| 集成测试的公共归档生成/结构化变异              | `crates/rar/tests/support/`                                                                                                             |
| 公共 API / 内部 API 表面快照                   | `crates/rar/tests/{public_api,internal_api,architecture_boundaries,dependency_matrix,file_layout}.rs`、`docs/{public,internal}-api.txt` |
| 与官方工具逐字节对拍                           | `crates/rar/tests/{format_parity,format_assertions,official_interop,winrar_matrix}.rs`、`crates/rar-cli/tests/winrar_interop/`          |
| 改 CI workflow 的 job/步骤                     | `.github/workflows/CI.yml`（规则读 `docs/ci.md`）                                                                                       |
| 本地准备 WinRAR 语料 / WSL Linux 门禁          | `scripts/dev/{fetch_winrar.py,wsl/}`                                                                                                    |
| 发布资产/版本/发布自测                         | `scripts/ci/release/`                                                                                                                   |

## 如何守住：守卫、评审与验证

1. **现有快照守卫照旧并必须过。** `public_api` / `internal_api` /
   `dependency_matrix` / `architecture_boundaries` 四个测试里，`public_api`
   快照在纯搬迁中零 diff；`internal_api` 允许预期路径变化并逐行审
   diff；`dependency_matrix`
   只随顶层模块改名更新，分层方向不变；`architecture_boundaries` 继续禁止
   `archive`/`format`/`engine` 反向命名。
2. **新增布局守卫**（放 `crates/rar/tests/file_layout.rs`，用
   `syn`/目录扫描，不靠人工记）：
   - 本次搬迁/新增的生产 `.rs` 文件必须以实质 `//!`
     模块文档开头（存量按子树补齐，测试文件/测试辅助、`main.rs`/`build.rs`/生成文件除外）；
   - 禁止通用占位
     stem（仅扫生产源码，测试辅助等留白名单）：`common.rs`、`shared/`、`util*.rs`、`helpers*.rs`、`misc*.rs`、`values.rs`、`ops.rs`、`ctx.rs`、`shell*`、`engine.rs`（顶层
     `engine/` 目录用 `mod.rs`，不需要同名文件）；禁止再出现
     `rar50`、`rev50`、`rev3`、`rar30`、`parity2` 这类历史/编号路径名；
   - `lib.rs` / `mod.rs`（非测试）中不出现业务函数体或大型 `impl`
     块（只允许文档、`mod`/`use`/`pub use`、常量/类型声明与类型自身的小型
     `impl`）；
   - `format/{rar13,rar4,rar5}` 都具有 `mod.rs`、`policy.rs`
     与读/写模块入口（文件或目录均可）；
   - `rar-cli/src/bin/**` 不允许 `#[path = \"../..\"]`
     跨目录包含模块（共享代码必须走 `cli/`）。
     守卫只检查“机械可判定”的命名/文档/对称性，不把行数或主观风格做成 CI
     硬失败。
3. **文档路径的同步**：当前文档（`ARCHITECTURE` / `PITFALLS` / `testing` /
   `ci.md` / `README` / `AGENTS.md` / `fuzz/README.md`）中的仓库路径用 `rg`
   搜旧名清零；ADR
   历史路径不改。是否加一个校验反引号路径存在的脚本需单独拍板（现有
   `docs/README.md` 明确文档真实性不加强制脚本，见「需拍板事项」）。
4. **搬迁提交的评审规则**：纯搬迁 commit 应能用 `git diff -M --stat` 看到
   rename、引用更新、生成的快照更新；同一提交不夹带行为修复或新功能。每个提交写清“为什么这样命名/归位”（可以一句话指向本文对应小节）。
5. **验证命令**（按阶段挑受影响 target，不默认全量）：
   - 纯库内部改名：`cargo test -p rar-rs --test public_api --test internal_api --test dependency_matrix --test architecture_boundaries --all-features`，再按改到的子树跑对应测试（如
     `--test rar4_read` / `rar5_roundtrip` / `rar13_read` / `edit` /
     `recovery_commit_atomicity` /
     `format_parity`）；`cargo check -p rar-rs --all-targets --all-features --locked`；跨目标
     `cargo check`（wasm32 + linux-gnu）。
   - CLI 布局：`cargo test -p rar-cli --bins --test cli_behavior`；若有 WinRAR
     再跑 `winrar_interop`。
   - 脚本/绑定改动：`bash scripts/ci/release/test-release-scripts.sh`（发布脚本路径变了）、`npm test` +
     `npm run typecheck`（napi 路径改了）。
   - 收尾：`bash scripts/ci-lint.sh --no-tests`，更新所有实现文档的 `最后核对` 锚点。

## 实施顺序

按“先文档拍板、再纯路径、再内容重构、最后管线/守卫”推进；每一步独立可回退，不改变任何归档字节/CLI
输出/公开签名。

1. **拍板与冻结本文**：评审通过，把结论写回本文 Status；更新 `docs/README.md`
   索引。
2. **Phase 1：库内纯搬迁 + 改名**（按子树拆 3–4 个提交，便于 review）：
   - `archive` 门面/会话/编辑拆分；
   - `format` 三族对称 +
     `shared -> dispatch`（文件只搬不改职责；`dispatch/read`、`dispatch/write`
     的落位与 ADR 0014 同步）；
   - `codec` 去 `modern`、`common -> primitives`、legacy 按代际对称；
   - `recovery` 按 `inline`/`volumes` × family 重组；根级 `time/io_util/values`
     清理。
     每步更新内部
     `use`、`docs/internal-api.txt`、`docs/dependency-matrix.txt`；`public_api`
     必须零 diff。对 ADR 0014 明确要拆的子树（如
     `format/dispatch/read`、`format/dispatch/write`），若 0014
     接口形状已稳定，可直接按目标落点做“搬迁 +
     拆分”并在提交说明中分开标注，避免同一片代码两次大改；否则先搬、待形状稳定再拆。
3. **Phase 2：ADR 0014
   的内容级收敛在目标落点实施**：写/读选项策略收口（`WritePolicy`/`DecodeSpec`/`ExtractPlan`
   等）、`ExtractRun`、`format/dispatch/read` 去重（删 38 行 `read.rs`
   转发层）、`format/dispatch/write/{add,batch,solid}` 拆职责、`engine` 能力
   trait 收口、CLI 模块/共享 lib/运行上下文。语义变更遵循 ADR 0014
   的分步与验收，不在搬迁提交里顺带做。
4. **Phase
   3：测试、脚本、绑定整理**：先做错误码三处一致性测试；库测试只做改名（`rewrite_tests`→`edit`、`rar50_roundtrip`→`rar5_roundtrip`、`winrar_generation`→`winrar_matrix`
   等），不聚合 target；CLI 测试按命令/主题重排；脚本按 `ci/dev/fixtures`
   分工搬移并同步 workflow；napi 手写入口留在根目录，只补一致性测试与 README
   说明。
5. **Phase 4：守卫与导航文档**：加 `file_layout`
   测试、清理旧名引用、把导航表写进 `docs/ARCHITECTURE.md`
   开头、刷新各文档核对锚点与 ADR 状态。

## 迁移风险与协作约定

- **路径敏感点清单**：搬迁前逐项核对，不能只改
  `use`。至少包括：`include_str!`/`include_bytes!`、`env!("CARGO_MANIFEST_DIR")`
  拼接、`#[path]`、trybuild 快照、fuzz targets/seeds/corpus 路径；脚本与
  `.github/workflows/` 中的硬编码路径与 path
  filter；`.gitignore`；`package.json` 的
  `files`/`exports`/`main`/`types`；`scripts/ci/check-crate-licenses.sh`、`scripts/ci/release/test-release-scripts.sh`
  的路径断言；`docs/`
  反引号路径与“最后核对”锚点；`docs/internal-api.txt`、`docs/dependency-matrix.txt`
  快照；`architecture_boundaries.rs` 等按模块名匹配的规则；`AGENTS.md`
  中的路径约定。
- **冻结窗口与分批合并**：核心搬迁期间公告冻结窗口；按子树（如 `archive` →
  `format` → `codec` → `recovery` →
  CLI/脚本/测试）分批合并，不长期挂一个大分支；在途 PR 明确 rebase
  计划，避免一次 100+ 文件重命名长期阻塞所有人。
- **每批验收**：纯搬迁/改名提交必须 `public_api` 零 diff，`git diff -M --stat`
  可读；涉及 CLI 的批次补 `cargo test -p rar-cli`，涉及脚本/napi
  的批次补对应脚本自测与 `npm test`；`scripts/ci-lint.sh --no-tests`
  通过后再进入下一批。`ci-lint.sh` 打印 `SKIP:` 不算通过。

## 已拍板事项

1. **`rar-cli` 采用隐藏 lib 承载共享层**（`#[doc(hidden)] pub mod cli`，ADR 0014
   §9.6 的方案）：共享模块只编译一次、可单测、去掉 `#[path]` 与 `dead_code`
   补丁。若 `rar-cli` 会发布到 crates.io，需确认 `publish = false` 或接受内部
   lib 随包发布（`#[doc(hidden)]` 只是隐藏文档，不等于不可访问）。
2. **`format/shared` 改名 `format/dispatch`**（ADR 0014 原文仍写
   `format/shared/read`；以本文目标树为准）；`codec/common -> codec/primitives`、`codec/modern/lzss_huff -> codec/lzss_huff`。
3. **`recovery` 按 `inline`/`volumes` × `rar4`/`rar5` 重组**（替代
   `rar50`/`rev50`/`rev3`/`legacy`），与 `format` 的 family 名统一。
4. **新增 `crates/rar/tests/file_layout.rs` 布局守卫**（重点：模块文档、禁用通用
   stem、`mod.rs` 无业务逻辑、family 对称、CLI 无
   `#[path]`），只做机械判定、控范围：只扫生产源码；模块文档只强制本次搬迁/新增文件；`mod.rs`
   只禁业务函数体与大型 `impl`，允许类型自身的小型
   `impl`；测试辅助、`main.rs`/`build.rs`/生成文件留白名单。不增加“文档反引号路径必须存在”的脚本（按
   `docs/README.md` 的文档政策不默认加）。
5. **测试重命名允许在实施提交中同步更新 `docs/PITFALLS.md`
   等处的契约文件路径引用**（不改契约语义），避免为保留旧文件名留下误导性命名。

明确不做（已删除原“可延后事项”）：不重命名 crate 目录；不聚合库集成测试
target；不移动 napi 手写 JS 入口。

## 非目标

- 不改公开 API 名称、签名、行为、错误码或 CLI 文案/退出码；不改归档产出字节。
- 不改变 `archive -> format -> engine -> {codec, crypto, fs, model, options}`
  的分层方向与 `Engine` 接缝设计；不把 legacy/`recovery` 做成 feature。
- 不为了“单文件 vs 多文件”追求行数统一或文件数量
  KPI；不引入新的通用框架/宏驱动的模块系统。
- 不合并三个容器族的实现，不把 CLI 变成对外承诺的库
  API，不改法务文件布局与版本号规范。
- 不重命名 crate 目录（`crates/rar` / `crates/rar-napi`
  保持不变）；不聚合库集成测试 target（保持一文件一
  target，仅做必要改名）；不移动 napi 手写 JS 入口（保留根目录
  `rar-rs.js`/`rar-rs.d.ts`）。

## 修订记录

- 2026-12-16 评审修订：
  - 拍板事项拆为“核心事项（阻塞 accepted）”与“可延后事项（不阻塞
    accepted，单独决策或先 spike）”；crate 目录改名、库测试聚合、napi `js/`
    迁移延后，napi 错误码一致性测试提前独立实施。
  - 修正命名规则与目标树的矛盾：新增 `crypto/rar15.rs`、`crypto/rar20.rs`
    为跨容器族历史方案名例外；`archive/edit/rar5/solid.rs` 改名
    `solid_repack.rs`；同一 stem 规则改为“同层语义同角色，否则加限定词”。
  - 明确接受 `foo.rs` + `foo/` 布局；`mod.rs` 只禁业务函数体/大型
    `impl`，允许类型自身小 `impl`；模块文档守卫只强制本次搬迁/新增文件。
  - napi 表述改为“手写入口移出根、生成物保留根约定”，不再声称根目录完全分离。
  - 明确核心事项中 `rar-cli` 隐藏 lib 的发布面影响；`ADR 只增不改` 改为允许更新
    Status 与追加修订记录。
  - 新增「迁移风险与协作约定」（路径敏感点清单、冻结窗口、分批合并与每批验收）；导航表标注为实施后生效。
- 2026-12-16 二次修订：按评审结论删除“可延后事项”及目标树里的 crate
  目录改名、库测试聚合、napi `js/` 迁移；测试布局改为一文件一
  target（仅改名），Status 转 accepted，开始实施。

- 2026-12-17 发版前修订：`format/rar5/payload.rs` → `format/rar5/read/payload.rs`、`archive/edit/rar5/solid.rs` → `solid_repack.rs`、`format/rar4/envelope.rs` → `format/rar4/headers/envelope.rs`（头解析暂留 `format/rar4/mod.rs`）、`engine/batch.rs` 拆出、`fuzz/src/bin/seeds.rs` 就位、`scripts/{ci/checks,ci/release,dev}/` 与 `.github/workflows/CI.yml`、`scripts/ci-lint.sh`、文档引用同步。以下目标项留待后续独立重构，不阻塞 `0.23.0`：`format/rar4/headers/parse.rs` 拆分、`format/dispatch/read` 的 `extract.rs`/`verify.rs` 拆分、`format/dispatch/write/{add,batch,solid}.rs` 拆分、CLI `cli/input/`、`cli/output/` 与 `archive_ops` 的目录重排、CLI 测试文件进一步合并重排。
