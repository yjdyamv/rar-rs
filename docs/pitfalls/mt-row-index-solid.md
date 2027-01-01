# MT 行索引与 solid 成员

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **solid 成员必须走逐块滤镜选择器**：`try_solid_filters` 原来调的是整成员探针
  `lzss_huff::solid_filter_specs`（`filter_transform_wins` + 3 % 余量），它在
  ntoskrnl 上**不选 x86 滤镜**，于是 solid 比自己的非 solid 还大 487 KB
  （7,257,425 vs 6,770,399，官方 6,712,267）。改成先调
  `lzss_huff::best_combined_specs`（与非 solid 同一个逐 64 KiB `block_stats`
  判据）、失败才回退探针后：6,839,224。**新增 solid 路径时，滤镜 决策要和非
  solid 共用同一个选择器**，否则整条链白丢 6 %。
- **行索引的桶定位要 O(1)**：`collect` 原来每次位置都 `hash → starts[hash]`（4
  MB 随机）再 `partition_point` 二分找桶尾，19 B/位置里有一半是这次定位。 现在
  build 时顺手写 `slot[pos]`（该位置在自己桶里的下标），查询只需
  `index - starts[hash]` 得到可用候选数。collect 2.75 s → 1.55 s（整文件 depth
  64），输出逐字节不变。**多写 6 B/位置的构建成本是赚的**。
- **行索引 build 可以按连续位置区间并行**：分块统计桶计数 → 串行合并前缀和 →
  给每块一个写游标 → 并行填 `positions`/`slot`（块内位置递增保证桶内顺序不变）。
  155 → 82–90 ms。块数上限 8（16 块 123 ms，合并流量压过收益），每块最小 1
  MiB。这是本模块唯一需要 `unsafe impl Sync` 的地方（写区间互不相交），
  改结构体字段时要重新检查这个不变量。
- **MT 切片下限对齐官方的 128 KiB**：官方 wave 粒度是 `threads × 128 KiB`
  （`FUN_14004264c`），我们原来是 2 MiB 地板，13.9 MB 的成员永远只有 7 片，
  `-mt8`/`-mt16`/`-mt24` 同速（waves 600–620 ms）。降到 128 KiB 后 48 片， mt24
  1065 → 620 ms。**还要按整 wave 取整**：`div_ceil(waves * workers)`， 否则 48
  片后面挂一个 16 字节的尾片独占一整波。
- **单成员 MT 不值得喂长表，solid 链必须喂**：`LONG_RANGE_INSIDE_MEMBER = false`
  让 `entry_len == 0`
  的成员跳过采样长表——比例一个字节不变（行索引本身 就能覆盖整个窗口），wall 省
  10–12 %。但**上一个成员的字节不在 `data` 里**， 行索引看不到，solid
  链只能靠长表；早期"直接关掉"的写法会把
  `solid_members_share_the_window_through_mt` 弄挂。
- **第 5 字节过滤必须进 hash，别做候选循环里的过滤**：给 `RowIndex` 加一条与
  `positions` 对齐的 `key` 流（5 字节 hash 的高 8 位），在候选循环里 `continue`
  是安全的（前缀不同 ⇒ 长度 ≤ 4 ⇒ 不可能超过 `best_length`），但在 ntoskrnl 上
  几乎从不命中，多一条 14 MB 流反而 1.56 s → 1.96 s。要省得让 hash 本身吃掉第 5
  字节。
- **桶位数不是 MT 的速度杠杆**：`HASH_BITS`（`RowIndex` 的桶位数，
  `codec/primitives/match_finder.rs`）20 → 21 后 `waves` 仍是 300–305 ms
  （收集成本被内存流吃住，不是被候选数），`row_index` 反而 85 → 125 ms （计数表
  8 块 × 8 MB），总体 wall 616–649 → 615–628 ms、体积 5,911,145 → 5,910,583。21
  位唯一的好处是 20 位的哈希碰撞会占掉 `depth` 预算（碰撞项在
  长度检查里被丢掉），所以更高 depth 下差距会放大；为这点收益付双倍的 build
  内存不划算，留在 20 位。
- **小成员的 MT 不是「开了就赚」**：`encode_with_filters_mt` 的门槛是
  `mt_min_len()`（`RAR_RS_MT_MIN_LEN`），当时默认 8 MiB、现为
  `MT_MIN_MEMBER_SIZE` （1 MiB）。8 MiB 看着保守，但把 ntdll（2.5 MiB）放进来是
  593 → 176 ms（3.4x）却 990,282 → 1,014,263（**+2.4%**）。拆两项：升
  `RAR_RS_MT_DEPTH` 64 → 128 → 256 是 1,014,263 → 1,009,464 → 1,005,938（187 /
  238 ms），即**候选质量占 0.8 pp** （行索引有界 depth vs 顺序路径的 BT4
  树）；剩下的 1.6 pp 在切片本身—— 2.5 MiB 被切成 24 片 ×105 KiB，每片一个 DP
  块、价格从头估，而顺序路径 4 MiB 一个 chunk 只起一次价。想在 1–8 MiB 档拿到 MT
  的速度，得先做**跨片价格携带**
  或按整成员频次预算价，单纯降 `RAR_RS_MT_MIN_LEN` 是拿比例换时间。
- **滤镜通道扫描里别用 `i % channels`**：`block_stats` 选 delta
  通道时对每个字节取模 选 lane，11 个通道 × 全成员 = 1.5
  亿次整数除法，成了编码前最大的一块串行成本。 改成「按 lane 起头、步长 =
  channels」的走法后算术完全等价（同一 `prev` 初值、
  同一比较顺序，体积逐字节不变 5,911,145），mt24 wall 616–652 → 570–603 ms。
  写这种"每字节多次扫描"的判据时，先确认循环里没有除法/取模。
- **别为了「省一次随机读」去查桶起点表**：`collect` 原来用
  `slot[pos] - starts[hash(pos)]` 算可用候选数，每位置要随机读一次 4 MB 的
  `starts`；改成与 `positions` 平行的 `avail: Vec<u16>`（每位置同 hash 前驱数，
  饱和到 u16::MAX）后是一条顺读流，**位相同**（mt1 5,780,169 / mt24 5,911,145
  不变），mt8 876 → 772–792 ms、mt16 682 → 657–673 ms、mt24 570–604（噪声内）。
  build 端多写 2 B/位置（row_index 80–90 → 92–115 ms），净赚。
- **别裁剪 delta 通道候选集**：把 `BLOCK_DELTA_CHANNELS` 从
  `[1,2,3,4,5,6,8,9,12,16,32]` 收到 `[1,2,4,8,16]`，mt24 只从 578 → 561 ms （−17
  ms），体积却 5,911,145 → 5,954,837（**+43.7 KB / +0.74%**）——ntoskrnl 的块里
  3/5/6/9/12/32 通道确实会赢。这条成本不能靠"少扫几个通道"来省，
  要省就得像官方那样少发记录（判据层面），而不是少算候选。
- **官方的提前退出不能照搬到代价 DP 上**：`FUN_1400468d4` 里
  `best > 2 && distance > best * 0x4000 && length < best + 5` 就直接 return，
  因为它是**贪婪**解析、远距离同长度匹配不值得。我们照搬进 `collect` 后 ntoskrnl
  mt24 体积 5,911,145 → **6,113,355（+202 KB / +3.4%）**，速度没有变好 （waves
  362–386 vs 基线同批次 374–460）。代价 DP 会用"短而近"换"长而远"，
  砍掉远候选等于砍掉它的选择空间。要照搬官方行为，得连解析形态一起换（见 ADR
  0012 的两段式），不能只搬退出条件。
