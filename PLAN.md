# rar-rs 计划

> 写入与清理计划核对：2027-01-01 @ `88fb7de3`；其余条目上次核对：2026-12-30 @ `9d2fdb7b`。

本文件只留**下一步**与**当前判断**。规则、契约与「别改回去」的地雷在
[`docs/PITFALLS.md`](docs/PITFALLS.md)；模块地图与设计不变量在
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)；术语在
[`CONTEXT.md`](CONTEXT.md)；命令行与退出码在
[`docs/CLI.md`](docs/CLI.md)。**过程与逐批验证记录在 git 历史**（按主题
`git log -- <path>`，按结论 `git log -S<string>`），本文件不维护 CHANGELOG。

## 状态速览

状态标记：`[x]` =
已完成/已结案并保留结论；「有意不做」「已否决方向」「一致拒绝」=
已拒绝；「暂缓」= 等决策；`[ ]` = 待办。

| 类别             | 当前状态                                        |
| ---------------- | ----------------------------------------------- |
| 待办（未完成项） | 写入意图、清理授权与中断恢复，见「待办总览」 |
| 已知差异         | 3 项均标 `[x]`（已实现/已量化，结论留档）       |
| 性能             | 已结案，结论留档（含「已否决方向」表）          |
| 功能缺口         | 2 项均标 `[x]` 实现，按需、不阻塞发布；结论留档 |
| 有意不做         | 设计决定，别当缺口修（已拒绝）                  |
| 暂缓             | 无                                              |
| 已完成           | 发布记录（`0.15.1`–`0.22.1` 等）                |
| 开放议题         | 无（legacy-write/01 已关闭并入「现状」/PITFALLS） |
| 一致拒绝         | 官方拒绝而我们支持的判决，别"修"（已决）        |
| 已对齐           | 留存结论，防回归（历史结论）                    |

## 现状

- **RAR5 / RAR7**：支持以下读写能力；CLI 组合选项与更新路径的差异见「待办总览」。压缩（m0–m5、DP
  最优解析）、`-hp` 头加密、分卷（小写后缀按 1024、大写按
  1000，裸数字按千字节，`-v1.5m` 接受分数，重复 `-v` 逐卷定尺寸，`-v0`
  单卷，`-v-` 取消；已有档上 `-v` 被忽略，与 6.23/7.30
  一致）、solid、内联恢复记录（`-rr0` 关闭）、`.rev`
  恢复卷、quick-open（默认按官方的自动阀值写，`-qo` / `-qo-` / `-qo+`
  三档，`-hp` 下随档一起加密）、NTFS ADS 与压缩流（`-os`，`compInfo` method
  3）、三时间戳、owner、`-mt` 多线程、长距离匹配、v70 大字典。
- **WinRAR 7.30 CLI 对齐**：CLI 行为与退出码以官方 7.30 为基准（非 RAR
  输入的退出码区分、`-o-` 跳过已有成员、`-rr0` 移除记录、缺失归档参数、
  `--` 字面量、无扩展名归档参数、SFX 与 RAR5 `r` 加密成员重建等）。同时兼容：
  `-si` 加密分卷的非末卷文件头可带
  `FHFL_UNPUNKNOWN` 未知解包大小，读取时用末块头的真实大小覆盖；RAR4
  恢复卷集里短于 7 字节 trailer 的 `.rev` 直接跳过，不影响其余有效卷恢复。
  7.30 新增的 `la`/`va`/`lba`/`vba` 列表已接；`-limd`、`-limm` 与 `-limt`
  均已实现（`-limm` 按成员解码字典判压缩成员、跳过 STORE/目录，退出 15 与精确
  诊断，回归 `cli_limm_matches_winrar_memory_limit`）。互操作测试
  `winrar_730_encrypted_multivolume_stdin_interop`（7.30 双向对拍）与
  `short_rev_file_does_not_break_recovery` 钉住。
- **老容器族读取（RAR 1.3–4.x）**：三代解码器（RAR29/20/15）+ PPMd + 五大标准 VM
  过滤器 + 通用 RARVM 解释器，solid 链、分卷、`-hp`、各代数据解密。
- **RAR4 创建全能力**：LZSS m1–m5 + PPMd + 六大标准 VM 过滤器 + `-hp` + 多卷 +
  solid（链内亦应用 VM 过滤器与 PPMd 模型延续，且**绝不落
  STORE**：不可压/空成员照写压缩 method、目录亦带
  `FHD_SOLID`，链首之后每个成员都续链，2026-11-22 对齐官方 6.23）+ 并行 batch +
  单大成员块级 MT（v29 与 v20，字节同等）+ NEWSUB 恢复记录。能力表见
  [`docs/rar4-creation-spec.md`](docs/rar4-creation-spec.md)。
- **RAR 1.3 / 1.4 / 1.5 / 2.x 创建**：`-ma13` / `-ma14` / `-ma15` / `-ma2`，含
  solid、`-p` / `-hp`、旧命名分卷、归档注释（`-ma15`/`-ma2` 把注释嵌进主头，与
  1.5/2.x 读取器同构，2.90
  可原样读回；这类归档的注释只能创建时写，编辑一律拒绝）。
- **RAR4 编辑全补**（ADR 0005）：头/块级操作 + 非 solid 块拷贝 + solid 整档
  repack；`-hp` 与分卷（`rn`/`ch`/`k`/注释/`d`
  整集重打包）均已支持；PROTECT_HEAD（0x78）与 stored 成员混代的边角也已解除。
- **命令面**：官方 `rar` 全部命令（含 `rv` 补恢复卷、`lb/lt/vb/vt`
  列表变体）；官方 7.30 新增的 `la`/`va`/`lba`/`vba` 与服务块列表已接；`i`
  成员内容搜索（裸 `i` = 空标记命中全部、`ic`/`ih`/`it` 限定、`info`
  扩展名）已接。
