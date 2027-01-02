# 兼容性与设计约束

[架构地图](ARCHITECTURE.md) · [格式能力](CAPABILITIES.md) · [测试指南](testing.md) · [历史实验](history.md)

这里记录改动时容易破坏的行为。当前互操作基准为 **RAR/UnRAR 7.30**。6.23 等旧工具用于生成特定样本；7.23 的数据只用于解释历史实验。

## 目录

### 读写与恢复

| 场景 | 核对项 |
| --- | --- |
| [格式字节](pitfalls/byte-alignment.md) | 头宽、快速打开、时间、分片校验、恢复预算 |
| [RAR4 读取](pitfalls/rar4-reading.md) · [写入](rar4-creation-spec.md) | 目录标志、版本、时间、注释 |
| [RAR5 解码](pitfalls/rar5-decoding.md) | 未知长度、距离缓存、滤镜和固实状态 |
| [提取与安全](pitfalls/extraction-safety.md) | 路径、覆盖、链接、限额、残片与退出码 |
| [并行提取](pitfalls/parallel-extraction.md) | 资格、预算、落盘顺序与临时文件 |
| [恢复与编辑](pitfalls/recovery-editing.md) | 卷归属、提交、重建、注释和 SFX |
| [兼容性差异](pitfalls/intentional-differences.md) | 有意保留的差异及易混淆的命令语义 |

### 接口与工程

| 场景 | 核对项 |
| --- | --- |
| [公开接口](pitfalls/public-api.md) | 选项、密码、错误、取消、报告 |
| [架构边界](pitfalls/engineering-architecture.md) | 分层、平台差异、样本来源 |
| [整数宽度](pitfalls/integer-width.md) | 32 位目标、长度与偏移、数字后缀 |
| [Node.js 与 WASI](pitfalls/bindings-build-release.md) | 生成物、路径转换、类型与打包 |

### 编解码与性能

| 场景 | 核对项 |
| --- | --- |
| [压缩内核](pitfalls/compression-core.md) | 匹配、定价、距离与滤镜选择 |
| [解码与解析](pitfalls/decoder-parser-hot-paths.md) | 位读取、复制、旧格式、动态规划 |
| [短表与成帧](pitfalls/short-tables-fusion-framing.md) | 历史实验的假设与否决依据 |
| [并行行索引与固实成员](pitfalls/mt-row-index-solid.md) | 切片、窗口、跨成员状态 |

完整的旧实验笔记保存在[整理前的版本](https://github.com/yjdyamv/rar-rs/tree/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/pitfalls)。新决策写入 [ADR](adr/README.md)，复现命令和验收结果见[审查记录](review-0.25.1.md)。
