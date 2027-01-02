# 字节对齐（与官方逐字节/逐字段对拍）

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **`rar a` 的通配符展开按官方逐 mask
  对拍**（`crates/rar-cli/src/cli/name_policy/traversal.rs` 的 `MaskWalk`；回归
  `wildcard_expansion_matches_official_*`，141 个 mask × 开关组合与官方
  逐条对拍一致）。这些门控全是实测钉死的，**别按 "合理化" 直觉改**：尾斜杠 ≡
  追加一个 `*` 段（`d1/` 只存 `d1` 自己的文件， `d1/*/` ≡
  `d1/*/*`）；非末通配段匹配到目录时，只有"下一段恰为 `*` 且（本段 非纯 `*`
  或下一段即末段）"才发目录项（`*/*` 存 `d1`、`ee`，`*/*/*` 存 `d1\d2` 不存
  `d1`，`d*/d*/` 存 `d1\d2` 不存 `d1`）；末段通配匹配到目录： 无 `-r`
  且见过前面的通配目录时，纯 `*` 存项+整树、`X*` 只存项 （`*/d*` 存
  `d1\d2`、`d1\d2\d3` 两个目录项但没有文件），`-r` 下改为 "项 +
  模式重应用"（`-r d1/d*` 存 `d1\d2`、`d1\d2\d3`，无文件）；字面量
  末段目录按通配段数分档（≤1 个 → 目录+整树，≥2 个 → 仅项：`*/*/d3` 只有
  `d1\d2\d3` 没有内容）。空匹配：通配段的前一段是字面量且后面还有段时，
  该段可吃零层（`d1/*/*/d3` 由此够到 `d1\d2\d3`；`d1/*/*` 因"下一段是末段"
  而不空匹配，所以 `d1\f2.txt` 不进档）。缺失的普通路径参数打
  `Cannot open <name>`（含 `-ilog`）、归档照建、退出码 10——即使别的参数
  加了文件（实测 `a f1.txt nosuch`）。`-r0` 对 `a` 命令与 `-r` 完全等价
  （`-r0 *`、`-r0 d1/*` 均全深度匹配）。
- **RAR5 尺寸字段最小 2 字节**：成员头与服务块（QO/RR/CMT）的
  `data_size`/`unpacked_size`/`comp_info` 一律 ≥2 字节（成员头在大成员上还会额外
  分档预留，见下一条）；STM 服务块按 `vint_size(unpacked_size << 12)` 预留（官方
  先写头后回填，故更宽）。契约 `member_size_fields_use_a_two_byte_minimum` /
  `stream_block_size_fields_use_the_reserved_width`。
- **成员头的 `data_size`/`unpacked_size` 宽度按成员总大小分档预留**：
  成员总大小超过阈值后官方不再写最小宽度，而是**预留**（实测： < 7 680 →
  最小宽度（下限 2 字节）、7 680–1 048 063 → 3 字节、 1 048 064–1 048 575 → 4
  字节、1 048 576–8 388 607 → 5 字节、 ≥8 388 608 → 6 字节，256 MiB 仍是 6）。3
  字节那一档最容易漏（阈值 `2^13 - 512`）：7.5 KiB 的成员头因此比按值算宽 2
  字节，后面每个成员都偏移， 分卷归档会整体错位。规律按成员 **unpacked**
  总大小跳档（8 MiB 成员压到 4 MiB 仍预留 6 字节），
  且**单卷成员同样预留**；分卷时每个卷都重复成员总大小，两个尺寸字段共用这一个
  宽度（而不是本卷数据块自己的宽度：200 000 字节成员按 32 KiB 分卷，末卷 3 793
  字节的数据块仍写在 3 字节里），按本卷大小写最小宽度会让头短 1 字节。契约
  `member_size_fields_use_the_reserved_width_tiers` /
  `rar5_size_fields_follow_the_official_reservation_tiers` /
  `multivolume_sets_are_byte_identical_to_official_rar`。