- **CLI 开关面**：`-si` 从 stdin 读成员、`-sc<charset>` 名字字符集、`-oc`
  提取时给落盘成员打 NTFS 压缩属性、`-ri<p>` 优先级、`-am[s,r]`/`-amr`
  元数据保留、`-mes` 跳过加密成员、`-vp`
  卷提示（`Create next volume? [Y]es, [N]o, [A]ll`；n/q 退 255、关闭的 stdin =
  `Read error in the file stdin` 退 12、管道输入不提示）、`-dr` 入回收站、`-ver`
  由旧到新重编号、`ch` 参数修改、`d` 无成员时删除全部并删空档、`u`
  对缺失档建档、损坏/截断/缺卷诊断与退出码、SFX 裸模块识别（无覆盖 = 用法、退
  0）。
- **成员顺序与目录形状对齐官方**：solid 归档按官方的分组规则排序（扩展名 →
  基本名 → 大小 → 全名，目录条目排最后且深度降序），`update`/`freshen`
  追加的成员同样排序（`-m0`/`-ds` 保持收集顺序），目录成员不带尾分隔符（RAR5
  `FILE_FLAG_DIRECTORY`、RAR4 `0x10`），`rarfiles.lst`
  的优先级与子集规则照抄。契约见 [`docs/PITFALLS.md`](docs/PITFALLS.md)「solid
  成员的顺序」。
- **solid 共享窗口按全批最大成员定档**（2026-11-21）：RAR5 solid
  链的字典取**全批最大成员**的 2× 档（`add_batch` 记
  `CompressionSettings::dict_basis`，`solid_dict_params` 据此建链首字典），与
  WinRAR 一致（实测官方 2×600 KiB 的两个成员挑 `-md=2m` 而非请求的
  32m，故是「最大成员」而非「首个成员」也不是「总量」）；链内每个成员都声明链首字典（读者只按链首建一个窗口）。此前链首取写完的**首个**成员，8
  个 System32 DLL 的 `-s -md32m` 因此被压成 8m。实测 87 MB 语料 `-m3 -s -mt1`
  38,681,741 → 37,761,273 B（−2.4%，且优于官方固实的 37,222,347 与自己的非固实
  37,518,912）。回归
  `rar5_roundtrip::solid_multivolume_roundtrips_with_exact_volumes`。
- **RAR5 STORE 单遍写入**（2026-12-18，#165 修订）：显式 STORE 不先 `hash_file` 再重开同一路径。小项立即写出，大项边读边算 CRC/BLAKE2，分卷在卷收尾前回填同长头（`-hp` 重新加密），QO 和目录取回填后的头。`-htb` 非末片按本片落盘字节计算，末片才需要整项哈希，明文分卷不再做临时快照。回归 `rar5_roundtrip::store_member_checksums_follow_a_source_rewritten_mid_write`。
- **老容器族大文件流式成员单遍读**（2026-12-18）：RAR4 大成员（显式 `-m0`、
  探测降级 level 0、压缩回退 STORE）改为把源复制到临时 spill 并同遍算 CRC32
  （`snapshot_source_to_spill`），压缩成功路径继续用 `CrcReader` 写出的 spill；
  所有 STORE/压缩回退都从 spill 发射，不再重开可变源路径。RAR13 大成员的整员
  滚动校验和改由 `RollingChecksumReader` 在编码读取时计算（压缩路径），
  `store_only` 与压缩回退走 `snapshot_rar13_source_to_spill` 复制+哈希同遍的
  spill；已删除独立 Pass 1。两族缓冲路径（< 64 MiB）原本就是一次
  `read_to_end`。回归
  `rar4_create::create_rar4_streamed_store_checksums_follow_a_source_rewritten_mid_write`、
  `rar13_create::rar13_streamed_store_checksum_follows_a_source_rewritten_mid_write`、
  `rar13_create::rar13_streamed_compressed_checksum_follows_a_source_rewritten_mid_write`。
- **对外两组 API**：Rust 库是角色门面（`ArchiveReader` / `ArchiveWriter` /
  `ArchiveEditor`）；Node 绑定（`crates/rar-napi`）**手写入口 `rar-rs.js` +
  `rar-rs.d.ts`**，生成物只叫 `binding.*`，`tsc --noEmit` 在 CI
  把关。错误类别一路传到消费者（`ErrorCode` → CLI 退出码 /
  `RarError.rarCode`），提取可选逐成员容错（`ExtractErrorPolicy`）并带进度。密码走
  `Password`（`Zeroizing<String>`，Debug 打 `<redacted>`，相等用常时比较）；KDF
  迭代数可调（写侧 `kdf_strength`、读侧
  `max_kdf_strength`，0–24）；创建/提取都有进度回调。`simd` feature 已在 0.18.0
  移除（0.17 起它已是空开关：真正的 SIMD 路径只按 `cfg(target_arch)`
  编译），分支上还用 `--features simd` 的构建会直接失败。
- **工程**：workspace 三 crate（`rar-cli` 产出 `rar`/`unrar`/`rar-sfx`
  三个二进制）；CI 做 actionlint（workflow 文件本身）+
  shellcheck（`scripts/**/*.sh`）/ fmt / 路径分隔符守卫 / clippy `-D warnings`
  与 rar-rs 各 feature 组合 / wasm 目标 `cargo check` / 确定性测试 smoke /
  版本一致性 / cargo deny / rustdoc / 声明的 MSRV（`rust-version = 1.95`，用
  1.95 真跑 `cargo check`），绑定侧的类型闸门 `tsc --noEmit` 在 build
  矩阵里跑一次（`test-napi` job 另在每次 push 上构建 debug addon、跑
  `__test__.mjs` 与 `tsc`）；另有两条 Windows job（`check-windows` = clippy
  全目标，`test-windows` = WinRAR 开关契约 + 绑定单元测试），cargo deny
  每周定时重跑一次以接住新的 RustSec 公告；七目标 fuzz；取消钩子；QO
  快路径；流式修复；零填充分卷。**发布路径不再只在打 tag
  时才第一次执行**：资产收集与 release notes 已抽成
  `scripts/ci/release/collect-release-assets.sh` /
  `scripts/ci/release/release-notes.sh` 并由
  `scripts/ci/release/test-release-scripts.sh` 用 fixture 在每次 push
  上验证（addon / WASI 清单、跨 target 生成的 loader 一致性、license
  扁平化碰撞、notes 分组与上一个 tag 的取法）；`build` 的 9 条矩阵移入
  `scripts/ci/release/build-matrix.js`，PR 只跑其中 1 条（带 `tsc`
  类型闸门），每周定时跑满 9 条 + wasi bundle。job 图、每个 job
  允许证明什么、成本与取舍见 `docs/ci.md`。
