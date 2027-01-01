# 有意不追平官方

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **分卷 `partNN` 零填充宽度：官方按输入大小估算，我们按最终实际卷数补最小宽度**
  （故意不对齐，别按“对齐官方”改回去）：官方 `Rar723.exe` `sub_14007D298`
  （6.23/7.30 实测同一规则）在压缩前只用输入列表算出
  `width = digits(8 * estimate / 7 / effective_volume_size + 1)`（整数除法；
  任一侧为 0 默认 3 位）。`estimate` 是成员逐个累加
  `unpacked_size + 3 * utf16_name_units + 32`：目录只算名字（UTF-16 码元，
  非 BMP 算两个，`a😀.bin` 为 7）、硬链接 redirect 按声明的目标大小算、
  符号链接/复制 redirect 按 0 算；有效卷大小取所有 `-v` 的最小值，`-rr` 时
  再缩成满足 `u + reserve(u) <= V` 的最大前缀 `u`（RAR5：奇偶载荷 + 固定
  `0x16` 头估算；RAR4：`52 + ceil(u/512)*2 + sectors*512`，估算头 52 不是落盘
  54；`u <= 1` 取 1）。它靠 7/8 容量折扣 + 多算一卷做保守上界，所以
  `-m0 -v100k` 下 `"d.bin"` 806352 B 是 `part1`、806353 B 就变 `part01`
  （实际都只有 8 卷），压缩成 4 卷也可能仍叫 `part01`。我们先把卷写到临时
  文件、close 时已知最终实际卷数 `nd`，直接取 `digits(nd)` 补必要的最小宽度
  （实际 4 卷就是 `part1..part4`，12 卷才是 `part01..part12`）；理由是不复制
  这套保守估算 magic，实际卷数精确且无需预知压缩结果。发现/重建/`.rev` 命名
  对两种宽度都兼容。
- **极小 `-v` 的钳位是简化实现（RAR4 匹配 6.23，RAR5 与 7.30 有差）**：
  我们对正数 `< 1000` 一律取 1000 字节。实测 `-m0 -v1b` 的 3 KiB 成员：RAR4
  我们与 6.23 都是 `1000,1000,1000,328`；RAR5 7.30 从 1000 字节预算扣头尾预留，
  同一输入是 `923,923,923,522`（50 KiB 时是 921；`-v924b` 恢复 924），而我们是
  `1000,1000,1000,291`。两种写法都产出合法分卷；我们生成的 RAR5/RAR4 分卷均通过
  7.30 `unrar t/x`。官方是 7.30 参考语义（更接近 RAR5）；我们保留简单精确的
  1000 字节上限且匹配 RAR4 6.23。旧文档里的 512 字节 floor 未在 7.30 实测复现。
  契约 `tiny_volume_size_is_clamped_to_the_minimum_like_winrar`。
- **`-rr<N>%` 的取整口径**：官方那套取整没有闭式（斜率等于
  P%，偏差是扇区上的加性常数且随尺寸变），我们的规则是
  `max(2, ceil(prefix*P/(100*512)))`——只向上取整、绝不少于请求的百分比。裸
  `-rr<N>`（计数）精确对齐。
- **带 `-rr` 的分卷：卷尾预算 + 零填充已对齐**。官方 7.30 先为记录预留
  （`FUN_14007de58` 的 `term`），非末卷再按「gap ≤ max(V/128, 1024) 就补零到
  `V`」填满；我们复刻了同一预算（`volume_tail_reserve` 的 `volume_term`）与补零
  规则（`pad_volume_tail`），故非末卷**逐字节一致**。唯一差别是 `{RB}` 头的随机
  nonce（见上），官方侧本就不确定。`.rev` 编码本身逐字节一致
  （`rar5_recovery_volumes_match_winrar_byte_for_byte`）。
