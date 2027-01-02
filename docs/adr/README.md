# 架构决策记录

这里记录做决定时的方案、依据和反例。**当前接口和路径**请查[架构地图](../ARCHITECTURE.md)、[能力矩阵](../CAPABILITIES.md)和[迁移说明](../MIGRATION.md)。旧记录中的计划、模块名和测量结果按当时的版本理解。

## 容器与分层

| 记录 | 决定 | 后续 |
| --- | --- | --- |
| [0001](0001-rar4-creation-architecture.md) | 为旧格式提供独立写入路径 | [当前 RAR4 写入](../rar4-creation-spec.md) |
| [0002](0002-format-neutral-model-and-api-v2.md) | 以格式中立的目录模型提供读、写、编辑入口 | 依赖方向以 0008 为准 |
| [0004](0004-single-archive-version-table.md) | 统一 `ArchiveVersion` 与编解码器映射 | 取代 0003 的版本方案 |
| [0005](0005-rar4-edit-architecture.md) | 区分改头、固实重压和分卷重建 | [编辑约束](../pitfalls/recovery-editing.md) |
| [0008](0008-one-way-family-layering.md) | 格式实现依赖引擎接口，不回调归档门面 | [依赖矩阵](../dependency-matrix.txt) |

## 接口与文件组织

| 记录 | 决定 | 后续 |
| --- | --- | --- |
| [0003](0003-breaking-release-scope.md) | 界定一次破坏性升级的范围 | 版本、底层接口分别由 0004、0007 修订 |
| [0006](0006-public-api-convergence.md) | 公开类型按角色分工 | 调用写法见 0013 |
| [0007](0007-raw-feature-retired.md) | 移除 `raw` 特性，开放 `wire` | 不把内部会话作为公开入口 |
| [0013](0013-public-api-experience.md) | 统一选项、错误、取消和报告 | `0.23.0` 迁移依据 |
| [0014](0014-internal-api-experience.md) | 收敛内部接口与状态归属 | 文件布局另见 0015 |
| [0015](0015-file-organization.md) | 按功能组织模块和文件 | 搬迁清单是历史记录，当前路径见架构地图 |

## 压缩实验

| 记录 | 方案 | 结论 |
| --- | --- | --- |
| [0009](0009-match-finder-kernel.md) | 更换匹配内核 | 实测否决 |
| [0010](0010-hash-ring-finder.md) | 哈希环与单遍动态规划 | 已回退，保留 BT4 |
| [0011](0011-official-shaped-matcher.md) | 按官方结构重做匹配器 | 四种候选均未达到目标 |
| [0012](0012-deferred-distance-adjudication.md) | 串行发射阶段再决定距离 | 实验未达预期，未设为默认 |

另见[兼容性与性能实验](../history.md)。新决策注明范围、状态、依据和取代关系，不把历史基准当作当前发布指标。
