# 解码与解析热路径

[约束目录](../PITFALLS.md) · [压缩内核](compression-core.md) · [RAR5 解码](rar5-decoding.md) · [原始测量](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/pitfalls/decoder-parser-hot-paths.md)

优化目标是减少**每个符号**和**每个匹配**的工作。先固定压缩字节，验证解码结果、截断错误和历史窗口行为，再比较性能。

## 解码

| 路径 | 快路径 | 不能省略的检查 |
| --- | --- | --- |
| RAR5 位读取 | `u64` 移位寄存器的高位保存未消费的比特；按 `pos * 8 - bits` 计消费量 | 区分预取和实际消费，尾块不能越界 |
| Huffman | 前缀表用一个 `u32` 同时保存码长和符号 | 长码走慢路径，不能把表未命中当成合法符号 |
| [滑动窗口](../../crates/rar/src/codec/primitives/window.rs) | 不重叠时一次复制。自重叠时先复制一个周期，再倍增已生成的前缀 | 环尾、距离 1、短周期、跨输出边界。`copy_match_overlapping_is_the_repeating_pattern` 验证逐字节结果 |
| [符号读取](../../crates/rar/src/codec/lzss_huff/decoder/symbols.rs) | 短返回值，错误放在 `SymbolReader`。块头解析与少见分支独立 | 循环结束后调用 `take_error()`，不能把解码失败当作正常流尾 |
| 流式输出 | `append_output_into` 直接追加到输出缓冲区 | 等待滤镜跨度完整再输出；检查跨缓冲区的记录 |
| [旧格式 LZ](../../crates/rar/src/codec/legacy/lz.rs) | 位读取最多装载 4 字节，Huffman 使用 10 位前缀，重叠匹配分段扩展 | 不足一个窗口时保留截断错误。跨输出上限的匹配进入 `pending_match`，历史之前的距离仍要报错 |

重复零字节和实际二进制都要测。早期 13 MB 全零样本用倍增复制后从 106 ms 降到 47 ms；同样的改动在自重叠稀少的程序文件上并不显著。检查内联时用 release 汇编确认 `next_symbol` 等调用是否仍在每符号循环内，不能只看 `#[inline]`。

## 旧格式并行写入

- **RAR 1.5** 是连续自适应流，没有独立块边界。
- **RAR 2.x** 的 LZ 块可并行分析。每块从新 `ParseState` 开始，只引用本块引入的偏移；窗口包含前序历史。按块序建表和发射，见 `block_mt_matches_sequential`。
- **RAR 3/4 固实成员**的 LZ、滤镜和 PPMd 候选从相同的成员前状态出发。按串行顺序决胜，平局保留靠前候选。PPMd 输出只会增长，达到不能胜出的大小时可放弃。`solid_search_parallel_matches_serial` 要求两种执行方式逐字节一致。

## 动态规划定价

[SlotPricer](../../crates/rar/src/codec/lzss_huff/encoder/parse/optimal/priced.rs) 对一组连续长度只分类一次距离。缓存索引、距离价格和长度修正来自同一个计划，不再逐长度搜索重复距离。

1. 同一长度槽内的普通截断可以沿用当前价格。
2. 遇到重复上次匹配的边界时，`repeat_length - 1` 可能在另一槽，甚至无法编码。单独计算 `repeat_bound`，保留 `None` 情形。
3. `MAX_PARSE_STEPS_PER_POSITION` 只对非最长候选计步。到达位置序列变化也会改变预算和压缩字节。保留测试用的慢实现，运行 `slot_pricer_tests` 逐长度对比价格和可达位置。

测量用 [decode_bench](../../crates/rar/benches/decode_bench.rs) 和 [ratiocheck](../../crates/rar/benches/ratiocheck.rs)。区分解码、落盘和进程启动时间；不要把单次 `t` 与内核基准直接比较。