- **`ch -rr` 就地插入时卷尾填充要丢掉**。非末卷的 `pad_volume_tail`
  补零不属于档案（ENDARC 之后没有块），插入记录时末尾只能搬到 ENDARC 的
  `data_end`；把填充一起搬过去会让我们比官方长 8 字节（这次踩过，见
  `insert_volume_recovery_record`）。同理，用两个工具建“同名档案”才知道 RAR5 RR
  载荷尺寸其实一致：差 3 字节是 `../f` 与 `f` 的成员名，不是奇偶。
- **`rar rr` 只在 3% 上写记录是官方缺陷**：6.23/7.30 无视
  `-rr10`/`-rr20`/已有记录一律写 3%。我们**显式强度照样生效**（与 `a`
  同一套单位），裸 `-rr` 才 3%。
- **0% 等于「不写记录」，两条记录都没有 0 这个档位**：RAR5 至少一个 shard、 RAR4
  至少两个扇区，把 0 传下去就会写出没人要的记录（1 KiB 归档凭空多 651
  字节），超过 200 KiB 时还会因 shard 数算出 0 而在关闭时报
  `RAR 5 recovery shard count is invalid`。归一化点在
  `Archive::new_with_options`（所有写入口共用的漏斗），CLI 的
  `--recovery-percent` 也只接 1..=100。编辑面无法表达「删掉记录」（缺省语义是
  「沿用归档自己的强度」），`SetRecovery(0)` 直接拒绝。契约
  `zero_percent_recovery_writes_no_record_in_either_format`。
- **`-ts` 的「字母+数字」组合**：官方 `-tsc2`/`-tsa2`/`-ts3` 静默退化成仅 mtime
  （丢掉用户点名的种类）。我们按文档语义处理（`1` 对**已选**时间做秒截断），故
  `-tsc1`/`-tsa1` 与官方差一个 ns 位。
  同类原则：**静默丢弃用户请求＝缺陷，不照抄**。
- **`rar r` 没修动时不写
  `fixed.<name>`**：官方即使没修成功也拷一份与损坏输入逐字节相同的产物。
  我们按「不能进行的修复不留产物」不写，只提示并在询问后重建
  `rebuilt.<name>`（退出码 3 与询问行为已对齐）。
- **`rar r` 的退出码只由结果决定**：丢成员或没产出 → 3，全部救回 → 0。
  官方按容器分叉（RAR5 头损坏 3、legacy 头损坏 0、RAR13 不产物
  0），同一「丢数据」事实给出不同信号，属官方缺陷。
- **官方对载荷损坏不校验、原样拷坏成员**；我们丢坏成员并逐条打印。
- **WinRAR 的 RAR4
  修复对周期数据有缺陷**：恢复记录块落在其保护的最后部分扇区且成员数据短周期重复时，官方
  `rar r` 会修坏 RR 尾部（6.23 上确认）。我们的 parity
  组与官方一致，差别只在**只写回落在前缀里的字节、记录自身永不改写**，故能逐字节修复同样损坏。互操作测试因此用伪随机成员数据。
- **无控制台且非静默时的覆盖询问**：官方先打印再读 stdin 失败并
  `Program aborted`；我们直接按跳过处理（不询问、继续、全跳则 exit 10）。同一
  TTY 场景与官方一致。判据在 `ops::extract` 的 `wants_prompt()` 分支里，**必须有
  非交互的 else 分支**（`options.skip_existing = true`）：漏了它 `skip_existing`
  保持默认 false，脚本里一句 `rar x arc` 就会**静默覆盖**已存在的文件（实测退
  0、 内容被换掉），正好是"没让我覆盖却覆盖了"的坏事。`-idq` 仍按"静默即回答
  Yes" 覆盖，`-o+`/`-y` 照旧覆盖。契约
  `crates/rar-cli/tests/cli_behavior/parity_extended/extract.rs::extracting_without_a_console_skips_an_existing_file`。
