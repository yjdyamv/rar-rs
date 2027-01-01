# 工程与架构

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **分层单向**：层次与逐条约束的**权威**在
  [`ARCHITECTURE.md`](../ARCHITECTURE.md)「设计不变量」（`archive` → `format` →
  `engine` → `codec`/`crypto`/`fs`/`model`/`options`，根级词汇是叶子，`recovery`
  在 `format` 之上）。这里只记规则：**下层不得反向命名上层**，逐行由
  `crates/rar/tests/architecture_boundaries.rs` 与 `docs/dependency-matrix.txt`
  钉住；发现边像违规是**评审事件**，不是更新快照。
- **单次操作选项是局部计划，不是引擎状态**：读取/抽取的 `DecodeSpec` /
  `ExtractPlan` 由调用点显式传给 `format`，`ReadState` 不得新增
  `extract_options` 一类字段；`ExtractRun::finish_member` 是整档与按 id 两条
  抽取路径唯一的结果决策点（`crates/rar/tests/architecture_boundaries.rs` 的
  `per_call_extract_options_stay_out_of_engine_state_and_format`）。
- **取消与回调槽只在 `hooks/`**：其他模块不得另造 `Arc<AtomicBool>` 取消字段
  或 `Arc<Mutex<Option<Box<...>>>>` 回调别名，统一用 `CancelToken` 与
  `CallbackSlot`（`architecture_boundaries.rs` 钉住）。
- **`rar_rs::internal` 只是工作区接缝**：导出必须用 `docs/internal-api.txt`
  快照过目（`crates/rar/tests/internal_api.rs`），新导出要有具名仓内消费者，不进入公开 API
  或 semver 承诺。
- **CLI 错误类别不得被字符串化吞掉**：transaction 闭包、`open_editor`、
  `apply_version_edits`、comment/recovery/move 路径用 `CliResult` +
  `CliError::context(..)`，否则 `u -pwrong` 会从 11 退化成 fatal 2。
- **裸 `-p` 要在 clap 之前就解析成值**：`common::normalize_switch` 把裸 `-p`
  （以及后面没有值的 `--password`）变成 clap 不认识的 `--password-prompt`
  标记——`num_args = 1` 会把它后面的档名当密码。`password::resolve_bare_password`
  在 `error::parse_args` 之前把该标记（还有「没有任何密码开关时的裸 `-hp`」，
  官方 `-hp[p]`）替换成 `--password=<值>`，所以 `--password-prompt` 必须留在
  `common::switches_after_command` 的放行集里，否则会被当未知选项丢掉。
  读密码统一走 `secret::read_password`：只在 stdin 真是终端时关回声，
  管道/重定向就按一行读（官方 `rar -p texts.rar *.txt < psw.txt` 的形态）， 127
  字符按**字符**截断，EOF 等于用户中断（退出 255），绝不能退化成空密码。
  `rar-sfx` 复用同一个读取器，只是保留自己带档名的提示语。
- **选项可加性契约**：所有操作选项（`OpenOptions` / `ReadOptions` /
  `ExtractOptions` / `WriterOptions` / `AppendOptions` / `EditOptions` /
  `RecoveryOptions`）是私有字段 builder，用 `Default`/`new()` 起步再链式设置；
  新字段只加 setter，不破坏调用方。固定值类型（`FilterOptions`、`MarkOfTheWeb`、
  `Password`、`CancelToken`、`DictionarySize` 等）可以保留公开字段，但加字段按
  breaking 处理，文档示例用 `..Default::default()` 作为函数式更新。CLI
  `ExtractRequest::options` 与绑定 `options.rs` 是从策略值到 builder
  的显式映射点。输入枚举保持可穷尽匹配，这样新变体
  是调用方的编译错误；`#[non_exhaustive]` 只留给库返回的数据（`EntryMetadata`、
  `ArchiveInfo`、`ArchiveOrigin`、`ArchiveStart`、`ExtractionReport`、
  `VerificationReport`、`WriteReport`、`EditReport`、`ReconstructReport`、
  `RepairReport`、各
  `*Failure`、`StreamInfo`、`Redirect`、`RawTimes`、恢复计划/条目等）
  和错误枚举（`RarError`、`ErrorCode`
  等）。`crates/rar/tests/option_literals.rs` 钉住这条。
