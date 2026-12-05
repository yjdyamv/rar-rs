# 卷集缺一卷：读写各该退几

Type: task
Status: fixed (2026-12-05) — reads and `a`/`d` now match 6.23/7.23; `ch`/`rr` refuse
where official rewrites the single volume, and `p` cannot name the member when the
tolerant catalog is empty.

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

## 官方语义（6.23 与 7.23 实测一致）

以 `part1` 定位、随机 200 000 字节、`-v40k`（5 卷）为例，删最后一卷或删中间任何一卷：

- `t` / `x` / `p` → **6**，stderr 两行：`Cannot find volume vol.part5.rar`
  （或实际缺的那一卷）与 `big.bin              - checksum error`；`p` 先把在场卷里能解的
  数据流到 stdout，再打这两行。
- `l` → **0**，照常列出在场卷里读得到的成员（官方不把缺卷当列目录的失败）。
- `a` / `d` → **4**，`ERROR: Cannot modify volume`。
- `ch` / `rr` → **0**：它们只重写被给到的那一卷，缺卷不影响。
- 基名（`vol.rar` 这个文件本身不存在）→ `t`/`l` 是 **10** `Cannot open vol.rar`：
  这是"没有这个文件"，与缺卷无关。

## 修法

1. 严格打开遇到缺卷不再退到容错扫描：`ops::open_reader` 直接交给
   `bad_archive_error`，后者用 `rar_rs::error::missing_volume_member` 认出 RAR5
   （`member '<名字>' continues past the last volume` / `starts before the first volume`）
   与 RAR4（`split member <名字> is missing its final volume`）两种措辞，打出缺卷名与
   成员行、退 6。缺卷名取**最后一个在场卷**的下一个——`discover_volumes` 遇洞即停，丢
   最后一卷时它仍返回全部在场卷，用第一个会错报成 `part2`。
2. `l` 与 `p` 仍走容错目录：前者要列出、后者要先流出一段（官方正是这么做的）。
   `ensure_complete_catalog` 因此继续吞掉快速目录重建的失败——它现在只服务"列出"。
3. 写命令开暂存副本时遇到缺卷，报官方措辞 `Cannot modify volume`、退 4（不再漏
   `.vol.tmp` 路径），`a`/`u`/`f`/`d`/`ch`/`rr` 一致。
4. 回归测试沿用 `crates/rar-cli/tests/cli_behavior/parity2.rs` 里的四个用例（它们原本就
   按官方 6.23 的行为写：`t`/`x` = 6 + `Cannot find volume` + `checksum error`、
   `l` 成功），只把 `p` 的断言改成"只保证卷名那行"，因为见下。

## 剩余差异

- `p`：容错目录为空时拿不到成员名，所以只打 `Cannot find volume <卷>`，不流数据、也没有
  成员行；官方保留了成员头，会先流一段再打两行。
- `ch` / `rr`：官方 0（只改一卷），我们 4（集级命令是整集重打包，缺卷无法重打包）。这是
  `PLAN.md` 的"一致拒绝"决定，不是回归。
- 基名：官方 10 `Cannot open vol.rar`（文件不存在），我们按设计把基名解析成在场卷并报缺卷
  （6 + 缺卷名）。基名寻址是我们有意保留的便利。
- `l`（RAR4，缺卷）：我们打一行 `ERROR: RAR format error: RAR4: split member …` 后退出 0，
  官方静默列出。RAR4 的 `SplitMerge` 没有容错目录，暂时列不出成员。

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