- **主头 locator：默认（automatic）模式总会预留，只有 `-qo-` 才整条不写**。
  官方默认（不带 `-qo`）的主头**始终**带 `LOCATOR` 记录：没有 QO 记录时两个
  偏移都写 0（3 字节字段，`05 01 01 80 80 00`），而 `-qo-` 的主头缩到
  `type/flags/归档 flags` 三个字节。我们按「`quick_open`（含 automatic）或 `-rr`
  才写 locator」实现。写了 locator 时 QO 标志先置、偏移写 0 占位，关闭时
  回填。**有 QO 与实际偏移无关的判断只看偏移非零，不看标志位**（只看标志会凭空
  重建 QO 记录、破坏前缀逐字节不变）。契约
  `locator_is_present_with_a_zero_qo_placeholder` /
  `no_locator_without_quick_open_or_recovery` /
  `locator_parity`（`tests/format_parity.rs`）。
- **locator 偏移字段的宽度按「输入总大小」分档**：官方用 `locator_offset_width`
  那张表（< 512 → 3、< 64 KiB → 4、< 8 MiB → 5、否则 6），但喂进去的估算值是
  **成员原始大小之和**，不是压缩后的大小、也不是卷大小：600 字节输入压到 103
  字节仍用 4 字节字段，100 000 字节输入压到 161 字节仍用 5 字节，200 000 字节
  输入按 20 KiB 分卷仍是 5 字节（按卷大小算只会给 4）。CLI 在 `create` 时把
  文件大小求和后交给 `WriterOptions::estimated_size`（压缩只会变小，故输入总量
  是安全上界；每档宽度还留了约 32 倍余量，估小了也不会溢出，真放不下时
  `patch_locator_fields` 会把偏移降级成 0＝「没有记录」）。
- **QO 服务块没有 `SUBDATA` extra 记录**：官方 7.30 的 `QO` 块 flags 是
  `0x06`（`DATA_AREA|SKIP_IF_UNKNOWN`）、extra 区为空，载荷就是 data area；`RR`
  块相反，`0x07` + extra 里的百分比字节。多发一条空 `SUBDATA` 记录（`type`
  only）会让每个归档多 3 字节且 flags 不同。
- **QO 条目 CRC 覆盖「体长 vint + 体」**：官方 7.30 的条目是
  `[crc32][body size vint][body]`，校验和从 body size 那个字节算起；只覆盖 body
  会让官方读到校验失败。契约 `decode_qo`（`tests/format_parity.rs`）按官方口径
  校验，字节级对拍才能一致。
- **服务块（QO/RR/CMT）也写写方 host_os**：官方按自己运行的平台填，Windows 是
  0、Unix 是 1；写死 `OS_UNIX` 会让 Windows 官方产出的归档在服务块里差一字节
  （`locator_width_follows_official_size_tiers` 就是这么发现的）。用
  `crate::platform::host_os()`。
- **QO 记录在编辑/追加时整体重建，不是原样拷贝**：记录里存的是每个成员头
  的副本与「回退到该头的相对偏移」，所以删除/改名/注释/`rr` 之后偏移必须重算。
  编辑走 `transaction`（保留原有「有无
  QO」的判定：`had_qo && !header_encryption`，`-hp`
  归档因此不带记录），追加先截断尾部的 QO/RR 再按 现有+新增成员重写，关闭时回填
  locator。契约 `edits_rebuild_the_quick_open_record` /
  `edits_do_not_invent_a_quick_open_record`。注意我们总是缓存**全部**成员头，
  而官方默认只缓存相对大的文件，故编辑官方归档后记录会变大（合法但有别）。
