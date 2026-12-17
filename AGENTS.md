# AGENTS.md

前几节在任何仓库都适用，后几节只适用于本仓库。

## 通用规则

### 提交消息

- 提交消息里不要出现工具或生成器的署名行：`Co-authored-by`、`Generated-by`、`Assisted-by`、`Signed-off-by`
  都算。代理不自行添加任何这类行。
- 人类协作者照常署名：`Co-authored-by: Name <email>`。
- 标题写成 `type(area): imperative`，例如
  `feat(rar4): …`、`fix(rar5): …`、`docs: …`、`ci: …`。

### 提交内容

- 逐个写文件名暂存，例如 `git add crates/rar/src/detect.rs docs/CLI.md`。不要用
  `git add -A`、`git add .`、`git add --all`、`git add -u`、`git commit -a`、`git commit -am`，也不要把目录交给
  `git add`。
- 提交前看
  `git status --short`、`git diff --cached --name-status`、`git diff --cached --stat`；有意外文件先查来源。
- 0 字节文件、重定向产物、构建和测试临时文件、工具留下的文件、`*.fixed.*.rar`
  之类，提交前删除；来源不明的按残留物处理。

### 推送

- 未经用户许可不要 push
  到远程；`git push --force`、`--force-with-lease`、`--mirror`、删除远程分支，一律先问。

### 测试

- 只跑能证明本次改动的测试：受影响的 `--test`
  目标，必要时按测试名过滤。不要默认全量 `cargo test`，不要重复跑同一套。
- 耗时长或输出多的命令把输出写进 `target/test-<topic>.log`，不要用
  `head`、`tail`、`sed -n` 读。
- 用 `rg` 读日志，例如
  `rg -n "FAILED|panicked at|test result" target/test-*.log`，需要上下文加
  `-C 20`。
- 没有 `rg` 先装：Windows 用
  `winget install BurntSushi.ripgrep.MSVC`、`choco install ripgrep`、`scoop install ripgrep`，或从
  GitHub releases 取 `ripgrep-<ver>-x86_64-pc-windows-msvc.zip` 解压后放进
  PATH；Debian/Ubuntu 用 `apt install ripgrep`，macOS 用
  `brew install ripgrep`；任何平台都可以 `cargo install ripgrep`。
- 装不上就用替代品读同一份日志：`grep -nE "FAILED|panicked at|test result"`（上下文
  `grep -C 20`）；Windows 上用
  `Select-String -Pattern "FAILED" -Context 20`（PowerShell 5.1、7 均自带）。

### 等待

- 不要用 `sleep` 等任务；该命令会阻塞到结束，用超时参数控制上限。要查正在跑的长任务，
  直接另起一次调用看它的日志或结果文件，不要先睡一会儿再看。
- 不要把 `sleep` 塞进循环里轮询；真需要等外部状态，就重复发起检查（每次调用已经
  在等），或让任务把结果写进文件后重新读。

## 本仓库的规则

### 测试

- 缺 WinRAR 时官方工具套件跳过，不算跑过；要硬失败设 `SA_REQUIRE_WINRAR=1`。
- 跑语料套件前先备好官方工具：`python3 scripts/dev/fetch_winrar.py`（默认填到
  `.cache/winrar`，路径可用 `SA_WINRAR_CACHE` / `SA_WINRAR_SRC` 改；`--check`
  只校验不下载，`--list` 打清单，`--all` 取全部版本）。

### 推送之前

- 跑 `bash scripts/ci-lint.sh`；只看静态部分加 `--no-tests`。
- 改了 `.github/workflows/` 再跑 `scripts/ci/checks/run-actionlint.sh`。
- 改了 `scripts/ci/` 里的发布脚本再跑 `scripts/ci/release/test-release-scripts.sh`。
- `ci-lint.sh` 打印 `SKIP:` 时不算通过。

### 必须一起改的地方

- 版本号五处：`crates/rar/Cargo.toml`、`crates/rar-cli/Cargo.toml`、`crates/rar-napi/Cargo.toml`、`crates/rar-napi/package.json`、根
  `Cargo.toml` 的 `rar-rs = { version = … }`；`scripts/ci/checks/check-versions.sh`
  会比对。
- `scripts/ci/release/build-matrix.js` 的 addon 清单与 `cli` 列，必须和
  `collect-release-assets.sh` 的 `EXPECTED_ADDONS`、`EXPECTED_CLI`
  一致（`test-release-scripts.sh` 断言）。
- `LICENSE`、`NOTICE`、`THIRD_PARTY_LICENSES.md`、`LICENSES/Apache-2.0.txt`
  在根目录和 `crates/rar`、`crates/rar-cli`、`crates/rar-napi`
  各存一份，逐字节相同（`check-crate-licenses.sh` 比对）。
- 新增或替换二进制、字节语料要登记到 `THIRD_PARTY_LICENSES.md` 的
  `## Test data`：来源、授权、生成方式；能用 `scripts/fixtures/`
  现场生成的就现场生成。
- 加平台改 `napi.targets`，不要另外列表；根包 `files` 要含
  `NOTICE`、`THIRD_PARTY_LICENSES.md`、`LICENSES`、`wasi-worker*.mjs`。
- npm 只发 `@yjdyamv/rar-rs` 一个包，不拆平台包；不要提交
  `crates/rar-napi/npm/`。
- 新增 crate 要加进 `scripts/ci/release/publish-crates.sh` 的 `CRATES`，并手工
  `cargo publish` 一次。
- MSRV 1.95。
- 不要提交 `crates/rar-napi/*.node`、`binding.js`、`binding.d.ts`。

### CI

- job 级 `if:` 里不用 `env`、`matrix`；按事件挑矩阵子集用
  `fromJSON(needs.build-matrix.outputs.settings)`。
- 中文段落不手工折行。