- **RAR4 成员注释（`cf`）是 `CMT` 子块，不是 `COMM_HEAD`**：`cf` 是我们的
  兼容扩展（官方 7.30 的 `rar` 已无此命令，实测 `rar cf` 退 7；旧 RAR4 工具与
  UnRAR 仍可读取该块）。member
  数据之后是一个 `NEWSUB`（0x7a）`CMT` 块，`attr`
  最高位（`0x80000000`）标记「属于成员」 （归档注释同形但该位为 0），flag 上带
  `FHD_SOLID`（0x0010），payload 用 `0x33` 或 `0x30` 均可（4.20 实测都能 `v` 出
  `Comment:`）。旧实现写的是独立 `COMM_HEAD`（0x75），官方 3.93/4.20 的 `v`
  根本看不见（`t`/`x` 之所以 `All OK`
  是因为它们忽略未知块），读取侧也不认官方布局、还会把成员注释误当
  归档注释——回归
  `archive::edit::rar4::tests::basic::member_comment_uses_the_official_cmt_block_layout`。
  pre-RAR3（`unp_ver`<29）仍是嵌套 `COMM_HEAD` 布局，多卷成员注释继续拒绝。
  `-hp` 时头被 header 加密、payload 是自己的 AES
  流（与归档注释同一套两条加密层）。
- **`-ed` / `-ed1` 语义**：`-ed` 是「完全不写目录记录」（属性丢失），`-ed1` 才是
  「只排除不含文件的目录」（子树有文件的目录保留）。
- **Windows 联接点的 redirect 目标串**：我们写原始路径（反斜杠），WinRAR 写 NT
  打印名（正斜杠 + `/??/`）。默认抽取对两者都拒绝绝对目标，差别只在 `-ola`
  信任档。
- **RAR4 错口令与损坏头不可区分**：RAR4 没有口令校验值，加密块的垃圾
  `head_size`、解析/CRC 失败**统一映射 `WrongPassword`（exit
  11）**，别试图"区分"。
- **不可压探测的门槛不能下调**：官方对**小**成员是真的压一遍再决定（1 MiB 纯随机
  → STORE，1 MiB 随机夹 8 KiB 零 → 压小 5.3 KB 照压），只在更大成员上先用抽样
  判“不可压”（3 MiB 随机夹 8 KiB 零 → 官方直接 STORE，没找到那块零）。我们的
  `SAMPLE_PROBE_MIN_INPUT` 就是 2 MiB 这条线：低于它的成员不探测、老老实实压。
  把 legacy 门槛降到 768 KiB（省下 1 MiB 随机成员的整轮 LZ+PPMd 试压，实测 10×1
  MiB 随机 solid m5 从 17 s 降到 0.5 s）会让“1 MiB 随机夹小块可压数据”的成员被
  我们 STORE、被官方压小——2026-10-27 因此没有采纳。
- **抽样探测看不见“远处的重复块”，双方都不完美**：成员主体是随机数据、只把一段
  字节在后文原样重复时，判语完全取决于那段重复落在哪里。实测（8 MiB 以内、
  `-ma5`）：“2 MiB 随机头 + 4 MiB 随机尾 + 头再来一遍”官方 `-m1` 直接 STORE
  （100%），我们 `-m1` 照压 75.04%；“128 KiB 随机头 + 4 MiB 随机尾 + 头再来一遍”
  反过来——官方 `-m2` 压到 97.24%，我们 STORE 100%（重复块在抽样点之外，
  `SAMPLE_REPEAT_MIN_MATCH` 的远重复逃生口只在**抽样区间内**找重复）。两个方向
  各输一次，量级都在 3pp 以内；要改就得让逃生口扫全成员（多一遍 O(n) I/O），
  目前不动。
