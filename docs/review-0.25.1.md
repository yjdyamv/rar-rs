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

## 定向验证入口

- `crates/rar-cli/tests/cli_behavior/commands/update.rs`：归档路径、筛选、源文件删除。
- `crates/rar/tests/reconstruct.rs`：原地重建、取消、重复成员、损坏恢复；`crates/rar/src/archive/reconstruct.rs` 的单元测试检查压缩方式保留。
- `crates/rar/tests/archive_editor.rs`：冲突拒绝、来源元数据、单卷替换取消和编辑器复用。
- `crates/rar/tests/edit.rs`：`rar5_multivolume_edit_` 覆盖注释过大、中途取消和最后一次进度回调取消后的回滚与重试。
- `crates/rar-napi/__test__/index.test.mjs`、`crates/rar-napi/__test__/types.test-d.ts`：原生、强制 WASI、TypeScript 调用约定。
