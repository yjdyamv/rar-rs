# 不变量与地雷（改代码前先看）

> 最后核对：2026-12-30 @ `b1b6bdf5`；实现细节以源码为准。
>
> 当前 CLI 行为 / 退出码的对齐基准是 **WinRAR 7.30**。各篇若出现 “7.23”，
> 仅指明确标注的历史逆向/计时记录或固定测试夹具，不代表当前目标；新增或修改
> 的行为按 7.30 对拍。

本索引与各篇文档是**长期规则**的单一来源：所有「改回去就是 bug」「看着像 bug 其实是设计」
「与官方有意不同」的结论都收在这里，**一条一行**。每条都由源码或测试钉住
（括号里是契约）；过程、日期、实测表与被否方案的论证留在 git 历史，这里不维护
CHANGELOG。

库与绑定是同一套设计约束的两个出口，[公开 API 契约](pitfalls/public-api.md)仍在同一篇文档中维护，避免两者漂移。

相关文档：[`../PLAN.md`](../PLAN.md)（下一步与开放议题）·
[`ARCHITECTURE.md`](ARCHITECTURE.md)（模块地图与设计不变量）·
[`CLI.md`](CLI.md)（命令行与退出码）· [`../CONTEXT.md`](../CONTEXT.md)（术语）。

## 目录

| 领域                                                            | 内容                                          |
| --------------------------------------------------------------- | --------------------------------------------- |
| [字节对齐](pitfalls/byte-alignment.md)                          | 与官方逐字节/逐字段对拍的格式、编码与对拍陷阱 |
| [有意不追平官方](pitfalls/intentional-differences.md)           | 官方缺陷、有意保留的差异与兼容口径            |
| [RAR4 读取](pitfalls/rar4-reading.md)                           | legacy 读取：目录标记、`lt` 与时间字段        |
| [RAR5 解码](pitfalls/rar5-decoding.md)                          | 解码器取证、滤镜记录、队列与形态切换          |
| [提取与安全](pitfalls/extraction-safety.md)                     | 路径、链接、覆盖、卷集、截断、只读与加密防护  |
| [恢复与编辑](pitfalls/recovery-editing.md)                      | 恢复记录、重建、编辑原子性、注释与 SFX        |
| [整数宽度（32 位目标）](pitfalls/integer-width.md)              | i686 收窄规则、契约与 burndown                |
| [工程与架构](pitfalls/engineering-architecture.md)              | 分层、选项、错误、MSRV、CI 与发布不变式       |
| [压缩内核（匹配器与解析器）](pitfalls/compression-core.md)      | BT4、DP、滤镜与匹配器实测                     |
| [公开 API 契约（库与绑定）](pitfalls/public-api.md)             | 库/N-API 命名、取消、选项、错误与密码         |
| [解码器与解析器热路径](pitfalls/decoder-parser-hot-paths.md)    | RAR5/legacy 解码、RAR4 solid 搜索与 DP 解析   |
| [并行抽取与落盘](pitfalls/parallel-extraction.md)               | 并行校验/抽取、临时文件、进度与报告           |
| [绑定、构建与发布](pitfalls/bindings-build-release.md)          | N-API/WASI 产物、仓库 URL 与 `.d.ts`          |
| [短表、融合路径与成帧](pitfalls/short-tables-fusion-framing.md) | ADR 0011 的短表、预取、融合与成帧实验         |
| [MT 行索引与 solid 成员](pitfalls/mt-row-index-solid.md)        | MT 行索引、solid 滤镜选择与相关对拍           |

以下标题保留原有锚点，旧链接仍可跳到对应文档的入口。

## 字节对齐（与官方逐字节/逐字段对拍）

[`pitfalls/byte-alignment.md`](pitfalls/byte-alignment.md)

## 有意不追平官方

[`pitfalls/intentional-differences.md`](pitfalls/intentional-differences.md)

## RAR4 读取

[`pitfalls/rar4-reading.md`](pitfalls/rar4-reading.md)

## RAR5 解码

[`pitfalls/rar5-decoding.md`](pitfalls/rar5-decoding.md)

## 提取与安全

[`pitfalls/extraction-safety.md`](pitfalls/extraction-safety.md)

## 恢复与编辑

[`pitfalls/recovery-editing.md`](pitfalls/recovery-editing.md)

## 整数宽度（32 位目标）

[`pitfalls/integer-width.md`](pitfalls/integer-width.md)

## 工程与架构

[`pitfalls/engineering-architecture.md`](pitfalls/engineering-architecture.md)

## 压缩内核（匹配器与解析器）

[`pitfalls/compression-core.md`](pitfalls/compression-core.md)

## 公开 API 契约（库与绑定）

[`pitfalls/public-api.md`](pitfalls/public-api.md)

## 解码器与解析器热路径

[`pitfalls/decoder-parser-hot-paths.md`](pitfalls/decoder-parser-hot-paths.md)

## 并行抽取与落盘

[`pitfalls/parallel-extraction.md`](pitfalls/parallel-extraction.md)

## 绑定、构建与发布

[`pitfalls/bindings-build-release.md`](pitfalls/bindings-build-release.md)

## 短表、融合路径与成帧

[`pitfalls/short-tables-fusion-framing.md`](pitfalls/short-tables-fusion-framing.md)

## MT 行索引与 solid 成员

[`pitfalls/mt-row-index-solid.md`](pitfalls/mt-row-index-solid.md)
