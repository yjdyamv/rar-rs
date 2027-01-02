# 工程与架构

[约束目录](../PITFALLS.md) · [依赖方向](../ARCHITECTURE.md#依赖方向) · [CI](../ci.md) · [测试](../testing.md)

## 模块边界

- 新增依赖先确认职责。格式层通过引擎接口访问状态，不引用 `archive`；角色门面不直接下探格式代码。跨族逻辑放在 `dispatch`。`rar_rs::internal` 仅供具名工作区消费者使用。
- 操作策略按次传入，目录和会话只保存可复用状态。取消与进度复用 `hooks`，不另建平行的共享标志或回调槽。
- 保持读状态装箱。内联的大型 Huffman 表曾导致 Windows 调试版追加操作耗尽主线程栈。优化过的测试二进制可能无法复现，另看 `archive_engine_stays_small_enough_for_the_main_thread_stack`。
- 所有格式都要执行目录项、分片数和声明长度检查。跨卷读取检查卷号和短读，不用缺卷之后的字节补足本片。

## 命令行

- 裸 `-p`、`-hp` 要在 clap 消费下一参数前识别，不能把归档名读成密码。终端关闭回声，管道按行读取。提示中遇到 EOF 不等于用户提供了空密码。
- 共用 `CliError` 的分类和上下文，不能先转字符串再映射退出码。可忽略不适用的已知开关，但不能吞掉保护请求或明确拒绝的破坏性操作。`-dr` 只有 Windows 支持。
- 用归档内名和相对样本路径生成测试，不把开发机绝对路径写进归档。目录记录的存在与否不等于是否递归选中文件。

## 平台与工具

| 环境 | 检查 |
| --- | --- |
| Rust | MSRV 来自根 `Cargo.toml`，目前是 1.95。工作区与 `fuzz/` 有独立锁文件，改依赖后分别用 `--locked` 验证。 |
| SIMD | 按目标架构编译，必要时做运行时特性检测。保留和标量实现等价的回退路径；不能假定 ARMv7 有 NEON。 |
| Unix / Windows / WASI | 用平台 `cfg` 而不是归档里的 `host_os` 选择系统调用。WASI 不匹配 `unix` 或 `windows`。musl 的时间类型与 glibc 可能不同。 |
| Windows | 绑定使用 MSVC。`created()` 等平台时间能力可能不可用，要验证回退。 |
| QEMU | Cargo runner 只包裹测试程序。自启动子进程还要设置 `SA_TEST_RUNNER`，动态链接目标要带正确的 sysroot。 |
| 发布 | 五个版本字段、三份锁文件、四套相同许可文本。见[发布清单](../release.md)。 |

## 语料

统一用 `scripts/dev/fetch_winrar.py` 准备工具。Windows 自解压安装包只提取，不执行安装程序。旧档现场生成，版本选择、缺工具行为和严格模式以[测试指南](../testing.md#generated-test-archives)为准。测试中文注释时区分文件编码和控制台代码页，优先用带 BOM 的 UTF-16LE 输入，比较解码后的内容。新增或替换字节语料需要同步登记[来源和许可](../../THIRD_PARTY_LICENSES.md#test-data)。
