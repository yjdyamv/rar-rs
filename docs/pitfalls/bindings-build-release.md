# 绑定、构建与发布

[返回不变量与地雷目录](../PITFALLS.md#目录)

- **生成物与手写物必须分名，别和生成器抢文件名**：`napi build --platform --js binding.js --dts binding.d.ts`
  决定生成物叫 `binding.*`；**手写入口是 `rar-rs.js`（错误再水化）+
  `rar-rs.d.ts`（公开类型）+ `wasi-path-map.cjs`**，它们必须跟踪、不能出现在
  `crates/rar-napi/.gitignore` 里。历史教训：入口曾叫 `index.js`，于是
  `napi build`
  会把包入口整个删掉（生成器的"重写入口"步骤），每次手写包装都得靠事后打补丁。
- **WASI 路径映射表按名字维护，并让漂移失败于构建**：`patch-wasi-loader.mjs`
  的包装表必须以导出名作键，且 `assertEveryExportIsWrapped` 在生成 loader
  出现表里没有的导出时 **让构建失败**。按下标维护的表曾经漏掉
  `setMemberComment`，使 WASI 后端把 Windows 主机路径直接交给沙箱并
  ENOENT；`mapMemberCommentArgs`
  只翻归档路径，**成员名是归档内名，翻了就坏**。JS 侧由
  `__test__/wasi-path-map.test.mjs` 钉住。
- **WASI loader 的文件名不归我们选，补丁必须最后一步跑**：
  `napi build --target wasm32-wasip1-threads` 恒把 flavor loader 写成
  `<binaryName>.wasi.cjs`（`wasiLoaderSuffix()`，这里是
  `rar-rs-napi.wasi.cjs`）；`--js` 只改*平台解析器*的名字，对 wasi 目标会把
  一个用不到的 `binding.wasi.cjs` 落到 wasm 产物名上。所以 `build:wasi` 用
  `--no-js --dts rar-rs-napi.wasi.d.cts`，release 契约仍是 0.12.0 的
  `rar-rs-napi.wasi.cjs` / `.wasi.d.cts` / `.wasi-browser.js`。两个连带后果：
  **任何一次 `napi build` 都会把 wasi loader 重新生成为未打补丁版**，改完要
  `node scripts/patch-wasi-loader.mjs` 再跑；`build:wasi` 靠 `--no-js` 不碰
  native 的 `binding.js`（`--js` 会把平台解析器改写成 wasi 版，native 就加载不到
  自己），本地想同时持有两者就先 native 后 wasi + 补丁，别反过来。0.13.0 的 tag
  首跑就是被这个骗了：补丁按旧名字找 `binding.wasi.cjs`，CI 的 build-wasm 在
  patch 步骤硬失败。
- **仓库 URL 以远端为准**：根 `Cargo.toml` 的 `repository` 与
  `crates/rar-napi/package.json` 的 `repository`/`homepage`/`bugs`
  必须同源。曾长期写着一个不存在的 codeberg 路径，而真实远端是 GitHub（三个
  crate 的 metadata 一起错）。
- **`.d.ts` 必须被编译**：`npm run typecheck`（`tsc --noEmit` 加
  `__test__/types.test-d.ts` 的编译期断言）是它的闸门，CI 在 build 之后运行。
  挡住的是：公开面里声明了实现没有的东西。