- **QO 记录只是「部分目录」，不能当成员表用**：官方自动规则只把数据块 > 4096
  字节的成员头缓存进记录，目录、空文件和小文件一律不缓存（全小成员的归档干脆
  没有记录）。因此 `l`/`lb`/`lt`/`i` 若直接用 `open_quick` 的目录，会静默少列
  成员（官方 6.23 写的 `-ma5 -m0` 归档配上目录/空文件即可复现：`lb` 只出
  一个成员）。改用 `ScanStrategy::QuickOpenComplete`：先读记录，再补一次只读头的
  扫描（`rebuild_catalog`， `seek_past_data_area` 跳过 payload），并以
  `ReadState::catalog_complete` （全扫是否见到 end-of-archive
  块）判断是否需要补；补扫失败而 QO 目录已在时 保留 QO
  目录（官方对「真实头损坏但 QO 里有副本」的归档也是照列、退出码 0）。
  读指定成员仍可用 `open_quick`——要的头按构造一定在记录里。契约
  `quick_open_listing::open_quick_complete_lists_members_the_record_omits`、
  `open_quick_listing::open_quick_lists_identically_to_full_scan`、
  `cli_behavior::switches::cli_listing_uses_the_quick_open_record`。
- **`-qo` 裸写法＝官方默认的自动规则**：成员数据块 > 4096 字节才写 QO 记录
  （实测 4096 不写、4097 写），`-qo+` 强制每卷都写、`-qo-` 关掉。CLI 把裸 `-qo`
  映射成 `--quick-open-auto`、`-qo+` 映射成 `--quick-open`；
  `WriterOptions::quick_open(true)` 对应 `-qo+`，与官方对拍时必须让官方也带
  `-qo+`，否则官方在几十 KB 的归档上根本不写 QO 记录。自动模式下主头仍预留
  locator（偏移 0），所以「小归档没有记录但有 locator」是正常形态。 RAR4/RAR13
  只能报错（`-ma4 -qo` 走 `quick_open || quick_open_auto` 的矩阵被
  `validate_rar4_only` 拒掉）。
- **自动规则要在每条发射路径上打点**：RAR5 有三处把成员数据写进当前卷，每处都
  必须先调 `mark_quick_open_data`（`emit::write_file_entry` 的单卷分支、
  `emit::write_split_member` 的每块预算之前、`stream::write_store_file` 的
  STORE 单卷分支），漏一处就出现「CLI 建出来有 QO 记录、库 API 建出来没有」
  这种同参数不同字节的诡异现象（STORE 走的是 `stream` 而不是
  `emit`，最容易漏）。 分卷路径要在 `volume_tail_reserve`
  之前打点，否则挣来的记录没进卷预算、 写完才溢出。契约
  `quick_open_automatic_matches_official`。
- **`-qo` + 分卷：每卷各带一份目录**。官方 7.30 跑 `-ma5 -m0 -v32k -qo+`
  时**每卷各写一个 QO 服务块**（紧贴 ENDARC 之前，单成员时头 14 字节 + 载荷 50
  字节），并在**每卷主头**的 extra 区加一条 `LOCATOR` 记录；`-qo-`
  两样都没有。条目布局与单卷完全一致，`rel` 仍是「从本卷 QO
  块起点回退到本卷那份分片头」的距离（实测 part1 = 32683−25 = 32658，part2 =
  32683−26 = 32657），即分卷里每个分片头各自
  生成一条条目，而不是全档共用一个绝对偏移。**我们照这个布局写**：
  `record_quick_open_entry` 在每卷写头时就地记下该头相对本卷 QO 位置的
  距离，卷尾 `write_quick_open_record` 打包；跨卷成员在下一卷开新头的
  情形（同一卷里两个分片头）自然得到两条条目。预算上，卷尾要把 `ENDARC` + QO
  块的最大长度一起算进 `quick_open_volume_reserve`， 并在 QO 放不下时整卷不写
  QO（宁可少一份目录也不溢出）。契约
  `quick_open_volumes_cache_each_volume_headers_in_that_volume`、
  `official_unrar_validates_quick_open_volumes`。官方每卷在 ENDARC 后预留 8
  字节松弛（与 `-rr` + `-v` 同一类），我们的卷尾预算同样计入并把非末卷补零到
  `V`，故逐字节一致（而非「填满不留」）。
