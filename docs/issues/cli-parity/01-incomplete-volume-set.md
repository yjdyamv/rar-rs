# 卷集缺一卷：读写各该退几

Type: task
Status: fixed (2026-12-09) — `t`/`x`/`l`/`d`/`a`/`p`/`ch`/`rr`/`cw` match 7.23 on both
formats: read commands list/stream what the present volumes carry, `ch`/`rr` rewrite only
the volume they are given, and the remaining differences are listed under 剩余差异.

## 现象

分卷集少一卷（删掉 `vol.part3.rar`，或删掉最后一卷）之后，用 `part1` 或基名访问：

| 命令 | 我们（修前） | 官方 7.23 |
| --- | --- | --- |
| `t`（丢最后一卷） | 10，且**不打任何消息** | 6 `Cannot find volume vol.partN.rar` + `<成员> - checksum error` |
| `x`（丢最后一卷） | **0**（静默成功，什么都没写） | 6，同上 |
| `t`/`x`/`p`（中间少一卷） | 6，消息正确 | 6，消息相同 |
| `l` | 0（列出在场卷的成员） | 0，相同 |
| `a` / `d` | 2（RAR5）/ 9（RAR4，消息里漏出暂存路径 `.vol.tmp`） | 4 `ERROR: Cannot modify volume` |
| `ch` / `rr` | 2 | 0（只改被给到的那一卷） |

修前的 10/0 不是"两种风格"，而是同一个缺陷的两种表现：块级扫描在"数据延续到下一卷"
处停下后，容错（salvage）扫描把该成员丢掉，目录为空——`t` 于是 "No files" 退
10，`x` 看出没有成员可写、退 0。脚本因此无法区分"读完了"和"集是坏的"。

## 官方语义

以 `part1` 定位、随机 300 000 字节、`-v100k`（4 卷），删最后一卷或中间任一卷。下表是
**删最后一卷**、显式给 `part1` 的实测（7.23 为准，6.23 附注）：

| 命令 | 7.23 | 6.23 | 修后我们 |
| --- | --- | --- | --- |
| `t` | 6 | 3（先流一遍再报 `Total errors: 1`） | 6 |
| `x` | 6 | 3（同上） | 6 |
| `p` | 6 | 3 | 6，先流出现场卷的字节再报 |
| `l` | **0**，正常列出在场卷的成员 | 0 | 0 |
| `d` | 4 `Cannot modify volume` | 4 | 4 |
| `ch` | 6（只改被给到的卷） | 6 | 0（只改被给到的卷） |
| `rr` | 0（只改被给到的卷） | 0 | 0 |

`ch`/`rr` 的"只改被给到的卷"包括注释（`ch -z`）与内联恢复记录（`ch -rr`）：官方
6.23/7.23 都退 0、打 `Done`，别的卷字节不变，`cw` 立刻能读出新注释。

`t`/`x`/`p` 的诊断是两行：`Cannot find volume vol.partN.rar` 与
`big.bin              - checksum error`。`l` 完全不报错——官方拿成员头里的名字、大小、
时间正常列一行，这就是这条议题最后修掉的那处（我们此前打一行
`ERROR: RAR format error: RAR4: split member …` 然后什么都不列）。

基名寻址是另一件事：`vol.rar` 本身不存在时，7.23 对 `t`/`l` 都是 10
`Cannot open vol.rar`（“没有这个文件”），与缺卷无关；我们按设计把基名解析成在场分卷，
因此走的是缺卷那条路（6 + 缺卷名）。

## 修法

1. 严格打开遇到缺卷不再退到容错扫描：`ops::open_reader` 直接交给
   `bad_archive_error`，后者用 `rar_rs::error::missing_volume_member` 认出 RAR5
   （`member '<名字>' continues past the last volume` / `starts before the first volume`）
   与 RAR4（`split member <名字> is missing its final volume`）两种措辞，打出缺卷名与
   成员行、退 6。缺卷名取**最后一个在场卷**的下一个——`discover_volumes` 遇洞即停，丢
   最后一卷时它仍返回全部在场卷，用第一个会错报成 `part2`。
2. `l` 与 `p` 仍走容错目录：前者要列出、后者要先流出一段（官方正是这么做的）。
   `ensure_complete_catalog` 因此继续吞掉快速目录重建的失败——它现在只服务"列出"。
   缺卷时 `p` 一律走「流一段 + 报缺卷」那条路径（不再只在目录为空时走）：它直接用
   `open_reader_for_print` 已经打开的容错 reader（`keep_broken: true`，`-p` 密码也在
   其中），不再另开只读快速目录的 reader——快速目录里每个成员只有"整段数据都在第 0
   卷"的单个 chunk，读第一个就短读，一个字节也出不来。为此两种格式的容错目录都发布
   截断成员：RAR4 由 `SplitMerge::finish` 发布，RAR5 由 `rebuild_catalog_capped` 把
   `builder.pending` 推进 `entries`（以前只在 `!salvage` 时报错时看它）。成员保留的是
   每卷真实的 chunk，所以 `read_packed` 能把在场卷的字节依次读完，再由成员 CRC 报出
   短缺。头部加密（`-hp`）的成员是一条跨卷的 AES-CBC 密文流，在场卷的字节数未必是 16
   的倍数：允许截断时先把密文按 16 字节向下取整再解密，完整的块照解，缺的那半块本就
   没法解——官方流出的正是这段前缀（同一 fixture 204 368 B，逐字节相同）。是否缺卷只认严格打开失败的原因（`missing_volume_member`）：完整的卷集最后
   一段之后同样没有文件，按文件名推断的旧写法会让每个完整卷集的 `p part1` 也退 6。
