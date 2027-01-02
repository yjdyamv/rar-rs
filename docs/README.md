# rar-rs 文档

[项目首页](../README.md) · [下载命令行工具](https://github.com/yjdyamv/rar-rs/releases/latest) · [Rust API](https://docs.rs/rar-rs/) · [报告安全问题](../SECURITY.md)

## 使用

| 想做什么 | 从这里开始 |
| --- | --- |
| 选择格式，判断旧档能否编辑或修复 | [格式能力矩阵](CAPABILITIES.md) |
| 压缩、解压、分卷、恢复、编写脚本 | [命令行](CLI.md) · [退出码](CLI.md#exit-codes) |
| 在 Rust 中读写归档，处理重名、错误和取消 | [Rust 指南](USAGE.md) · [可运行示例](../crates/rar/examples/) |
| 从旧版 Rust API 迁移 | [迁移对照](MIGRATION.md) |
| 使用 JavaScript、TypeScript 或 WASI | [Node.js 指南](../crates/rar-napi/README.md) |

## 开发与发布

| 任务 | 参考 |
| --- | --- |
| 找到实现和相关测试 | [架构地图](ARCHITECTURE.md) · [术语表](../CONTEXT.md) |
| 判断行为能否改变 | [兼容性与设计约束](PITFALLS.md) · [RAR4 写入格式](rar4-creation-spec.md) |
| 本地验证与性能测量 | [测试指南](testing.md) · [Fuzz](../fuzz/README.md) |
| 变更接口 | [公开接口命名](ARCHITECTURE.md#术语和公开接口命名) · [快照检查](testing.md#public-api-snapshots) |
| 准备新版本 | [项目状态](../PLAN.md) · [发布清单](release.md) · [CI](ci.md) |
| 核对再分发条款 | [LICENSE](../LICENSE) · [NOTICE](../NOTICE) · [第三方许可](../THIRD_PARTY_LICENSES.md) |

接口快照：[导出项](public-api.txt) · [公开方法](public-methods.txt) · [工作区内部接口](internal-api.txt) · [模块依赖](dependency-matrix.txt)。内部接口不承诺跨版本兼容。

## 历史记录

- [架构决策](adr/README.md)：按主题查找采用、替代和否决的方案。
- [以 0.25.1 为基线的审查](review-0.25.1.md)：复现条件、修复边界与回归证据。记录中的旧行为不代表当前实现。
- [性能与兼容性实验](history.md)：保留历史样本和结论，不作为当前版本的性能承诺。

## 维护约定

首页只提供安装、最短示例和入口。命令行为写在命令行参考，格式边界写在能力矩阵，构建与验证命令写在测试或发布指南。改行为时同步更新对应文档；历史实测保留基线和环境。中文段落不手工折行。