- **格式对拍**：`crates/rar/tests/format_parity.rs` 把同一批载荷分别喂给我们的
  writer 与官方 `Rar.exe`，逐块逐字段比对（自带 RAR4/RAR5
  头解析器，不依赖库内解析代码）：STORE 档要求整档逐字节相同（RAR5 / RAR4 / RAR2
  三族），压缩档只放过 pack 长度与覆盖它的校验和；另有 locator、QO、solid
  链、RAR2 无 ENDARC 的专项契约。分卷同样要求逐卷逐字节相同（RAR5 store、RAR4
  新旧两套卷名、RAR2 两套卷名）；加密成员只放过密文与 KDF 盐。`.rev` 由
  `rar-cli` 侧对拍：同一份逐字节相同的数据卷喂给两边的 `rv3`，产出的 `.rev`
  必须逐字节相同，且两边 `rc`
  都能补回被删的中间卷（`rar5_recovery_volumes_match_winrar_byte_for_byte`）。恢复记录 +
  分卷（`-rr` +
  `-v`）只能字段级对拍：官方每卷预留并把剩余空间补零，我方不补（`recovery_records_repeat_in_every_volume`）。
- **主头 locator 与 QO 默认形态已对齐**：locator
  偏移字段宽度按**输入总大小**分档（CLI 把文件大小求和后交给
  `WriterOptions::estimated_size`），默认 QO 按官方自动阀值（成员数据块 > 4096
  字节）写，没挣到记录的卷仍预留 locator（偏移 0），`-qo-` 才整条不写。契约
  `locator_width_follows_official_size_tiers` /
  `quick_open_automatic_matches_official`。
- **测试归档零提交**：legacy 套件（RAR 1.3–4.x、`.rev`、VM
  过滤器、恢复记录）全部由 `.cache/winrar/` 的官方 `Rar.exe`
  现场生成（`tests/support/generate.rs` + `corpus.rs`），RAR 1.3/1.4 与
  v26/v36/v70 用我们自己的 writer 或改 `unp_ver` 字节；`tests/data/`
  只留两份原始载荷。代价：没有 tool cache 的机器上这些套件打 `SKIP:`
  跳过（本地闸门覆盖，CI smoke 不覆盖）。

## 下一步

> 状态说明：以下 `[x]` 项均已完成/已结案并留存结论；未标 `[x]`
> 的「有意不做」「暂缓」不是待办。

### 待办总览（未完成项）

输入选择和保护策略（#136–139、150）已完成：五个写命令共享参数，流与磁盘来源分开，磁盘筛选先于槽位匹配。`-dw` 一律拒绝；`-hp` 升级要求完整重建，发布前独立于 `-t` 检查受保护的成员槽位和每个数据卷的头。复现条件与官方对照见[审查清单 #136–153](docs/review-0.25.1.md#88fb7de3-写入意图清理与中断恢复复审)。以下设计不扩大公开 Rust API，不把命令行规则移入格式模块。

- [x] **统一格式选项（#148、149）。** `WriteFormat` 按实际容器校验新建、追加、替换和重建参数。替换按成员 ID 应用级别、字典和哈希，QO 和 RR 按最终卷重建，REV 在卷数和字节确定后生成。已用 RAR/UnRAR 7.30 检查成员方法、服务记录、解出字节和丢卷恢复。
- [x] **Windows 原生验证（#153）。** 删除源前比对暂存成员的实际解码结果，删除归档前核对提取句柄记录与全部落点，日志后重新取得发布锁并复核整批。`8b9f99a0` 的 [Tests (windows)](https://github.com/yjdyamv/rar-rs/actions/runs/53275303215/job/164985260997) 核心和 CLI 两步均通过，覆盖同内容同时间换对象、目录 junction、整套卷清理和 NTFS 流更新。
- [x] **先恢复再选择目标（#143、145–147）。** 写入口在同一把锁内恢复并重新发现目标，发布时复核输入或空缺快照。日志 v4 记录事务、原件、安装件与暂存目录的身份，重放先预检整批，冲突或证据不足则保留现场。独立登记使递归遍历能跳过写日志前的暂存目录；没有提交计划时不自动清除遗留目录。
- [x] **回归门槛。** Linux CLI 用管道控制读取前与发布后的交错，检查源、提取落点、数据卷、REV 和无关邻文件；子进程在停放和部分安装后退出，再执行两次恢复。RAR 1.4、4、5 的首次重试测试按基名、首卷分别重开，复核旧数据及每卷字节，首次新建中断则两次都应看到空目标。Linux 和 Windows 均验证文件身份；进程退出测试不能替代断电测试。

### 跨格式连续写入（[审查清单 #154–163](docs/review-0.25.1.md#1f4c6073-跨格式连续写入与复杂度复审)）

- [x] **先保证可恢复性（#154、155）。** 选择阶段一次建索引，区分当前同名槽位、历史版本、依赖目标的引用。跨重开只传逻辑身份，不复用旧的 `EntryId`。应用前验证最终引用关系；无法无损改写则保留原档并报错。发布前按当前版本和预期槽位核对待删源，用空目录解压验证保留项。
- [x] **分卷上限与版本索引（#156、163）。** 按序继承所有非尾卷长度，增长时重复最后一个已知上限；覆盖多轮扩缩与前导异长卷。版本计划一次遍历目录，按原 ID 轮换，按目录访问次数回归。
- [x] **统一重建和追加策略（#157–160）。** 五个写命令默认继承已确认 REV 行数，显式百分比按最终卷数计算。路径替换与新增使用相同属性、所有者和时间策略，采集访问时间早于内容取证；非写入命令只把 `-hp` 当作读取凭据。交替扩缩、版本链和官方解压属性已验证，Windows NTFS 流更新已在上述 Windows 任务验证。
- [x] **减少整档遍历、限制替换内存（#161、162）。** CLI 基于源目录规划，在空暂存目录内连续写入保留项、替换与新增项，最后生成服务记录。路径替换逐项打开和复核，不在计划中持有整批内容。保留发布锁、取消、最终字节验证和删除授权。在同一 Linux debug 样本上，8 MiB 常驻成员的 RAR5 单卷 `a` 逻辑写入由 32 MiB 降至 8 MiB，20 × 4 MiB 的 `u -mt1 -m0` 峰值 RSS 由 108.42 MiB 降至 32.39 MiB；测量条件与仍需重写的情况见 `docs/review-0.25.1.md`。

