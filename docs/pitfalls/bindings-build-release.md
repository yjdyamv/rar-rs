# 绑定、构建与发布

[约束目录](../PITFALLS.md) · [构建和测试命令](../testing.md#node-bindings) · [发布清单](../release.md)

## 文件归属

| 文件 | 维护者 | 要求 |
| --- | --- | --- |
| `rar-rs.js`、`rar-rs.d.ts` | 项目 | JS 公共入口、错误和进度适配、公开类型，提交到版本库 |
| `wasi-path-map.cjs` | 项目 | 只转换主机路径，不能修改归档内成员名 |
| `binding.js`、`binding.d.ts`、`*.node` | 原生构建 | 生成物，不能作为手写入口或提交到版本库 |
| `rar-rs-napi.wasi.cjs` 与 WASI 产物 | WASI 构建 | 加载器补丁必须在最后一次构建后运行 |
| `browser.js` | npm 发布脚本 | 生成浏览器入口，保持与 Node 入口相同的错误和回调语义 |

## 容易遗漏的检查

1. `napi build` 可重写加载器。WASI 使用 `--no-js`，`--js` 不改变 WASI 专用加载器的名称。混合测试按 CI 顺序构建，最后运行 `node scripts/patch-wasi-loader.mjs`。
2. [补丁脚本](../../crates/rar-napi/scripts/patch-wasi-loader.mjs)按导出名映射，遇未覆盖的导出要失败。`setMemberComment` 只翻译归档路径，不能翻译成员名。新增参数还要验证未映射参数原样透传。
3. `npm run typecheck` 检查手写声明；`npm test` 分别在原生和 `NAPI_RS_FORCE_WASI=error` 下验证。不能用原生后端自动回退的结果代替 WASI 运行。
4. npm 只发布一个包。核对 `napi.targets`、构建矩阵、原生扩展数量、WASI 资源、worker、README 和许可文件。发布测试不证明注册表权限或所有平台均能加载。
