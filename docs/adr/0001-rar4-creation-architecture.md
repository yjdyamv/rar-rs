# ADR 0001 · 为 RAR4 保留独立写入路径

**已采纳** · 2026-09-05，2026-09 修订 · [决策目录](README.md) · [原始记录](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0001-rar4-creation-architecture.md)

## 问题

新增 RAR 3/4 写入时，能否复用 RAR5 的写入器？两者都要压缩、加密和分卷，但头字段、头校验、块布局与续卷标志不同。把差异放进一个通用 trait 会让每个步骤都先判断格式。

## 决定

- 让 [RAR4 写入器](../../crates/rar/src/format/rar4/write/)负责固定宽度块头、加密、分片和卷尾。共享调用接口和文件安装机制，不共享 RAR5 的头布局。
- 编码器输出成员数据，容器层负责封装。最初引入的 V29 编码器改编自 `rars`，见[第三方声明](../../THIRD_PARTY_LICENSES.md)。`-m0` 始终表示 STORE，PPMd 是压缩候选，不是 STORE。
- 按阶段验证 STORE、LZ、PPMd、加密和恢复。验收依据是官方工具能解出相同内容，不要求与官方编码器生成相同字节。

## 后续修订

最初只在成员之间换卷的设想已被分片写入取代。当前支持跨卷成员、头加密、卷内恢复记录和外部恢复卷，具体组合见[能力矩阵](../CAPABILITIES.md)。QO 和 BLAKE2sp 不属于 RAR4。版本选择见 [0004](0004-single-archive-version-table.md)，编辑见 [0005](0005-rar4-edit-architecture.md)。
