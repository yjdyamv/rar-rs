# 架构地图

[格式支持](CAPABILITIES.md) · [术语表](../CONTEXT.md) · [兼容性约束](PITFALLS.md) · [决策记录](adr/README.md) · [测试指南](testing.md)

`rar-rs` 负责归档和编解码。命令行与 Node.js 绑定负责把用户请求转换为库选项，并解释结果。三者在运行时均不调用 RARLAB 工具。

## 按任务找代码

| 任务 | 实现 | 先看什么 |
| --- | --- | --- |
| Rust 接口 | [archive/facade](../crates/rar/src/archive/facade/) · [options](../crates/rar/src/options/) | `ArchiveReader`、`ArchiveWriter`、`ArchiveEditor` 的参数、返回值和失败状态 |
| 打开、创建、追加、收尾 | [archive/session](../crates/rar/src/archive/session/) | `Session` 的读写状态、`WritePhase`、取消和清理 |
| 目录与成员 | [engine](../crates/rar/src/engine/) · [model](../crates/rar/src/model/) | `EntryId`、拆卷分片、首卷发现、读写接口 |
| 容器读写 | [rar13](../crates/rar/src/format/rar13/) · [rar4](../crates/rar/src/format/rar4/) · [rar5](../crates/rar/src/format/rar5/) | 头、服务块、成员和卷尾；共享行为在 [dispatch](../crates/rar/src/format/dispatch/) |
| 压缩和加密 | [codec](../crates/rar/src/codec/) · [crypto](../crates/rar/src/crypto/) | 旧格式 `legacy`，RAR5/7 `lzss_huff`。窗口、滤镜、密码状态不能跨不相关的链复用 |
| 编辑与恢复 | [archive/edit](../crates/rar/src/archive/edit/) · [recovery](../crates/rar/src/recovery/) · [重建](../crates/rar/src/archive/reconstruct.rs) | 成员选择、复制或重压、卷内 RR、外部 REV、无记录抢救 |
| 安装和删除 | [卷集](../crates/rar/src/archive/volume_set.rs) · [fs/atomic](../crates/rar/src/fs/atomic/) · [证据](../crates/rar/src/fs/evidence.rs) | 源快照、锁、日志、实际输出身份和内容 |
| 命令行 | [命令](../crates/rar-cli/src/bin/) · [共享逻辑](../crates/rar-cli/src/cli/) | `rar`、`unrar` 和控制台自解压器 `rar-sfx`；读命令共用 `archive_ops` |
| Node.js | [入口](../crates/rar-napi/rar-rs.js) · [类型](../crates/rar-napi/rar-rs.d.ts) · [异步任务](../crates/rar-napi/src/tasks/) | 参数、进度、取消、错误和 WASI 路径映射 |

## 依赖方向

```text
rar-cli、rar-rs-napi
         ↓
archive（公开角色 → 会话、编辑、重建）
         ↓       ↘ recovery
format/dispatch → format/{rar13,rar4,rar5}
         ↓
engine（ReadEngine、WriteEngine、目录、状态）
         ↓
codec、crypto、fs、model、options 及共享基础类型
```

这是职责分层，不是全量依赖图。实际边见[依赖矩阵](dependency-matrix.txt)；[架构测试](../crates/rar/tests/architecture_boundaries.rs)检查源码中的引用方向。

- 角色门面不直接引用格式、编解码器、加密或恢复模块。需要访问格式时通过[会话操作](../crates/rar/src/archive/session/format_ops.rs)转发。格式层只借用引擎接口，不引用归档门面。
- 各容器族不互相调用。共用的校验、DOS 时间和长度约束由 `dispatch` 提供。恢复模块可以复用格式解析，格式模块不反向调用恢复操作。
- `codec` 从 `options` 取滤镜策略，`options` 复用 `crypto` 的 KDF 边界。跨层共享的版本表、检测、时间、错误和变长整数不归某一容器独占。
- 对外提供常用入口和底层 `wire` 工具。`#[doc(hidden)] rar_rs::internal` 只供工作区消费者使用，见[内部快照](internal-api.txt)。新增依赖和导出先评审，不能仅更新快照让测试通过。

