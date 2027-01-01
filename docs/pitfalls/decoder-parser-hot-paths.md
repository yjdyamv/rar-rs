# 解码器与解析器热路径

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **RAR5
  解码热路径的四个不变量**：解码速度靠四处结构，改动前先想清楚谁在付钱——①`BitReader`
  是**移位寄存器**（`u64` 里高位是未消费比特，一次 8 字节大端装载能填进 7
  个字节），所以 `peek_bits` 是一次移位、`skip_bits` 又是一次，别退回逐字节
  `copy_from_slice`：那是每次 peek 拷 8
  字节，实测约占总解码时间的四成；②`DecodeTable::quick` 把**码长和符号压进一个
  `u32`**（高 16 位码长、低 16 位符号），一个 `QUICK_BITS`
  前缀一次装载，拆回两个并行数组会让每个字面量多一次内存访问；③`SlidingWindow::copy_match`
  在**源不跨环尾**时走 memmove：`dist >= len` 是一次
  `copy_within`，`dist < len`（自我重叠）则先搬一个 `dist`
  周期的前缀、然后**倍增**（`done = dist; while done < len { copy_within(dst..dst+n, dst+done); done += n }`），代价从
  `len/dist` 次 memmove 降到 `log2(len/dist)`
  次；只有源跨环尾（每绕一圈最多一次）才退逐字节——逐字节版每字节一次掩码，是仅次于
  ① 的开销。别把倍增「简化」回「每次搬 `dist` 字节」：真实二进制里自我重叠只占
  0.26%，看不出差别，但 13 MB 全零这种长游程（`dist=1`）会退化成上百万次单字节
  memmove，端到端实测 **0.106 s → 0.047 s（−56%）**，13 MB 的 `abcd` 重复是
  −25%。契约 `copy_match_overlapping_is_the_repeating_pattern`（`window.rs`
  单元测试，扫 `dist∈{1,2,3,4,7}` × `len∈{1..4096}`
  逐字节比对周期）；④`get_output` 只留给原地调用，流式路径用
  `append_output_into` **直接追加到 staging**，少一次中间 `Vec`
  和它的分配。⑤**`SymbolReader::next` 的返回类型只许两字宽**：`RarError` 是 88
  字节，早先返回 `RarResult<Option<Symbol>>` 就是每个符号把这 88
  字节压一遍栈（一颗 13 MiB 成员约 660
  万次），实测占了符号流开销的一大半——现在错误装在 `SymbolReader::error` 里，由
  `take_error()` 在循环结束后取，`fail()` 挂
  `#[cold] #[inline(never)]`，热路径上只有两个字；⑥**热路径上的
  `peek_bits`/`skip_bits`/`fill`/`decode_symbol`/`next`/`decode_symbol`（`symbols.rs`
  那层）必须挂 `#[inline(always)]`，稀有半边（`decode_non_literal`）反而要
  `#[inline(never)]`**：`#[inline]` 只是提示，实测 LLVM 会把
  `huffman::decode_symbol` 留成外联调用，每个符号多吃一次调用和一次 24 字节 sret
  返回，强制内联后同机交替 A/B 是 −10~−17%（`ntoskrnl` 无过滤 m5 0.221→0.195
  s、text 13 MiB 0.084→0.072 s）。⑦`BitReader::consumed_bits()` 直接算
  `pos*8 - bits`，别用
  `byte_position()*8 + bit_position()`——后者每次带一次除法和一次取余，而块结束判断是**每个符号**都要问的；⑧**`next_symbol`
  要小到能被内联，`read_block_header` 必须 `#[inline(never)]`
  **：块头里建霍夫曼表是几百条指令，一旦被内联进 `next_symbol`，它就长到 LLVM
  不肯再往 `run_engine` 里塞——而 `next_symbol`
  是**每符号一次**的调用点，这一层外联调用就是每个符号白付的调用+返回。判据不是看源码长短而是数汇编：`cargo rustc -p rar-rs --release --lib -- --emit asm`
  之后在 `run_engine` 那一段里 `grep callq`，出现 `next_symbol`
  就说明没内联、出现 `read_bits` 就说明位读取也被踢出局（修好后只剩
  `read_block_header`
  一次，那是每成员几次的量级）。收益要按场景说清楚：合成语料（`decode_bench`
  三个语料的中位数）**+6~7%**，而 `ntoskrnl` 的 m5 真实归档只有
  **−1~2%**（长匹配多、符号数相对少），别把前者当成后者的承诺。契约：库内 580
  个单元测试中的往返类（`mt_tests::*`、`member_larger_than_shared_window_decodes`、`split_filter_records_decode_across_staging_boundaries`）覆盖正确性；性能对比必须用
  `--release` 且**交替跑两个二进制取最小值**，同机上单次运行抖动可达
  ±30%；仓库里能复现的解压基线是
  `cargo bench --bench decode_bench`（自建语料、固定种子、打印 CRC32 与 packed
  比例，`--keep` 会把归档留在临时目录好交给官方 `UnRAR` 对拍——官方的进程启动约
  0.10 s，端到端比 `t`/`x` 必须扣掉这个常数，否则会得出「官方更慢」的假结论）。