### 写入资源上限（[审查清单 #164–171](docs/review-0.25.1.md#aef85c97-写入资源复审)）

这组工作针对归档读写和验证，不重开压缩内核调参议题。先把输入句柄、在途字节、编解码窗口和目录访问数分开测，不能把卷大小、批次输入上限或 `-limm` 当作进程 RSS 承诺。第一阶段不新增公开 API 或 CLI 开关。

- [x] **解除源卷句柄耗尽和新增 STORE 的分配突增（#164、165）。** `VolumeReaders` 只保留当前卷句柄，重开核对身份；Linux 文件描述符上限 64 下，96、161、290 卷均可追加。显式 STORE 的磁盘输入在原位置顺序写入，压缩批次按输入加最大留存输出计费。4 × 64 MiB、`-mt4 -m0` 新建峰值 RSS 由 769.03 降至 8.96 MiB。`-htb` 的分卷校验也已用官方 7.30 双向验证。
- [x] **卷尾预算按缓存头增量记账（#170）。** `QuickOpenCatalog` 在新写、追加导入、编辑和换卷时同步维护预算，测试对照慢速重算并断言查询不遍历头表。加密卷按相对距离上界预留 QO 空间；CLI 进度用游标推进，不反复查找首个未完成成员。
- [x] **共用有界分片输入（#166、167）。** `PackedInput` 每次最多读 128 KiB，按旧卷边界验证原分片。保留项直接转送原盘字节并按新边界重新计算分片校验；STORE 读回跨卷连续解密，校验实际输出的原文。128 MiB 加密分卷追加、单卷 `-t` 和 `-df` 的峰值 RSS 均降到约 9 MiB。已覆盖混合加密、`-hp -qo+ -rr`、取消、源卷替换与官方丢卷恢复。压缩解码、并行提取仍可能聚合输入。
- [x] **按访问次数约束 Solid 顺序校验（#169）。** 解码器与已校验区间一起移动。96 项连续读取只需 191 次链首查找步骤；覆盖跨目录、跳读、倒序、切链、限额收紧和失败重试。
- [x] **先消除可证明无用的缓冲和重复解码（#168 第一阶段、#171）。** 删除或替换旧 Solid 数据时，输出到校验器而不收集原文。`-df -t` 按最终物理成员 ID 在同一次读回中计算待删源的摘要，仍校验全档。不合并跨锁、跨发布或跨用户回调的身份和内容检查。
- [x] **限制保留项重压的内存（#168 后续）。** RAR5/7 按物理块解码，超过 4 MiB 的保留项按窗口重编码，临时句柄保存压缩候选和 STORE 回退原文。仅当单卷链内首个变化是本来就会重置编码器的路径替换时，边校验边原样转送此前的压缩字节。公共字节替换和删除仍按原规则重压。开销和边界见[第四阶段复测](docs/review-0.25.1.md#第四阶段修复与复测168)。

压缩内核的 issue 09（DLL 单线程解析）与 issue 04（窗口级不可压缩跳过）已于 2026-12-05 结案，见上面「性能」段与 [`docs/PITFALLS.md`](docs/PITFALLS.md)「压缩内核」段。

### 已知差异（均标 `[x]` 留档；已量化；`-qo`/`-rr` 分卷已对齐）

- [x] **`-qo`/`-rr` + 分卷的「卷尾补零 /
      每卷预留量」**（**已实现并对拍**）：布局早已追平（每卷 QO 服务块 + 主头
      `LOCATOR`、条目 `rel` 重算，有官方 `UnRAR` 对拍）；卷尾 trailer
      的预留与补零也已逐卷一致。旧记录里的「末卷差 ~20–22 字节」「`-rr`
      松弛量不规则」都是下面这套规则的副产物。**机制（历史逆向：`Rar7.exe`
      7.23）**：`FUN_14003631c(stream,size)` =
      `seek`+`SetEndOfFile`，把每个非末卷预分配到计划大小，扩出来的零就是卷尾；多卷驱动
      `FUN_14005be6c` 在 L428 对每卷调用它，大小取自
      `[base+vol*0x40+0x30]`。每卷数据预算在
      `FUN_14007de58(ctx,volume_size)`；`FUN_14007d704`
      是前缀搜索；`FUN_140054100(type=3,pct,prefix)` =
      `plan_inline_recovery(prefix,pct).payload_size() + 0x16`（官方按**固定 22
      字节**估 RR 服务头，实际头是 19/23/25，差额落在零尾）；`FUN_140054dfc` 是
      RR 计划（data_shards 上限 200、`(2*pct*ds)/200`、group_count
      取偶、header_size=`ds*8+0x48`、shard=`blocks*header+gc`，与我们
      `plan_inline_recovery` 逐项一致）；`FUN_1400542cc` 发射 `{RB}` 块（magic
      `7b52427d`、64 KiB 分块）。**完整预算模型**（设 `V = volume_size`）：①
      `bound = V − 8`（8 = RAR5 END；`-hp` 时 32）。② 无 `-rr` 时
      `term = bound`；有 `-rr` 时取满足
      `u + plan_inline_recovery(u,pct).payload_size() + 0x16 ≤ bound`
      的**最大前缀** `u`，再 `term = u − 8`（`FUN_14007de58` 里
      `ctx[0x1f80] = lVar3 − lVar6` 的 `−8`）。③
      `QO 预留 = 有 QO ? quick_open::entry_len_upper(V, header_len) + 8 : 0`（我们现在只到
      `+0`）。④ 成员数据预算
      `data = term − QO预留 − (8 签名 + 主头 + 文件头)`。⑤
      **补零规则**：`content = 8 + 主头 + 文件头 + data + QO实际 + RR实际 + END`；非末卷**当且仅当
      `V − content ≤ max(V/128, 1024)`** 时补零到 `V`，否则停在
      `content`（末卷永不补）。**对拍**（`-m0`
      STORE，`-v{32k…512k} × -rr{1..100}%`，取每例的非末卷）：实现后**卷文件大小
      / 成员 `data` / `content` 全部 1000/1000**。`-qo-` 无 RR
      时本就逐字节相同。**实现（2026-11-22）**：`volume_term()` 复刻
      `FUN_14007de58` 的 term；`volume_tail_reserve()` 用
      `QO预留(+8) + (V − term)`；`pad_volume_tail()`
      复刻「`V − content ≤ max(V/128,1024)` 才补零」；顺带把服务块
      `data_size`/`unpacked_size` 改为走成员宽度分档（实测官方在 >7.5 KiB 时也宽
      3 字节，QO 与 RR 都如此）。`format_parity` 的 `-rr`
      分卷用例已从「字段级」升级为「padding 与 chunk
      全等」，`cargo test --workspace --all-features` 全绿。取证过程在 git
      历史；Ghidra 结论在 `Rar7.exe` 的 `rar5-volume` note。RAR 1.5–4 的 `-rr`
      分卷（2026-12-04）：非末卷同样留 18 字节松量并补零到卷大小（实测
      5%/10%/50% 与 200k 卷恒为 18），`total_blocks`/parity
      与官方逐字节相同；唯一残余是 legacy RR 头里未被读取的
      `file_crc`/`file_time` 字段（我们写 0）。
