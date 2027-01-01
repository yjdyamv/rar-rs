# 0.25.1 审查问题与长期回归清单

基线 `42a892ff`。勾选表示已有修复和针对性验证，不代表通过全平台 CI。后续修改相关路径时，保留以下行为约束。

## P0 · 文件完整性

- [x] 01 更新时省略扩展名导致 `u -df` 删除归档自身。`crates/rar-cli/src/bin/rar/update.rs` 必须按解析后的目标路径排除归档；覆盖隐式通配和删除源文件组合。
- [x] 02 同路径重建会截断健康归档并返回空结果。`crates/rar/src/archive/reconstruct.rs` 拒绝原地重建；RAR5 原块复制写入 `StagedFile`，验证通过后才提交。
- [x] 03 取消重建曾删除已有目标。仅清理本次创建的临时文件，取消和输出错误不触发备用策略。RAR4、RAR5 均检查目标字节和目录残留。

## P1 · 操作组合与公开契约

- [x] 04 `u`、`f` 曾忽略名称筛选条件。与 `a` 共用 `crates/rar-cli/src/bin/rar/args.rs` 的输入收集逻辑，包括 `-x`、`-n`、列表文件和属性筛选。
- [x] 05 RAR5 组合编辑曾报告重命名成功却保留旧名。`crates/rar/src/archive/edit/rar5/transaction.rs` 在写入前拒绝替换与重命名、版本标记冲突，包括目录展开和重压缩链。
- [x] 06 单独设置来源曾返回 `no members to edit`，下一次重命名却写入来源。允许独立设置或清除；来源配置只在单次重写中生效，验证失败后复用编辑器。
- [x] 07 同名成员曾因按名称验证触发降级，进度从 100% 回退至 50%。重建按目录顺序验证，策略切换不重复报告已完成字节。
- [x] 08 Node.js 的类型声明与运行时回调参数不同。`crates/rar-napi/rar-rs.js` 默认传递单参数进度事件；显式声明两个参数（`length >= 2`）时保留旧式 `(null, event)`。
- [x] 09 `crates/rar-napi/scripts/patch-wasi-loader.mjs` 的 `extractArchive` 曾丢失第四个参数。原生和 WASI 都要验证进度及取消信号透传。

## P2 · 复杂度、设计与风格

- [x] 10 重建原先逐个查找并删除 `Vec` 元素，最坏 O(n²)。按目录顺序一次遍历成员决策与块，名称不一致则放弃原块复制。
- [x] 11 重建 Rustdoc 已区分 RAR5 原块复制、加密块未验证、头部容错与 STORE 备用路径。
- [x] 12 CLI 清理操作移入 `cli/cleanup.rs`，参数语法、名称策略和 N-API 任务按职责拆分，见[架构地图](ARCHITECTURE.md)。保留 `archive/session/format_ops.rs`：它隔离角色门面与格式内部实现，受 `architecture_boundaries` 测试约束。
- [x] 13 `crates/rar-cli/tests/cli_behavior/parity_extended.rs` 已按行为拆为 13 个子模块。使用 `--exact` 时需包含子模块名。涉及权限的测试显式设置 Unix 样本模式，SFX 只修改测试目录内的副本。单卷与分卷编辑均覆盖取消后目录、原成员 ID 和编辑器复用；分卷还检查 `.rev`、磁盘快照、成功报告与重开结果。
- [x] 14 分卷重写被取消后，磁盘内容不变，但编辑器目录多出未提交的成员。单卷替换也会追加暂存条目。`crates/rar/src/archive/edit/rar5/apply.rs` 统一管理临时写入状态，丢弃暂存期间追加的目录尾部，只通过重开已提交的归档发布新目录。提交前再次检查取消信号，包括最后一次进度回调触发的取消。

## 259cfeee 边界与官方互操作复审

使用 Linux 官方 RAR/UnRAR 7.30 对照；退出码为 0 还要核对成员、明文可读性、源路径和恢复卷字节。历史 CI 用 UnRAR 7.23，未发现 15。以下记录修复前现象。

