# 恢复与编辑

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **短于 7 字节的 `.rev` 直接跳过，不能毒死整套恢复**：WinRAR 7.30 修复的
  边角：恢复卷集中某个 `.rev` 小于 `TRAILER_LEN`（7 字节）时没有可解析
  trailer，但其余有效恢复卷仍应能重建缺失数据卷。发现阶段按长度丢弃该候选
  （legacy 命名也要检查，否则会被当坏 parity 补零并导致整次恢复失败）。回归
  `short_rev_file_does_not_break_recovery`。
- **跨多条固态链的删除要收集全部受影响链**：只按最低被删序号取一条，会漏掉链外的被删成员，其后的幸存者逐字拷贝却引用已消失的窗口（产出损坏但
  `apply` 报成功）。每条链头都要重建共享窗口。
- **多卷重写失败不提交半成品**：暂存卷集只在写循环全部成功后摘除，失败要恢复
  path/volume 状态并清暂存文件（`ArchiveEditor` 与 `ArchiveWriter` 一样失败即
  abort）。
- **编辑必须在写任何字节前拒绝数据区越过 EOF 的块（原子性）**：`BlockCursor`
  遇到声明数据区超过 `file_len` 的块会置 `done` 却仍返回该块；`plan_rewrite`
  必须在这一步报错。否则重写按声明长度逐字拷贝、把成员静默截断，而损坏只在**提交之后**重开新档时才暴露——`apply`
  返回 `Err`
  却已替换原档，违反「失败的重写不动原档」。回归：`crates/rar/tests/corruption.rs`（`damaged_archives_survive_the_operation_battery`、`multivolume_damage_survives_edits`）。
- **无 ENDARC 的老归档（RAR
  2.9）可编辑**：以最后一个块的结束为重建插入点，重写时补一条新 ENDARC。
- **`rar r` 的损坏头打捞扫描只覆盖 RAR5 与 RAR4 且仅非
  `-hp`**（加密流的块头无法廉价探测）；RAR 1.3/1.4 没有坏头重同步，
  `open_salvage` 对它只发布缺卷边界的残片，供缺卷 `l`/`v` 列目录。
- **损坏的明文头是「报告」，不是「丢弃」**：打捞扫描（`ScanStrategy` 之外的
  `ArchiveReader::open_salvage`）里，块头 CRC
  对不上但**块体仍能解析**时，不许把它当垃圾跳过——官方 7.30
  会把这个成员按它残存的元数据列出来、照常解出（数据区完好时逐字节一致）、并以 3
  退出，只在 stderr 打 `Corrupt header is found` +
  `<name> - the file header is corrupt`（同一行无结尾换行；RAR5 才有前一句，RAR4
  只有后一句）。实现：RAR5 的 `read_block_tolerant` 让 `BlockMeta::damaged` 随
  `EntryMetadata::damaged` 一路传到 CLI 的
  `ops::report_damage`/`finish_read`/`finish_test`/`refuse_damaged`；RAR4 走
  `EnvelopePolicy::SALVAGE`（`tolerate_crc`）把 `Rar4Block::damaged`
  同样标出来。三条硬规则：①
  严格打开（`open`）绝不宽容，失败就是失败，调用方自己决定要不要 fallback
  到打捞；② 头部加密（`-hp`）的流永不宽容——那里的 CRC 是唯一的密码校验值；③ `t`
  的 `Total errors` 每个损坏头记 2 个错误，`rar a`/`u`/`f`
  一律拒绝改伤档（`Corrupt archive - use 'Repair' command`，3）。回归：`crates/rar-cli/tests/cli_behavior/regressions.rs`。
- **一个校验失败的头不能拿来说明「这档是加密的」**：RAR4 主头被打坏时 `flags`
  里的 `MHD_PASSWORD` 位可能只是翻错的一位；若照它切进加密模式，`rar r`
  会去要口令而不是重建（`RAR4: header-encrypted archive, a password is required to list it`）。真正的
  `-hp` 档根本不会以明文块解析成功，所以只有 `!block.damaged` 时 `MHD_PASSWORD`
  才可信。
- **`reconstruct` 必须丢掉 `damaged()` 成员**：`rar r`
  要在新档里重写头，而损坏头的名字/元数据是不可信的（`f2.txt` →
  `�2.txt`），逐字拷贝会把腐蚀带进新档，解码重存也会写出一个假名字；两条路径都过滤器掉
  `entry.damaged()`，把损失体现在 `ReconstructReport` 上。
- **legacy RR 定位有两版**：容忍版 `scan_protect_tolerant` **仅 repair
  入口**用，编辑路径仍走严格版（坏归档在那里就该报错）。
- **恢复记录要检测/修复它自己那个不完整尾扇区**（按前缀零填充算
  tag，只写回前缀部分，绝不改写记录自身字节）；修不动时逐条报
  `cannot recover data` 并询问是否重建。
