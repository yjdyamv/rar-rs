# RAR4 写入格式

本文的 RAR4 指使用 `Rar!\x1a\x07\x00` 签名的 RAR 1.5–4.x 容器，不包括 RAR 1.3/1.4。实现见[写入模块](../crates/rar/src/format/rar4/write/)，调用方法见 [CLI](CLI.md#compression-and-format) 和 [Rust 指南](USAGE.md#写入)。

## 选择版本

| CLI | `ArchiveVersion` | 成员编码 | 卷尾 |
| --- | --- | --- | --- |
| `-ma15` | `V15` | 连续自适应流 | 无 ENDARC |
| `-ma2` | `V20` | RAR2 LZ 位流 | 无 ENDARC |
| `-ma4` | `V29` | RAR3/4 LZ，可选择 PPMd 和 VM 过滤器 | ENDARC |

三者都可用 `-m0` 存储原文、`-s` 选择固实模式、`-v` 分卷。单个输入大小不得超过 `u32::MAX`。RAR4 没有 RAR5 快速打开、BLAKE2sp 和变长整数块头。`-md` 对应 64 KiB 到 4 MiB 的窗口档位。

**容器版本不等于成员版本。** `-ma4 -m0` 未加密时文件头可以标 `unp_ver=20`。加密或压缩后回退 STORE 不适用这条规则。编辑时不能仅凭一个 STORE 头把归档改成 RAR2。奇数秒 `EXTTIME` 也依据容器而不是成员版本决定。

## 块与文件头

`ArchiveWriter::create_with` 启动会话。每卷从签名和主头开始，随后写成员头、数据和可选的服务块。`finish()` 写卷尾并安装结果。旧格式注释必须在第一个成员前设置。

```text
HEAD_CRC (2) | HEAD_TYPE (1) | HEAD_FLAGS (2) | HEAD_SIZE (2) | 其余字段
```

字段为小端。`HEAD_SIZE` 含前 7 字节；`HEAD_CRC` 取头部校验范围内 CRC32 的低 16 位。主头 `0x73` 的固定部分为 13 字节。普通文件头 `0x74` 的固定部分如下，偏移从解密后的头起算。

| 偏移 | 字节 | 字段与含义 |
| ---: | ---: | --- |
| 0 | 7 | 公共块头 |
| 7 | 4 | `PACK_SIZE`，本片数据长度，含数据加密填充，不含文件头 |
| 11 | 4 | `UNP_SIZE`，原始大小 |
| 15 | 1 | `HOST_OS`，Windows 写 2，Unix（包括 macOS）写 3 |
| 16 | 4 | `FILE_CRC`，非末片为该片存储字节校验，末片为整成员明文校验 |
| 20 | 4 | `FTIME`，DOS 本地时间 |
| 24 | 1 | `UNP_VER`，解压版本 |
| 25 | 1 | `METHOD`，STORE 为 `0x30`，压缩级别 1–5 为 `0x31`–`0x35` |
| 26 | 2 | `NAME_SIZE`，文件名字段的字节数 |
| 28 | 4 | `ATTR`，Windows 文件属性或 Unix `st_mode` |
| 32 | 可变 | 文件名，随后按标志写盐和扩展时间 |

- 非 ASCII 名称设置 `FHD_UNICODE` 时使用兼容名、NUL 和 RAR 编码的 Unicode 数据，不能把整个字段当作 UTF-16LE。
- 从 RAR2 起，标志位 5–7 的值 7（`0x00e0`）表示目录。更早版本读取属性 `0x10`。不能仅凭目录项的 STORE 方法判定它中断固实链。
- 主头、文件头、扩展时间和卷尾的实际布局见[序列化与单元测试](../crates/rar/src/format/rar4/write/mod.rs)。

## 压缩与加密

| 代际 | 编码边界 | `-p` 成员数据 |
| --- | --- | --- |
| V15 | 自适应表与标志跨读取窗口延续，不能按独立块并行 | 流式，无盐、无块填充 |
| V20 | 主表符号 269 结束一个 LZ 块，下一块重新读表，不补齐到字节边界 | 16 字节分组，无盐 |
| V29 | LZ、可选过滤器和 PPMd 候选。固实压缩链不能擅自回退 STORE | AES-128-CBC，每成员 8 字节盐 |

- V29 在高压缩级别可选 PPMd。模型首次使用写 `0xa7`，连续使用写 `0x87`，中间切换到 LZ 后重新起模。方法字节仍表示压缩级别。
- 大路径输入可将压缩结果暂存到磁盘，确定长度和校验后分段写入。V20 跨窗口保留旧距离与上次匹配。启用 `parallel` 时可以并行分析独立块，仍须按顺序写位流。
- `-p` 不隐藏文件名。`-hp` 另对主头之后的块头使用带盐的 AES-128 加密，不改变成员数据所属的算法。跨卷写入时不应在分片边界重新开始成员密码流。见[分段发射](../crates/rar/src/format/rar4/write/cbc.rs)。

## 分卷与恢复

| 场景 | 写入规则 |
| --- | --- |
| 跨卷成员 | 头上按位置设置 `FHD_SPLIT_BEFORE` 和 `FHD_SPLIT_AFTER`。中间片同时有两个标志。 |
| V15/V20 恰好在两成员间换卷 | 没有 ENDARC 提示下一卷。修补上一成员为未结束，下一卷写空续片，再写后续成员。加密头仍按加密形式回填。 |
| V29 单卷 | 明文 ENDARC（`0x7b`）为 7 字节，标志 `0x4000`。 |
| V29 分卷 | 明文 ENDARC 为 20 字节。标志 `0x400e`，非末卷再置低位。含卷尾之前数据的 CRC32、从零开始的卷号和 7 字节保留区。加密时另计盐和填充。 |
| 编号 | 新式使用 `.partN.rar`，按实际卷数补零。`-vn` 使用 `.rar`、`.r00` 等旧式名称。 |
| 恢复 | 卷内记录使用 `-rr`。生成 `.rev` 用 `-ma4`、明文卷尾和等长非尾卷；末卷不能更长。原有恢复卷布局见[恢复与编辑](pitfalls/recovery-editing.md)。 |

## 验证

[核心往返测试](../crates/rar/tests/rar4_create.rs)覆盖写入、固实、加密与分卷。[CLI 互操作测试](../crates/rar-cli/tests/winrar_interop/rar4_create.rs)用官方 UnRAR 7.30 读回，RAR 6.23 用于生成旧格式对照。运行方法和跳过规则见[测试指南](testing.md#official-tools-and-the-interop-suites)。
