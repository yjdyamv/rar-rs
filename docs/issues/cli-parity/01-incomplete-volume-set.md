# 01 — 卷集缺一卷时的读写：静默成功与退出码

Type: task Status: open (2026-12-05)

对分卷的写命令，我们**故意不跟**官方的 `Cannot modify volume`：`a`/`u`/`f`/`d` 都走整集重打包（原卷大小、编号、固实、注释、逐卷 RR、`.rev` 比例保留），见 `PLAN.md`「一致拒绝」两条。代价是这类命令必须把**整集**读出来，于是"卷集缺一卷"在我们这里是硬失败，而官方在原路径上本来
就不改写单卷——所以这里要对齐的不是"能不能写"，而是**退出码与消息**；更要紧的是**读命令不能静默成功**。

## 复现

```
mkdir t && cd t
python -c "import os;open('big.bin','wb').write(os.urandom(300000));open('o.txt','wb').write(b'other')"
rar a -v100k -y vol.rar big.bin      # vol.part1..part3（102400/102400/95656）
rm vol.part3.rar                     # 只剩前两卷
```

同一目录、同一份文件分别用我们的 `rar` 和官方 `Rar.exe 7.23 x64` 跑，结果如下（`RAR5` 指默认 `-ma5`，`RAR4` 是建档时加 `-ma4`）。

## 读命令（缺最后一卷）

| 命令          | 我们 | 官方 7.23 | 备注                                                        |
| ------------- | ---- | --------- | ----------------------------------------------------------- |
| RAR5 `t`      | 0    | 10        | 我们既没有报错也没有提示                                    |
| RAR5 `l`      | 0    | 10        | 我们列出表头与已扫描部分，缺的 `big.bin` 不出现              |
| RAR5 `x -o+`  | 0    | 10        | **一个文件都没写**，没有任何诊断                            |
| RAR4 `t`      | 6    | 10        | `RAR4: split member big.bin is missing its final volume`     |
| RAR4 `l`      | 0    | 10        | 同 RAR5 的 `l`                                              |
| RAR4 `x -o+`  | 6    | 10        | 有诊断，不落盘                                              |

`x` 不落盘是唯一让人放心的地方（没有半个文件），但退出码 0 会让脚本把"卷集不全"当成成功。

## 写命令（缺最后一卷）

| 命令                        | 我们 | 官方 7.23                                         | 我们的消息（尾部）                                                              |
| --------------------------- | ---- | ------------------------------------------------- | ------------------------------------------------------------------------------- |
| RAR5 `a vol.rar o.txt`      | 2    | **0**：新建一个 74 B 的 `vol.rar`（只含 `o.txt`），part1/part2 原样不动 | `open: RAR format error: archive is missing a volume: member 'big.bin' continues past the last volume` |
| RAR5 `a vol.part1.rar o.txt`| 2    | **4**：`ERROR: Cannot modify volume`              | 同上                                                                            |
| RAR5 `u vol.rar o.txt`      | 2    | 0（同 `a`，新建 base 名）                          | `open staged archive for append: …`                                             |
| RAR5 `d vol.rar big.bin`    | 2    | 6                                                 | 同 `a`                                                                          |
| RAR5 `ch -z vol.rar`        | 2    | 10                                                | 同 `a`                                                                          |
| RAR5 `rr -rr1 vol.rar`      | 2    | 10                                                | 同 `a`                                                                          |
| RAR4 `a` / `u vol.rar`      | **9**| 0（同 `a`，新建 base 名）                          | `Cannot find volume …\.vol.tmp\vol.part2.rar` + `big.bin              - checksum error` |
| RAR4 `d` / `ch` / `rr`      | 2    | 6 / 10 / 10                                       | `RAR4: split member big.bin is missing its final volume`                         |

每个写用例前后都对比了两卷的字节（大小 + sha256 前缀）：**我们的失败路径没有改动磁盘**，官方在 base 名用例里多出一个独立的新单卷归档。

## 判读

- **官方把 base 名当新档名**：`a vol.rar` 时 `vol.rar` 这个文件不存在，官方直接造一个新的单卷归档，把已有的 `vol.part1/2` 留在原地——卷集被静默"分叉"了。这行为能跑通但语义含糊；我们选择发现卷集后拒绝，方向更保守，缺的是官方那样的码与消息。
- **`Cannot modify volume`（4）**：官方对"按 `partN` 命名的卷"拒绝改写，用的正是我们 `EXIT_LOCKED` 的 4。我们现在把它落成格式错误 2，等于把"不允许改单卷"说成了"归档坏了"。
- **`d`/`ch`/`rr` 的 6/10/10**：官方语义是"打不开"或"没有可改的东西"，我们是统一的格式错误 2。
- **RAR4 的 `a`/`u` 消息**：不仅码不对（9），还把内部暂存目录 `.vol.tmp\vol.part2.rar` 漏给了用户，并用逐成员 `checksum error` 表达"缺卷"——这两点都是诊断问题，不是能力问题。
- **读命令的静默成功是最该先修的**：`t`/`l`/`x` 返回 0 而什么都没做，属于"看起来成功"的错误信号。

## 待定

1. 读命令：缺卷时按官方给 10，并打印官方的 `Cannot find volume <path>` 形态；`l` 也一起（官方 10 也不列表）。
2. 写命令：参数是 `partN` → 4（`Cannot modify volume`）；参数是 base 名 → 与官方 6/10 对齐，或保持拒绝但换成官方的消息形态（倾向前者，码对齐比语义对齐便宜）。
3. RAR4 写路径：用户可见消息里不得出现 `.vol.tmp` 暂存路径；缺卷统一用 `Cannot find volume <name>`。

## 相关

- 拒绝点：`crates/rar/src/format/rar5/extract/open.rs:760-766`（`builder.pending` 存在时拒绝）、
  `crates/rar/src/format/rar4/mod.rs:168`（`split member … is missing its final volume`）、
  `crates/rar-cli/src/ops.rs:1190`（`Cannot find volume` 的既有形态）。
- 策略背景：`PLAN.md`「一致拒绝」的分卷 append / 分卷删除两条（完整卷集上我们比官方多做整集重打包，这是有意为之，不是本议题要改的东西）。
- 退出码口径：[`docs/CLI.md`](../../CLI.md) 的「Exit codes」表（4 = archive locked / 6 = open error / 10 = no files found）。