- **错误构造集中化**：`RarError` 的构造一律经 `error.rs`
  的构造函数（文案风格单一来源：小写、无句点、家族前缀
  `RAR4:`/`RAR 1.3:`/`RAR5:`/`RARVM:`），匹配分支仍直接用变体。
- **`Context` 只包 I/O，不包语义错**：`open`/`create`/`append` 用
  `RarError::Context` 给 I/O 失败加路径前缀（`open a.rar: I/O error: …`）；
  `WrongPassword`、`ArchiveLocked` 等保持原变体，方便调用方匹配。需要拿出 底层
  `io::Error` 用 `io_error()`（会递归穿过 `Context`），判类别用 `code()`。
- **CLI「绝不静默丢弃开关」的唯一例外**：官方把已知开关挂在不适用命令上默默忽略，为兼容我们也过滤，但**故意拒绝的
  `-dr`/`-dw`/`-vd` 必须仍走到显式拒绝**，`-p` 的安全豁免不能被丢掉。
- **MSRV 是 `1.95`**（根 `Cargo.toml` 的 `rust-version`，三个 crate 都
  `workspace = true` 继承）：`crates/rar/src/archive/facade/reader.rs` 用了
  `AtomicU32::try_update`，那是 1.95 稳定的。`msrv` job 用恰好这个工具链跑
  `--all-features`，别顺手把新语法写进库代码——比它旧的一版工具链会直接拒绝 整个
  crate。改依赖时留意：图里最大的 `rust_version` 现在来自 `aes 0.9`（1.89），
  低于我们的地板。
- **手写 SIMD／预取不由 cargo feature 门控**：能选的只有
  `cfg(target_arch)`（决定这段代码编不编进来）和
  `is_*_feature_detected!`（决定运行时走不走它），回落路径必须存在且逐字节相同。0.17
  里那个 `simd` 特性门控的其实只是 `filters.rs` 里一个 16 字节数组窗口，`wide`
  删掉后它成了空开关，于是整个特性退役；真正的 `pshufb` 校验行、BLAKE2sp 的
  `avx2`／`sse2`／`neon` 内核、`prefetcht0`／`prfm` 从来
  只按 `target_arch` 编译（x86 上 `avx2`／`sse2` 再叠运行时检测）。同理，32 位
  x86 的 addon 与 CLI 也是发布产物，`ssse3` 的门控必须写成
  `any(target_arch = "x86", target_arch = "x86_64")`，否则 win32-ia32
  静默拿标量核。NEON 只在 AArch64 是基线，ARMv7 上可选，不能照抄。
- **别在签名里写 `libc::time_t`**：musl 1.2 把它从 32 位移到 64 位，libc crate
  于是把**别名**标成
  deprecated（`This type is changed to 64-bit in musl 1.2.0`，#1848），只有 musl
  目标才会报警——glibc 的 `check job` 看不到，日志里那行就是
  `crates/rar/src/civil_time.rs` 的
  `d.as_secs() as libc::time_t`。要的是**参数类型**不是别名，写成
  `libc::localtime_r(&(secs as _), &mut tm)`：`as _` 从签名推出 `i64`（musl、 64
  位 glibc）或 `i32`（32 位 glibc），三种都对。
- **CI 里装工具要按上游包名，别装 meta 包**：`ubuntu-latest` 已经是 26.04，
  `qemu-user-static` 在那儿变成**虚包**（只由 `qemu-user-binfmt`/`-hwe` 提供），
  原来由它装的 `qemu-*-static` 二进制一并消失，于是
  `apt-get install -y qemu-user-static` 直接
  `E: Package 'qemu-user-static' has no installation candidate`，job
  在第一秒就红。装 `qemu-user`、runner 写 `qemu-aarch64`（上游自己
  的名字，各发行版都这么叫），musl 目标本身是静态的，不需要 static 变体。
- **Windows 上绑定 crate 必须用 MSVC 目标**：`napi-build` 在 windows+gnu
  下要求一个没有发行版会带的 `libnode.dll`。
