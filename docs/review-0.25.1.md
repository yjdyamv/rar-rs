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

## 定向验证入口

- `crates/rar-cli/tests/cli_behavior/commands/update.rs`：归档路径、筛选、源文件删除。
- `crates/rar/tests/reconstruct.rs`：原地重建、取消、重复成员、损坏恢复；`crates/rar/src/archive/reconstruct.rs` 的单元测试检查压缩方式保留。
- `crates/rar/tests/archive_editor.rs`：冲突拒绝、来源元数据、单卷替换取消和编辑器复用。
- `crates/rar/tests/edit.rs`：`rar5_multivolume_edit_` 覆盖注释过大、中途取消和最后一次进度回调取消后的回滚与重试。
- `crates/rar-napi/__test__/index.test.mjs`、`crates/rar-napi/__test__/types.test-d.ts`：原生、强制 WASI、TypeScript 调用约定。