- **legacy 解码器（RAR
  2.x/3.x/4.x）的钱在「位读取」和「逐字节匹配拷贝」上**：`codec/legacy/lz.rs`
  那一套 `BitReader`/`Huffman`/`History` 同时喂
  `rar15`/`rar20`/`rar29`，它早先是**逐比特**的——`peek_bits` 对每一位算
  `bit_index / 8`、`bit_index % 8` 再 `input.get`
  一次（除法、取余、边界检查各一次），而 `Huffman::decode` 又用
  `for len in 1..=15 { code = (code<<1) | bits.read_bit()? }`
  走一遍，于是每个符号要十几次慢 peek；`History::copy_match` 则**逐字节**用
  `current_pos()` + `raw_byte`
  拷，长匹配退化成每字节一次边界检查。改法三件事：①`peek_bits` 一次装载至多 4
  字节（`shift+count ≤ 31`），`(word << shift) >> (32-count)`
  取出，尾部不足一个窗口时落到 `#[cold] peek_bits_short` 保留原来的
  `Error::Truncated` 边界；②`Huffman` 建 10 位前缀表
  `quick: Vec<u32>`（`(len<<16)|symbol`，0 = 未命中），命中就 `skip_bits`
  直接返回，长码走 `#[cold] decode_slow`——`rar4-m3` 实测 14 190 487 次命中 / 117
  469 次走慢路径；③`copy_match` 改成倍增：每轮
  `extend_from_within(len-offset..len-offset+step)`，`step = offset.min(剩余)`，`offset=0`
  仍按 1 处理、越过 `output_size` 的尾巴照旧进 `pending_match`、源早于
  `base_offset` 仍报 `match distance is out of range`。收益（同机 python
  交替计时，旧/新二进制各 9 次取最小/中位，`t -idq`）：`rar4-m3` **159.4 → 143.8
  ms**（官方 139.5）、`rar4-m5` **161.9 → 143.9**（官方 143.5）、`rar4-m3-s`
  **202.1 → 142.1**（官方 136.5）；`x`（含落盘，7 次）：165.1 → 149.7 / 167.2 →
  150.8 / 209.9 →
  153.2。注意**单次跑两次二进制会得出「没变化」的假结论**（这台机器同二进制抖动
  ±30%），必须交替跑；正确性靠 `codec::legacy`
  的往返测试（`rar15`/`rar20`/`rar29` 编码器逐字节回环，含 PPMd
  与滤波），另对官方 4.20 写的四档归档做过 sha256 逐文件比对。快表是按 10
  位建的，别只改 `QUICK_BITS` 而不重测 `decode_slow` 的占比。
- **RAR4 solid 成员搜索可以并行，胜负必须串行裁决**：没开 `parallel` 时的
  `search_solid_member_serial` 是**参照序**，并行版只改“何时算”不改“谁赢”——每个
  候选（plain LZ、逐个 `-mc` 过滤候选、PPMd 试压）都只读进入该成员之前的链状态
  （`history` 只借用、`levels` 各拿一份、被携带的 PPMd
  模型克隆或新建），结果再按 串行顺序排名（最小者胜、平局留靠前、PPMd
  严格更小才赢）。PPMd 试压因此可以 提前放弃：区间编码器只追加字节，超过当前 LZ
  最优（并行时是所有 LZ 候选共享的
  原子计数器）就必然输，放弃不可能改字节；并行版把 `limit` 换成那个活计数器，
  所以它**只能**让试压更早停，不能改判。成员超过
  `RAR29_PARALLEL_MEMBER_THRESHOLD` 时根本不进这条路（它自己的块级并行会把切片
  排到彼此后面）。契约：`solid_search_parallel_matches_serial`（同一链两种跑法逐
  字节相等，并覆盖 PPMd 胜、LZ 过滤胜、STORE 三条分支）。
- **v20 块级 MT：每块 fresh `ParseState`，按块序写位流**：RAR2.x 成员本就是 LZ
  块 序列（块间主符号 269 `EndOfBlock`、各自读表），块间唯一依赖是 `ParseState`
  （`old_offsets`/last-match）。编码时每块用**全新**状态、块窗口取
  `history ++ input[..块首]` 的末尾 `max_match_distance`，所以块间独立、分析可在
  压缩池上并行；解码端 `old_offsets` 虽跨块保留，但块只引用自己推入的偏移（陈旧
  槽位在编码器里是
  0/无效、永不引用），因此字节一致。建表与写块（`write_lz_block`）
  必须**按块序**串行。契约 `block_mt_matches_sequential`（串行 vs
  池化逐字节相等 + 解码回环）。**v15
  不能这样**：单连续自适应流，没有可分块边界。
