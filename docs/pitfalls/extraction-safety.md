# 提取与安全

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **固实链里的滤波记录是成员内坐标**：解码器在 `apply_complete_filters` 用
  `block_start - member_start` 换算，因此同一链里可以有任意多个滤波成员，
  分块与跨卷都不影响；编码端只能在写数据前决策（共享 `EncoderState` 不能回滚），
  所以 `solid_filter_specs` 必须先探测后编码，且 `-mc` 策略要在探测前生效。
  `add_bytes` 走 `add_bytes_rar5`，不试滤波——只有文件路径（`add_file_rar5`）
  才有滤波；要体积对比必须用文件路径或 CLI。契约
  `rar5_solid_filters::solid_archive_filters_are_applied_and_roundtrip`。

- **固实链里的空成员没有自己的块**：`decode_until(target)` 的循环条件是
  `while current_pos < target`，0 字节成员一次都不进循环，于是上一成员的
  `block_mode`（可能是 `Ppmd`）被 `finish_member` 继续吃，报
  `PPMd member has trailing data`——只在我们自己写的 `-ma4 -s`
  链上（可压成员后紧跟空文件） 复现；同一档官方 `Rar.exe t` / `UnRAR.exe x` 都是
  `All OK`。官方给空成员写的是 2 字节尾巴（`fe 80`，所在成员头 bit0=1 表示
  PPMd）且自己从不读它，我们写的是 15
  字节自造块，同样不读。修法：`decode_member` / `decode_member_streaming_to` 在
  `output_size == 0` 时直接返回并置 `in_lz_block = false`，**不要**改成
  `read_tables()`——那样反而读不动官方那 2 字节尾巴，会报
  `RAR 2.9 bitstream is truncated`。契约
  `rar4_create::create_rar4_solid_empty_member_keeps_the_chain_readable`。

- **解压写不进去是 create 错（9），不是 I/O 错（6）**：目标目录拒绝写入时，
  旧代码把 `create_dir_all`/`canonicalize`/`create_new` 探针/`create_temp`
  的错误 原样冒成 `RarError::Io`，CLI 打 `I/O error: 拒绝访问。 (os error 5)` 退
  6；官方打 `Cannot create <成员>` + 原因退 9。这四处现在都包成
  `RarError::create(dest_path, …)`， 消息里带成员名。别顺手把它做成"任意
  `PermissionDenied` 都算 9"：打开归档被拒是 6 （`open_denied`
  那条），两类错误的差别是"读不到归档"与"写不进目标"。

- **成员路径上的链接一律换成真目录/真文件，绝不穿过去写**：官方 7.30 解
  `sub/c.txt` 到目标目录时，若 `sub` 是
  junction/symlink（指向目标外或目标内都一样），
  它删掉链接、建真目录、文件落在目标里；我们原先对"指向外"的那种直接
  `security: entry ... resolves outside the destination directory` 退
  2、整轮中止， 对"指向内"的则穿过链接写进链接目标——两条都与官方不一致。现在
  `dest::replace_linked_ancestors` 在包含性检查之前把父链上的目录链接换成真目录
  （Windows 用 `FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT`
  判目录链接， **不能**用 `is_dir()`——reparse
  位会压过目录位，`symlink_metadata().is_dir()` 对它 返回 false；再用
  `fs::read_link` 成功与否排除云客户端那种"目录形状但不是链接"的 reparse
  点，否则会把用户的同步目录删掉），目录成员也走
  `members::materialize_directory`
  的同一条替换。硬链接是反向差异：官方会**穿过硬
  链接**改到外部原件，我们按"替换"处理，外部原件不动——这条保留，因为我们更安全。
  契约
  `crates/rar-cli/tests/cli_behavior/parity_extended/filesystem.rs::extracting_through_a_directory_junction_replaces_the_link`。

