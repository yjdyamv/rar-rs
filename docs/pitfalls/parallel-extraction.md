# 并行抽取与落盘

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **并行提取必须给逐成员语义让路**：开了进度回调、或策略不是 `Abort` 时，
  `extract_all_parallel` 一律返回 `None`
  退回串行——它先把所有成员解码完，"在第一个失败处停下"根本无法实现，与其猜不如让路。改这些条件前先想清楚顺序语义。
  （因此该函数**不接** progress tracker：资格条件已经排除了它的存在，
  传进去只会留一段永不执行的报告代码。）
- **并行校验的资格门槛**：`verify_indices_parallel`（`t` 的并行路径）接手 RAR5
  与 RAR4（RAR 1.3/1.4 除外）、非固实链成员、≥`PARALLEL_MIN_MEMBERS`(4)
  个成员、总解压量 ≥`PARALLEL_MIN_UNPACKED`(8 MiB)、且没有进度回调的批次。
  并发数由 `live_workers_for` 按预算算出：RAR5 预读的全部 packed 常驻，剩余
  `PARALLEL_PEAK_BUDGET`(512 MiB) 按成员解压缓冲从大到小装入，只放得下 1 个
  时退回串行（0/1 路都走串行）。不要把这件事改回"整档是否超预算"的一刀切： 8×90
  MB、200 MB packed 的档预算是 3 路，串行 1358 ms，3 路 1245 ms；而
  packed+unpacked 总量口径会直接把它打回串行。RAR5 的负载必须 先在**单个**
  `Engine` 游标上串行读出解密（`read_packed_data`），再并行 decode
  ——不要让多个线程共享 `Engine`；RAR4 反过来：工作线程各自 `File::open` 卷 0，
  由 `decode_member_bytes` 按 chunk 打开后续卷，所以分卷/跨卷成员也能并行，且
  不需要预读负载。一个成员一份缓冲，哈希算完就丢，峰值内存是"RAR5 全部 packed
  每线程一个解压缓冲"。错误按目录顺序汇总，`Cancelled` 仍然整体返回。门槛改 成
  64 MiB 时 87 MB 的 DLL 档就不会走并行，`t` 从 205 ms 退回 ~330 ms——这是
  故意调的，不要为了提高命中率去动内存预算。
- **整档 `x` 的并行路径是解码/落盘流水线**：工作线程解码后经**有界**
  `sync_channel` 交给主线程，主线程仍按目录顺序执行 `resolve_member_target` →
  `materialize_member_file` → `finish_member`，所以 `-o-`/`-or`/`-kb`/覆盖提示的
  语义与串行完全一致；重排窗由通道容量限制，不会攒下整档。写失败时先丢弃接收端，
  工作线程的 `send` 失败即退出，`scope` 不会死锁。`chunks.len() == 1` 的限制已
  取消：RAR5 多块/多卷成员按整成员预读，RAR4 由工作线程按 chunk 读卷。
- **落盘别对新建目标做"暂存+改名"**：`materialize_member_file`
  早先对所有成员先写 `.name.N.tmp` 再 `rename` 到目标；Windows
  上改名要过一遍过滤驱动（Defender），实测 13.3 MiB 文件 `MoveFileEx` 本身就要
  **23 ms**（约 1.7 ms/MiB，写同样字节只要 3 ms），21.33 MiB 的 STORE 档 `x`
  因此比官方 UnRAR 慢 34 ms（90 vs 56 ms）。目标不存在时直接 `create_new`
  写目标、失败再删，只有**要替换已存在文件**时才走暂存 +
  `replace_file`（那一步的原子性正是它存在的理由）。改后同机 python 交替计时（各
  5 次取最小/中位）：`-m3` 真实档 `x` **143.8 → 107.9 ms**（官方 118.3），STORE
  档 **90.1 → 55.2 ms**（官方 56.4）；`t` 本来就快（96.9 vs
  112.3），别把端到端差距记到解码器头上。覆盖场景仍有该代价（STORE 档覆盖写 108
  ms vs 官方 56 ms），要收就得放弃"失败时旧文件完好"这条。计时也别再用 git-bash
  的 `date +%s%N`：MSYS 起进程自带 40–60 ms，官方 `UnRAR -idq` 的"启动"会被量成
  84 ms（python `perf_counter` 下 39 ms）。
- **RAR4 的 0x78/0x7a 恢复记录不是唯一的"跨卷"陷阱**：`is_rar4_solid_member` 对
  pre-RAR3 的 codec 依赖 `MHD_SOLID`（这些版本不写 `FHD_SOLID`），并行路径
  必须用同一个判定，否则会把固实链拆到多个线程、解码出垃圾。两种格式的判定统一
  走 `parallel_solid_member`。