## 术语和公开接口命名

| 名称 | 约定 |
| --- | --- |
| Archive / Volume | 整个逻辑归档 / 单个物理卷 |
| Entry / Member | 面向目录的条目 / 编解码或格式中的成员。两者不是两套 ID |
| Block / Header | 格式块 / 块头。载荷不属于块头 |
| `ArchiveFamily` / `ArchiveVersion` | 容器族 / 有效版本。`entry.version()` 只描述成员，`codec()` 选择编解码器 |
| `EditPlan` / `EditOptions` / `EditReport` | 改什么 / 如何执行 / 结果。是否安装还要看提交状态 |

默认入口和 `*_with` 配对。选项用名词，清除用 `without_*`，回调或共享控制对象用 `with_*`，放宽限制用 `allow_*`。`is_*`、`has_*` 描述状态，`can_*`、`supports_*` 描述能力。`ContainerCapabilities` 不能代替具体的密码、归档锁、布局和成员检查。新增接口写清 I/O 成本、副作用及失败后能否继续使用；不为改拼写增加同义入口。

## 打开、校验和提取

1. **发现。** [discovery](../crates/rar/src/engine/discovery.rs) 解析基名、编号和显式输入。显式首卷不能换成其他宽度或扩展名。`detect::find_archive_start` 核对签名后的头，避免认错 SFX 存根里的常量。
2. **确认卷集。** `keep_volume_prefix` 只保留格式真正消费的前缀。RAR5 和有 ENDARC 的 RAR4 依据结束块；更早格式依据待续成员。余下候选进入 `ignored_volumes`，显式指定被排除的尾卷要报错。`.r99` 到 `.s00` 仍须连续。混合编号可读不代表可以删除。
3. **建立目录。** `EntryId` 绑定目录实例，重开或重扫后重新选择。快速打开记录可能省略小成员。完整列举用 `ScanStrategy::QuickOpenComplete` 补扫头部；损坏或截断时不能用已列出的条目证明全档完整。
4. **校验。** 按次传入 `DecodeSpec`，不把调用策略存进读会话。`SolidCursor` 同时保存解码器、已验证范围和字典限制。正序读取可以复用窗口，倒序、重读或限额变化需要重新判断。推进失败不放回半成品状态。
5. **提取。** `ExtractPlan` 增加路径、链接、覆盖和错误策略。先检查路径是否在目标目录内，再创建目录。新文件独占创建，替换已有文件先暂存再安装。整档和按 ID 提取共用 `ExtractRun::finish_member`。进度、覆盖询问、保留残片等要求会限制[并行提取](pitfalls/parallel-extraction.md)。

## 共享写入计划

`rar a/m/mf/u/f` 共用 `CreateArgs` 和 [WritePlan](../crates/rar-cli/src/bin/rar/write.rs)。`a -u/-f` 只改变选择。下表描述 CLI，不是对 Rust 调用者额外执行的清理承诺。

| 阶段 | 职责与边界 |
| --- | --- |
| 选择目标 | `Target::inspect` 在同一把安装锁内先恢复再发现。已有卷集记录可替换输入，新建记录同名候选。随后释放锁，不跨文件读取和压缩持锁。 |
| 选择输入 | 区分 `Inputs::Stream` 和 `Disk`，流标签不是磁盘路径。先筛选再分配同名槽位。进入时间比较后即使跳过也消耗该槽位。无变更不复制旧档。 |
| 解析计划 | [slots](../crates/rar-cli/src/bin/rar/slots.rs) 按当前目录选择保留、替换、轮换和删除项。[policy](../crates/rar-cli/src/bin/rar/write/policy.rs) 依据实际容器、非尾卷长度和确认的恢复卷数构造写入选项。 |
| 写入 | `PreparedVolumeSet::stage_output` 建立空私有目录。[WriteFormat](../crates/rar/src/archive/facade/writer/format.rs) 复用选择阶段的目录与解码状态，不转移源档的安装权限。保留项、替换项和新增项写入同一输出。 |
| 收尾 | 各卷完成 QO、RR 和尾块。旧格式重排、转换 SFX、修正 `-ams` 名称或加锁可能再次改写。`Batch::finalize` 按最终卷表生成 REV，执行请求的 `-t` 和时间设置。 |
| 发布 | 核对私有目录中的实际文件清单，拒绝漏卷、重卷或未知文件。复核源和候选，安装后返回真实路径。只有 `Published` 可以触发结果日志和清理。 |