- **链接目标按文件系统的方式解析，不只做字面抵消**：目标里的 `..` 只能向上穿过已经存在的真目录；名字不存在、是普通文件或本身是链接时一律拒绝（后续成员还可能把它变成链接）。所以 `a -> ..` 之后 `a/../x` 会被拒绝，而不是按字面把 `a/..` 抵消。硬链接到 symlink 等于同一个 symlink 换个名字，目标要从新位置解析；file copy 则从源位置解析。目标里的链接已经存在时也照样跟随，这样输出目录里原有的外链不会被新成员借道。`safe_paths=false` / `-ola` 仍然完全关闭这项检查。契约 `crates/rar/tests/edit.rs::hard_link_to_a_symlink_is_checked_where_it_lands`、`crates/rar/tests/edit.rs::redirects_through_existing_links_are_checked_where_they_point`、`crates/rar/tests/edit.rs::file_copy_of_an_escaping_link_is_refused`。

- **不安全链接目标只跳过该链接、不中止整轮**（记进
  `ExtractionReport::refused`，与 `-o-` 的 `skipped` 分开，exit 1）；
  链接目标的校验在删除既有目标**之前**。
- **`-ap` 的前缀按官方归一，别把原名直接拼上去**：官方把 `-ap..\esc\` 存成
  `..\esc\a.txt`、`-apC:\win\` 存成 `C_\win\a.txt`（`:` 变 `_`），分隔符统一成
  `\`、首尾与重复分隔符去掉；`..` 保留（解压侧夹紧）。我们原先直接
  `format!("{prefix}/{name}")`，于是存出 `..\esc\\a.txt`、`C:\win\\a.txt` 这种
  只有本平台能寻址的名字（Linux 上解会造出带冒号的目录）。归一在
  `crates/rar-cli/src/cli/name_policy/names.rs::normalize_path_prefix`，契约
  `archive_path_prefix_is_normalized_like_official`。
- **Windows 保留/歧义成员名改成可用名字**，不是拒绝：`:` → `_`，组件最后一字节是
  `.`/空格 → `_`，组件整体等于保留设备名 → 前加 `_`，带扩展名的
  `aux.txt`/`NUL.log`
  不动。`-oni`（`ExtractOptions::allow_incompatible_names`）跳过设备名前缀，但
  `:` 与尾部点/空格仍归一（我们选不丢名字的安全处理）。 空名与 NUL 仍拒。**`..`
  与开头的分隔符不是拒绝而是"夹紧"**：官方解 `/abs/a.txt` 落
  `abs/a.txt`、`../../a.txt` 落 `a.txt`、`sub/../a.txt` 落 `a.txt`（`..`
  弹掉上一级，在根上直接丢），我们原先整轮
  `security: … contains a '..' traversal component` 退 2、一个文件都不出——官方
  用 `-ap..\` 造的归档我们根本解不出来。现在 `sanitize_archive_path_corrected`
  同样夹紧（弹栈实现，永远不会越过根），空路径仍拒。官方的
  `WARNING: Attempting to correct the invalid ... name` 走 stderr 且 `-idq`
  不抑制，由 `ExtractionReport::corrected` 携带。
- **目的地类型冲突两个方向都要成功**：文件压同名空目录 → 删空目录再装；
  目录压同名文件 → 删文件再建；**非空目录**才报 `Cannot create` + exit
  9（`ErrorCode::Create`）。安装失败一律清掉暂存文件。Windows 上有三处
  `ACCESS_DENIED` 会冒充"别的原因"，都得单独处理：`create_new`
  撞**已存在的目录** 报 5 而不是 `AlreadyExists`（`materialize_member_file`
  的探测因此要先
  `!dest_path.is_dir()`，否则模型冲突路径根本走不到安装那步）；`ReplaceFileW`
  不肯盖**只读**文件（POSIX `rename` 可以），覆盖前要先 `clear_readonly`——只在
  Windows 做，Unix 上 `rename` 本来就能盖，而写只读**归档**必须仍然报错（官方
  `rar a` 就是 9）；成员父路径被只读文件占住时 `create_dir_all` 报 183，要按
  `RarError::create` 报 exit 9，落成 `I/O error` + 2 就和官方不一致。契约
  `extract_type_mismatch::{an_empty_directory_is_replaced_by_the_file, a_read_only_destination_is_overwritten, a_read_only_file_blocking_a_parent_directory_is_a_create_error}`。
- **先校验后建目录**：路径包含性校验必须在 `create_dir_all` 之前。
- **重定向成员重复抽取要先删既有非目录目标**（普通成员走原子替换，两者行为要一致），
  目录挡路则明确拒绝。
- **`-or` 优先于询问**：同设时不询问、直接编号改名，且编号只从**原文件名**取一次
  （否则会写出 `a(1)(2).txt`）。
- **有界内存**：成员从不整块进内存（分块大小与峰值见
  [`ARCHITECTURE.md`](../ARCHITECTURE.md)「设计不变量」）；legacy 大成员（≥64 MiB）
  与压缩成员同样走 spill。
- **`-limm` 限制的是解码字典分配，不是进程 RSS**：官方 7.30
  只对需要字典的压缩成员检查，STORE 成员即使头里写 128 KiB 也不触发，目录不触发；
  字典等于上限允许（`>` 才拒）；`current` 报成员声明的字典字节（RAR5
  `128 KiB<<log` / RAR7 直接字节 / legacy `64 KiB<<bits`），不是总内存。
  超限退出 15，stderr 是 `\r\nMemory usage limit exceeded. Allowed <limit> bytes,
  current <dict> bytes.`（无尾换行），stdout 打 `Program aborted`；`-idq`
  只保留 stderr、`-inul` 全静默；列表命令接受但忽略。实现走
  `ReadLimits::max_memory_bytes` + `check_member_limits`（串行/并行/验证共用），
  回归 `cli_limm_matches_winrar_memory_limit`。**别把它并进
  `max_dict_size`**：后者是 `-mdx` 的 4 GiB 字典上限（退出 8），两者消息和语义都不同。
  `-limm` 与 `-limd` 可同时给：两者各自生效，但任一先触发即中止，只打印一条诊断；
  同一压缩成员两者都会超限时内存检查先于落盘计费，所以报内存错误（官方 7.30
  同）。
- **`-mcde+` 按 64 KiB 块二选一**，记录**不相交**（重叠记录会被官方 UnRAR 拒）；
  缓冲与流式两条路径都如此。
- **KDF strength 上限 2²⁴ 是 DoS 护栏，不是待补功能**：ENCR 头/记录里的
  `strength` 是来自不信任归档的 1 字节；`derive_keys` 要跑 `2^strength` 次
  HMAC，所以解析处 把它封顶在
  `MAX_KDF_COUNT_LOG = 24`（`crypto/rar5.rs`，头加密与成员加密两处解析
  都查），超过直接 `Err`——否则恶意档写 255 能触发天量迭代拖死进程。写侧默认
  2¹⁵；WinRAR 控制台没有抬升迭代的开关，没有已知实现产出 >24 的档，所以正常归档
  不会撞到它。读写两侧现在各有一个旋钮：写侧 `CreateOptions::kdf_strength`
  （`WriterOptions::kdf_strength`，默认 15，`0..=24`，超过在
  `validate_combinations` 就拒），读侧 `ExtractOptions::max_kdf_strength`（默认
  24＝格式上限，只能往小调，
  用于批量处理不信任归档）。读侧的三个入口都要查，漏一个就等于没封顶：成员 ENCR
  记录（`payload::read_packed`）、"STM" 服务记录（`read_streams_with`）、 归档级
  ENCR 头（`headers::derive_header_key` 走 `CatalogBuilder`，因为那一处是
  在扫描期就派生密钥，`ExtractOptions` 还没机会生效；`ArchiveReader::open_with`
  因此 经 `RarArchive::open_capped` 在扫描前把上限装进 `read_ctx`）。

- **随机数只有一处来源，且不用于文件名**：盐与 IV 全部来自 `rand::fill`
  （`ThreadRng`，ChaCha12，OS 播种，`rand 0.10` 文档明确它是密码学安全的），共 6
  处： `crypto/rar5.rs`（成员 salt+IV）、`archive/session/services.rs` 与
  `archive/session/write.rs`、 `archive/mod.rs`（头加密
  IV）、`format/rar4/write/encode.rs`、`format/rar4/comment.rs` （RAR29/注释 8
  字节盐）。两个容易改错的地方：暂存文件名是**计数器 + `create_new`**
  （`.name.N.tmp`，O_EXCL），可预测是有意的——预置同名文件/链接只会让调用失败并进位，
  换成随机名反而不利于崩溃后找回；恢复记录的 8 字节 nonce 也是**故意确定**的
  （`crc64` of 首个 parity 分片，`recovery/inline/rar5/encode.rs` 两处），官方用
  `CryptGenRandom` 但 repair 会忽略该字段，写随机值只会让 `-rr` 输出不可复现。
  另外 `ThreadRng` 文档说明"fork 后不会自动重播种"：本库不在 `fork`
  后继续用同一个 `ThreadRng`（没有 fork 的服务端用法），若将来引入必须显式
  `reseed`。 历史档的 `rar15/20/30`
  加密按格式就是弱算法，只能读，不能用来写新档。

- **缺卷不是损坏，别用"容错扫描"兜底**：分卷集少了一卷时，块级扫描在
  "数据延续到下一卷"处停下，容错（salvage）扫描会把该成员丢掉，于是目录为空——
  修之前 `t` 因此退出 10 且不打任何消息、`x` 直接退出
  0（看起来成功），这在脚本里 等于把坏集当完好。官方 6.23/7.30 对"给了
  `part1`、少一卷"一律：`t`/`x`/`p` 退出 6，打
  `Cannot find volume <缺失的那一卷>` 与 `<成员> - checksum error`；`l` 照常
  列出在场卷里能读到的成员、退出 0；`a`/`d` 退出 4 `Cannot modify volume`。所以
  "缺卷"要在**严格**打开时就拒绝（`ops::open_reader` 走 `bad_archive_error`，
  用结构化的 `RarError::MissingVolume` / `error.missing_volume_member()`
  认错），而 `l`/`p` 仍走容错目录（前者要
  列出、后者要流出一段再报）。缺失卷名取**最后一个在场卷**的下一个（`discover_volumes`
  遇洞即停，丢最后一卷时它仍返回全部在场卷），用第一个会报成 `part2`。 `p`
  不能只靠容错**目录**：快速目录（QO）里每个成员只有一段"整段数据都在第 0 卷" 的
  chunk，缺卷时第一个 chunk 就短读，一个字节也流不出来。缺卷的 `p` 必须用
  `open_reader_for_print` 已经打开的容错
  reader（`ReadOptions::allow_truncated(true)`），它的目录发布了截断成员、保留的是每卷真实的
  chunk，`read_packed` 因此能读完在场卷的字节，再由 成员 CRC 报短缺（RAR4
  `SplitMerge::finish` / RAR5 `rebuild_catalog_capped` 都在
  容错扫描里发布该成员）。"缺卷"只能由**严格打开失败的原因**（结构化的
  `RarError::MissingVolume` /
  `error.missing_volume_member()`）判定，不能只看"最后一个在场卷之后没有文件"
  ——完整的卷集最后一段之后同样没有文件，早先按文件名推断的写法让每个完整卷集的
  `p part1` 都流出全部字节后退 6 并打一行不存在的卷（回归：
  `crates/rar-cli/tests/cli_behavior/parity_extended/volumes.rs::printing_a_complete_volume_set_succeeds`）。
  头部加密（`-hp`）的成员是**一条**跨卷的 AES-CBC 密文流，缺卷时在场卷的字节数
  未必是 16 的倍数，而 `read_packed` 把整段收齐后一次 `decrypt_data`
  会因此直接拒绝
  （`ciphertext length … is not a multiple of 16`）。允许截断时（读侧的
  `ReadOptions::allow_truncated`，落盘抽取的
  `ExtractOptions::keep_broken`，缺卷的 `p` 走前者）先按 16
  字节向下取整再解密：完整块都能解出，缺的那半块本就没法解。 这样 `-hp` 缺卷的
  `p` 与官方逐字节相同（同一 fixture 204 368 B），不再需要把解密
  改造成跨卷流式。
  列表的卷号标签**不能**用"磁盘上找到几卷"来判：`discover_volumes` 遇洞即停，
  缺中间卷时 `part1` 只发现洞前的 prefix，于是 `Details:` 丢
  `, volume`、表尾卷号列为空，而官方照旧标（6.23 实测
  `Details: RAR 4, volume` + `volume 1`）。判据是容器自己的位
  （`ReadState::volume_set`，RAR4 `MHD_VOLUME` / RAR5
  `ARCHIVE_FLAG_VOLUME`）加上
  被给到的那一卷的**文件名号**（`ops::volume_number_from_name`，`part4` → 4、
  旧编号 `set.r00` → 2）——位置法在缺洞后就不准了。RAR 1.3/1.4 表头照官方
  保留 `, volume`、但表尾卷号列留空；RAR 1.5–4.x（新旧编号都一样）表尾打印
  `volume N`。用洞后的卷名打开时（`l part3` / `l set.r01`）官方扫描
  **从被点名的那卷开始的在场后缀**，列的是那一卷自己的成员而不是 `part1`
  的；`discover_volumes` 因此保留洞前 prefix（被点名卷在 prefix 内）或返回
  从被点名卷起的后缀，被点名的卷文件不存在时只返回该路径本身、让打开失败，
  不静默退回前面某卷（回归：`listing_a_volume_after_a_hole_lists_that_volumes_members`）。
  分卷扫描的 `finish` 也要分严格/容错：严格扫描把仍挂起的成员报成
  `split member … is missing its final volume`，容错扫描则把这个截断成员**发布**进目录；
  洞后第一段是无头延续时，容错扫描同样发布它并置
  `EntryMetadata::leading_chunk_missing`（公开读作 `starts_in_earlier_volume()`），
  `l`/`v` 据此把该片段排除在起始成员合计外并显示 `<--`/`<->` 箭头。RAR5、RAR4
  与 RAR 1.3/1.4 的容错扫描都这样做（RAR13 只做缺卷边界的残片发布、不重同步
  坏头）——官方 `l` 正是照成员头里的名字与大小列出一行、退 0，而 `t`/`x` 在 CLI
  层因缺卷拒绝（7.30 实测）。 `ch`/`rr`/`cw`
  在缺卷集上是**单卷**操作，不是集级重打包：官方 6.23/7.30 实测
  `ch -rr`、`ch -z` 只改被给到的那一卷、退 0 打 `Done`，`cw` 照常读出注释。为此
  `ch` 有两条旁路（`crates/rar-cli/src/bin/rar/edit.rs` 的 `recovery_only` /
  `comment_only`）：RAR5 的注释由 `crates/rar/src/format/rar5/splice.rs` 把
  `CMT` 块 插在**主头之后**（放到 ENDARC 之前官方读不到：`cw` 会说
  `Comment is not present`）， 并给 locator 的 QO/RR 偏移加同样的位移——QO
  记录里的成员偏移是相对记录自身的 （`open.rs` 的
  `qo_abs.checked_sub(rel)`），所以整段平移后不用重算；RAR4 复用
  `apply_multivolume_edits`，但要传
  `rescan = false`：它在提交后会重扫整集，缺卷时
  正是那一步报错（此时卷已经写完了）。**最容易踩的坑**：容错打开的
  `volume_paths` 遇洞即停，只有洞之前的卷，而这个列表同时被 `stale_volume_paths`
  当作"要保留的 文件"，于是洞之后的卷会被当成上一版留下的残卷**删掉**（实测
  `ch -z` 把 `part4`/ `part5` 连同数据一起删了，还写出一批
  `.rev`）。走单卷改写前必须用
  `crates/rar/src/fs/volume.rs::present_volume_paths`
  把列表换成"磁盘上真实存在的 每一卷"。

- **截断的归档要报告，不能报成功**：文件在成员数据中间断掉时，旧代码的
  `l`/`lt`/`lb` 与 `t` 一律退 0——目录只是归档的一个前缀，脚本无法区分"列完了"和
  "只列到断点"。官方 7.30 在 stderr 打 `Unexpected end of archive`（RAR4
  一次，RAR5 两次：扫描与最后一遍各报一次，末行不带换行）并退
  1。判据不能用"没看到 ENDARC"： 官方接受**正好在两个块之间结束**的文件（缺整块
  ENDARC 不报），只在"还应有字节却 没了"时报——所以 RAR5 记在 `scan_source`
  两处（头解析跑到 EOF：
  `stream_position() >= volume_len`；或声明的数据区越过文件末尾），RAR4 只记
  自包含成员的 `block.end() > volume_len`，汇总进
  `Rar4VolumeScan::truncated_tail`；尾部只剩半截块头（`truncated block header`，
  例如 ENDARC 被削掉 1–6 字节）**不是**截断，而是 `trailing_header_damaged`
  （见下）。RAR4 曾用
  `!saw_endarc`，那是错的：1.5/2.x 归档本来就不到 ENDARC（本仓库 `-ma15`/`-ma2`
  写出来也一样），整块 ENDARC 被削掉的文件也正好停在块边界，官方对两者都是静默退
  0——实测 `l`/`t` 曾对每个这种归档打 `Unexpected end of archive` 退 1。判据现在
  只看"还应有字节却没了"，两者都只认单一来源（分卷缺卷走 6 的那条路，裸 `-v` 会
  单独打开非末卷）。注意 RAR4 分片头在每卷重复整个成员的 pack 大小，所以越界检查
  必须跳过 `FHD_SPLIT_BEFORE`/`FHD_SPLIT_AFTER`
  的块，否则缺卷集会被误报。回归用例：
  `crates/rar-cli/tests/cli_behavior/parity_extended/damaged_archives.rs::listing_an_archive_that_ends_on_a_block_boundary_is_not_truncated`。
  RAR5 的 QO 目录还会让这个错误被 `ensure_complete_catalog` 吞掉（它要让 `-qo`
  坏头 归档仍能列出），所以错误路径先把 `catalog_truncated` 写进
  `ReadState`，CLI 再报； `t` 只在该成员全部校验通过时才打这条通知（有 CRC
  错时按 3 走）。判据不能顺手带上 "`pending` 为空"：solid
  成员的压缩数据越过单卷文件末尾也会留下 `pending`，而那正是 官方报 1
  的情形；真正要排除的是分卷集（`volume_paths().len() > 1`）与自带诊断的 截断
  service 块。回归用例：
  `crates/rar-cli/tests/cli_behavior/parity_extended/damaged_archives.rs::listing_a_truncated_archive_warns_instead_of_reporting_success`。
  读写两边的口径不同：`d`/`rn` 把截断归档改写成合法文件后**仍退
  1**（官方同样先报 `Unexpected end of archive`
  再删，空归档照样抹掉），所以编辑路径在 `apply` 之前取
  `ArchiveEditor::truncated_family()`、成功后经 `ops::report_truncated_notice`
  报一声 并退 1；而 `a`/`u`（以及 `f`/`m`）遇到截断归档我们**拒绝**（打开即
  2），官方则照旧 追加到断点之后、退
  1，结果仍是一份截断归档——这是有意保留的差异，写在 `docs/CLI.md`
  的退出码说明里。 解压侧也要报：`x`/`e`/`p` 原来只报截断的 service 块，所以"末
  4 字节被削"的归档能解出 正确内容、退 0，而官方打两句通知退 1——现在开档后同样调
  `ops::report_truncated_catalog`，`finish_read` 据此回 1（有成员失败时仍是
  3）。 RAR4 还有一处：声明的 packed 数据越过文件末尾时，`read_exact`
  原先直接包成 `RarError::Io`，CLI 打 `I/O error: failed to fill whole buffer`
  并退 2，官方是 `<成员> - checksum error` + `Unexpected end of archive` 退
  3；现在 `read.rs` 的 `packed_read_error(hdr)` 把 `UnexpectedEof` 换成
  `Format("RAR4: <名字>: packed payload is truncated")`（RAR 1.3 标签为
  `RAR 1.3:`），正好命中 CLI 已有的 `checksum_failure` 识别。末块/块头边角：
  - **RAR4 尾部半截块头**（剩 1–6 字节，或声明 `head_size` 越过 EOF，典型是削掉
    ENDARC 头 1–6 字节）是损坏头不是截断：`scan_volume` 遇 `truncated block
    header` 记 `Rar4VolumeScan::trailing_header_damaged` 并停止，不设
    `truncated_tail`；它经 `ReadState`/`ArchiveHealth::trailing_header_damaged`/
    `ArchiveReader::trailing_header_damaged()` 到 CLI，`report_damage` 打
    `\r\nCorrupt header is found`（末行无换行）并退 3，`ArchiveDiagnostics` 的
    `single_errors` 让 `t` 的 `Total errors` 计 1（不翻倍）。完整成员照常
    列出/校验/抽取，整块 ENDARC 被削掉仍静默退 0，成员数据被削仍走
    `Unexpected end of archive`。
  - **RAR 1.3/1.4 成员数据越过卷尾**：`parse_volume` 不再在 `open` 时拒绝，仍把
    条目发布进目录（官方无容错目录：`l` 静默退 0、列出成员）；`t`/`x`/`p` 解码
    时读到真实 EOF，经 `packed_read_error` 报成员 `checksum error` 退 3（该族不
    补 `Unexpected end of archive`，`t` 计 `Total errors: 1`）。CLI
    `checksum_failure`/`report_member_failures` 用 `RAR 1.3:` 标签区分，所以
    RAR4 的截断仍保留 `Unexpected end`。无加密 STORE 的截断读取会先把已读前缀
    交给 writer 再报错，因此 `p` 与 `x -kb` 能输出/保留可读前缀。
  - `p` 另有一条：成员字节完好但 service 块被截断时，`p` 原先照样输出、退 0，
    官方退 1；现在 `cmd_print` 也调 `ops::report_truncated_service`，
    `finish_read` 给出 1。
  回归用例同在 `crates/rar-cli/tests/cli_behavior/parity_extended/damaged_archives.rs`：
  `listing_a_truncated_archive_warns_instead_of_reporting_success`、
  `listing_a_truncated_solid_archive_warns`、
  `deleting_from_a_truncated_archive_warns_and_repairs_it`、
  `extracting_a_truncated_archive_reports_it`、
  `rar4_partial_trailing_header_is_reported_as_corrupt_header`、
  `rar13_member_data_past_volume_end_reports_checksum_error`；库侧
  `rar13_read::rar14_truncated_payload_lists_and_fails_decode`。方法论：把每种
  写法的归档按 1/8、1/4…n−4 等十个切点各试 `l`/`t`/`x`，两工具逐项对比退出码
  ——比盯单个样例容易发现问题。

- **`unrar` 不是 `rar` 的别名，报表要各接一遍**：两个二进制共用
  `ops`，但列表/解压 各自的入口函数是分开写的。`rar`
  侧补了"截断/损坏/校验失败"的报告后，`unrar` 仍在 静默（`l` 退 0）、把 ENDARC
  损坏报成截断（1）、把被截断的载荷报成
  `RAR format error … packed payload is truncated`（2）。现在
  `crates/rar-cli/src/bin/unrar.rs` 的
  `cmd_list`/`cmd_list_bare`/`cmd_list_technical` 都加
  `ops::report_truncated_catalog`，`extract_one` 复刻 `rar` 的错误映射（错密码
  11 + `Incorrect password for <成员>`，校验失败 3 +
  `<成员> - checksum error`（截断时再 加 `Unexpected end of archive`）+
  `Total errors: n`）。改动任何一个二进制的报告 路径，都要回 `unrar.rs`
  对照一遍。`p` 与 `x -so` 的 `ReadOptions` 必须带 `allow_truncated(true)` （CLI
  的 `stdout_read_options`）：读路径用它放开 "载荷超出卷尾"的早期报错
  （`payload.rs` 的 `allow_truncated`），否则解码器连一个字节都拿不到（曾出现
  `p` 退 3、stdout 空，而官方先写 30079 B 残件再报 3）。落盘抽取的对应选项仍是
  `ExtractOptions::keep_broken`。两条 stdout
  路径没有落盘文件，所以"残件"语义只会
  让字节到达消费者。诊断两行的先后也不同：官方 `Unexpected end of archive`
  在前，我们 `<成员> - checksum error` 在前（退出码一致）。
- **ENDARC 的 CRC 也要校验**：容错读（`read_block_tolerant`）对坏 CRC 返回
  `BlockMeta { damaged: true }` 而不报错，`scan_source` 的
  `BLOCK_TYPE_END_ARCHIVE` 分支只做了
  `let _ = EndOfArchiveHeader::from_raw(raw)?`，把 `damaged` 丢了——于是把 ENDARC
  的四个 CRC 字节之一翻掉，我们 `l`/`t`/`x` 全退 0、stderr 空，官方退 3 打
  `Corrupt header is found`。现在 ENDARC 分支记 `self.damaged` 与
  `end_damaged`， `ReadState` 多一个 `end_header_damaged`，`ops::report_damage`
  按官方字节输出：RAR5 只打一行
  `Corrupt header is found`（有成员或主头损坏时后面还有换行），RAR4 的 ENDARC
  损坏**不出声**、只把退出码变成 3（主头损坏才打
  `Main archive header is corrupt`）。判据陷阱：大块 STORE
  归档里同一个翻转常常先被 容错重扫接住、报成"归档被截断"退
  1——仍然非零，但不是官方的码；回归用例用 **小成员**（几 KB）才能走到 ENDARC
  那条路：
  `crates/rar-cli/tests/cli_behavior/parity_extended/damaged_archives.rs::listing_reports_a_corrupt_end_block`。
  仍存的差异（都只是措辞，退出码一致）：RAR5 主头本身坏掉（body
  解析失败）时我们打 一行 `CRC mismatch in block header: …` 退
  3，官方会继续列出成员并打
  `Corrupt header is found`、`Unexpected end of archive`、`Main archive header is corrupt`；
  `-hp -qo` 归档里翻 ENCR/QO 头区的字节（实测偏移 40）我们同样只打那一行，官方打
  `Corrupt header is found` + `Main archive header is corrupt`；翻成员头区（偏移
  60/80）我们先过 header 解密、报 `Main archive header is corrupt`
  /`a.txt - the file header is corrupt`，官方报的是
  `Checksum error in the encrypted file hp.rar`。要对齐这几句得仿官方的"加密头校验"
  路径，收益仅是文案，暂不做。

- **只读归档：任何写命令都不许碰，退出码按命令分**：Windows 上 `create_new`
  探针对已存在的 目录给 5，`ReplaceFileW` 对只读目标给 5，而 `unlink`
  **无视**只读属性——所以"归档变空就删掉 归档"的路径会把用户 `k`
  锁过（或光盘拷来）的只读归档直接删了，退出 0。官方（Windows）对只读归档： `a`/`u`
  打 `Cannot create <名字>` + 原因、退 9；`d`/`m`/`mf`/`rn` 打
  `<名字> is read-only` 与 `Cannot open <名字>`、退 6（归档原样保留）；
  `ch`/`c`/`rr` 打一行 `<名字> is read-only` 后 **退出 0 且不改动**。因此写命令
  在暂存之前统一过 `ops::read_only_guard`（`ReadOnlyFamily:: Create`/`Open`/`Warn`），
  `lock` 本身要设只读所以不过闸。回归用例在
  `crates/rar-cli/tests/cli_behavior/parity_extended/read_only.rs`（`deleting_from_a_read_only_archive_leaves_it_untouched`
  等三个）。
  跨平台核对：Linux 官方 7.30 走 Unix unlink/replace 语义，实测只读档 `d` 直接
  删除退 0、`c`/`rr`/`ch` 改写后退 0、`a` 退 9；Windows 语义下才会 `d`/`m`/`mf`/`rn`
  退 6、`c`/`rr`/`ch` 警告退 0 不改。我们统一采用 Windows 语义并在所有宿主启用
  guard：与 Windows 官方更接近、比 Linux 官方更安全（不删除/改写只读档），这是
  有意保留的跨平台差异。