- **临时文件名一律 `.{原名}.tmp`，`.N` 只用于撞名**：所有暂存/落盘/备份/日志名
  都由 `fs::atomic::primitives` 生成，形状固定为 `.{原名}.tmp`（撞名时
  `.{原名}.1.tmp`，最多到
  `.999.tmp`）、`.{原名}.commit.j`、`.{原名}.commit.done`、
  `.{原名}.bak`，暂存目录同形（`.{原名}.tmp/`）。三条约束同时成立：名字以点开头
  （在暂存期间不可见）、`.tmp`
  永远在最后（因此**永远不会以数字段结尾**）、撞名只在 `.tmp`
  前插入计数器。`temp_name(base, attempt, tail)` 把「调用方之后还要追加的尾
  巴」（最宽的是 `VOLUME_TAIL = ".part16384.rar"`）也计入 255 字节预算，只截断
  `base`，所以任何原本合法的名字都能派生出合法的临时名——0.17.0 之前
  `volume_tail_reserve` 只留 15 字节，base ≥ 233 的 `-v` 建卷直接报
  `os error 123`。截断按字符边界走（`shortened_to`），CJK 名不会产生半个字符。
  **被截断的只是暂存名**：`PendingCommit::Volumes { tmp_base, final_base }` 用
  `final_base`
  重算最终卷名，安装出去的归档名与用户输入完全一致；真正超长的**最终
  名**仍然拒绝（截断不是让人写出非法名字的许可）。 反例是 0.17.0 之前的
  `.vn.rar4tmp-<hex>`：数字段落在**名字末尾**， `recovery::volumes::rar4::name`
  的 `trailing_groups` 会把它当计数器解析成 `usize`，64
  位下解析成功但值从不被使用，32 位（i686 CI）下越界返回 `None`，整条 `.rev`
  候选被丢弃，`rar a -vn -rv2` 报 `not a recovery-volume name`（约 1/28 的 CI
  作业）。因此：需要「名字里有几段数字/是否为零」时用 `trailing_digits`（不转数
  值），确实要计数时用 `u64` 解析并显式限界；临时名自己不承载任何语义。
  进程内唯一性靠 `create_temp` 的重试（最多 999），跨进程靠文件
  系统本身——名字里不再放 pid/时钟，**「看起来唯一」不等于唯一，只有 `create_new`
  成功才算**。撞名的判定**不能只看错误种类**：POSIX 是 `AlreadyExists`，Windows
  若占住名字的是**目录**则报 `PermissionDenied`（本机只读文件连 `remove_file`
  都报 5），所以 `retryable` 要带路径判断（`path.is_dir()`）才换下一个序号——
  否则残留的 `*.tmp` 目录或只读同名文件会让整次写盘直接失败。
  「没有残留暂存文件」之类的断言必须用 `rar_rs::internal::is_staging_name(name)`
  判形 （`.tmp`/`.bak` 扩展名、`.commit.` 子串），不要再写
  `contains("rar5tmp")`：
  改名之后那种过滤条件匹配不到任何东西，断言会静默变成永真。回归：
  `fs::atomic::tests::temp_names_do_not_end_in_a_digit_run`、
  `fs::atomic::tests::create_temp_re_rolls_a_taken_name`、
  `fs::atomic::tests::create_temp_re_rolls_a_directory_holding_the_name`、
  `fs::atomic::tests::temp_names_fit_a_component_next_to_a_long_name`、
  `fs::atomic::tests::temp_name_truncation_is_char_boundary_safe`。
- **`create_temp` 返回的句柄必须先关闭再安装**：Windows 上 `replace_file` 移动
  staging 文件时，若同进程还有句柄持有它，会失败为
  `os error 32（另一个程序正在使用此文件）`。`materialize_member_file`、
  `stage_file`、RAR4 rewrite 都在 `sync_all()` 之后 `drop(file)`
  再安装；流式压缩 的 spill 则相反——句柄和 `SpillGuard`
  都必须活到函数末尾（payload 是在分支之后 才回读的），所以 guard 用
  `Option<SpillGuard>` 提到函数作用域，spill 路径也在 函数作用域里被
  `create_temp` 的结果覆盖。
- **提取进度的粒度是逐成员，且不许倒退**：成员经临时兄弟文件**原子安装**，中途没有可发布的字节数；因此
  `on_progress` 的 `bytes_written`
  在一个成员落盘后才前进（单个巨成员会长时间只报很少）。终态事件必须重发**库给出的真实总量**，写
  `done: 1, total: 1` 会让消费者看到进度从 80000/80000 倒退到
  1/1；库从未报告过总量时 **不发**终态事件（否则 1/1 会被读成字节数）。
- **报告与选项的派生是刻意的**：`ExtractionReport` 不能 `Clone`/`PartialEq`
  （`failures` 里的 `RarError` 含 I/O 源），要取出失败用 `into_failures()`；
  `ExtractOptions` / `ReadOptions` / `WriterOptions` / `AppendOptions` /
  `EditOptions` / `RecoveryOptions` / `OpenOptions` / `SalvageOptions` 可
  `Clone` （共享回调槽），`PartialEq`
  是手写的——**比较时忽略进度/取消/卷提示句柄**， `same_policy_as()`
  是同一语义的显式写法。所有报告类型都带 `#[non_exhaustive]`。