### 成员和保护策略

- [版本轮换](../crates/rar-cli/src/bin/rar/edit.rs)按原 ID 执行。当前同名序号不含历史，物理序号包含历史。旧格式 `name;N` 与 RAR5 VERSION 分开处理。
- [引用解析](../crates/rar/src/archive/references.rs)按目录顺序记录直接目标和最终负载。即使只验证子集也在完整目录中解析。编辑时检查目标是否保留、是否唯一，更新名称和长度。新增引用在发布前验证，不依赖 `-t`。
- `IncomingFile` 只在计划中保存路径、策略和身份。执行时同一打开句柄承担属性采集、探测、压缩与 STORE 回退，前后复核。访问时间早于内容取证采集；`-tsp` 恢复前核对身份。公共 `replace_raw` 保留调用者提供的字节。
- [保护策略](../crates/rar-cli/src/bin/rar/write/protection.rs)区分文件数据与头。要求 `-hp` 时完整重建或拒绝；逐卷确认头保护，不能只看 `headers_encrypted()`。按最终物理槽位核对新增和替换项。非写入命令的 `-hp` 仅提供读取凭据。

### 分卷边界

- `inherited_limits` 按顺序继承非尾卷长度，增长时重复最后一个已知上限。短尾卷不参与。尾卷较大时仅该位置按已用长度另加 16 字节余量。CLI 未指定 `-rv` 时继承已确认的行数。
- RAR 1.3/1.4 和 1.5/2.x 没有 ENDARC。两成员间换卷时，写入器修补上一片的 `SPLIT_AFTER` 和校验，下一卷写空续片，保留整项校验，不复制首片注释。新卷放不下续片和新项时报错。加密头按片封装。
- SFX 前缀在签名前写入，参与位置、容量与恢复计算。RAR4 改头后先重算 ENDARC 卷校验，再生成 REV。`VolumeStage` 将数据卷、恢复卷和退役路径交给一次提交。
- `QuickOpenCatalog` 按卷缓存头并累计空间。新写、导入、复制都更新预算；换卷清零。估算不遍历目录。加密卷按最大相对距离估算变长整数，QO 头和数据分别计 IV 和填充，再计 RR。

## 内存和临时文件

