# 发布清单

[项目状态](../PLAN.md) · [CI 触发条件与平台](ci.md) · [本地测试](testing.md) · [发布记录](https://github.com/yjdyamv/rar-rs/releases)

**推送 `v*` 标签会发布。** `main` 绿色表示检查与测试通过，不表示本次提交已经生成所有平台产物。只想演练构建时，在 Actions 的 CI 工作流选择**分支**，留空 `release_tag`。

## 1. 确认版本和变更

- 对照上个发布标签检查公开 API、CLI 退出码和默认行为、Node 类型与加载方式。给需要改调用代码或脚本的用户写迁移说明。
- 查 [crates.io](https://crates.io/crates/rar-rs)、[npm](https://www.npmjs.com/package/@yjdyamv/rar-rs) 和 GitHub，确认目标版本未发布。项目在 `0.x` 阶段，含不兼容变化时升次版本，不复用补丁版本。
- 在干净分支上同时修改以下字段，然后检查锁文件。只升本项目版本时不要顺带升级依赖。

| 文件 | 字段 |
| --- | --- |
| [库](../crates/rar/Cargo.toml)、[CLI](../crates/rar-cli/Cargo.toml)、[绑定](../crates/rar-napi/Cargo.toml) | `[package].version` |
| [工作区](../Cargo.toml) | `[workspace.dependencies]` 下 `rar-rs` 的 `version` |
| [npm](../crates/rar-napi/package.json) | `version` |
| `Cargo.lock`、`fuzz/Cargo.lock` | 对应的本地包版本，两个工作区都要支持 `--locked` |
| `crates/rar-napi/package-lock.json` | 根版本及 `packages[""].version` |

## 2. 本地验证

从仓库根目录执行。先按[测试指南](testing.md#official-tools-and-the-interop-suites)准备官方工具。检查日志中的失败、忽略和跳过，不把缺工具当作互操作通过。

```sh
bash scripts/ci/checks/check-versions.sh
bash scripts/ci/checks/check-crate-licenses.sh
bash scripts/ci-lint.sh
bash scripts/ci/release/test-release-scripts.sh
```

提交候选版本后，在干净工作树运行 `cargo package --workspace --locked`。这会在本地打包并编译验证三个 crate；和单独打包 CLI 不同，工作区打包可以使用尚未上传的同版库。检查 `.crate` 中的 README、LICENSE、NOTICE、第三方声明和 Apache-2.0 正文。

运行[绑定测试](testing.md#node-bindings)，分别核对原生模块与强制 WASI。发布脚本的本地测试使用模拟产物和注册表，不验证线上权限。不要在源码目录手工执行 `npm publish`。

## 3. 构建与发布

1. 确认分支 CI 通过，建议再用空 `release_tag` 演练完整平台矩阵。核对工作流提交与候选提交一致。
2. 用 `bash scripts/ci/checks/check-versions.sh vX.Y.Z` 比对拟发布标签。仅在批准发布后为该提交创建并推送标签。
3. 等 `release` 完成，检查 GitHub Release 的说明、8 个 CLI 包、10 个原生扩展、WASI 包文件、许可文件和 `SHA-256SUMS`。平台名单以[收集脚本](../scripts/ci/release/collect-release-assets.sh)为准。
4. 检查两个独立的注册表任务。`publish` 依次上传 `rar-rs`、`rar-cli`、`rar-rs-napi`；`publish-npm` 只上传一个含所有平台的 `@yjdyamv/rar-rs`。两者使用 Trusted Publishing。首次发布新包名需另行配置。

## 4. 验收和重试

| 渠道 | 验收 |
| --- | --- |
| GitHub | 下载对应平台压缩包和校验清单，核对摘要，检查 `rar`、`unrar`、`rar-sfx` |
| crates.io | 在临时目录执行 `cargo install rar-cli --locked --version X.Y.Z --root ./install`，用新装的命令创建、测试、解压并比对原文 |
| docs.rs | 核对三个 crate 对应版本的构建状态和文档入口，不依赖 `/status.json` |
| npm | `npm view @yjdyamv/rar-rs version`，在空目录安装指定版本并加载模块；分别验证本机和 `NAPI_RS_FORCE_WASI=error` |

如果只有部分渠道成功，先核对标签、提交、线上版本与失败阶段。带 `release_tag` 的手动重跑是**真实发布**：会跳过注册表已有版本，却可能覆盖同名 GitHub 文件，重建的二进制不保证逐字节相同。修正已发布的包内容必须换新版本。详见 [CI 的重试说明](ci.md#changing-it-safely)。
