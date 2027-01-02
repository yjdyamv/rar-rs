# ADR 0007 · 移除 `raw`，保留明确的 `wire` 接口

**已采纳** · 2026-09-12，取代 [0003](0003-breaking-release-scope.md) 的决定 3 · [决策目录](README.md) · [原始记录](https://github.com/yjdyamv/rar-rs/blob/8abd3278bd73a2aadf96348fd87c414ec8b57659/docs/adr/0007-raw-feature-retired.md)

## 问题

为测试开放整棵实现模块树会扩大兼容性承诺，让开发构建和用户构建暴露不同接口。实际需要的只是少数盘面类型、序列化和恢复函数。

## 决定

- 移除 `raw` 特性、`rar40` 和 `rar50` 别名。`format`、`recovery`、`crypto` 的实现模块保持私有。
- 在 `rar_rs::wire` 明确重导出可支持的块、成员模型、变长整数、恢复和加密基础操作。一般归档任务仍使用[角色接口](0006-public-api-convergence.md)。
- 测试和模糊测试直接使用 `wire`，不再通过自依赖额外开启实现模块。新增导出要审查[公开接口快照](../public-api.txt)。

## 后续修订

2026-11 移除了仅为与上游源码对照而保留的无调用入口。兼容性依据是官方工具的实际读回结果。2026-12 又移除了独立 `simd` 特性，不能照搬旧的四种特性组合。当前检查以 [CI](../ci.md) 为准。