- **`quick_open` + `volume_size` / `header_encryption` 均可组合**：
  `validate_combinations` 里的拒绝项已删除；`-hp` 下每卷 QO 记录的块头与 data
  area 都用归档密钥封装（读取时先从首个 ENCR 块取密钥）。契约
  `open_quick_lists_header_encrypted_archives` /
  `quick_open_combines_with_header_encryption`。
- **STORE 成员单遍写、头后回填**：大于 64 KiB 的 RAR5 磁盘 STORE 由 `HashingFile` 在读取原文时计算整项校验，`FragmentWriter` 只按实际落盘字节计算分片校验。先留同长占位头，卷收尾前回填（`-hp` 重加密同长头），QO 和目录用回填后的头。压缩回退会重读源，但不复用前一遍的校验。小项有界读入直接写最终头。回归 `rar5_roundtrip::store_member_checksums_follow_a_source_rewritten_mid_write`。
- **老容器族大文件流式成员只读源一次**：RAR4 `add_rar4_file_streaming` 的
  显式 level 0 / 压缩回退 STORE 用 `snapshot_source_to_spill` 复制源到 spill
  同时算 CRC32，再统一从 spill 发射；压缩成功路径的 spill 由 `CrcReader` 与
  压缩同遍。RAR13 `add_rar13_file_streaming` 的整员滚动校验和由
  `RollingChecksumReader` 在编码读取时算，`store_only`/压缩回退用
  `snapshot_rar13_source_to_spill` 复制+哈希同遍，禁止再独立 Pass 1 预读或
  `source_path = path` 回读。缓冲路径（< 64 MiB）保持整员 `read_to_end`。回归
  `rar4_create::create_rar4_streamed_store_checksums_follow_a_source_rewritten_mid_write`、
  `rar13_create::rar13_streamed_store_checksum_follows_a_source_rewritten_mid_write`、
  `rar13_create::rar13_streamed_compressed_checksum_follows_a_source_rewritten_mid_write`。
- **RAR5 时间载体二选一**：头内 4 字节 mtime（`FILE_FLAG_TIME_UNIX`）**或**
  FILE_TIME extra 记录，绝不同时写；有记录就清头内标志（redirect
  与多卷分片头同规则）。契约
  `whole_second_mtime_has_no_file_time_record_on_unix`。
- **RAR5 元数据按宿主平台写**：Windows 上 `host_os`=0 + DOS 属性 + FILE_TIME
  记录的 Windows FILETIME（头里不写 4 字节 mtime），Unix 上 `host_os`=1 +
  `st_mode`；写错平台会让 WinRAR 读取器 NFC 归一化成员名并丢只读/隐藏/系统属性。
- **RAR4 头**：主头**不置** `LONG_BLOCK`；窗口位按归档级规则
  `clamp(ceil_log2(size)−16, min, 6)`（非 solid 用最大成员、solid 用整链总量；
  `unp_ver`<29 恒写 4）；`-m0` 成员写 `unp_ver` 20（加密成员仍 29——`-p` 布局是
  RAR29 的，写 20 会让读取器选错密码）。单卷与分卷 `-m0` 与官方 3.00–6.23
  逐字节相同。
- **RAR4 分卷创建用新式命名**：`base.partNN.rar`（按总卷数补零）+ 每卷主头置
  `MHD_NEWNUMBERING`、20 字节 ENDARC（`prefix_crc32` + `volume_index`；单卷仍是
  7 字节旧式），`.rev` 随之落 trailer
  布局。`-vn`（`old_numbering`）是**唯一**回到 `base.rar`/`base.rNN`
  的开关，且**只作用于 RAR 1.5–4.x**：RAR5/RAR13 恒忽略它，共用命名助手必须经
  `old_volume_numbering()`（否则 RAR5
  分卷创建会在安装阶段找不到暂存卷而整次失败）。契约
  `old_numbering_is_ignored_by_rar5_and_rar13`。
