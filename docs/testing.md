# Testing

> Last verified: 2027-01-02 @ `8abd3278` (source review).

Run commands from the repository root. Start with the affected target. **A passing test can still skip official-tool checks.** [Fetch the tools and require them](#official-tools-and-the-interop-suites) before counting interop or corpus coverage.

## Running

| Scope | Command |
| --- | --- |
| Library module | `cargo test --locked -p rar-rs --lib -- archive::` |
| One integration target | `cargo test --locked -p rar-rs --test rar4_read` |
| Library including `parallel` | `cargo test --locked -p rar-rs --all-features` |
| CLI binaries and switch behavior | `cargo test --locked -p rar-cli --bins --test cli_behavior` |
| Binding unit tests (Rust) | `cargo test --locked -p rar-rs-napi --lib` |
| Local checks without Cargo test suites | `bash scripts/ci-lint.sh --no-tests` |
| Local checks plus Rust suites and generated corpus | `bash scripts/ci-lint.sh` |

`rar-rs` has no default features. Use `--all-features` to exercise parallel paths. For a full local Rust run, `cargo test --workspace --all-features --locked` still excludes [ignored tests](#where-the-time-goes), [fuzz](../fuzz/README.md) and JS. `cargo nextest run --workspace --all-features` is useful for per-test timings.

[ci-lint.sh](../scripts/ci-lint.sh) needs the `wasm32-wasip1-threads` and `aarch64-unknown-linux-gnu` Rust targets. It runs release fixtures and JS path checks even with `--no-tests`. Inspect every `SKIP:`; the script does not fetch WinRAR. See [CI](ci.md) for the platform and event matrix.

## Official tools and the interop suites

[fetch_winrar.py](../scripts/dev/fetch_winrar.py) downloads official packages to `.cache/winrar-src/` and extracts them to `.cache/winrar/<version>/`. Override these roots with `SA_WINRAR_SRC` and `SA_WINRAR_CACHE`. Windows installers need 7-Zip or an available RAR extractor; Python handles Linux tarballs. If a proxy is required, set `HTTP_PROXY` and `HTTPS_PROXY` explicitly.

```sh
python3 scripts/dev/fetch_winrar.py          # default versions for this host
python3 scripts/dev/fetch_winrar.py --check  # verify cache contents, no download
```

Use `--list` for known releases, `--all` for all available builds, or pass version names such as `6-23 7-30`. `--check` looks for files, not whether the binaries work. For a CLI change, run **both** `cli_behavior` and `winrar_interop`. On Linux the CLI suite does not infer `SA_WINRAR_DIR` from the cache.

### Linux

```sh
tools="${SA_WINRAR_CACHE:-$PWD/.cache/winrar}"
SA_WINRAR_DIR="$tools/7-30" SA_REQUIRE_WINRAR=1 \
  cargo test --locked -p rar-cli --test cli_behavior --test winrar_interop

SA_OFFICIAL_RAR="$tools/7-30/rar" SA_OFFICIAL_UNRAR="$tools/7-30/unrar" \
SA_OFFICIAL_SFX="$tools/7-30/default.sfx" SA_OFFICIAL_RAR4="$tools/6-23/rar" \
SA_REQUIRE_OFFICIAL=1 \
  cargo test --locked -p rar-rs --test official_interop --test edit --test rar4_edge_cases
```

### Windows (Git Bash)

Pass Windows paths. With the default cache:

```sh
tools=$(cygpath -w "$PWD/.cache/winrar")
SA_WINRAR_DIR="$tools/7-30" SA_REQUIRE_WINRAR=1 \
  cargo test --locked -p rar-cli --test cli_behavior --test winrar_interop

SA_OFFICIAL_RAR="$tools/7-30/Rar.exe" SA_OFFICIAL_UNRAR="$tools/7-30/UnRAR.exe" \
SA_OFFICIAL_SFX="$tools/7-30/Default.SFX" SA_OFFICIAL_RAR4="$tools/6-23/Rar.exe" \
SA_REQUIRE_OFFICIAL=1 \
  cargo test --locked -p rar-rs --test official_interop --test edit --test rar4_edge_cases
```

- **7.30** is the CLI, RAR5, SFX and validation reference, including encrypted multi-volume stdin (`winrar_730_encrypted_multivolume_stdin_interop`). **6.23** writes and edits RAR4 because 7.30 dropped `-ma4`. Do not substitute the older reader: RAR7 and Mark of the Web results differ (observed at `1fbfaba`).
- **Strict mode:** `SA_REQUIRE_OFFICIAL=1` requires the library interop tools. `SA_REQUIRE_WINRAR=1` requires the CLI tools and supported generated fixtures. Otherwise missing or unusable tools can cause an early return; append `-- --show-output` to see skips. Strict mode does not add unsupported host features such as NTFS streams on Linux.

## Generated test archives

[corpus.rs](../crates/rar/tests/support/corpus.rs) names the recipes. [generate.rs](../crates/rar/tests/support/generate.rs) runs cached writers on deterministic inputs in temporary directories. To run the selected targets with default library features:

```sh
SA_REQUIRE_WINRAR=1 bash scripts/ci/checks/test-generated-corpus.sh
```

| Writer | Fixtures |
| --- | --- |
| `7-30` | RAR5 |
| `6-23` | RAR3/4 (`unp_ver 29`) and stored v20 (`-ma4 -m0`) |
| `4-20` | Per-file comments (`cf`) and `.partN.rev` |
| `3-93` | `<base>N.rev` |
| `3-00` | `<base>4_3_N.rev` and legacy PPMd reference |
| `2-90` | Compressed v20 |

Missing 2.90 and 3.00 builds are skipped outside Windows even in strict mode. A supplied legacy tool is still checked. [Format parity](../crates/rar/tests/format_parity.rs) allows only `host_os`, attributes and the corresponding header checksum to differ when RAR4 hosts differ.

For other layouts, tests use our writer, patch generated bytes or construct decoder inputs directly. The [test data register](../THIRD_PARTY_LICENSES.md#test-data) records both raw payloads. Rebuild `dense-x86-prefix.bin` with [gen-x86-fixture.sh](../scripts/dev/gen-x86-fixture.sh) only when changing the fixture.

### Optional local samples (never machine-fetched)

- `.cache/winrar-src/rar155/wrar155.rar` — the 1995 WinRAR 1.5 Beta archive. [genuine_rar155_beta_archive_decodes](../crates/rar/tests/rar4_read.rs) reads its ANSI-art comment and both members, then checks with UnRAR 2.90 and 7.30 when available. The test skips if the archive is absent.
- `winrar200.exe` and `winrar206.exe` — third-party mirror copies used while developing legacy comments, not official references. Keep them in `.cache/winrar-manual/`, outside the tool cache. Tests must not depend on them.

## Cross-check Linux and WASI from Windows

From a Windows checkout, check Linux and WASI without linking. These commands do not run platform-specific tests.

```sh
rustup target add x86_64-unknown-linux-gnu wasm32-wasip1-threads
cargo clippy --workspace --all-features --all-targets --locked \
  --target x86_64-unknown-linux-gnu -- -D warnings
RUSTFLAGS="-D warnings" cargo check -p rar-rs --all-features \
  --target wasm32-wasip1-threads --locked
```

## Node bindings

Use Node 24 and the MSVC toolchain on Windows. The Windows GNU build can fail looking for `libnode.dll`. For WASI, `napi build` supplies `EMNAPI_LINK_DIR`. Restore the native loader after the WASI build and patch **last**, as in Linux CI:

```sh
export SA_OFFICIAL_UNRAR="$PWD/.cache/winrar/7-30/unrar"
rustup target add wasm32-wasip1-threads
cd crates/rar-napi
npm ci
npm run build:debug
npm run typecheck
npm test
npm run build:wasi
npm run build:debug
node scripts/patch-wasi-loader.mjs
NAPI_RS_FORCE_WASI=error npm test
```

Windows CI uses `7-30/UnRAR.exe` and stops after the native suite. WASI uses POSIX paths even on Windows; JS cases keyed to `process.platform` can differ there.

## Cross-architecture targets

- **i686 Linux** runs the library, CLI and binding Rust suites natively with a 32-bit runtime. **AArch64 musl** runs library unit tests under `qemu-aarch64`.
- **PowerPC Linux** adds big-endian coverage. Install `gcc-powerpc-linux-gnu`, `libc6-dev-powerpc-cross` and `qemu-user` on Debian, then run the example below. CI also runs CLI binary and binding unit tests, but not `cli_behavior`: Cargo wraps the harness, not the CLI processes it spawns.
- **i686 GNU/Hurd** needs nightly `rust-src` and `-Z build-std=std,panic_abort`. [The Hurd scripts](../scripts/ci/hurd/) extract a sysroot, cross-link with Clang and run unit tests in a Debian GNU/Hurd VM. Inspect `hurd-serial-log` for runtime failures, including the `created()` fallback that a compile check cannot exercise.

```sh
rustup target add powerpc-unknown-linux-gnu
(
  export CARGO_TARGET_POWERPC_UNKNOWN_LINUX_GNU_LINKER=powerpc-linux-gnu-gcc
  export CARGO_TARGET_POWERPC_UNKNOWN_LINUX_GNU_RUNNER='qemu-ppc -L /usr/powerpc-linux-gnu'
  export SA_TEST_RUNNER="$CARGO_TARGET_POWERPC_UNKNOWN_LINUX_GNU_RUNNER"
  cargo test --locked -p rar-rs --lib --all-features --target powerpc-unknown-linux-gnu
)
```

`SA_TEST_RUNNER` lets tests re-execute their own harness under the same emulator. It splits on whitespace without a shell. Leave it unset for native tests.

## Running the Linux half under WSL2

Use a checkout on the Linux filesystem. For a fresh Ubuntu installation, review [setup-apt.sh](../scripts/dev/wsl/setup-apt.sh), [setup-rust.sh](../scripts/dev/wsl/setup-rust.sh) and [setup-node.sh](../scripts/dev/wsl/setup-node.sh) before running them: they change mirror settings. Install `cargo-deny` separately for step 12.

```sh
python3 scripts/dev/fetch_winrar.py
REPO="$PWD" bash scripts/dev/wsl/ci-linux.sh        # steps 1–19
REPO="$PWD" bash scripts/dev/wsl/ci-linux.sh 14 14  # official library interop only
REPO="$PWD" bash scripts/dev/wsl/ci-linux.sh 20 20  # optional fuzz smoke
REPO="$PWD" bash scripts/dev/wsl/stage12-linux.sh   # legacy streaming vs UnRAR
```

[ci-linux.sh](../scripts/dev/wsl/ci-linux.sh) accepts an inclusive `FROM TO` range. Steps 1–10 check the workspace and fuzz builds, 11 runs workspace tests, 12–13 run cargo-deny and rustdoc, 14 requires the official tools and 15–19 build and test the bindings. Set `RARLAB` for a custom tool directory. Step 11 does not include ignored tests or set `SA_WINRAR_DIR` for the CLI.

The mirror choices came from one host on 2026-09-17 (8 MiB Rust download ranges, a crate and `Packages.gz`): Aliyun for apt, crates and Node, Tencent for Rust, USTC for `rustup-init` and `registry.npmmirror.com` for npm. Recheck availability and speed on your network.

## Guide examples

`python3 scripts/ci/checks/check-guide-examples.py` tests Rust fences in the root README, [USAGE](USAGE.md) and [MIGRATION](MIGRATION.md) against the workspace library. `no_run` examples compile without executing. A guide without Rust fences contributes no tests.

## Public API snapshots

```sh
cargo test --locked -p rar-rs --test public_api
python3 scripts/ci/checks/check-public-methods.py
```

- [public-api.txt](public-api.txt) tracks exported names from source.
- [public-methods.txt](public-methods.txt) tracks public inherent methods and associated functions, including macro output. A fresh all-feature rustdoc build captures `impl` headers, receivers, generics and bounds. It excludes trait implementations, hidden items and APIs disabled on the host. Review formatting changes after rustdoc upgrades: this compares rendered signatures, not semantic equivalence.

After an intentional API change, update **only the affected snapshot** and inspect the diff:

```sh
UPDATE_PUBLIC_API=1 cargo test --locked -p rar-rs --test public_api
python3 scripts/ci/checks/check-public-methods.py --update
git diff -- docs/public-api.txt docs/public-methods.txt
```

## Dependency gate

```sh
cargo install cargo-deny --locked
cargo deny --all-features --locked check
```

[deny.toml](../deny.toml) governs RustSec advisories, dependency licenses and sources. The weekly run catches new advisories without a push. For in-tree ports and test data see [third-party licenses](../THIRD_PARTY_LICENSES.md).

## Why test targets are optimized

`[profile.test]` uses `opt-level = 2` to speed up compression, PPMd and AES while keeping debug assertions and overflow checks. It does not change `cargo build`.

## Where the time goes

The full fast-path comparison is **ignored**, including in CI. Run it after changing the relaxed trigger, `collect_block_matches` or pricing passes:

```sh
cargo test --locked -p rar-rs --lib --all-features matchless_fast_path_is_byte_identical -- --ignored
```

The matrix encodes about 1.6 GiB across seven corpora, nine configurations and both fast-path settings. Keep whole inputs: a mismatch may occur in a later block. `matchless_fast_path_smoke_is_byte_identical` runs by default and asserts that the shortcut fired.

Historical timings (16-core host, recorded 2026-12-30 at `b1b6bdf5`; reproduce with `cargo nextest run -p rar-rs --lib --all-features --run-ignored all -E 'test(/mt_tests::/)'`): about seven minutes for the matrix, 20 s for `cli_like_external_chunking_serial_chain` and 18 s for `sequential_solid_chain_random_shared_blocks`. The latter two guard cross-chunk state and solid-window reuse. Filter tests locally rather than shortening the fixtures.

### Traps

Tests can create their own Rayon pools. If a run oversubscribes the host, try `RUST_TEST_THREADS=8` before changing the test or interpreting the timing.

## Measuring write resources

The [write resource review](review-0.25.1.md#aef85c97-写入资源复审) separates creation, retention, replacement, verification and publication. This Linux example probes sizes around 64 MiB and a low descriptor limit. **Use disposable input only:** `-df` deletes the source on success. At `aef85c97` the append hit `EMFILE`; after #164 the 96-volume case passed. The failure branch checks that the original volumes and input survived.

```sh
cargo build --release -p rar-cli --bin rar
(
  set -eu
  rar="$PWD/target/release/rar"
  dir=$(mktemp -d)
  trap 'rm -rf -- "$dir"' EXIT
  cd "$dir"
  for bytes in 67108863 67108864 67108865; do
    truncate -s "$bytes" input
    "$rar" a -mt1 -m0 -ma5 "$bytes.rar" input
  done
  truncate -s 3129344 keep
  truncate -s 16 add
  "$rar" a -mt1 -m0 -ma5 -v32k a.rar keep
  sha256sum a.part*.rar add > before
  (ulimit -n 64; "$rar" t -mt1 a.part01.rar)
  if (ulimit -n 64; "$rar" a -mt1 -m0 -df a.rar add); then
    test ! -e add
  else
    sha256sum -c before
    test "$(find . -name 'a.part*.rar' | wc -l)" -eq 96
    exit 1
  fi
)
```

- Measure only the CLI command under study, not Cargo, fixture creation,
  the whole shell or an official extraction. Use a fresh process and restore
  the same input set before each edit. For updates, give the new file a
  strictly later mtime. Check exit status, names, lengths and contents before
  interpreting measurements. For successful writes, extract into a fresh
  directory with UnRAR 7.30; do not count unavailable tools as passes.
- For peak RSS, use a small native launcher (e.g. GNU `time -f '%M'` on
  Linux, KiB). A large Python driver that forks and then execs the CLI can
  impose its own pre-exec high-water mark on `wait4`. Check the measurement
  floor with `/bin/true`. Keep the build profile, features, worker count and
  input layout fixed; compare slopes, not absolute RSS across machines.
- For I/O, have the launcher `fork`/`exec`, call `waitid(P_PID, pid, &info,
  WEXITED | WNOWAIT)`, read `rchar`, `wchar` and `syscr` from `/proc/<pid>/io`,
  then reap with `wait4` for status, `ru_maxrss` and CPU time. These are
  logical bytes and read calls, not disk traffic. Measure a successful
  operation with and without `-t` and `-df` separately. Report failed writes
  as failures, not as fast samples.
- For scaling runs, use medians of at least three CPU measurements on the
  same inputs. Compare `-qo+ -v16m` with both `-qo- -v16m` and `-qo+` without
  splitting. Keep all entries on one physical volume to vary the number of
  headers per budget query. For Solid verification, compare `t` on the same
  corpus with and without `-s` at creation. Use operation counts rather than
  timings as portable regression assertions.
- Benchmark a many-small-file directory as well as a single large file.
  Per-member fixed costs (hash tables, probes, progress work) vanish in
  large-file timings and dominate thousands of tiny members. Compare against
  the previous release and the official tool in alternating clean runs,
  recording wall time and archive size; `crates/` default `-m3` is the local
  shape.

## Profiling an encode

Build `rar` in release mode and choose a fresh output path:

```sh
RAR_RS_PROFILE=1 target/release/rar a -m3 -md32m -mt1 -idq profile.rar big.exe
```

[Phase timers](../crates/rar/src/codec/lzss_huff/encoder/profile.rs) report cumulative parse counters and timings; emission is separate. In the historical `ntoskrnl.exe` sample (13.9 MB, `-m3`), match collection took 66% of parse time and priced DP 22%. Re-measure on your own input.

Set tuning variables **before starting the process**. [tuning.rs](../crates/rar/src/tuning.rs) snapshots the environment at first use. `RAR_RS_CAP` limits match measurement, `RAR_RS_COMMIT` controls when to stop pricing covered bytes (both default to 64), `RAR_RS_NEAR` caps the near window in KiB (default 8192) and `RAR_RS_SEQ_PRICE_TIER` controls the candidate budget. For the historical official-tool comparison, see the [Windows sampler](../scripts/dev/winrar-profile/README.md).