- [x] **solid 里的滤波：换逐块选择器（2026-11-21）**：solid 成员改用非 solid
      的逐 64 KiB 块选择器（`best_combined_specs`），拿回整员探针漏掉的 x86——87
      MB DLL 语料 `-m3 -s -mt1` 37,761,273 → 37,167,723 B（比官方固实 37,222,347
      小）。切换时暴露并修掉了一个链 bug：`try_solid_filters`
      在共享链状态上编码，候选**落败**时调用方的无滤波通路会从这个已被推进的状态继续编码，于是打包器发出读端没见过的距离（`match distance 262144 exceeds the 65536-byte window`，近随机成员首块
      delta 假赢即可复现，单卷即触发）。现在落败候选**就地 reset
      链状态**（链首字典保留），改走
      STORE，不再产出坏档。逐块选择器**整员全否**时回退整员探针
      `solid_filter_specs`（覆盖率启发式漏掉某些 `E8 rel32`
      串，整员探针仍能选中）。回归：`rar5_edge_cases::rar5_solid_filters::solid_archive_filters_are_applied_and_roundtrip`。
- [x] **`-mt` 的 solid 体积差主要是 walk 解析档**（非 solid
      同样存在）：`-m3 -s -mt24` 41.4 MB vs `-mt1` 37.8 MB（官方 mt24 37.2
      MB）。MT 各档走 walk（`-m3` 位置链深度 8），顺序档走定价 DP，二者在 DLL
      语料上差约 9%；`RAR_RS_MT_DP=1` 可把 MT 拉回 DP：`-m5 -s -mt24` 36.75
      MB（官方 36.86 MB，代价 1.6–2.1x 时间）。这是 issue 09/15 的已知权衡，不是
      solid 特有。**2026-12-05 把 DP
      的候选收集改成按位置懒取**（`LazySources`：DP
      走到哪儿才问哪儿，`parse/optimal.rs`）：99.2 MB DLL 语料上重新量到
      `-m5 -s -mt24` 25.70 MB / 6.98 s（walk 27.37 MB / 3.08 s，官方 24.86 MB /
      2.6 s），同名同档比改成懒取前快约 10%。DP 的 83% CPU 花在逐位收集上，而
      `committed_through` 只跳过 24% 的位置（要长度 ≥64
      才生效），所以懒取只是削掉一部分，**DP 仍是官方的 2.7
      倍时间，不默认开**，`RAR_RS_MT_DP=1` 留作追求比率的出口。

### 性能（已结案，结论留档）

**当前基线**（历史性能快照，2026-11-17，`exp/non-dp-official-shape`；
`ntoskrnl.exe` 13,917,568 B、`-md32m -mt24`，我们取三次最小、当时官方 7.23
取两次最小）：

| `-m` | 我们（内核镜像） | 官方 7.23       | dRatio   | 时间  |
| ---- | ---------------- | --------------- | -------- | ----- |
| 1    | 196 ms / 46.94%  | 129 ms / 54.34% | −7.40 pp | 1.52x |
| 2    | 224 ms / 46.10%  | 197 ms / 46.59% | −0.49 pp | 1.14x |
| 3    | 307 ms / 44.85%  | 245 ms / 42.30% | +2.55 pp | 1.25x |
| 4    | 369 ms / 43.56%  | 359 ms / 42.14% | +1.42 pp | 1.03x |
| 5    | 393 ms / 43.32%  | 376 ms / 42.10% | +1.22 pp | 1.05x |

档位靠候选结构与深度区分：`-m1`~`-m3` 用官方形状的位置索引（`prev[pos]`，深度
2/4/8），`-m4`/`-m5` 用排序行索引（深度 128/384 + 逐块滤镜扫描）。定价 DP 退到
`RAR_RS_MT_DP=1` 后面，可到 41.49%/41.29%（比官方小 0.65/0.81 pp），代价
1.6–2.1x。可达距离一律按 `-md` 整窗——32 KiB 前瞻在 9.2 MB markdown 上产出
3,246,179 B，整窗只要 244,295 B。

- `-m1`/`-m2` 比率好于官方；`-m4`/`-m5` 同档（1.03–1.05x）；`-m3` 慢
  25%（付给滤镜扫描）。markdown（9,251,209 B）与 Rust 源码（5,491,472 B）各档
  ±0.8 pp、0.9–1.3x。
- `WALK_LAZY_MAX=64` 是最便宜的一档：各档比率再低 0.1–0.25 pp，`-m3`/`-m5` 各
  +12/+23 ms。
- 判决规则（更近短匹配闸门、比特定价、收紧距离）三样实测为负，证据见
  [`docs/adr/0011-official-shaped-matcher.md`](docs/adr/0011-official-shaped-matcher.md)。
- `-m1` 只在 kernel 上慢（1.52x；另两份
  0.97/1.05x），差在每位置解析开销，不在索引结构（官方也是 4 B/位置）。