- **RAR4 的 `host_os`/`attr` 跟随写侧平台**：Unix 写 `host_os 3` + 原始
  `st_mode`（低位，**不左移**），Windows 写 `host_os 2` + DOS
  位（`0x1|0x2|0x4|0x20`，目录含 `0x10`；`FILE_ATTRIBUTE_NORMAL`
  不落）。`platform::rar4_host_os` 是唯一的判定点。服务块同形：归档注释的
  `NEWSUB CMT` 和恢复记录的 `NEWSUB RR` 也带 `host_os`，写死 `2` 会让一份 Unix
  归档逐块自相矛盾。macOS 与 FreeBSD 同属 Unix：`4` 只是 Mac OS 9 及更早（HFS 的
  type/creator 时代）的值，官方 macOS/FreeBSD 版是与 Linux 同一套 POSIX
  代码，不写 `4`。所以 Linux 上的 RAR4
  对拍现在整字节相同，`only_the_host_fields_may_follow_the_platform`
  只在参考工具**确实**换了宿主风格时才遮 `host_os`/`attr`/覆盖它们的头
  CRC——按两侧实际字节差触发，不按 `cfg!(windows)` 猜。契约
  `crates/rar/tests/rar4_attributes.rs`（写侧字节、读侧 `st_mode` 低位、`CMT`
  块）与 `the_comment_block_follows_the_writer_host` 钉住两侧。
- **RAR4 目录标记在头 flags（`0x00e0`），不在 attr**：RAR2+（`unp_ver>=20`）的
  目录把 flags 窗口位全置 7（`0x00e0`，全 7 即目录）；`file_attr & 0x10` 只是
  DOS 属性，只在 `unp_ver<20` 时回落。读侧不按 host 分流：Unix `st_mode` 的低位
  也会撞上 `0x10`（`0o100664` 的 attr `0x81b4`），拿它判目录会把普通文件读成
  空目录（Debian #1156755，python-rarfile 语料），旧的 host 二选一实现则会把
  OS/2/Mac 的目录读成 0 字节文件。写侧 `add_bytes("name/")` 也必须发 `0x00e0`。
  契约 `rar4_is_directory` /
  `directory_flag_is_host_independent`（覆盖两类宿主与 `unp_ver` 边界） /
  `add_bytes_directory_stamps_the_flags_marker`。
- **`NOT_CONTENT_INDEXED`（`0x2000`）要保留**：官方只额外保留这一位，offline /
  pinned / unpinned / no-scrub 一律丢弃，不进子集。写、抽取、`lt` 首列的 `I`
  三处都要处理。
- **RAR 1.5/2.x（`unp_ver` 15/20）不发 ext-time
  记录**：这两代读取器把普通文件头当定长，多发一条 `FHD_EXTTIME`
  会顶开数据偏移、官方 2.90 直接报 `the file header is corrupt`。只有 v29
  成员发（`build_member_ext_time`），四条发射路径都走它。
- **`-htb` 下 BLAKE2sp 记录取代 CRC32 字段**：包括续片。非末片计算该片的 packed 字节（加密时是跨 CBC 块边界截取的密文，清除 MAC 标志），末片计算整项原文并按加密标志做 MAC。不把缺失的 CRC 补成零。旧版同时写出分片 CRC 和重复整项哈希时，读端按分片 CRC 验证，末片仍验证成员。回归 `streaming::winrar_extracts_split_blake2_batch_members`、`lifecycle::appending_to_official_split_blake2_preserves_hash_only_members`。
- **加密 QO 的距离字段**：相对偏移达到 2 MiB 后，三字节估值可能少一个字节，跨 AES 块时整卷多出 16 字节。按当前卷长估计距离宽度后再分别计算 QO 头和数据的密文长度。回归 `volume_size_budget::encrypted_catalog_reserves_the_full_distance_to_a_split_header`。
- **BLAKE2sp 的叶节点是懒压缩**：满 64 字节的 `update` 只填 `buf`，要等下一块
  或 `finalize` 才 `compress`。向量内核必须复刻这个时序（先压上一组、再缓存本
  组），否则 `t`/`buf`/`buflen` 与标量路径分叉，512 字节起归档哈希就错。
