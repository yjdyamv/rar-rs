# RAR4 读取

[约束目录](../PITFALLS.md) · [写入布局](../rar4-creation-spec.md) · [修复与编辑](recovery-editing.md)

`RAR4` 在这里表示 RAR 1.5–4.x 容器族。`lt` 的 `Details: RAR 4` 不是成员版本。判断目录、编解码器和可用字段时还要读成员头。

## 字段判断

| 字段 | 规则 |
| --- | --- |
| 目录 | `unp_ver >= 20` 时看 flags 的窗口位是否为 `0x00e0`，不依赖宿主。只有更早版本才回退检查属性 `0x10`。目录名不要求末尾有斜杠。 |
| 宿主 | Unix `host_os = 3`，属性含 Unix 模式。Windows 属性和目录标记分开解释，不能用 RAR5 的宿主编号。 |
| 大小 | 按 `FHD_LARGE` 合并高低位。写入器的 32 位限制不是读侧丢弃高位的理由。 |
| 时间 | 基础修改时间为 DOS 时间。`FHD_EXTTIME` 按标志补奇数秒、亚秒和其他时间。创建与访问时间各带自己的 DOS 基准，修改时间可只用固定字段。 |
| 注释 | 区分嵌套 `COMM_HEAD`、归档 `CMT` 与成员 `CMT`。`-hp` 的注释负载另有自己的加密参数，不能只解块头。 |
| 卷边界 | 有 ENDARC 时核对续卷标志和卷号。更早的流看未结束分片，不能按相邻文件名无限追加。 |

## 固实链

主头的 `MHD_SOLID` 也可能表示依赖。不要仅凭当前 `FILE_HEAD` 允许并行解码。V29 固实流的零长度成员不读取新表，也不沿用前一个 PPMd 块的结束状态。应覆盖“可压缩文件 → 空文件 → 后续文件”。

回归：`directory_flag_is_host_independent`、`create_rar4_solid_empty_member_keeps_the_chain_readable` 和 [RAR4 分卷测试](../../crates/rar/tests/rar4_create.rs)。
