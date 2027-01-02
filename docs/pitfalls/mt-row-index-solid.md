# 多线程行索引与固实成员

[约束目录](../PITFALLS.md) · [压缩内核](compression-core.md) · [行索引](../../crates/rar/src/codec/lzss_huff/encoder/parse/optimal/row_index.rs) · [切片调度](../../crates/rar/src/codec/lzss_huff/encoder/chunked.rs)

并行路径按位置建立共享索引，再把输入分给工作线程。**切片不是新的归档成员**。区分成员、窗口、切片与动态规划块，尤其是跨边界的距离和滤镜起点。

## 构建与查找

1. 按连续位置区间统计各桶数量。合并前缀和，为每个区间确定独立的写入范围。
2. 并行写入 `positions`、`slot` 和 `avail`，保持桶内位置递增。`PlaceTargets` 的安全条件是工作线程写入互不相交的位置，且底层分配在构建期间不移动。变更字段、分块或生命周期时重新检查。
3. 查询时直接用 `slot` 定位，以 `avail` 取得同桶前驱数。`avail` 饱和到 `u16::MAX`。不要每次查找都重新二分或随机读取桶起点。

行索引默认使用 20 位桶号，和顺序 BT4 的表宽不同。增加桶数减少碰撞，却同时增加每个构建分块的计数表。评估时分开计构建、查询和压缩流大小。

## 边界与状态

| 边界 | 处理 |
| --- | --- |
| 进入多线程路径 | `MT_MIN_MEMBER_SIZE` 为 1 MiB。还要看可用线程、窗口和调用路径；达到阈值不保证并行更快 |
| 切片 | 调度按整批工作量分摊，默认参考下限 128 KiB、上限 512 KiB。调用方限制与尾部均分会影响实际长度 |
| 动态规划块 | `MT_DP_BLOCK_SIZE` 为 48 KiB。每个子块的长程查询使用该块起点的绝对位置，见 `windowed_priced_parse_probes_long_range_with_an_absolute_anchor` |
| 固实链 | 行索引只看到当前输入。前一成员的重复依赖保留的窗口与长程历史。开始新成员时不能沿用以旧帧为基准的树。见 `solid_members_share_the_window_through_mt` |
| 滤镜 | 固实与独立成员优先共用 `best_combined_specs`。仅按整项抽样可能漏掉局部适合 x86 或 Delta 的区段 |

## 已验证的取舍

以下是[历史样本](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/pitfalls/mt-row-index-solid.md)的结果，不是默认值或跨平台指标。

- `ntoskrnl` 的固实压缩改用逐块滤镜选择后，输出从 7,257,425 降到 6,839,224 字节。把 Delta 候选从 11 种裁到 5 种，另一次试验只省 17 ms，却多出 43,692 字节。
- `ntdll` 约 2.5 MiB。并行从 593 ms 降到 176 ms，输出却从 990,282 增到 1,014,263 字节。增加搜索深度只能挽回部分损失，切片还会改变初始定价。
- 贪婪搜索的距离早退移植到代价解析后，样本从 5,911,145 增到 6,113,355 字节。代价解析需要在较短的近匹配和较长的远匹配之间选择。见 [ADR 0012](../adr/0012-deferred-distance-adjudication.md)。