- **`-rr` 三种形式**：裸 `-rr<N>` 是 legacy RAR4 的 parity **扇区数**，`-rr<N>%`
  是受保护前缀的百分比，裸 `-rr` 是官方默认 3%。RAR5
  记录只按百分比定尺，故裸数字在 RAR5 上按百分比解释。
- **RAR5 的 parity 按 64 KiB 分块写，每块各带一个完整头**：一个 recovery shard
  的奇偶数据不是一整块，而是切成 `blocks = ceil(group_count / 65536)`
  个块，**每块各写一条 `{RB}` 头**（`header_size` 字节，含它自己那份
  `data_shard_states` 表），块内 `0x16` 字段是该块在 shard 内的字节偏移、
  末块的数据长度按真实末 shard 长度 clamp。故
  `shard_size = group_count + blocks * header_size`（不是
  `header_size + group_count`）。少分块会让 WinRAR 把记录长度算错：3.5 GB 归档
  5% 记录被显示成 `Recovery record 395 TB`，官方 `rar r` 报
  `cannot recover data`；官方 `t` 仍能通过，所以只有修复路径能暴露。
- **`data_shard_states` 是逐块算的，不是逐 shard**：第 `b` 块的 `state[i]` =
  `crc64(prefix[i*gc + b*65536 .. min(i*gc + (b+1)*65536, (i+1)*gc, prot)])`，
  **init 为 0、块间不链式**、末 shard 按 `protected_size` 截断（不补零）。
  每个块只能写自己那 64 KiB 切片的表；把整 shard 的 CRC 抄进每个块，
  头部长度仍对但官方修复会退化（`0 blocks are recovered`）。历史上的单块旧
  布局（一块覆盖整个 shard）仍可读，解析侧以 `legacy_whole_shard` 分支兼容。
  头末 8 字节（`header_size - 8`）官方是**随机 nonce**（`Rar7.exe` 里由
  `CryptGenRandom` 填充，已逆向定论），故官方 `-rr` 产物本就不确定、不可能逐字节
  对拍；我们写确定的 `crc64_rar_state(parity[0])`，两侧修复路径都忽略该字段。
- **`-rr` 配 `-v` 时每卷各带一份内联记录**，每卷只保护自己的前缀；卷预算按
  `recovery_volume_reserve(prefix_len)`
  的几何长度做**候选前缀二分**（直接按最大记录收窄每卷会白扔约 2 KB）。
  预算里还得算上成员头**按大小分档预留的尺寸字段**：跨 1 MiB 档的成员每卷多 3
  字节头，漏算就溢出一卷（`recovery_volume_budgets_count_the_reserved_size_fields`
  用 1.5 MB 成员 + 256 KiB 卷钉住「非末卷恰好填满请求的尺寸」与
  `data_width = 5`）。
- **`rc` 重建卷沿用数据卷自己的零填充宽度**（`.rev`
  的宽度是恢复卷号，两者位数可不同），没有现存数据卷时才用 `layout.width` 兜底。