- **版本号五处一致**（发布不变式）：三个 crate 的 `[package] version`、
  `crates/rar-napi/package.json`、根 `Cargo.toml` 的 workspace 依赖版本；发布
  tag `vX.Y.Z` 由 Release job 校验。改版本号要同步刷新 `Cargo.lock` 与
  `fuzz/Cargo.lock`。同理，**改任何依赖都要用 `--locked` 验一遍**：`fuzz/` 不在
  workspace 里、有自己的锁，删掉 `wide` 后 workspace 锁刷新了、`fuzz/Cargo.lock`
  还钉着 `wide`/`safe_arch`/`bytemuck`，CI 的
  `cargo check --manifest-path fuzz/Cargo.toml --locked` 当场报
  `cannot update the lock file … because --locked was passed`；而不带 `--locked`
  的本地检查会**静默重写**那把锁——本地绿、CI 红，正是这么发生的。
- **测试不能只靠主 CI 的 smoke**：CI 的确定性 smoke 覆盖 `rar-rs --all-features`、
  CLI `--bins --test cli_behavior` 与绑定 `--lib`；生成套件在两个平台都会先
  `python3 scripts/dev/fetch_winrar.py` 拉官方工具再跑（Windows 每次 push 跑
  `--all-features` 全量，标量配置留到 tag/dispatch 并带 `SA_REQUIRE_WINRAR=1`；
  Linux 因 2.90/3.00 无 Linux 版而允许自跳）。JS 绑定套件在 Linux
  `test-napi`（native + `NAPI_RS_FORCE_WASI=error`）和 Windows
  `test-napi-windows` 运行，都带 `SA_OFFICIAL_UNRAR`；只有 Windows 宿主的
  forced-WASI 仍留本地。**改行为后本地必须自己跑受影响套件**——0.12.0 曾带着
  过期断言发布。**Linux 上跑 `rar-cli` 的 `winrar_interop` 必须显式设置
  `SA_WINRAR_DIR="$PWD/.cache/winrar/7-30"` 和 `SA_REQUIRE_WINRAR=1`**：该
  测试目标在 Linux 不会自动读 `.cache/winrar/`，缺变量时整目标自跳过、cargo
  仍显示绿色，只有 Windows CI 才会真正执行并暴露用例错误；改过 CLI 行为后
  本地要同时跑 `--test cli_behavior` 和带这两个变量的 `--test winrar_interop`。
- **文档一致性靠人工**：面向实现的文档在标题下标注
  `最后核对：YYYY-MM-DD @ <短 commit>`（清单见
  [`README.md`](../README.md)），改行为要同步刷新。
  项目**不加**强制校验脚本（已定）。
- **`MAX_CATALOG_ENTRIES` / `MAX_MEMBER_CHUNKS` 等上限对每一族都要设**：RAR13
  每条 21 字节头也会 push 条目，legacy 跨卷合并同样要查 chunk
  上限（`check_chunk_cap`）。
- **RAR5 打包读取要读满声明长度并防御缺卷**（`get(vol)` 而非索引），与 RAR4 的
  `read_exact` 口径一致。
- **RAR4 清空归档先查 victim 非文件**（与 RAR5 同款守卫），否则会把同名目录 park
  成隐藏备份并遗留。
- **RAR 1.5/2.x 的归档注释在主头里**：RAR 3.0 才用 `rar` 后的 `CMT` 块，1.5/2.x
  把注释作为嵌套 `0x75` 块接在主头 13 字节之后（主头 HEAD_SIZE 覆盖整块，
  `MHD_COMMENT` 置位）。字段：`UNP_SIZE(2) UNP_VER(1) METHOD(1) COMM_CRC(2)` +
  数据；块头 CRC 只覆盖块自己的固定 11 字节（`block[2..13]`，**不含**数据），
  主头 CRC 只覆盖 `main[2..13]`，`COMM_CRC = crc32(text) & 0xffff`。载荷必须用
  容器同代编解码器压缩并声明 method 4（0x34）：官方 1.5 Beta 用 Unpack15、 2.90
  用 Unpack20，**即使压完更大也照压**；别图省事写 method 0x30（2.90 能
  容忍，但更老的 pre-3.0 读取器会判 "Comment header broken"，且与官方字节形状
  不一致）。四个后果： ① 注释必须在第一个成员之前写进去（`-z`
  在创建时就入队，并行批量路径必须先 冲刷队列，否则被静默丢掉）；②
  编辑/追加无法替换它，`ArchiveEditor` 直接 拒绝（"keeps its comment inside the
  main header"），别去写 `CMT` —— 老读取器 看不见；③
  读取端先认主头里的嵌套块，再回退到 `CMT`。
  契约：`legacy_versions_embed_the_archive_comment`、`legacy_comment_edits_are_refused_with_a_reason`、
  `cli_legacy_comment_is_embedded_at_creation`、`patch_main_header_preserves_an_embedded_comment`。