以下是实现中的局部预算，**不是进程内存上限**。测量方法见[测试指南](testing.md#measuring-write-resources)，数字见[资源审查](review-0.25.1.md#aef85c97-写入资源复审)。

| 操作 | 保留什么 |
| --- | --- |
| RAR5 路径 STORE | 最多 64 KiB 一次读入，更大文件按不超过 1 MiB 的区间写入，回填同长头。整项校验针对原文，非末片校验针对该片实际存储的字节。 |
| RAR5 批量压缩 | 每批 256 MiB 预算包含输入和最大留存输出及加密填充。字典、滤镜、目录和分配器另计。磁盘 STORE 不进准备队列。大型压缩候选暂存到磁盘。 |
| 分片转送 | `PackedInput` 每次最多读 128 KiB，检查原分片边界、校验和短读。`VolumeReaders` 只开当前源卷，重访核对身份。路径和印记仍随卷数增长。未改动的负载可以原样转送，不能据此断言明文已验证。 |
| 读回 | STORE 跨片连续解密。压缩解码和并行提取仍可能聚合输入，返回 `Vec` 的接口会持有完整输出。 |
| RAR5/7 固实重压 | 用旧窗口验证前驱，删除或替换的旧原文不收集。新窗口只接收保留与新写内容。超过 4 MiB 的保留项分窗重编码，原文与压缩候选分别暂存，按整项决定是否回退 STORE。 |
| 旧格式 | V15 延续自适应表，V20 跨窗口保持位流，V29 使用旧格式编码器。大文件 STORE 或回退时从同一次读取生成快照和校验，避免重新打开路径读到不同内容。 |

受影响固实链的第一个变化若是单卷路径替换，且该操作本来就重置编码窗口，可以边校验边转送原始前缀。`replace_raw` 不适用。重压临时文件**不是加密存储**；须预留原文、压缩候选和暂存输出的磁盘空间。

## 安装与恢复

提交保护的是同一命名空间内协作写入者的安装决定。多个文件分次改名，读者可能看到中间状态。其他工具和不同基名的别名不受同一把锁约束。

1. **互斥与快照。** `.commit.lock` 按父目录和归档基名排他获取，旧式 `x.r00` 沿用 `x.rar`。追加在扫描前恢复，编辑器在提交时核对源。`PublicationScope` 持锁至重扫和刷新结束。`EditSourceSnapshot` 核对身份、长度、修改时间和头中尾各 4 KiB；等长且保留时间的采样区外变化仍可能漏检。
2. **归属。** `VolumeInputs` 区分确认数据卷、确认 REV 和未确认邻项。候选名单用于检测变化，不授权覆盖或删除。私有目录在首个文件写入前用 `.rar-rs.stage` 登记目录身份和随机值，递归枚举只跳过有效登记。
3. **提交。** `commit_files_locked` 写日志、停放原件、安装暂存件、写提交标记。无标记尝试回滚，有有效标记则收尾。基名达到 239 字节时日志和标记改用完整基名摘要派生，锁名保留旧规则。Unix 安装普通替换件继承低九位权限，不跟随链接或复制特殊位。
4. **重放。** 读打开不改盘。写打开按日志恢复。v4 绑定父目录、基名、随机事务号和计划摘要；Unix 和 Windows 另记文件身份、长度、修改时间与完整 SHA-256。重放先预检整批。旧日志、残缺记录、身份冲突或未知子项均保留现场。提交日志出现前遗留的登记目录须先确认无活跃写入者再人工处理。
5. **重试。** `apply_detailed` 失败时，`NotStarted` 仅表示本次未尝试安装。源已变则重新计划。`Uncertain`、`Committed` 或全删成功后，旧编辑器失效。先核对磁盘，不能根据 `Err` 推断旧档仍在。

Unix 先在临时兄弟文件上加锁并写签名，再通过硬链接独占发布，文件系统不支持硬链接时写入失败。Windows 排他创建，关闭时删除。没有相应内核锁的目标依靠独占创建和析构清理，异常退出可能需要人工干预。

### 删除授权与完整性

编辑快照不能授权删除。`FileProof` 核对文件身份、类型、长度、修改时间及全内容 SHA-256。目录只比较身份和类型，链接文本与跟随读取的目标分开检查。

- **删除源。** 选择时取证，按最终槽位从暂存归档解码并比较摘要。`-t` 将此步骤并入全档校验。`commit_tracked` 安装后仍在锁内核对卷身份。结果日志成功后再加锁，复核卷集与源，先文件后目录。
- **删除归档。** `ArchiveCleanup` 在锁内记录确认卷。`WriteReceipt` 记录实际输出身份与写入内容。必须覆盖全部成员且至少写出一个文件或链接。遗漏、跳过或诊断失败均不删除。被成员覆盖的同路径卷作为输出保护。
- **并发边界。** 不跨编解码、提示或结果日志持锁。整批预检失败不开始删除，逐项复核和系统删除调用之间仍可能有变化。多项删除不是原子操作。