- **加密块 padding 是 zero-fill，不是 PKCS7**（7-Zip 会校验 padding 区全零）。
- **卷大小必须精确**：新增块类型（如 QO）记得同步配额记账。
- **x86 滤镜（E8/E8E9）的减法必须照旧回绕，不要加 `addr >= offset` 之类的
  守卫**：官方流里确实存在操作数小于 `offset` 的情况，官方的逆变换同样回绕。加
  守卫会把那些字节原样留下、**解坏真实归档**——实测官方 `-m3` 压 80 MiB 的
  `MRT.exe`，加守卫后回环 CRC 报错（`0x775C0113` vs `0xC449A434`），去掉即恢复。
  滤镜其余语义与官方逐条一致（操作码 `0xE8`、`!e8_only` 时加 `0xE9`；操作数位置
  `(CurPos + FileOffset) % 0x1000000`；命中跳 5、否则跳 1；5 字节下界），且它是
  `(缓冲区, 绝对起点, 长度)`
  的**纯函数**，所以**区域可任意重切**：流式窗口切出的 80/128
  字节碎片仍字节精确。取证与其余解码锚点见[RAR5 解码](rar5-decoding.md)。
- **过滤器类型 4–7 是保留值，必须显式报错而不是静默跳过**：盘面字段 3
  位（0–7）， 但只有 0 Delta / 1 E8 / 2 E8E9 / 3 ARM 会被任何写入器产出（WinRAR
  7.30/5.50/5.00、 7-Zip 实测止于 3；ARM 自 5.80 起停用）。unrar 给 4–7
  的那些名字是**编码器选型 id、不是盘面语义**，也没有任何工具能产出带 4–7
  的档供对拍。解码遇到 4–7 必须
  `Err`（`apply_filter_decode_in_place`）——当"无过滤"返回只会解出坏字节，以 CRC
  不匹配这种难查的方式炸。写入端同样拒写（`is_supported_filter_type`）。
- **逐块滤镜选型的成本在表的分配上，不在扫描上**：`CoverTable::cover`（4
  字节哈希的贪心覆盖量）原先每次调用都 `vec![u32::MAX; 1<<16]`——64 KiB
  的表、每块调用 3 次（原块、delta、x86），13.9 MB 的 `ntoskrnl` 就是 160 MB
  的表初始化，实测占 `-m3` 滤镜扫描 CPU 的 72%（943 ms 里的 680
  ms）。改成复用一张带**代际标记**的表（`CoverTable`：条目高 32 位存
  generation，新一次调用只递增标记、不清表）后同一份语料降到 260
  ms，选型逐块完全不变（四份语料归档字节一致）。另外 `delta_encode`
  只读输入、自己分配输出，走通用入口
  `apply_filter_encode(..., &mut block.to_vec(), ...)` 多拷贝一遍 64 KiB；x86 的
  `e8_encode` 是原地变换再返回副本，用一块复用的 `scratch` 喂它即可。`-m3 -mt24`
  在 `ntoskrnl` 上 340 → 321 ms、十 DLL 固实语料 1901 → 1842 ms，比率完全不变。
- **定位器位置以主头块起点为锚，不是 `签名 + 8`**：RAR5 主头的 locator 里 QO/RR
  偏移相对「主头块起始位置」记数。头加密时 `ENCR` 块夹在签名与主头之间，按
  `签名 + 8` 写会整整少掉这段长度（150 KB 的 `-hp` 归档差 38
  B）。症状不是读不出来——顺序扫描兜底让 `x` 正常——而是 WinRAR 的 `r` 顺着
  locator 找不到 RR，报 `Checksum error in the encrypted file`
  后仍靠扫描修出文件却以 12 退出。读写两侧都要以主头块起点为基准。
- **加密成员的 ENCR 记录只带口令校验位（flags = 0x01）**：WinRAR
  自己写的成员头存的是明文 CRC/哈希。把校验位设成 `0x03`（再叠 `0x02` 的
  hash-MAC 位）并用 KDF 哈希键去 MAC 存储的 CRC，会让**所有** `-p`/`-hp` 归档在
  WinRAR 侧解压时报
  `Checksum error in the encrypted file`，而我们自己的读取路径完全正常——自测发现不了。MAC
  位只能显式要求（`generate_with_flags`）时用。