- **RAR4 的 `-m5` 会比官方小一大截，这是对的**：6.23 的 RAR4 写入器根本 不产
  PPMd，所以同为 `-m5`，30 MB 文本官方出 4 237 187 B（纯 LZ）、我们出 2 734 467
  B（PPMd 胜）；纯 LZ 那条线双方同档（`-m3` 30 MB：5.7 s vs 5.9 s，
  尺寸也只差几个百分点）。别把“和官方不一样”当 bug 去砍 PPMd——读取侧 6.23/7.30
  都能解，这是 RAR4 唯一能拿到 PPMd 比率的路径 （见
  `docs/rar4-creation-spec.md`）。代价是 PPMd 试压比 LZ 慢约 4 倍 （30 MB
  文本、`-mt1`、匹配查找器优化后：18.9 s vs 5.0 s）。
- **`u`/`f` 的时间比较要看到纳秒**：官方比较的是完整时间戳，源文件在同
  一秒内被改成 `…:00.900`、归档里存的是 `…:00.100` 时，`Rar.exe u` 仍然替换成员
  （实测 `-ma4`/`-ma5` 都是）。只比整秒会走到「no files to Updated」退 10
  并留下旧 内容。实现按 `Entry::mtime_ns()`（`None` 表示归档只存到秒）分两档：
  `source_ns > archived_ns` 也算更新。RAR4 头只存 2 秒精度的 DOS 时间，纳秒来自
  `FILE_TIME` 额外记录，所以老归档天然退回整秒比较。契约
  `cli_update_replaces_a_source_that_changed_within_the_same_second`。
- **solid 成员的顺序是官方的分组规则，不是参数顺序**：`-s` 且压缩时（`-m0` 与
  `-ds` 除外），官方先把成员按**扩展名**分组（大小写不敏感、无扩展名在前、 `a.`
  这类尾点算无扩展名、`a.tar.gz` 取 `gz`），组内按**基本名**（不含目录
  前缀）升序、同基本名再按**大小**升序、最后按全名；目录条目全部排在文件之后，
  且**按深度降序**（`a/b/c` 在 `a/b` 之前，同深度仍按上面的键）。`update`/
  `freshen` 追加的成员同样按扩展名键排序（`-m0`、非 solid 也一样），但**不看
  `rarfiles.lst`**（实测）；`-ds` 关掉文件排序时，目录条目仍排在最后、深度降序。
  同一文件既作为显式参数、又落在目录参数里时，按官方 `-o+` 的覆盖语义**移到
  最后一次出现的位置**（不保留原位）。契约：
  `cli_solid_members_follow_winrars_group_order`、
  `cli_stored_and_no_sort_keep_the_input_order`、
  `cli_update_appends_members_in_winrars_order`、
  `duplicate_explicit_and_directory_member_keeps_the_last_position`。