- [x] 15 P0：删除 Solid 链首或中间成员，重压首成员误标依赖前驱；本地测试通过，UnRAR 7.30 退出 3，开关 Quick Open 均复现。
- [x] 16 P0：已有包 `f/u -df -ep` 或 `-apfoo` 用原路径匹配，错误覆盖原成员并删除源文件。
- [x] 17 P0：无恢复记录的 RAR5 `-hp`、RAR4 `-p` 使用密码重建，STORE 回退生成无密码可读副本。
- [x] 18 P0：`r -o-` 仍覆盖已有 `fixed.*` 和 `rebuilt.*`。
- [x] 19 P1：删除普通空目录误触发后继非 Solid 文件重压，官方 7.30 判坏。
- [x] 20 P1：RAR5 `rc` 把同长度损坏卷视为完好，未恢复却报告 `All volumes present`。
- [x] 21 P1：丢失 `part1.rev` 后，即使 `part2.rev` 足以重建缺卷，仍未恢复。
- [x] 22 P1：`rc` 直接传入 `.rev` 被当作普通归档拒绝且退出 0，涉及 RAR4 两种命名和 RAR5。
- [x] 23 P1：重建跳过目录；仅含空目录的包重建报告成功，官方测试结果为 10。
- [x] 24 P2：`a -ep1 z.rar dir` 将 `dir/a` 错写为 `a`。
- [x] 25 P2：`-df` 漏删已归档的 `-ol` 符号链接及 `-oh` 硬链接别名。
- [x] 26 P2：`-df -xdir/a` 留下非空目录，删除失败却返回 0；官方返回 14。
- [x] 27 P2：`-ol` 跟随目标判断存在性，拒绝悬空链接。
- [x] 28 P2：CI 统一改用 7.30，移除 7.23；旧格式生产能力与当前工具的校验职责必须分开，不能因缺少 `-ma4` 静默跳过验证。
- [x] 29 P1：切换 7.30 后，V15 的过大窗口、Solid 首文件自动 STORE 和 Unix `0664` 普通文件均触发官方读取失败。窗口上限改为 256 KiB，Solid 首次压缩不再自动退为 STORE；显式 STORE 开头再请求压缩时拒绝。V15 普通文件写入时去掉与 DOS 目录位冲突的 Unix 组写权限位，其他版本不变。

### 修复后的回归条件

- 15、19：只有压缩流已有前驱时才写 Solid 位；删除目录不应重压相邻文件。验证 `archive_editor` 和 `official_interop`，并用 7.30 解压核对内容。
- 16、24–27：`f/u` 按变换后的名字匹配，`-ep1` 区分显式目录和通配输入。`-df` 只清理已提交的源路径，不跟随链接删除目标，清理失败返回 14。回归见 `cli_behavior` 的 `commands::{create,update}`。
- 17、18、23：保留目录和顺序；无法保留加密的 STORE 重建返回不支持，不生成明文。`-o-` 保护实际产出的目标名。回归见 `reconstruct` 和 `cli_behavior` 的 `commands::recovery`。
- 20–22：按长度和 CRC 检查 RAR5 数据卷，按实际恢复卷编号选择校验行。损坏原卷另存 `.bad`，不覆盖已有备份。回归见 `rc_recovery_volumes`，成功条件是恢复内容逐字节一致。
- 28、29：CI 当前工具统一使用 7.30，`SA_OFFICIAL_RAR4` 仅为需要写入或编辑 RAR4 的用例提供 6.23；历史格式另用对应生产工具。回归见 `rar4_edge_cases`、`winrar_matrix`、`official_interop` 的 V15 流式大成员测试。

## 2c216204 分卷事务、清理和加密语义复审

以下为修复前的行为，官方对照版本为 Linux RAR 7.30。检查失败后的文件内容、备份、日志和重试结果，不能只看退出码。

- [x] 30 P0：`x -da arc.rar` 误删同前缀的 `arc.spare.rev` 和刚解出的 `arc.notes.rev`。只能清理确认属于本次归档的卷。
- [x] 31 P0：预建 `.z.commit.done` 目录后 `rc` 报错但新卷已安装，重试把目录当提交成功标志并清除日志。
- [x] 32 P0：恢复备份或 `.bad` 失败仍可能清除事务日志，应传播故障并允许排除阻碍后重试。
- [x] 33 P1：首个或中间 REV 损坏、截断时未选用仍然足够的有效校验行，官方可恢复。
- [x] 34 P1：RAR5 入口数据卷签名完好但主头损坏，`rc` 提前返回 0，官方重建并返回 3。
- [x] 35 P1：Linux 上 `.RAR` 数据卷被误判缺失，混合大小写可能生成重复文件。
- [x] 36 P1：替换 RAR5 独立加密成员时，未提供密码可使新内容变为明文。CLI 与官方一致，需明确库与 CLI 的选择和边界。
- [x] 37 P2：Windows 大小写不同的悬空输出链接可能被 `-ol -df` 当作输入。已移除依赖文件名大小写的判断，Windows 原生回归待跑。