- **测试归档不落盘、不提交**：legacy 套件一律现场生成
  （`crates/rar/tests/support/generate.rs`，配方见同目录 `corpus.rs`；crate 内用
  `crate::test_winrar`，同一个 `#[path]` 文件）。铁律：**7.30 不能写 `-ma4`**
  （RAR4 写入上限 6.23）、`cf` 文件注释在 5.00 起被删（上限 4.20）、`rv3` 到
  RAR5 消失（4.20 是最后一个现代布局）、没有任何官方版本能写 v14/v15/v26/v36/v70
  （用我们自己的 writer 或改 `unp_ver` 字节）。缺工具时打 `SKIP:`
  并跳过，工具在场却干不了这活时打 `warning:` 后跳过 （2.90 把 POSIX
  绝对路径开头的 `/` 当开关、wine 里 `-os` 写不出 NTFS 流——都
  是宿主形状的问题，与被测归档无关，判成失败会把 Linux/qemu 上的整套跑红），
  `SA_REQUIRE_WINRAR=1` 把这两种跳过都变回失败——**声称跑过生成套件就带上它**。
  判定统一走 `crates/rar/tests/support/generate.rs` 的 `require_unrar_accepts`
  与 `skip_fixture`，别在测试里自己 `unwrap_or_else(|e| panic!(…))`。
  另一个坑：`-z<file>` / `cw` 读注释文件用的是**控制台 ANSI 代码页**（本机
  cp936）， 拿 UTF-8 文件喂它就会被当成 GBK 存成另一个字符串（UnRAR
  回显反而看着正常—— GBK 往返）。要测 UTF-16 注释就把注释文件写成 **UTF-16LE +
  BOM**，工具会原样存； 断言用 `generate::comment_zh_text()`（UTF-8
  文本），不要用注释文件本身的字节。
- **工具缓存只有一个下载入口**：`scripts/dev/fetch_winrar.py`（Python 3 标准库，
  Windows/macOS/Linux 同一份），`scripts/dev/wsl/` 不再自带下载器。rarlab 的
  Windows 包是自解压 PE：**≤5.00 内嵌 RAR4、≥5.50 内嵌 RAR5**，只许用 7-Zip
  或（新到旧的）缓存 `Rar.exe` 解，**永不执行**——直接跑会启动安装程序；旧
  `Rar.exe` 只认得自己那代的载荷，所以要新版本先装。**Linux 只有 3.93+ 的
  tarball**，2.90/3.00 的配方在 Linux 自跳；且 Linux `rar` 写 `host_os = 3`
  （Windows 是 2），host 断言必须按平台取值。rarlab 对个别老文件会在最后一
  字节后重置连接，下载是否完好要看载荷能否完整解出，而不是看传输是否报错。
- **不要用带绝对路径的载荷名写归档**：`-m0` 会把源路径原样存进成员名 （历史
  fixture 里那个 `Users\yuan\AppData\...` 成员就是这么来的）。
- **标记编译门用 `cfg(unix)`/`cfg(windows)`，别用格式常量**：`OS_WINDOWS`
  是格式常量不是编译门；`wasm32-wasip1-threads` 既非 unix 也非 windows，漏门会让
  CI 红。
- **`RarArchive`
  的读状态必须装箱**（`read: Option<Box<ReadState>>`，别改回内联）： `ReadState`
  内联了解码器的 Huffman 表（~19 KiB），而 `RarArchive` / `ArchiveReader` 在
  open/write 路径里大量**按值**传递——内联时门面达 21 KB，未优化
  构建下这些按值拷贝吃掉 ~600 KiB 栈，CLI `rar a` 追加到已有档的调用链随即撑爆
  Windows 约 1 MiB 的主线程栈（`STATUS_STACK_OVERFLOW`；release 与 `cargo test`
  因 `[profile.test] opt-level = 2` 都不受影响，所以 CI 抓不到，只有 debug 的
  `cargo run`/本地构建会踩）。装箱后门面降到 1744 B、debug 栈需求降到 ~200 KiB。
  契约 `archive_engine_stays_small_enough_for_the_main_thread_stack`。