- **DP 解析的价格表：按 `plan` 只算一次**：`optimal_parse_tokens` 的每个
  位置、每个长度槽都要问「这个长度的价格区间到哪结束」（`same_price_run_end`），
  早先它每次都回头去扫 `state.reps` 找「该距离是否在缓存里」并重算
  `length_bonus`——这两件事 `EncoderMatchState::plan` 在同一个位置已经算过一遍
  （`plan.cache_index` 是否 `Some` 就是「在缓存里」，`plan.fresh.bonus` 就是那个
  加成）。改成 `same_price_run_end(&plan, length, max_match)`
  之后逐字节相同，同机 交替 A/B：`ntoskrnl` 12.5 MiB `-ma5 -m5 -mt1` 与
  `-m3 -mt1`、30 MB 文本 `-m5`、 以及 `-mt16` 全部 **−4.5~−8.9%**（20 组归档
  sha256 全等）。解析器现在是单遍（旧的多遍重定价已删，见[压缩内核](compression-core.md)「重定价（多遍 DP）
  不值得」），别再按多遍估成本。**别试图再往前推**： 按 (位置, 距离)
  缓存重复距离探测结果（跨块复用 `match_length_at`）实测无收益 （每位置多 16
  字节流式流量比省下的远地址读更贵），预取未来位置的两个重复距离
  同样无收益（±13% 的机器抖动就能吃掉全部信号），把 `OPT_BLOCK_SIZE` 从 64 KiB
  降 到 16 KiB 只换来 3.7% 且改变字节——**DP 的 55%
  是远地址探测的缓存缺失加每步定价
  本身，不是数组足迹**。做这类对比必须交替跑两个二进制取最小值：同机抖动可达
  ±30%，单跑一轮会得出反的结论。
- **槽步进定价的融合版：一个 run 只解一次距离侧，参考实现必须留着当判据**：
  `optimal_parse_tokens`
  的每一步原本问两次——`same_price_run_end`（这个长度的价格 区间到哪结束）与
  `match_cost`/`estimated_match_cost`（那个 reach 值多少）——两次都 从 `plan`
  重新解一遍 `MatchShape`、一次 `encode_length_slot`（`leading_zeros`）、一次
  `distance_bits` 查表。但一个 run
  的**距离侧**（缓存槽的码长、新鲜距离的槽符号与额外
  位、长度加成、以及哪个长度走 repeat）对 run 里每个长度都一样，于是
  `SlotPricer::for_run` 把它一次分类好，`step` 每步只解长度槽：
  `bits = value.ilog2() - 2`、`sub = (value >> bits) & 3`、`slot = 4 * (bits + 1) + sub`、
  `natural_end = (((value >> bits) + 1) << bits) - 1 + 2 + bonus`——**槽号不需要
  `encode_length_slot`，也不需要 `last_value`**（`last_value` 的 `ilog2` 恒为
  `bits + 2`，sub 恒为同一次移位的结果）。 **唯一不能省的是 repeat
  截断**：`reach = min(…, repeat_length - 1)` 落到的槽可能比
  当前长度**更靠后**，那一格得按 `repeat_length - 1` 自己算，所以每 run 预解一次
  `price_of_one(repeat_length - 1)`（`Option`，可能根本不可编码）当
  `repeat_bound`； `run_end`
  截断则始终同槽，可以沿用本步价格。`same_price_run_end` / `match_cost` /
  `estimated_match_cost` / `shape` 全部保留为 `#[cfg(test)]` 的参照实现，
  `slot_pricer_tests`（4000 组随机
  `TokenPrices`/reps/last_length/距离/variant，逐长度 比对 reach、价格与
  `None`）是这道口子的闸门——把 `if reach > bound` 改成
  `if false && reach > bound` 它会立刻报
  `V50: left (161, Some(14)) right (156, Some(14))`。同理**不许动步数预算记账**：
  `MAX_PARSE_STEPS_PER_POSITION` 只数非最长者的步，reach
  序列一变预算就变、字节就变。 实测：packed 字节逐位相同（4 语料 × 3 档的 packed
  流 FNV 全等，`benches/ratiocheck.rs` 的 hash 列）， DP 阶段 −9.4%（wordtext
  m3）/ −9.6%（m5），端到端 wordtext m3 −8%、xml −6.4%、 dll-like −6.3%、x86syn
  −3.0%、text −1.4%、mixed/random 持平。