- **RAR5 `-hp` 注释块的数据区是加密的**：CMT service 块带
  `BLOCK_FLAG_EXTRA_DATA`，extra 区里有一条独立 ENCR
  记录（`[rec_size][rec_type=1][version][flags=1][strength][salt16][iv16][checksum12]`），data
  area 用该记录的 salt/IV 走 AES-256-CBC 加密，header 里的 CRC32
  仍是**明文**校验值（所以只置 `ENCR_FLAG_CHECKSUM`，不置
  `ENCR_FLAG_HASH_MAC`）——与 STM 流记录同一条规则。6.23 写出的 `-ma5 -hp`
  档就是这么排的：注释在数据区不可见，`decrypt_data(&data, &keys.key, &params.iv)`
  才得到原文。`-p`（只加密成员、不加密头）时注释仍然是明文，别把那条路也「修」了。回归：`crates/rar/src/archive/tests.rs`
  的 `hp_archive_comment_is_encrypted_on_disk`。
- **RAR5 `-hp` 编辑**：重写头走 `write_block_header`
  重加密，多卷重写首卷补发明文 ENCR 头；注释块写成「头 frame + 加密 data
  area」两段（`build_comment_block` 返回 `(frame, payload)`，接受
  `Option<&MemberEncryption>`，录加密记录后 `data_size` 取密文长度、`unpacked`
  取明文长度）。`-hp` 与内联恢复记录**可以共存**（记录重建，`.rev`
  可选），`-k`（锁定档）先把整档重写（新 IV 重加密 main header），因此 main
  header 的 flags vint 变宽也能锁。重读 `-hp` 首块时**必须按明文读**（第一个
  块是无密钥的明文 ENCR 头）：已打开的归档再用档案密钥读它会解密密文 失败、报
  `CRC mismatch in block header`。 创建时每卷的文件头密文按 16
  字节对齐，而头部本身又按成员大小分档预留宽度，
  两个开销都要进卷预算（`header_encrypted_volumes_roundtrip_a_member_wider_than_a_size_tier`
  用 1.5 MB 成员 + 256 KiB 卷钉住「每卷不超过请求尺寸」，
  `official_unrar_validates_header_encrypted_volumes_with_wide_headers` 让官方
  UnRAR 解一遍）。
- **RAR4 `-hp` 编辑**：改名/注释/锁定逐卷重写，`-hp`
  档在同样加密下编辑（需要口令）；已有的逐卷 NEWSUB
  记录在重写时**按原强度重建**（丢弃旧记录再在末块前重发，否则 `rar r` 会用错
  parity 改坏数据），并在装好新卷后从新卷重建 legacy `.rev`。
  **显式请求新强度（`rar rr <set>` / `-rr`）自 2026-11 起也支持**：
  走整集重打包，按新强度逐卷重建记录并同步重建 `.rev`（见「一致拒绝」）。
- **RAR4 `-hp` 的注释 payload 也是加密的**：官方把 CMT NEWSUB
  的数据区写成**独立**的 `Rar30Cipher::new(password, Some(salt))`（零
  IV，覆盖恰好 `add_size` 字节，起点是 `head_size` 向上取整到 16），salt 追加在
  `CMT` 名字之后（`head_size = 35 + 8`）、并在 flags 里置
  `FHD_SALT`（0x0400）；此时 `packed` 是补齐后的密文长度而 `unpacked`
  仍是明文长度，`file_crc` 依旧是明文的 CRC32。早先只加密 35
  字节块头、数据区写明文，导致读官方 6.23 写的 `-ma4 -hp` 档时把密文喂进 LZ
  解码器（报 `RAR 2.9 stream: RAR PPMd …` /
  `oversubscribed Huffman table`）。`-p`（只加密成员、不加密头）时注释仍是明文。回归：`crates/rar/src/archive/edit/rar4/tests/hp.rs`
  的 `hp_archive_comment_payload_is_encrypted_on_disk`。
- **注释是 NUL 结尾的字符串，`unpacked`/数据区长度是补齐后的长度**：官方 6.23
  写注释时把 `\0` 也算进去并补齐到块边界（RAR4 的 AES 块、RAR5 的 16
  字节记录填充），所以 `cw` 必须从第一个 NUL
  截断（`crate::format::rar4::comment::trim_comment_terminator`）——否则 `-hp`
  档会把密文填充当注释输出（5200 字节的注释会多出 16 字节 `00…`）。官方读
  RAR4/RAR5 的 `-hp` 注释也按此截断，长度 1/8/15/16/31/32/48/5199/5200 逐一与
  `Rar.exe cw -psecret -idq` 字节一致。
- **非 ASCII 注释走 UTF-16LE + `attr` bit0，两边 `cw` 的终端字节不同不是
  bug**：官方对非 ASCII 注释做 UTF-16LE 编码（无 BOM）并置 CMT 的 `attr`
  bit0；读回时官方 `Rar.exe cw` 按 Windows ANSI 代码页（如 CP936）打印，我们按
  UTF-8 打印，所以管道里拿到的字节不同（同一个“中文注释”官方给
  `d6d0cec4d7a2cacd0a`、我们给 `e4b8ade69687e6b3a8e9878a0a`）。ASCII
  注释两边逐字节一致。判定一致性时比较写入的 payload
  字节与控制台代码页，不要直接拿 `cw` 的管道输出来比较。
