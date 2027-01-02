# RAR5 与 RAR7 解码

[约束目录](../PITFALLS.md) · [头部与校验](byte-alignment.md) · [分片读取](../../crates/rar/src/format/rar5/read/payload/cursor.rs) · [解码器](../../crates/rar/src/codec/lzss_huff/decoder/)

## 分片和原始长度

RAR 7.30 用 `-si` 写加密分卷时，非末片可能设置 `FHFL_UNPUNKNOWN`（`0x0008`），并填入 `0x7fff_ffff_7fff_ffff` 这样的占位值。按标志转为 `UNKNOWN_UNPACKED_SIZE`，不要用占位值分配、截断或提前验证。合并时以末片声明的原始长度和文件标志为准。

`PackedInput` 在旧分片边界校验实际存储字节。加密成员的 CBC 数据流可跨卷，卷边界不保证是 16 字节边界。只有允许截断的读取才可保留已解出的完整块；不能把残片报告为校验成功。

## 距离缓存

缓存有四个槽。以 `[a, b, c, d]` 为例，读取符号本身不应重复更新缓存。

| 操作 | 结果 |
| --- | --- |
| 新距离 `x` | `[x, a, b, c]` |
| 重复上次匹配 | `[a, b, c, d]` |
| 选中索引 2 | `[c, a, b, d]`，只移动选中位置之前的前缀 |

## 滤镜与固实窗口

- 滤镜记录有类型、起点、长度和通道数，不是距离匹配。等相应跨度完整后应用，不因输入分块或换卷丢掉待处理记录。
- 盘面类型 0、1、2、3 分别为 Delta、E8、E8E9、ARM。保留值 4–7 报错，不能按无变换继续。编码器内部的候选编号不等于盘面类型。
- x86 变换使用回绕算术。地址低于当前位置时也可能需要变换。解码按正确的绝对位置计算，不能对每个缓冲区从 0 开始。
- 固实流共享字典，但滤镜在成员内定位。`apply_complete_filters` 要扣除 `member_start`。复用解码状态前核对链、已验证位置和本次窗口上限，失败后丢弃半成品状态。

回归：`unknown_unpacked_size_flag_marks_the_size_as_pending`、`winrar_730_encrypted_multivolume_stdin_interop`、`solid_archive_filters_are_applied_and_roundtrip`。历史的 7.23 实现观察只用于说明实验，不是格式规范。
