# 公开接口契约

[约束目录](../PITFALLS.md) · [Rust 用法](../USAGE.md) · [Node.js 用法](../../crates/rar-napi/README.md) · [迁移](../MIGRATION.md)

## 选项与身份

| 设计 | 约束 |
| --- | --- |
| 操作入口 | 默认调用与 `*_with` 共享实现。额外入口要有不同的语义，例如 `apply_detailed` 在失败时提供提交状态。 |
| 选项 | 用 `new()` 或 `Default` 加链式设置方法。`same_policy_as` 比较策略，不比较进度、取消等句柄。 |
| 按次读取 | `ReadOptions` 用于读、复制和校验；`ExtractOptions` 另管路径、覆盖、属性、链接和错误策略。不能把单次选项残留在会话里。 |
| 覆盖 | `ExistingFilePolicy` 一次只表达一种策略。`Ask` 的退出是取消，不等于允许覆盖。 |
| 目录 | `EntryId` 不跨目录；重名必须按目录选定具体条目。`is_dir()` 不包含联接点。 |
| 写入 | `add_path` 可递归，`add_directory` 只记目录。`append` 增加条目，不是按名称更新。用 `finish()` 获取失败和实际数据卷路径。 |

用户可构造的枚举新增变体要评估穷尽匹配。返回报告和错误中的 `#[non_exhaustive]` 允许未来扩展。变更时检查[导出项](../public-api.txt)、[方法签名](../public-methods.txt)与[选项测试](../../crates/rar/tests/option_literals.rs)。

## 结果与回调

- `verify` 和 `verifyArchive` 将成员失败放进报告。获取报告成功不等于所有成员通过。Node 的 `testArchive` 只返回计数。
- `ExtractErrorPolicy::Abort` 遇错中止。`Collect` 记录失败再继续，整档和按 ID 提取共用 `ExtractRun::finish_member`。取消不进入失败列表。
- `CancelToken` 的克隆共享取消状态。复用选项时每次操作建立独立进度基线，只按本次选择计算总量，不从共享回调槽移走闭包。Rust 回调 panic 在支持展开时由回调层隔离。
- JS 进度回调首选单参数。仅 `callback.length >= 2` 走 `(null, event)`；默认参数和包装函数会改变 `length`。没有字节总量时不能伪造 `1/1` 完成事件。

## 错误与密码

- 按 `RarError::code()` 分类，不匹配错误文本。`io_error()` 和 `missing_volume_member()` 可穿过上下文。CLI 保留[退出码](../CLI.md#exit-codes)差异，不能把密码错误折叠为一般失败。
- 绑定通过 `[rar-rs:<code>]` 和 JS 包装层恢复 `rarCode`。`err.code` 是 N-API 状态，不是库错误类别。无标记的 `InvalidArg` 属于调用参数错误。
- Rust `Password` 隐藏调试输出并在释放时清理自身缓冲区。空密码折叠为未设置。命令行、调用方字符串和 JS 堆副本不受此保证。
- `apply_detailed` 的失败要同时检查 `state()`。有安装尝试或已提交时不可直接重放。见[事务边界](../ARCHITECTURE.md#安装与恢复)。