### 修复后的边界与回归条件

- 30：`rar` 和 `unrar` 在解压前记录数据卷和能验证归属的恢复卷，不从解压后的目录猜测。解压失败、目标被替换或属于解压输出时不删除。`cli_behavior` 的 `cli_da_` 系列覆盖。
- 31、32：兼容 v1–v3 的空普通文件提交标记，目录、符号链接和非空文件不算提交。回滚中途失败时留下日志；重试保留已还原的文件，继续恢复其余备份和 `.bad`。回归见 `fs::atomic::tests` 与 `recovery_commit_atomicity`。
- 33、35：`rc_recovery_volumes` 验证损坏行可跳过、实际行号保留、恢复字节一致。遇到不同卷集、取消、I/O 错误或大小写造成的同号歧义应失败，而非任取一份覆盖。缺卷沿用首个现存数据卷的扩展名。
- 34：`rc` 在入口 RAR5 主头损坏时仍尝试重建，恢复成功后也报告原始主头错误（退出 3）。若仅其他卷主头损坏，当前未额外扫描所有卷的主头以复现官方退出码；RAR4 和 SFX 不走此分支。
- 36：`ArchiveEditor` 在写入前按成员检查原密码及 KDF 上限；缺失密码检查值时默认拒绝。`EditOptions::allow_replacement_password_change(true)` 显式允许换密码或写入明文。CLI `u`/`f` 使用此选项，与 7.30 一致；未传密码时独立加密成员的新内容可能变为明文。读取加密头或 Solid 链仍需密码。回归见 `archive_editor` 和 `cli_behavior` 的 `encrypted_replacement`。
- 37：`-ol` 遇到无法解析的输出链接直接拒绝，不能因 `-df` 清理输入而删除输出；作为普通输入的悬空链接仍应可归档。

## ff22c342 命名、API 与文档复审

先建立检查，再调整契约。保留已有调用方式，破坏性更名或删除须另作迁移决定。勾选表示已完成本轮约定的工作，不代表未来兼容性不再需要验证。

- [x] 38 P1：保留导出边界测试，增设 `docs/public-methods.txt` 固有方法签名快照。它不替代 trait 兼容性和 semver 分析。
- [x] 39 P1：在编辑器契约与用法中区分提交前失败、回滚未完成和提交后刷新失败。现有错误类型不能可靠指示提交阶段，遇到 I/O 错误应重新核对归档。
- [x] 40 P1：Node 删除文档明确可能重压和重新分卷，删除全部条目会移除归档。
- [x] 41 P1：重建区分原块保留、明文验证、STORE 降级和无法保留加密时的拒绝。
- [x] 42 P2：在 `ARCHITECTURE.md` 规定 Entry 与 Member 的使用边界，保留已有名称。
- [x] 43 P2：区分容器家族、有效版本与条目编码版本。修正 `container_version()` 对 RAR 1.3/1.4 误报 V50；`rar14_lists_members_and_reports_v14` 断言返回 V14 且家族一致。
- [x] 44 P2：规定 builder 配置、回调、清除与能力查询命名。
- [x] 45 P2：编辑成功以 `Result` 为准，保留恒真的 `EditReport::is_ok` 兼容旧代码。
- [x] 46 P2：新增 `EditReport::applied_ops()` 统计计划操作，包括重复操作，不推断字节变化；旧计数仍只针对删除和改名。
- [x] 47 P2：来源元数据以 EditPlan 为主，EditOptions 旧入口仅作兼容。
- [x] 48 P2：说明结构性可替换不等同于计划预检成功。
- [x] 49 P2：明确卷查询的 I/O 成本与省略条件。它面向保守清理，不扩展为完整性报告；需要诊断省略原因时应另设接口。
- [x] 50 P2：Node `testArchive` 返回值声明为有名二元组。
- [x] 51 P2：明确校验计数和目录不能定位失败成员。若增加详细报告，应单设接口并携带条目序号以区分重名成员，不改变旧返回值。
- [x] 52 P2：明确旧进度回调的参数长度兼容限制与迁移方向。
- [x] 53 P2：修复公开 Rustdoc 对私有 EncoderState 的引用；CI 独立检查公开文档告警。
- [x] 54 P3：编辑器公开注释改以契约为主，明确实现注释与维护者文档分工。
- [x] 55 P3：拆分缺失条目选择失败和分卷删除成功的回归测试。
- [x] 56 P3：集中说明格式缩写和对外拼写。
- [x] 57 P2：按领域拆分 PITFALLS，保留旧索引与链接。
- [x] 58 P2：新增 [格式能力矩阵](CAPABILITIES.md)，附实现和测试依据。
- [x] 59 P2：为 Markdown 中的 Rust 示例建立编译门禁，区分编译和运行验证。
- [x] 60 P3：区分当前互操作基准、历史性能测量与旧格式生成工具。