3. 写命令开暂存副本时遇到缺卷，报官方措辞 `Cannot modify volume`、退 4（不再漏
   `.vol.tmp` 路径），`a`/`u`/`f`/`d`/`ch`/`rr` 一致。
4. `ch`/`rr`/`cw` 在缺卷集上也是**单卷**手术（官方实测只改被给到的那一卷、退 0 打
   `Done`）。`ch` 因此有两条旁路（`crates/rar-cli/src/bin/rar/edit.rs` 的
   `recovery_only`/`comment_only`）：内联记录用 `insert_volume_recovery_record` /
   `insert_legacy_volume_recovery_record`，注释用 `rar_rs::set_volume_comment` —— RAR5
   把 `CMT` 块插在**主头之后**（`crates/rar/src/format/rar5/splice.rs`；放到 ENDARC
   之前官方读不到），并给 locator 的 QO/RR 偏移加上同样的位移，RAR4 复用
   `apply_multivolume_edits`（`rescan = false`，提交后不再重扫整集）。容错打开的
   `volume_paths` 遇洞即停，而这个列表决定 `stale_volume_paths` 保留哪些文件，所以
   单卷改写前先用 `fs::volume::present_volume_paths` 换成"磁盘上真实存在的每一卷"
   ——否则洞之后的卷会被当成残卷删掉。RAR4 `cw`（读注释）在缺卷集上也走容错打开。
5. 回归测试沿用 `crates/rar-cli/tests/cli_behavior/parity2.rs` 里的四个用例（它们原本就
   按官方 6.23 的行为写：`t`/`x` = 6 + `Cannot find volume` + `checksum error`、
   `l` 成功）；`printed_missing_volume_reports_once_and_exits_6` 现在断言 `p` 的 stdout
   是成员的存储前缀、stderr 带卷名与成员行。

## 剩余差异

- 缺卷集的**卷号标签已对齐**：`Details: …, volume` 与表尾的 `volume N` 现在取自容器
  （`ArchiveReader::is_volume_set`，RAR4 `MHD_VOLUME` / RAR5 卷号位）和**被给到的那一卷
  的文件名**，不再取自"磁盘上找到几卷"——遇洞即停的 `discover_volumes` 会把它算成 1。
  回归 `cli_behavior::volumes::cli_listing_keeps_the_volume_labels_of_a_set_with_a_hole`
  （`part1` 的标签、`part4` 的卷号）。
- 余下一条 `l`：缺中间卷时给**非首卷**（如 `part4`），我们列的是第 1 卷的成员，官方列
  该卷自己的（`c.bin`；表尾 `0  volume 4  0`）。原因是读取时把打开的路径映射成
  `discover_volumes` 的第 0 卷，而该列表遇洞停在 `part1`；完整套系上 `l part4` 已与
  官方一致（`parity2::…`）。修法要从被给到的文件开始扫描并仍然按它的卷号取片段，
  属于读取路径的重构，单独处理。
- 基名寻址见上：我们 6 + 缺卷名，7.23 为 10 `Cannot open`。这是刻意放宽
  （`PLAN.md` 的「放宽便利」）：`a set.rar -v…` 收基名，读命令就该同义；
  回归 `cli_behavior::volume_base_name::base_name_addresses_the_set_like_the_first_part`
  同时钉住"完整套系基名可读"与"缺卷时基名报缺卷"。

## 复现

```bash
rar a -v40k -y vol.rar big.bin        # 200 000 字节随机内容 → 5 卷
rm vol.part5.rar                      # 或删中间任一卷
rar t vol.part1.rar; echo $?          # 6，两行诊断
rar l vol.part1.rar; echo $?          # 0
rar a vol.part1.rar o.txt             # 4 Cannot modify volume
rar ch -rr5% vol.part1.rar            # 0 Done，只改 vol.part1.rar
rar ch -zcmt.txt vol.part1.rar        # 0 Done，注释落在第 1 卷
rar cw vol.part1.rar                  # 0，打印注释
```

## 相关

- 拒绝点：`crates/rar-cli/src/ops.rs` 的 `open_reader` / `bad_archive_error` /
  `print_members` / `print_missing_volume_prefix`，`crates/rar-cli/src/bin/rar/edit.rs`
  的 `open_editor_or`。
- 单卷手术：`crates/rar/src/format/rar5/splice.rs`、
  `crates/rar/src/archive/volume_comment.rs`、
  `crates/rar/src/archive/rar4_edit/engine.rs::apply_multivolume_edits`、
  `crates/rar/src/fs/volume.rs::present_volume_paths`。
- 库侧措辞与判定：`crates/rar/src/error.rs::missing_volume_member`，
  `crates/rar/src/format/rar5/extract/open.rs` 的 `builder.pending` 检查。
- `docs/PITFALLS.md` 的"缺卷不是损坏"条目；`docs/CLI.md` 退出码 4/6 两行。