- 链不能分片建（markdown：精确 244,419 B，2 片 393,459，8 片
  1,231,478），但头表可按波序追加，输出逐字节不变；`LongRange::push`
  推迟到确有下一成员，单成员不付。
- DP 成本：collect 38%、DP 55%；每位置约 170 ns，两笔重复距离探测占
  27%，只能减不能删（并缓存/预取实测为负）。二进制语料反过来 collect
  55–60%，中间档的瓶颈在收集预算。

**压缩性能契约（动解析器之前先读）**

- **比率是契约**：任何提速必须让标准语料（text / mixed / xml / sparse +
  random）的 packed 字节不变或变小。
- **优先字节相同的快路径**，而不是启发式。
- **先测再优化**：`mtprobe` / `ratiocheck` 是回归闸门；`ratiocheck` 打印 packed
  流 FNV 指纹，证明「字节相同」而不只是「大小相同」。
- **发射块策略只有一个 owner**：`EMITTED_BLOCK_SIZE` + `find_block_end_adaptive`
  在 `codec/lzss_huff/encoder/parse/block.rs`。
- **`-mt` 低步数搜索是已接受的取舍**（ratio 换速度），不是待修的 bug。

**已否决方向（实测为负或结构不可行，别重试）**

| #  | 方向                                                  | 判决                                                                                                                                                                                                                        |
| -- | ----------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 07 | 字面量密集块跳过重定价                                | 否决：闸门只在解析本来就很便宜处触发，却改变了 DLL 字节                                                                                                                                                                     |
| 10 | 2–3 字节短匹配                                        | 否决：短匹配槽码长依赖频率 bootstrap，两遍定价无法安全复现，各变体都掉比率                                                                                                                                                  |
| 14 | 两制近存（近带 L3 驻留 + 远树重插）                   | 实测为负（seq −75%、mt8 −98%），废弃                                                                                                                                                                                        |
| 06 | 成员级 solid MT                                       | 结构不可行（无法跨成员并行共享窗口）；chunk 级 MT 已落地                                                                                                                                                                    |
| 09 | BT4 字节级流水                                        | 已到顶（首步 value-carry −3.6% 即全量）；再降步数只剩显式取舍项                                                                                                                                                             |
| 13 | 远带候选预算（原 `RAR_RS_FAR_BAND`）                  | 仅 seq opt-in 有效（−9% @ +0.22pp），非 mt8 解药；已删除，不留开关                                                                                                                                                          |
| 15 | 行索引替 BT4 / 砍步数预算 / 砍近窗（都是给 seq 提速） | 否决：`RowIndex` 单测全位置 collect 在 depth ≥ 16 时比树慢（437–904 vs 166–362 ns/位置）；`MAX_PARSE_STEPS_PER_POSITION` 12→4 在 `ntoskrnl` 上时间与比率都不动；近窗 w4/w2/w1 掉 0.6–1.6pp 且 `mixed` 更慢。数字见 issue 15 |

**已落地（别再重新论证）**

- 01 matchless-block DP 快路径（字节相同）、02 collector fast-mode
  门（`longest==0`，阈值 256）、03 delta 候选通道 + 采样预门、05 流式路径 auto
  delta/x86、08 持久树跨 chunk 增长的损坏修复。
- 04 窗口级不可压缩跳过：`RAR_RS_SKIP_PCT`（默认 99）跳过纯字面量块；随机 64 MiB
  `-s -m3` 6022 ms（mt8）/3131 ms（mt1）→ 585/1032 ms，32 MiB 4584 → 653 ms，39
  MiB 混合 2772 → 517 ms，真实语料字节不变。防「随机 + 拷贝」膨胀靠
  `member_has_repeats` 与 `chunk_repeats_history` 双闸。
- 11 BT4 首步 value-carry（−3.6%）、12 MT 近窗对齐（已被 13 取代）、13
  远带预算仅 seq opt-in（−9% @ +0.22pp，已删）。
- 09
  结构锁定：`HASH_BITS`/dict-log/提交阈值/近远带宽四个旋钮已验证弹回；两级近邻
  finder `RAR_RS_HASH4`/`RAR_RS_CHAIN` 更慢；`RAR_RS_CUT` 给出 cut16 44.76%/−12%
  步、cut8 45.40%/−37% 步；边际步成本 23.5 ns，2/4/8 通道交错不降反升。
- 15 中间档梯度光滑（m1 54.40%/747 ms、cut4 48.87%/3472 ms、cut8 47.82%/4575
  ms、m2 46.87%/6621 ms），但**不做公开 `-m1.5`**，留测量开关
  `RAR_RS_SEQ_PRICE_TIER=<cut>`。
- 16 哈希链走查预取（提前载入下一候选，RAR4 `-m5` −26%、RAR5 `-m5` −18%，solid
  持平）、17 MT DP 块顺延价格表（text l3 −0.51pp、30 MB 文本 −0.6~0.8pp）。
- 18 RAR5 解码热路径（移位寄存器、单装载表、分块 memmove；`ntoskrnl` m5 提取 47
  → 60 MB/s）、19 符号流两笔结构账（`decode_bench` 总体 +9%、m5 −17%、text
  −15%）、20 `next_symbol` 不外联（+6~7%，asm 判据见 PITFALLS 第 ⑧ 条）、21
  `copy_match` 重叠倍增（13 MB 全零 −56%、`abcd` 重复 −25%；真实重叠仅 0.26%）。
- 22 创建侧 DP 两笔账（−4.5~−8.9%，20 组归档 sha256 全等）、23
  槽步进定价融合（DP 阶段 −9.4%/−9.6%，端到端 wordtext m3 −8%、xml
  −6.4%、dll-like −6.3%）。
- 24 并行校验/解压：8 个 System32 DLL、87 MB、`-m3`，`t` 327 → 205 ms（官方 317
  ms），`x` 384 → 306 ms（官方 343 ms）；内存门槛按「RAR5 预读 packed + 解码缓冲
  ≤512 MiB」节流（`live_workers_for`），4×90 MB `t` 553–611 ms，8×90 MB 只够 3
  路 1245 ms。
- 25 固实档滤波（−8.5%；`add_bytes` 不跑，只有文件路径试；RAR7 固实压缩本身 mt8
  1.73 s / mt1 7.74 s，分段并行是后续项）、26 跳过无滑动 desc 复核（collectbench
  4604 → 3502 ms，−24%，ratio 不变）。