- **目录成员不带尾分隔符**：RAR5 用 `FILE_FLAG_DIRECTORY`、RAR4 用 `0x10`
  属性位标记目录，名字本身就是 `sub`（不是 `sub/`）。我们旧版 RAR5 写入器补了
  `/`，`lb` 会打出 `sub\`；2026-10-27 修正，`rename_entries` 对源名字带斜杠的
  外来归档保持原样（不强行归一）。契约：
  `cli_directory_members_carry_no_trailing_separator`。
- **`-idn` 仍不生效、`-idc` 恒等效**（我们不打印官方版权/Trial 横幅）、`-iver`
  文案与官方不同；`rar r` 对载荷损坏的处置见上。
- **`rar d` 的成员参数是掩码，不是字面名**：`*`/`?` 生效、`\`
  当分隔符、裸目录名连子树带目录条目一起删（实测 6.23：`d d` 删
  `d\a.txt d\sub\b.txt d\sub d`，留
  `keep.txt`）；名单里有的名字没命中就跳过、只要有一个命中就 exit
  0，全部没命中才是 `No files to delete`（exit
  10）；重复名字继续删后续同名成员，删完再遇到同名**不算错**。实现对 `d` 走
  `editor_delete_selector_plan`（`crates/rar-cli/src/bin/rar/edit.rs`），内部只剩「精确名 +
  必存在」语义的 `editor_delete_plan`
  保留给替换/更新/超量版本丢弃那些已经算好名的路径。**唯一不追平**的官方怪癖：带尾斜杠的名字（`d/`、`sub/`）在官方会匹配一切并删空归档（6.23
  与 7.30
  一致，`Erasing empty archive`），我们只把它当普通选择器：去尾斜杠后删该子树，没命中就
  `member not found` 退 10。契约 `cli_delete_expands_directories_and_masks`。
- **成员掩码的匹配面按官方实测对齐**：无分隔符的掩码（`d*`、`*sub*`）只比**基本名**，因此
  `d*` 命中目录条目 `src/d` 而不命中 `src/d/a.txt`、`src*` 只命中 `src`
  本身；带分隔符的掩码比**完整存储路径**，且**位于段首的 `*`
  会跨分隔符**（`src\*b.txt` 命中 `src/d/sub/b.txt`），跟在字面量后的 `*`
  不跨（`src/d/s*` 只命中 `src/d/sub`）。31 条掩码与 UnRAR 6.23 `lb`
  逐条比对全部一致。实现在 `crates/rar-cli/src/cli/selector.rs`（`mask_match` 的
  `crosses` 判定 + `name_matches` 的两分支），单测
  `masks_match_the_stored_path_or_the_basename_but_never_a_subtree`。旧实现是「掩码一律再兜底比一次基本名」，会让
  `d*` 命中整棵子树，已废弃。
- **「什么都没解出来」都退 10**：官方 6.23/7.30 的 `Rar.exe x -o-` 与
  `UnRAR.exe x -o-` 在「所有成员都已存在」时都打印 `No files to extract` 并
  **exit 10**；`-f`/`-u` 把候选集过滤空（目标都比归档新）时同样退 **10**。实现
  在 `crates/rar-cli/src/bin/{rar/extract.rs,unrar.rs}` 的
  `report.written_count() == 0 && report.skipped_count() > 0` 分支，契约
  `cli_all_skipped_exit_codes_match_the_official_tools`、`cli_overwrite_never_skips_existing_files`、`cli_repeated_switches_last_wins`。注意同一批情形里
  `x -u` 的**非静默**官方行为是逐文件询问覆盖（无 tty 时 `Program aborted`、exit
  255），那是交互语义，不是本仓库的差异项。
- **`rar s` 覆盖已存在的 `<base>.exe` 前要问**：官方 6.23 打印
  `Overwrite base.exe ?` 与
  `[Y]es, [N]o, [A]ll, n[E]ver, [R]ename, [Q]uit`（`-idq` 下也打印），`y`
  覆盖并补 `OK`、`n` 不写且仍 `Done` + exit 0、无法识别的答复重问、**读到 EOF 就
  `Program aborted` + exit 255**（`-idq` 下不打印这句）。我们照此实现
  `crates/rar-cli/src/bin/rar/sfx.rs` 的
  `confirm_sfx_overwrite`：无控制台（`output::interactive()` 为假）直接当 EOF 退
  255，否则问同一句；`-y` 跳过询问。`r`/rename
  未实现，会被当成无法识别而重问。契约
  `cli_sfx_asks_before_replacing_an_existing_exe`。另外官方控制台 SFX
  无法用来对拍：6.23 只带 GUI 版 `Default.SFX`（忽略
  `-t`/`-?`、静默解压），`WinCon.SFX` 只在 2-90 里且是 16 位 NE（x64
  跑不起来），所以 `rar-sfx` 存根按 WinCon 文档语义实现。
- **`-n`/`-x` 的掩码与成员选择器同一条规则，且目录条目也算**：实测 6.23，`a -n*`
  会写入 `t` 与 `t/sub` 两个目录条目，`a -n*.txt` 一个目录都不写（`*.txt`
  不比中目录基本名），`a -ns*` 只写目录 `t/sub`（掩码无分隔符 →
  比基本名），`a -n*f1.txt` 写 `t/f1.txt`，`a -nt\sub` 连子树一起写，`a -nsub`
  什么都不写（无通配的掩码比完整存储路径，`sub` ≠ `t/sub`）。实现走
  `crates/rar-cli/src/cli/name_policy/matching.rs` 的 `file_kept`/`dir_entry_kept`/`dir_subtree_skipped`，三者统一调
  `crate::selector::name_matches`（旧实现直接调 `mask_match`，导致
  `-ns*`/`-n?ub` 一个都不中、`-n*` 丢掉所有目录条目、`-nsub\f3.txt` 误中）。21
  条掩码与官方逐条比对一致，契约 `cli_path_switches_and_filters`。
- **`rn` 的旧名既不区分匹配失败也不区分分隔符**：官方 6.23
  把成对的名字当**过滤器**，`Rar.exe rn a.rar gone.txt new.txt` 打印 `Done` 并
  **exit 0**（不是错误），只有真正改到成员时才输出
  `Renaming ...`；旧名接受**两种分隔符**（`src\a.txt` 与 `src/a.txt`
  等价，实测两者都能改名）。注意官方**只**认平台分隔符这一点在其它命令上成立（`UnRAR x/lb`
  用 `/` 选 `src/d/a.txt` 会一个都不命中，`Rar.txt` 第 2565
  行写明日志掩码的尾分隔符 `\\` 仅 Windows、`/` 仅 Unix），但 `rn`
  是例外；我们统一两种都收。`rn` 全部没命中时我们与官方一样 exit 0（`cmd_rename`
  在 `plan.is_empty()` 时提前返回），名字统一走 `normalized_name()`（折
  `\`→`/`、去尾分隔符）。契约
  `cli_rename_skips_unmatched_pairs_and_accepts_both_separators`。
- **`-df` 连空目录一起删**：官方 `Rar.exe a -df arc.rar src` 结束后 `src`
  整个消失，而我们只删文件、把目录留在原地（旧注释还写着「directories are left
  in place, like WinRAR」，是错的）。官方对「目录里还剩被 `-x`
  排除的文件」会打印 `Cannot delete src\sub` 与 `Directory is not empty`
  并**保持 exit 0**，这一点也照做：`crates/rar-cli/src/cli/cleanup.rs` 的
  `delete_empty_source_dirs` 按路径深度倒序 `remove_dir`，非空就静默跳过，`a` 与
  `u` 两条 `-df` 路径都接上了。契约
  `cli_delete_after_df_removes_empty_source_directories`。
- **`-mt` / `--threads` 不设上限**：官方 `Rar.exe`/`UnRAR.exe`（6.23、7.30
  实测）拒绝 `-mt65`+（退 7），但我们接受任意正整数，只拒 0 与非数字；worker
  池按宿主 `available_parallelism` clamp、OS
  拒绝时退回单线程（`parallel::build_pool`），所以 `-mt100` 在 128
  核机器上正常、也不会 panic。这是**有意不追平官方**，别按官方把它修回 64。
- **`rar info` 的 `Quick open:` 行是扩展，官方没有可对拍的对象**：官方 CLI
  完全不报告 QO——6.23 与 7.30 Linux 实测 `lt`、`lt -v`、`vt`、`l` 均无此信息，
  `Rar.txt` 只有 `-qo` 写开关，二进制里也搜不到 “quick open”。该行取自主头
  LOCATOR 的 QO 偏移：`-qo+` 为 `yes`，RAR4、`-hp`、`-qo-` 为 `no`。别因为
  “官方没这行”删掉它，也别把它加进 `lt`——`lt` 的字节输出要跟 7.30 对拍； `info`
  本来就是 WinRAR 没有的命令，扩展行放这里不破坏任何对照。