## 18869d9f 后续接口重构

- 39、48：`ArchiveEditor::validate_with` 与执行路径共享计划检查。`apply_detailed` 将原始 `RarError` 与主归档安装状态一起返回；不通过错误码猜测阶段。临时归档改写不算主归档安装，安装后刷新目录或生成旧格式恢复卷也不应重置状态。回归覆盖过期 ID、加密替换、删除提交标记冲突与 RAR4 安装后恢复卷写入失败。
- 49：`VolumeOwnershipReport` 区分已确认数据卷、恢复卷、未确认候选和扫描诊断。只处理实际发现的路径，不能从结果推断缺失卷总数。
- 51：Node `verifyArchive` 返回通过和失败计数及按目录顺序排列的 `{ index, name, code }`。索引从零开始、包含目录，不能用名称代替；旧 `testArchive` 保留计数元组。

## 6ef998d4 会话与事务设计跟进

- [x] 61 P1：`Session` 按角色拥有装箱的读写上下文，移除 `RarArchive` 上独立的 `read`、`write` 字段。读取会话只在 RAR5 编辑期间临时持有写上下文；`Parts` 不再暴露读状态的所有权槽。
- [x] 62 P1：`commit_pending` 统一处理安装失败，`abort` 和 `Drop` 共用 `discard_pending`。修复 RAR5 分卷降为单卷时改头失败遗留临时卷，以及 RAR4 `-vn` 中止按错误卷名清理的问题。回归：`failed_demotion_discards_staged_volume_immediately`、`abort_removes_old_numbered_rar4_volumes`。
- [x] 63 P1：RAR4 显式扇区数或百分比优先于继承，修复 Solid 重压忽略指定扇区数。百分比为零时移除记录并清除 `MHD_RECOVERY`，零扇区仍为 `InvalidOption`。未指定时结构编辑沿用扇区数，Solid 重压按比例继承，分卷重排沿用首卷扇区数。
- [x] 64 P2：`OperationScope` 隔离单次读取、校验和编辑的取消令牌及编辑进度，覆盖错误返回与 panic 展开。资源限制与诊断按 #67 分层处理，保留写入器会话级回调。

## f154226b 事务与操作边界跟进

- [x] 65 P1：`PendingInstall` 在错误或展开时立即清理未安装的输出。修复按前缀删除无关 `.rev` 的问题：仅清理生成器移交的恢复卷。回归：`failed_volume_install_removes_only_owned_recovery_paths`、`unwinding_install_releases_data_and_recovery_paths`。
- [x] 66 P1：公共进度回调已有 panic 隔离，维持原契约。另在 RAR5 重写内部注入展开，复现并修复临时写状态、目录及卷路径未恢复的问题。单卷和分卷均验证提交前磁盘逐字节不变、原成员 ID 可用、同一编辑器可重试。不把提交后错误视为回滚。
- [x] 67 P2：读取与校验共用选项校验和解码配置，消除全包校验的重复预算遍历。保留成员限额在校验报告与直接读取之间的差异、指定 ID 的重复计费，以及选中提取预检与全量串行提取逐项计费的差异。

## 定向验证入口

- `crates/rar-cli/tests/cli_behavior/commands/update.rs`：归档路径、筛选、源文件删除。
- `crates/rar/tests/reconstruct.rs`：原地重建、取消、重复成员、损坏恢复；`crates/rar/src/archive/reconstruct.rs` 的单元测试检查压缩方式保留。
- `crates/rar/tests/archive_editor.rs`：冲突拒绝、来源元数据、单卷替换取消和编辑器复用。
- `crates/rar/tests/edit.rs`：`rar5_multivolume_edit_` 覆盖注释过大、中途取消和最后一次进度回调取消后的回滚与重试。
- `crates/rar-napi/__test__/index.test.mjs`、`crates/rar-napi/__test__/types.test-d.ts`：原生、强制 WASI、TypeScript 调用约定。
