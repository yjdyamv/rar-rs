# ADR 0008 · 格式实现通过引擎接口单向依赖

**已采纳** · 2026-09-19，修订 [0002](0002-format-neutral-model-and-api-v2.md) 的分层 · [决策目录](README.md) · [原始记录](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0008-one-way-family-layering.md)

## 问题

格式代码需要目录、输入流、密码和卷状态。直接在归档会话上实现格式操作会让会话和格式相互依赖，多个写入器也要各自维护计数、目录代次和固实边界。

## 决定

| 层 | 责任与依赖 |
| --- | --- |
| `archive` | 管理角色与会话生命周期。通过会话操作调用格式派发 |
| `format` | 处理格式差异。按操作派发，具体格式借用引擎能力，不依赖归档门面 |
| `engine` | 提供目录、流、头保护、分卷等共享状态与接口，不反向引用 `archive` 或 `format` |
| `recovery` | 可以复用格式层的块读取器，格式层不得反向依赖恢复实现 |

引擎负责成组操作：登记目录项时同步身份，写入时同步字节数、卷号与 QO，切换固实成员时更新链状态。共享服务比直接返回可变容器更容易保证这些约束。

## 取舍与验证

保留借用的能力接口，而不是把整个会话移到格式层，或为每个调用者生成一份泛型实现。代价是需要明确的转发和状态拆借。旧格式、恢复属于产品范围，不为减少依赖行数引入大量条件编译。

[架构边界测试](../../crates/rar/tests/architecture_boundaries.rs)约束依赖方向并检查重导出绕行；[依赖矩阵](../dependency-matrix.txt)记录新增关系供审查。原称 `format::shared` 的派发职责现见 [format/dispatch](../../crates/rar/src/format/dispatch/)。后续见 [0014](0014-internal-api-experience.md)。
