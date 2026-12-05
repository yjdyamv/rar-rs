# 卷集缺一卷：读写各该退几

Type: task
Status: fixed (2026-12-05) — `t`/`x`/`l`/`d`/`a` match 7.23 on both formats (RAR4
lists what the present volumes carry); `p` (RAR4), `ch` and `rr` still differ and are
listed under 剩余差异.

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
| `p` | 6 | 3 | 6（RAR5）/ 2（RAR4，见剩余差异） |
| `l` | **0**，正常列出在场卷的成员 | 0 | 0 |
| `d` | 4 `Cannot modify volume` | 4 | 4 |
| `ch` | 6 | 6 | 4 |
| `rr` | 0 | 0 | 4 |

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
   缺卷时 `p` 一律走「流一段 + 报缺卷」那条路径（不再只在目录为空时走），RAR4 的截断
   成员由 `read.rs` 允许短流（`packed_size < unpacked_size` 且分片和等于 `packed_size`
   时跳过尺寸校验，让 CRC 报出短缺）——此前它死在 STORE 等长校验上、退 2、一个字节也
   没输出。
3. 写命令开暂存副本时遇到缺卷，报官方措辞 `Cannot modify volume`、退 4（不再漏
   `.vol.tmp` 路径），`a`/`u`/`f`/`d`/`ch`/`rr` 一致。
4. 回归测试沿用 `crates/rar-cli/tests/cli_behavior/parity2.rs` 里的四个用例（它们原本就
   按官方 6.23 的行为写：`t`/`x` = 6 + `Cannot find volume` + `checksum error`、
   `l` 成功），只把 `p` 的断言改成"只保证卷名那行"，因为见下。

## 剩余差异

- `ch`（两种格式）与 `rr`（两种格式）：我们退 4 `Cannot modify volume`，7.23 退 6 / 0。
  这不是缺陷而是策略：集级命令按 `PLAN.md` 的「一致拒绝」整集重打包，缺卷无法重打包。
  要对齐得先决定是否允许 `ch`/`rr` 只改被给到的那一卷（7.23 在 RAR4 上确实这么干，
  打印 `Done` 却仍退 6）。
- `p`（RAR5）：我们退 6、只打卷名那行、stdout 为空；7.23 会先流出在场卷解出的
  204 491 字节再打成员行。RAR4 已经流了（见下），RAR5 还差一点：RAR5 的容错目录不发布
  截断成员（只靠快速目录列出），所以 `p` 没有可复制的东西。要补的是让 RAR5 的分卷合并
  也发布截断成员。
- stdout 字节数：RAR4 `p` 我们 204 731 B、官方 204 632 B（差 99 字节，未查）。
- RAR4 `l` 在缺**中间**卷时，头部仍是 `Details: RAR 4`（缺 `, volume`）且表尾卷号列为空，
  因为 `discover_volumes` 遇洞即停、目录只认得第 1 卷；成员行本身与官方一致。
- 基名寻址见上：我们 6 + 缺卷名，7.23 为 10 `Cannot open`。

## 复现

```bash
rar a -v40k -y vol.rar big.bin        # 200 000 字节随机内容 → 5 卷
rm vol.part5.rar                      # 或删中间任一卷
rar t vol.part1.rar; echo $?          # 6，两行诊断
rar l vol.part1.rar; echo $?          # 0
rar a vol.part1.rar o.txt             # 4 Cannot modify volume
```

## 相关

- 拒绝点：`crates/rar-cli/src/ops.rs` 的 `open_reader` / `bad_archive_error` /
  `print_members`，`crates/rar-cli/src/bin/rar/edit.rs` 的 `open_editor_or`。
- 库侧措辞与判定：`crates/rar/src/error.rs::missing_volume_member`，
  `crates/rar/src/format/rar5/extract/open.rs` 的 `builder.pending` 检查。
- `docs/PITFALLS.md` 的"缺卷不是损坏"条目；`docs/CLI.md` 退出码 4/6 两行。