**解压基线**：`decode_bench` 自建语料纯解码落后官方 1.9–3.7x；21.33 MiB 真实档
`t` 96.9/44.3 ms 对官方 112.3/51.7 ms（我们更快），`x` 修落盘后 107.9/55.2
ms。当前本机（第 1–24 项落地后）text 315 / mixed 336 / code-ish 266 MB/s，总体约
300 MB/s。

### 功能缺口（按需，不阻塞发布；2 项均已实现 `[x]`，结论留档）

- [x] **RAR4 solid 归档
      MT**：成员级并行不需要跨成员共享窗口——真正共享的是*进入成员之前*的链状态，而每个候选（plain
      LZ / 逐个 `-mc` 过滤 / PPMd
      试压）对它都只读，所以候选之间可以并行、胜负仍按串行顺序裁决，字节不变（2026-10-27
      已实现，`search_solid_member_parallel`，契约
      `solid_search_parallel_matches_serial`）。30 MB 文本 solid m5：23.2 s →
      14–17 s（16 核）；剩下的差距在 match finder 本身（官方 1.0
      s），不是并行度。
- [x] **无恢复记录时的重建改为原样搬块**（2026-11-17）：`rar r` 在既无 `.rev`
      也无内联记录时，先前是「逐成员解压、再以 STORE 重新加入」，528,797 B
      的归档重建出 665,288
      B，成员的时间戳和属性也一并丢掉。现在先**解码验证**每个成员（模块原有承诺，不信任仅头部
      CRC 正确的块），通过后**原样拷贝该成员的头+数据块**：RAR5
      文件块是连续跨度且不存绝对偏移，所以搬块无需任何修正。实测同一归档重建为
      **528,663 B**（官方
      528,789），成员时间戳逐字节保留。带坏头的归档、以及任何无法用「重新打开并逐成员解码」验证的产物，一律退回到解码+STORE
      路径（宁可变慢也不能搬错）；legacy 源仍走 STORE（`unp_ver` 20
      的既有理由）。测试
      `archive::reconstruct::tests::rebuild_keeps_the_members_compression`。

### 有意不做（设计决定，别当缺口修）

- **分卷 `partNN` 宽度不追官方的输入大小估算**（2026-12-22 逆向
  `Rar723.exe` `sub_14007D298`）：官方用
  `digits(8 * estimate / 7 / effective_volume_size + 1)` 提前估算，成员按
  `unpacked_size + 3 * UTF-16 名字码元 + 32` 累加，`-v` 取最小、`-rr` 再扣
  记录预留，所以 `-m0 -v100k` 下 `"d.bin"` 806352 B 是 `part1`、806353 B
  就是 `part01`（实际只有 8 卷），压缩后 4 卷也可能叫 `part01`。我们先把卷写
  到临时文件，close 时按最终实际卷数 `nd` 取 `digits(nd)`，只补必要宽度
  （4 卷 `part1..part4`，12 卷 `part01..part12`）；这是有意保留的差异，不复制
  官方的保守估算 magic。取证细节与公式在 `docs/PITFALLS.md`「有意不追平官方」。
- **v15 块级 MT**：RAR1.5 成员是单一连续自适应流（表逐 token
  演化），成员内没有可分块独立解码的边界，切块会改变甚至破坏码流——与 PPMd
  同属结构不可行。v20 已做块级 MT（`encode_member_blocks`，每块 fresh
  `ParseState` + 按序写位流，字节一致），v29 早有块级 + 候选级 MT。
- **PPMd 块级
  MT**：单自适应模型，切块会改变输出（结构上不可行）；成员级并行已有。
- **RAR13 非 solid 成员级 batch**：成本低但价值最低（DOS 时代格式）。
- **把容器族 / recovery 做成编译期 feature**：不把 legacy 族（`codec/legacy` +
  `format/{rar13,rar4}`，21,000 行 ≈ 29%）或 recovery（`.rev`/RR，7,037 行 ≈
  10%）做成可选 feature。它们是产品范围本身——默认必须开启，feature 化对本仓库的
  CI、本地构建与发布产物**零收益**；代价是 50–90 处新 `#[cfg]`、CI clippy
  矩阵翻倍。真需要「只读 RAR5」的消费者应该用裁剪的 fork。（同类先例：ADR 0007
  删掉 `raw` feature。）

### 暂缓（等决策，不自行推进）

无。

## 已完成

已发布 `0.15.1`–`0.22.1`（GitHub Releases、crates.io、npm
`@yjdyamv/rar-rs`、docs.rs 三个 crate 同步）；发布链路在 `v0.16.1`
端到端验证。流水线、Trusted Publishing 与 npm 单包决策见
[`docs/ci.md`](docs/ci.md)，语料与 `SA_REQUIRE_WINRAR` 见
[`docs/testing.md`](docs/testing.md)。

## 开放议题

`docs/issues/<feature>/` 只留**未关闭**议题；关闭时判决并入本文件或
[`docs/PITFALLS.md`](docs/PITFALLS.md)，并删掉文件。

无。上一轮关闭的「老容器族大文件流式 STORE 的校验和竞态」结论并入上面
「现状」与 [`docs/PITFALLS.md`](docs/PITFALLS.md) 的单遍读取契约，文件已删除。

## 一致拒绝（别"修"）

共同规则与实现坑见
[`docs/PITFALLS.md`](docs/PITFALLS.md)「有意不追平官方」与「恢复与编辑」；这里只留判决：

- **分卷 append /
  删除**：官方拒绝（`Cannot modify volume`），我们整集重打包，保留原卷大小、编号、固实、注释、逐卷
  RR 与 `.rev`；已有档的 `-v` 被忽略。测试 `multivolume_delete_*`。
- **分卷 `-rr` /
  `rar rr <set>`**：创建时每卷各带记录；编辑已带记录的卷集按原强度逐卷重建（含
  `.rev`）。官方对自建卷集一律拒绝，我们支持。测试 `multivolume_rr_*`。
- **PROTECT_HEAD（RAR 2.5）**：就地编辑/追加/重打包，按原强度重建为 NEWSUB
  `Protect+`。