- **分卷 append（RAR4/RAR5）是整集重打包，不是就地拼最后一卷**：`prepare_append`
  把整个卷集重写到暂存目录（原卷大小 = 除末卷外最小卷长、编号、固实标志、注释、
  逐卷 RR、`.rev` 比例），只留最后一卷的写入流打开，随后普通 `add` 追加；关闭时
  逐卷回填 QO/RR/ENDARC 并整体换卷。两个坑：跨 10 卷时 `part1` → `part01`
  重命名，调用方必须在 `{base}.rar` 上重新
  `discover_volumes`（旧首卷路径已不存在）； `discover_volumes`
  对不存在的输入会回退成单元素，不能拿它判断“有没有卷集”。
  追加成员另起非固实链（合法，且不需要旧链窗口）；多卷 SFX 的编辑/append
  仍拒绝。**对已有档显式 `-v<size>` 被忽略**：单文件档保持单文件、卷集保持原卷
  大小与编号（官方 6.23/7.30 实测同样忽略，`-v0` 也只是「不切」）；`-v` 只在创建
  时生效——曾经的「按新大小整集重切」是已修掉的偏差（`7c9d929b`），回归
  `cli_rar5_set_keeps_its_size_on_append`、
  `cli_rar5_single_file_stays_single_on_append`。 无 `-v` 时 RAR4
  取**最大**卷长作上限（RAR5 取除末卷外最小），单文件源 `-v`
  默认新式编号。**`-sfx` 创建的卷集首卷命名对齐 WinRAR**：单卷为
  `{base}.exe`（Linux 为 `{base}.sfx`，官方 `rar s` 的拼法），卷集首卷为
  `{base}.part1.exe`（Linux `{base}.part1.sfx`），其余卷保持
  `{base}.partN.rar`；`discover_volumes` 把 `.part1.exe`/`.part1.sfx` 当作第 1
  卷（从任意后续卷或 base 名都能解析整套）。默认模块是**我们自带的控制台
  自解压器 `rar-sfx`**（与 `rar` 同目录构建，`RAR_SFX_STUB` 可覆盖），回退到
  官方控制台存根（`WinCon.SFX`/`default.sfx`），无需桌面即可自解压。自带存根
  链接 rar-rs，rodata 里含 RAR 签名常量——`detect` 因此按「签名后能解析出合法
  主头」挑选起点（`detect.rs`），否则会把存根里的假签名当归档开头。这条判定只有一个
  owner：`rar s-` 的兜底与 CLI 的 `list::is_rar4_file`/`is_rar13_file` 都走
  `detect::find_archive_start`，别再按「文件里哪个签名先出现」重扫——存根 rodata
  里 RAR5 常量可能排在 RAR4 之前，那种写法会把 RAR4 SFX 判成
  RAR5，还会随编译器排布漂移。存根的 CLI 对齐官方控制台
  SFX（`-x`/`-t`/`-v`/`-?`、密码提示、覆盖提示、退出码 11/12）；创建的 SFX 在
  Unix 上置可执行位（否则无法直接运行）。
- **删光成员后的重建保留档级元数据**：`a` 替换全部成员时 staging 档会被抹掉，
  `create` 必须把原档的格式（RAR4/RAR5）、卷大小（有 `-v`
  时用请求值）、固实标志、注释、`-hp` 和 RR
  重新写回，否则会塌缩成单卷或静默丢注释/加密。`-hp` 重建还要关掉 quick-open
  （二者互斥）；`headers_encrypted()` 不能只读缓存状态（目录扫描会清掉缓存），
  需要探测首块 `ENCR`。RAR5 卷集注释自此也可编辑（`rewrite_multivolume`
  接受新注释），并且 `write_archive_header_vol` 会把固实标志写进每卷主头—— 此前
  RAR5 卷集的主头根本没有 solid 位，读取端一律当非固实处理。
- **PROTECT_HEAD（RAR 2.5 时代记录）可编辑/追加/重打包**：布局扫描越过 ENDARC
  继续找记录（首字节 3 位类型探测，不把尾部杂字节当格式错），删除/追加 把 0x78
  记录按原 `rec_sectors` 强度重建为 NEWSUB `Protect+`（官方 `rar r` 只认 NEWSUB
  形态）；官方 RAR 2.5 时代的 0x78 记录也能就地处理，不再要求重建归档。
- **`reconstruct` 保留的是容器族，不是成员 codec**：legacy 源重建为 RAR4
  容器、成员是 STORE（`unp_ver` 20）。**别把成员改回 29**，那会破坏 `-m0`
  的逐字节对拍。
