# CI

> Last verified: 2027-01-02 @ `8abd3278` (source review).

[CI.yml](../.github/workflows/CI.yml) runs checks and tests on every trigger. **Only a `v*` tag ref or a nonempty `release_tag` enables publishing.** For local commands, fixtures and manual tests, see [Testing](testing.md).

## Event matrix

| Event | Windows checks and tests | Release builds | Extra default-feature corpus | Publish |
| --- | --- | --- | --- | --- |
| Pull request | Yes | Linux x64 GNU + WASI | — | No |
| Push to `main` | Yes | — | — | No |
| Monday, 04:00 UTC | No | Full matrix + WASI | Linux | No |
| Push of a `v*` tag | Yes | Full matrix + WASI | Linux and Windows | Yes |
| Dispatch from a branch | Yes | Full matrix + WASI | Windows | Only with `release_tag` |

The Linux checks and tests run in every row. The weekly build still includes Windows **artifacts**. The extra Linux corpus run checks `github.ref`, not the dispatch input. Only the extra Windows run sets `SA_REQUIRE_WINRAR=1` for this corpus. Private workspace rustdoc runs on `v*` tags and dispatches; public docs run every time.

```text
checks + tests ────────────┐
build-matrix → build ──────┼→ release ─┬→ publish      (crates.io)
build-wasm ────────────────┘          └→ publish-npm  (npm)
```

## Checks and tests

| Jobs | Coverage |
| --- | --- |
| `check` | actionlint, ShellCheck, release fixtures, formatting, host paths, versions, licenses, Clippy, cargo-deny, rustdoc, public methods and guide examples. Checks `rar-rs` for WASI and AArch64 GNU, and [fuzz](../fuzz/README.md) in both modes. |
| `check-windows` | Windows Clippy. Both Clippy jobs cover the workspace with all features, then `rar-rs` alone with no features and with `parallel`. |
| `msrv` | Reads `rust-version` from Cargo metadata. Checks the workspace on Linux and Windows MSVC, and `rar-rs` for WASI and AArch64 GNU. |
| `test`, `test-windows` | `rar-rs` with all features, CLI binaries and `cli_behavior`, plus `rar-rs-napi` library tests. Both fetch and check the WinRAR cache. Linux also tests JS path mapping and the Zig installer. |
| `test-interop`, `test-interop-windows` | Require official tools for `official_interop`, `edit` and `rar4_edge_cases`. Windows also requires `winrar_interop` for the CLI. See [versions and skip rules](testing.md#official-tools-and-the-interop-suites). |
| `test-rarfile` | A pinned [python-rarfile suite](https://github.com/markokr/rarfile/tree/d2f7df6fc843dae356fd6b0a85971dc36fd6e757) exercises our `unrar` on its own corpus (see [Debian #1156755](https://bugs.debian.org/1156755)). |
| `test-i686` | The three Rust test commands from `test` on 32-bit Linux, without the WinRAR fetch. |
| `test-aarch64`, `test-powerpc` | QEMU runs `rar-rs` library tests on AArch64 musl and 32-bit big-endian PowerPC. PowerPC adds CLI binary and binding library tests. |
| `check-hurd`, `test-hurd` | Nightly builds `std` and checks all targets of all three crates. A Debian GNU/Hurd VM runs the same unit suites as PowerPC. See [cross-architecture targets](testing.md#cross-architecture-targets). |
| `test-napi`, `test-napi-windows` | Native debug addon, TypeScript and JS tests with official UnRAR. Linux also runs the suite with `NAPI_RS_FORCE_WASI=error`. |

## Release builds

- **Fixtures** — [test-release-scripts.sh](../scripts/ci/release/test-release-scripts.sh) checks asset lists, loader consistency, license files, note grouping, crate ordering and npm staging with local fixtures and registry substitutes. It does not test live uploads or credentials.
- **Native builds** — `build-matrix` reads [build-matrix.js](../scripts/ci/release/build-matrix.js). A PR selects the `smoke` row, which also type-checks the binding. A full `build` matrix produces 10 addons and 8 CLI archives (`rar`, `unrar`, `rar-sfx`). AArch64 GNU/Linux and Armv7 GNU/Linux are addon-only. The job checks `.node` names and counts, not loading on each platform.
- **WASI** — `build-wasm` patches the loader for Windows paths and uploads the bundle. [collect-release-assets.sh](../scripts/ci/release/collect-release-assets.sh) requires eight WASI files, checks the native artifacts and shared loaders, copies license texts and writes `SHA-256SUMS`. The GitHub Release also requires the CLI archives.

### Cost

Counting each matrix row once and excluding skipped jobs, a successful `main` push runs 15 jobs, a PR 18, the weekly run 23 and a branch dispatch without a tag 27. Publishing adds three jobs to a full dispatch (30, also the tag-push total). The workflow caches Rust dependencies, WinRAR downloads and the musl build tools; the matrix stops on the first failed row.

## Publication and retries

- **No path filters.** Docs-only PRs still report required checks. A docs-only tag still triggers a release. Only PRs cancel an in-progress run in the same concurrency group.
- **One GitHub Release per tag.** `release` checks the tag exists and [matches all five versions](../scripts/ci/checks/check-versions.sh), collects the assets and [generates notes](../scripts/ci/release/release-notes.sh) from non-merge commits. It creates a verified release or updates the notes and overwrites same-named assets with `--clobber`.
- **Two independent registry jobs.** Both need `release` and use OIDC Trusted Publishing. [publish-crates.sh](../scripts/ci/release/publish-crates.sh) polls the index and publishes `rar-rs` → `rar-cli` → `rar-rs-napi`. [publish-npm.sh](../scripts/ci/release/publish-npm.sh) stages one `@yjdyamv/rar-rs` package from the binding artifacts, checks the native count against `napi.targets` and publishes with `--access public --provenance`. Both skip existing versions.

### Coverage limits

There is no per-PR macOS build, forced-WASI suite on Windows, fuzz run or separate `cargo package` / `cargo publish --dry-run` gate before GitHub upload. Markdown formatting is local and advisory. Action references use tags or toolchain refs rather than fixed commit hashes.

## Changing it safely

1. Run `bash scripts/ci-lint.sh --no-tests`. A `SKIP:` is not a pass. For workflow edits run `bash scripts/ci/checks/run-actionlint.sh`; for release scripts run `bash scripts/ci/release/test-release-scripts.sh`.
2. For a new target, keep `napi.targets`, the build matrix and `EXPECTED_ADDONS` / `EXPECTED_CLI` in sync. Keep notices, licenses and both WASI workers in the package. Add new crates to `CRATES`; the first upload of a new crate name is manual, before configuring Trusted Publishing.
3. To rehearse all builds **without publishing**, dispatch from a **branch** with `release_tag` empty. Do not select a `v*` tag as the workflow ref.

**Repairing an existing release is a live publish.** With `release_tag`, checks and tests use the workflow ref, while the matrix, builds and `release` use the requested tag. Only the registry jobs overlay `scripts/ci` from the workflow commit. Manifests still come from the tag: for example, `v0.15.2` lacks the npm `NOTICE` entry and fails validation before the skip check.

A retry can fill missing registry versions but cannot replace existing ones. GitHub assets **can** change: past Linux and macOS addon rebuilds matched, but MSVC rebuilds did not always match. Compare checksums and update downstream digest pins if needed. Do not assume the registry package now matches a rebuilt GitHub asset.