- **`-rv<N>`**：按请求如数生成（`-rv9` 出 9 个
  `.rev`），总量逐字节一致；历史上截断到数据卷数的 `.min(nd)` 已删。
- **恢复能力不足**：打印缺卷/恢复卷数并退 2，官方静默退 0。

### 已对齐（留存结论，防回归）

- **缺卷集**：严格 `t`/`x`/`p` 按缺卷拒绝、退 6；缺卷的 `p`
  流出在场卷的前缀（`-hp` 按整块截到 16 的倍数），`l` 退 0。`d`/`a` 退 4
  `Cannot modify volume`；`ch`/`rr`/`cw` 只改被给到的那一卷、退
  0。用 `part1` 以外的卷 `l`/`v` 缺卷集时按官方扫描从被点名卷起的在场后缀，
  列那一卷自己的成员（`part3`/`set.r01`；RAR5、RAR4、RAR 1.3/1.4 一致）。
  实现与逐条坑见 [`PITFALLS.md`](docs/PITFALLS.md)「恢复与编辑」，
  回归 `listing_a_volume_after_a_hole_lists_that_volumes_members`。
- **`lb` 与分卷成员**：跨卷成员在首卷和每个后续卷各打印一次，官方 4.20/6.23/7.30
  同；`lb` 也接受套系基名（官方要求 `part1`，退 10），是有意宽松。测试
  `cli_bare_list_prints_split_member_on_every_volume`、`cli_behavior::volume_base_name::base_name_addresses_the_set_like_the_first_part`。
- **`u`/`f` 成员顺序**：单卷 RAR5 就地替换被刷新成员（solid
  链就地重压）；多卷、链接重定向、`-ver`、目录成员、重名回退「删旧+追加」。同一源
  文件既是显式参数又在目录参数内时按官方 `-o+` 覆盖语义移到最后一次出现的位置；
  `-ds` 关掉更新时的文件扩展名排序但目录条目仍排在最后、深度降序。测试
  `cli_update_keeps_refreshed_member_in_place`、`cli_update_solid_refresh_keeps_member_in_place`、`editor_replaces_a_member_in_place`、`editor_replaces_a_solid_member_in_place`、`duplicate_explicit_and_directory_member_keeps_the_last_position`。
- **`-oh` 硬链接声明大小**：redirect
  成员写目标文件大小（`LinkRedirect.size`），与官方 `lt` 逐字段一致；`-ol`
  符号链接元数据也逐字段一致。
- **SFX 产物**：`rar s` 写 `<base>.exe`（3.93–7.30 同）；无 `-y` 不覆盖已有
  exe，`s-` 先校验合法主头再剥离，并识别 7 字节 RAR4 签名。测试
  `cli_sfx_roundtrip_with_module`、`cli_sfx_strip_rejects_non_archive`、`cli_sfx_asks_before_replacing_an_existing_exe`、`cli_sfx_roundtrip_rar4`。
- **文件头编码与 WinRAR 版本无关**：固定 mtime 下 RAR5 `-m0` 与 6.23/7.30 的
  sha256 相同；RAR4 文件头 4.20 与 6.23 逐字节相同。
- **RAR4 奇数秒 EXTTIME**：按容器 `unp_ver` 决定，`-ma4` 写 2 字节
  `PRESENT|ADD_SECOND` 与官方 4.20/6.23 逐字节相同；`-ma2`/`-ma15` 不写以保
  RAR/UnRAR 2.90 可读。见 [`PITFALLS.md`](docs/PITFALLS.md)「RAR4 读取」。

## 发布清单（改版本号时逐项过）

1. 五处版本一致：`crates/rar`、`crates/rar-cli`、`crates/rar-napi` 的
   `[package] version`，`crates/rar-napi/package.json`，根 `Cargo.toml` 的
   `[workspace.dependencies] rar-rs`。
2. 刷新 `Cargo.lock` 与 `fuzz/Cargo.lock`（两个 CI 检查都带
   `--locked`）。只改版本号时不要整个 `cargo update` fuzz
   工作区——那会顺带升级一堆依赖，把 `fuzz/Cargo.lock` 里 `rar-rs` 那一行的
   version 改掉就够了。
3. 本地跑测试闸门：`SA_REQUIRE_WINRAR=1 cargo test --workspace --all-features`（CI
   只跑 smoke；不设这个变量时依赖官方工具的语料套件会静默跳过）。
4. 确认三个 crate 目录里的 `LICENSE` / `NOTICE` / `THIRD_PARTY_LICENSES.md` /
   `LICENSES/`
   与根目录逐字节相同（`bash scripts/ci/checks/check-crate-licenses.sh`）：`cargo package`
   看不到根目录，缺副本就会发出一份没正文的许可声明。
5. 打 tag `vX.Y.Z`（Release job 校验它等于 `crates/rar-napi` 的 Cargo.toml 与
   package.json）。
6. **发 crates.io / npm 都不用手工**：tag 推上去后 `release` 发 GitHub
   资产，紧接着 `publish` job 用 Trusted Publishing 换临时 token 跑
   `scripts/ci/release/publish-crates.sh`（依赖顺序、轮询稀疏索引、已存在版本跳过），`publish-npm`
   job 并行走 `scripts/ci/release/publish-npm.sh`（单包，全部平台二进制在一个
   tarball 里）。只有**新名字首次**仍需手工/token：crates.io 要求 crate
   先存在才能挂可信发布者（token 需 `publish-new`）；npm 同理，`@yjdyamv/rar-rs`
   首发已手工完成，之后可挂 Trusted Publisher 去掉 `NPM_TOKEN`。发布失败只需重跑
   `workflow_dispatch` 带同一个 `release_tag`：已发出的版本会被跳过。
7. 发布后复核：`cargo install rar-cli --locked`
   能装能跑、`https://docs.rs/{rar-rs,rar-cli,rar-rs-napi}/X.Y.Z/<crate_with_underscores>/`
   三条 200（`/status.json` 一律
   404，别拿它当判据）；`npm view @yjdyamv/rar-rs version` 与
   `npm i @yjdyamv/rar-rs` 后 `require('@yjdyamv/rar-rs')` 能加载。
8. 刷新本文件与各实现性文档的 `最后核对` 锚点（清单见
   [`docs/README.md`](docs/README.md)）。
