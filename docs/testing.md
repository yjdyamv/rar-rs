# Testing

> Last verified: 2026-12-30 @ `b1b6bdf5`; every timing number here is a
> host-specific snapshot, not a contract.

Suite layout, cost and the traps to know before changing it. For the CI side —
the job graph, what each job may prove and what is deliberately not gated — see
[`ci.md`](ci.md).

## Running

```sh
cargo test --workspace --all-features       # everything
cargo test --package rar-rs --lib           # library unit tests only
cargo test --package rar-rs --lib -- archive::   # one module
```

**Local convenience.** `cargo nextest run --workspace --all-features` also
works, is roughly twice as fast (it parallelizes across test binaries instead of
running them one after another) and prints a per-test timing report — the
easiest way to find what got slow. It is a local convenience only.

**This is the main gate.** CI runs a deterministic **smoke** subset in the
`test` job — `cargo test -p rar-rs --all-features --locked`, the rar-cli
hermetic targets (`--bins --test cli_behavior`), and
`cargo test -p rar-rs-napi --lib`. The official-tool interop suites have their
own jobs that fetch the official builds and set `SA_REQUIRE_OFFICIAL=1` so they
execute instead of self-skipping; the JS binding suite runs in `test-napi`
(native + `NAPI_RS_FORCE_WASI=error`, with `SA_OFFICIAL_UNRAR` set) and
`test-napi-windows` (native Windows addon). The job graph itself — every job,
what it may prove and what it costs — is [`ci.md`](ci.md)'s. Two of the choices
here are testing's own:

- **`--all-features`, one run rather than a `default`/feature pair.**
  `crates/rar` declares `default = []` and no test is `cfg(not(feature = ...))`:
  under `default` the feature-gated code (`extract_all_parallel`,
  `encode_chunked_mt`) was only ever _compiled_ by the clippy matrix and never
  executed — which is how a dead progress tracker and a `Collect` policy that
  silently behaved like `Abort` reached main.
- **The hermetic CLI targets are named explicitly.** `--bins` covers only the
  unit tests inside the binaries, so `cli_behavior` (the WinRAR switch contract,
  including the bare-relative-name regression that only surfaced on Unix) is
  listed by name, so a new hermetic suite cannot silently stay out of CI.

**Binding suites in CI.** The native JS suite runs on Linux and Windows
(`test-napi`, `test-napi-windows`) with `SA_OFFICIAL_UNRAR` set; the Linux job
also builds the WASI addon and runs the suite with
`NAPI_RS_FORCE_WASI=error`. The only binding path still left local is the
forced-WASI run on a Windows host: the WASI build follows POSIX path semantics
while the JS test gates some Windows-only cases on `process.platform`, and the
pure-JS path-mapping suite already covers the Windows host-path rewrite in CI.

**Before tagging a release,** everything under "Running" above — the interop
suites and the ignored codec matrix included — is still yours to run; the Linux
half in one command is `bash scripts/dev/wsl/ci-linux.sh` (WSL2 — it _is_ the
Linux test gate now).

**One local command.** `scripts/ci-lint.sh` runs the `check` job's static checks
(fmt, the manifest guards, the version comparison, clippy, rustdoc（含私有项）,
`cargo deny`, actionlint and shellcheck) plus the `test` job's targets:

```sh
scripts/ci-lint.sh              # static checks + the `test` job's targets
scripts/ci-lint.sh --no-tests   # static checks only (fast)
```

It runs on Linux, macOS and Windows Git Bash, skipping the `cargo deny`,
actionlint, shellcheck and node steps when those tools are absent (set
`ACTIONLINT_BIN` to a local binary to include actionlint). What each check is
and why it is shaped that way is [`ci.md`](ci.md)'s; the guards that used to be
copy-pasted now live in `scripts/ci/`, so only the orchestration can drift.

## The other two platforms

`check`/`test` run on Linux and the `*-windows` jobs only cover Windows — a
green run on one says nothing about the other two surfaces. They stay local and
check-only (`clippy`/`check` do not link, so no cross toolchain is needed):

```sh
rustup target add x86_64-unknown-linux-gnu    # once
cargo clippy --workspace --all-features --all-targets --locked \
  --target x86_64-unknown-linux-gnu -- -D warnings

rustup target add wasm32-wasip1-threads       # once
RUSTFLAGS="-D warnings" cargo check -p rar-rs --all-features \
  --target wasm32-wasip1-threads --locked
```

- **Linux**: a `let mut` only pushed under `cfg(windows)` trips `unused_mut`
  under `-D warnings`, and tests asserting a Windows-only path hazard fail when
  POSIX accepts the name. The cfg-gated branches can only _run_ on Linux, so
  assert what POSIX actually does (see `extract_rejects_unsafe_entry_names`)
  rather than assuming a Windows-only hazard.
- **wasm32-wasip1-threads** is the quietest: it is neither unix nor windows, so
  helpers those branches use are dead there. That is why the library gates such
  helpers on `any(unix, windows)`.
- **The binding crate needs an MSVC target on Windows.** Node ships MSVC-built
  binaries and `napi-build` does nothing for a Windows MSVC target, but its
  `windows-gnu` path insists on a `libnode.dll` in `LIBNODE_PATH` / `LIBPATH` /
  `PATH` that no Node distribution ships — so on a host whose rustup default is
  `x86_64-pc-windows-gnu` a workspace-wide `cargo build` dies in the binding's
  build script with `libnode.dll not found in any search path`. Select the MSVC
  toolchain (`rustup default stable-x86_64-pc-windows-msvc`) or pass
  `--target x86_64-pc-windows-msvc`; Linux and macOS need nothing, which is why
  CI's `--workspace` jobs pass.
- **The `wasm32-wasip1-threads` binding** additionally needs the
  `EMNAPI_LINK_DIR` that `napi build` injects, so build it with
  `npm run build:wasi` (`--target wasm32-wasip1-threads --no-js`, then
  `crates/rar-napi/scripts/patch-wasi-loader.mjs` — it must stay the last step:
  a later native `napi build` regenerates the loader unpatched, and the
  `--no-js` WASI build prunes the generated `binding.js` that `rar-rs.js`
  requires).

## Cross-architecture targets

Two more word-size/OS targets run in CI rather than locally, because they need
emulation or a build of `std` that is not worth reproducing by hand:

- **`test-powerpc`** — 32-bit **big-endian** `powerpc-unknown-linux-gnu`, the
  axis neither x86_64 nor i686 exercises. It runs `test-i686`'s pointer-width
  library suite and the `rar-cli` bin unit tests (including `rar_sfx`'s
  `elf32_be` byte-order cases) under `qemu-ppc`. It deliberately skips
  `--test cli_behavior`: `qemu-ppc` wraps the test harness, not the powerpc
  `CARGO_BIN_EXE_*` children a test spawns, which the x86_64 host cannot exec.
  To reproduce: `rustup target add powerpc-unknown-linux-gnu`, install a
  `gcc-powerpc-linux-gnu` cross toolchain and `qemu-user`, then set
  `CARGO_TARGET_POWERPC_UNKNOWN_LINUX_GNU_LINKER=powerpc-linux-gnu-gcc` and
  `CARGO_TARGET_POWERPC_UNKNOWN_LINUX_GNU_RUNNER='qemu-ppc -L /usr/powerpc-linux-gnu'`.
  Export `SA_TEST_RUNNER="$CARGO_TARGET_POWERPC_UNKNOWN_LINUX_GNU_RUNNER"`
  too: Cargo wraps only the harness. The lock and interrupted-commit tests
  re-execute it as a child, which needs the same runner and loader prefix.
  Use the corresponding runner for other cross targets (e.g. `qemu-aarch64`
  for static musl); leave `SA_TEST_RUNNER` unset for native tests. The value
  is split on whitespace without shell evaluation.
- **`check-hurd`** — `i686-unknown-hurd-gnu` (the Debian GNU/Hurd i386 port) is
  compile-only. Hurd is not Linux, so `qemu-user` cannot run its binaries; the
  job checks the same three suites `test-powerpc` runs (`rar-rs`, `rar-cli`,
  `rar-rs-napi`, each `--all-targets` so the test targets compile too) but runs
  none of them. `std` is unpublished for the tier-3 target, so it uses nightly
  `-Z build-std=std,panic_abort` (`rustup +nightly component add rust-src`).
  Execution lives in `test-hurd`, which runs in `CI.yml` on every push.
- **`test-hurd`** — the runtime counterpart to `check-hurd`, run in `CI.yml` on
  every push. It boots a real Debian GNU/Hurd guest under `qemu-system-i386` (KVM when
  `/dev/kvm` is present) and runs the cross-built test binaries natively inside
  it: `test-powerpc`'s three suites (the `rar-rs` lib unit tests, the `rar-cli`
  bin unit tests, and the `rar-rs-napi` lib tests). No packaged cross toolchain exists for Hurd
  (`gcc-*-hurd-i386` runs *on* Hurd, not on Linux), so the libc/sysroot and the
  GCC runtime are extracted from the same image the tests run on and clang
  cross-links against it, with nightly `-Z build-std` supplying `std`. This is
  the only way to observe the `created()` → `filters.rs` ctime fallback, a
  runtime property the compile gate cannot see. Driven by `scripts/ci/hurd/`
  (`fetch-image.sh`, `extract-sysroot.sh`, `build-tests.sh`, `run-in-vm.sh`).
  The full serial console is printed untruncated and uploaded as the
  `hurd-serial-log` artifact, so a red test's assertion text is always visible.

## Guide examples

`python3 scripts/ci/checks/check-guide-examples.py` checks the root README, `docs/USAGE.md` and `docs/MIGRATION.md` against the workspace library. Rust fences marked `no_run` compile without executing filesystem examples. A guide without Rust fences contributes zero tests. The public documentation and examples run in the Linux checks job and `scripts/ci-lint.sh`, separately from the private workspace documentation build.

## Public API snapshots

Run both checks from the workspace root:

```sh
cargo test --locked -p rar-rs --test public_api
python3 scripts/ci/checks/check-public-methods.py
```

The source test pins exported names in [`public-api.txt`](public-api.txt).
The Python script runs stable `cargo doc` with warnings denied and all features in a fresh target
directory, so removed types cannot survive as stale HTML. It records public
inherent methods and associated functions, including macro-generated ones,
in [`public-methods.txt`](public-methods.txt). It keeps the `impl` header,
receiver, generics and `where` clauses, not source links, tooltips or line
wrapping. Trait implementations, hidden items and APIs disabled on the host
are outside this check. It compares rendered signatures, not semantic type
equivalence; review any rustdoc formatting changes on toolchain upgrades.

After an intentional API change, update only the affected snapshots and review
`git diff -- docs/public-api.txt docs/public-methods.txt`:

```sh
UPDATE_PUBLIC_API=1 cargo test --locked -p rar-rs --test public_api
python3 scripts/ci/checks/check-public-methods.py --update
```

## Dependency gate

**Scope.** `check` also runs `cargo deny --all-features --locked check` (the
global flags go before the subcommand), which judges the _dependency graph_
rather than this tree: RustSec advisories, the license allow-list and the
registry sources. Configuration and the rationale for each allowed license
family live in the root [`deny.toml`](../deny.toml); a dependency under an
unlisted license fails on purpose. In-tree `rars` ports are _not_ covered by
that file — see [`THIRD_PARTY_LICENSES.md`](../THIRD_PARTY_LICENSES.md).

**Weekly schedule.** The advisory database moves without a commit, so the
workflow also runs `check` on a weekly `schedule`; a push-only trigger would
notice a new RustSec advisory only after the next unrelated change.

```sh
cargo install cargo-deny --locked    # once
cargo deny --all-features --locked check
```

## Running the Linux half under WSL2

WSL2 runs the job for real, including the official-tool interop suites.
`scripts/dev/wsl/` sets the box up and drives it:

```sh
sudo bash scripts/dev/wsl/setup-apt.sh     # mirror + build-essential (root)
bash scripts/dev/wsl/setup-rust.sh         # toolchain, cargo/crates mirrors
bash scripts/dev/wsl/setup-node.sh         # Node 24 + npm mirror
git clone /mnt/c/path/to/rar-rs ~/rar-rs   # ext4 target/ beats building there
cd ~/rar-rs
python3 scripts/dev/fetch_winrar.py        # official tools the suites need (incl. 6.23 / 7.30)
bash scripts/dev/wsl/ci-linux.sh           # the Linux gate: checks + tests + interop + bindings
bash scripts/dev/wsl/stage12-linux.sh      # legacy streaming vs official unrar
```

**Steps.** `ci-linux.sh [FROM] [TO]` runs the Linux half from WSL2 (default
`1 20`): `1-13` the checks and the workspace test suite (step 11 is the
workspace tests, 12 the `cargo deny` gate, 13 rustdoc), `14` official interop,
`15-19` the binding builds and JS tests, `20` the optional fuzz smoke. It used
to mirror the workflow step for step; it is now a one-command wider Linux gate,
adding the ignored/fuzz smoke and local binding checks alongside the suites CI
also runs in its own jobs. With the rarlab tools present it exports
`SA_OFFICIAL_*`, so the interop suites and the binding official-UnRAR check run
instead of skipping.

**Mirrors.** Mirrors were picked from measurements on the author's box;
re-measure before trusting them elsewhere. (2026-09-17: 8 MiB ranges of the real
`rustc` tarball, a real crate download, a real `Packages.gz`.)

| mirror  | toolchain | crate     | ubuntu    |
| ------- | --------- | --------- | --------- |
| aliyun  | 2.41 MB/s | 2.08 MB/s | 2.78 MB/s |
| tencent | 2.50 MB/s | —         | 2.69 MB/s |
| nju     | 2.31 MB/s | 403       | 1.70 MB/s |
| ustc    | 0.89 MB/s | 0.13 MB/s | 0.87 MB/s |
| tuna    | 0.20 MB/s | 0.05 MB/s | 0.36 MB/s |
| sustech | —         | —         | 1.96 MB/s |

**Chosen mirrors.** The scripts therefore use apt and crates.io from Aliyun, the
toolchain from Tencent, `rustup-init` from USTC, Node 24 from Aliyun (the only
mirror carrying it) and npm from `registry.npmmirror.com`. Why the others lose:
Aliyun's rustup manifest is months stale and rewrites component URLs to itself
(so `rustup target add wasm32-wasip1-threads` 404s there) and it has no
`rustup-init`; NJU refuses crate downloads (403); TUNA/USTC/Tencent/NJU keep the
manifests pointing at `static.rust-lang.org` (so they honour
`RUSTUP_DIST_SERVER`); SUSTech has no Rust mirror.

## Official tools and the interop suites

**Cache layout.** Interop runs on Windows without installing WinRAR:
`scripts/dev/fetch_winrar.py` puts the tools in `.cache/winrar/<version>/`.
CI and `scripts/dev/wsl/ci-linux.sh` use **7.30** for RAR5 fixtures, archive
validation (including legacy formats) and SFX. CLI behavior and exit-code
parity are also measured against **7.30**. Because 7.30 no longer writes
`-ma4`, only creation and editing of RAR4 archives use **6.23** in interop.

- `SA_WINRAR_DIR` — the `7-30` directory for `rar-cli`'s `winrar_interop`.
- `SA_OFFICIAL_RAR`, `SA_OFFICIAL_UNRAR`, `SA_OFFICIAL_SFX` — paths to
  `7-30/rar`, `7-30/unrar` and `7-30/default.sfx` for `rar-rs` on Linux.
- `SA_OFFICIAL_RAR4` — `6-23/rar` for the legacy writer, not the reader.

Run from the repository root. On Windows pass **Windows** paths (in Git Bash:
`cygpath -w "$PWD/.cache/winrar"`):

```sh
SA_WINRAR_DIR='C:\path\to\rar-rs\.cache\winrar\7-30' \
SA_REQUIRE_WINRAR=1 \
  cargo test -p rar-cli --test winrar_interop

SA_OFFICIAL_RAR='C:\path\to\rar-rs\.cache\winrar\7-30\Rar.exe' \
SA_OFFICIAL_UNRAR='C:\path\to\rar-rs\.cache\winrar\7-30\UnRAR.exe' \
SA_OFFICIAL_SFX='C:\path\to\rar-rs\.cache\winrar\7-30\Default.SFX' \
SA_OFFICIAL_RAR4='C:\path\to\rar-rs\.cache\winrar\6-23\Rar.exe' \
SA_REQUIRE_OFFICIAL=1 \
  cargo test -p rar-rs --test official_interop --test edit --test rar4_edge_cases
```

**Linux local interop trap (must do after CLI changes):** `rar-cli`'s
`winrar_interop` does **not** fall back to `.cache/winrar/` on Linux. Without
`SA_WINRAR_DIR`, `rar_bin()` / `unrar_bin()` skip every test in that target and
cargo still reports green. Always point it at a fetched Linux tool directory and
require the tools so a missing or broken binary is a hard failure, not a skip:

```sh
SA_WINRAR_DIR="$PWD/.cache/winrar/7-30" \
SA_REQUIRE_WINRAR=1 \
  cargo test -p rar-cli --test winrar_interop --locked
```

This is how a Linux-only run of `cargo test --workspace` can stay green while
Windows CI later fails: `winrar_interop` self-skips on Linux unless
`SA_WINRAR_DIR` is set, while Windows CI sets it and `SA_REQUIRE_WINRAR=1`.
CLI-behavior changes therefore need both `--test cli_behavior` and an explicit
`--test winrar_interop` run above locally.

**Skips and hard failures.** A missing tool prints `SKIPPED` and the suite
passes, and so does a tool that cannot be executed or do its job here — the
`SA_OFFICIAL_*` suites probe the binary once (`official_tool`) and the WinRAR
cache helpers do the same (`winrar_tool`), so a Windows build on a host without
wine skips instead of panicking at the first spawn: the 2.90 build reads the
leading `/` of a POSIX path as a switch (exit 7), and `-os` produces no NTFS
stream where the filesystem has none. Those print `warning:` with the tool's own
message and the test returns early — the archive under test is not implicated.
`SA_REQUIRE_WINRAR=1` / `SA_REQUIRE_OFFICIAL=1` make missing required tools
and unexpected command failures fatal. The generated corpus follows the host
list in `fetch_winrar.py --check`: missing Windows-only 2.90 and 3.00 are
skipped on non-Windows hosts, even in strict mode. An explicitly supplied
legacy tool is still checked. The `-os` fixture requires Windows and NTFS;
the Linux RAR executable has no such switch.

**Version trap: pointing `SA_OFFICIAL_UNRAR` at 6.23 fails `v70::*` and
`om_mark_of_the_web_matches_winrar`** — 6.23 predates RAR7 and its MOTW differs.
That is a version difference, not a regression (confirmed on `1fbfaba`).

## Optional local samples (never machine-fetched)

Two things sit outside the fetched toolchain and are therefore **manual,
optional, and never a reference**:

- `wrar155.rar` — a genuine WinRAR 1.5 Beta (1995) release archive with an
  ANSI-art comment (`T R A K - O N E !`). No fetched build can write a 1.3/1.5
  container, so this is the only shipped evidence for that layout.
  `crates/rar/tests/rar4_read.rs::genuine_rar155_beta_archive_decodes` decodes
  its comment and both members and re-checks them with the official `UnRAR.exe`
  2.90 and 7.30; the test skips when the file is absent.
- Older 2.x installers (`winrar200.exe`, `winrar206.exe`) are no longer served
  by rarlab (404 under `https://www.rarlab.com/rar/`); the copies used while
  developing the legacy comment support came from a third-party mirror. They are
  kept in `.cache/winrar-manual/` — **not** in `.cache/winrar/`, which is what
  the suites scan — because a mirror build is not an official reference. Keep
  them out of the tool cache and never let a test depend on them.

## Generated test archives

**Generator.** No archive files are committed. Legacy-format suites call
`crates/rar/tests/support/generate.rs`, which runs a cached `Rar.exe` in a fresh
temp directory on deterministic payloads built in Rust, then hands back the
archive path (memoized per recipe). `crates/rar/tests/support/corpus.rs` names
the recipes. `crates/rar/src/lib.rs` pulls the same file in as
`pub(crate) mod test_winrar` (`#[path]`, `cfg(test)`), so in-crate tests reuse
it instead of duplicating recipes.

**Cache.** The cache is `.cache/winrar/<version>/` (gitignored): the Windows
installers ship `Rar.exe` + `UnRAR.exe` + `Default.SFX`, the Linux tarballs
`rar` + `unrar` + `default.sfx`, and both spellings are accepted. Override the
root with `SA_WINRAR_CACHE`. Missing tool or failed generation prints `SKIP: …`
and returns `None`, which the tests treat as "skip"; `SA_REQUIRE_WINRAR=1` turns
both into a hard failure for supported releases. Use `-- --show-output` to
see skipped recipes within a passing test; they are not coverage.

**Fetcher.** `scripts/dev/fetch_winrar.py` (Python 3, standard library only)
fills the cache from rarlab and is the one place that maps a release to its
installer. Its default list includes `7-30` for CLI parity, interop and the
generated RAR5 corpus, plus older writers for legacy formats:

```sh
python3 scripts/dev/fetch_winrar.py           # the releases the suites need
python3 scripts/dev/fetch_winrar.py --all     # every release the script knows
python3 scripts/dev/fetch_winrar.py --check   # verify a cache, download nothing
```

**Behind a proxy, pass it explicitly.** `urllib.request.getproxies()` returns
`getproxies_environment() or getproxies_registry()` — one stray `*_PROXY`
variable (the harness here exports `BILLION_CONTEXT_PROXY`) makes the
environment result non-empty, so the Windows registry proxy is never consulted
and every download goes straight out (3 MB took minutes, then failed). Set
`HTTP_PROXY` / `HTTPS_PROXY` to the system proxy when running the script:

```sh
HTTP_PROXY=http://127.0.0.1:7897 HTTPS_PROXY=http://127.0.0.1:7897 \
  python3 scripts/dev/fetch_winrar.py
```

**Extraction and host fields.** Both package shapes are self-extracting — the
Windows installers are PE stubs wrapping a RAR4 payload (up to 5.00) or a RAR5
payload (5.50 and newer), the Linux ones are plain `.tar.gz`. Extraction
therefore goes through 7-Zip or a cached `Rar.exe`, newest release first,
because an old release only understands the payload format of its own era.
rarlab published Linux builds from 3.93 on, so `2-90` and `3-00` exist only for
Windows: the recipes that need them (`corpus::rar20_*`, the RAR2 comment layout,
`REV3_OLD`) self-skip on Linux, which is why the legacy `.rev` layout is _also_
covered by `REV3_LATE` (3.93) — a third naming shape that Linux can generate.
The host OS field follows the writer as well — Windows builds stamp `host_os 2`,
Linux ones `3` — so assertions about it are per-host. Our own RAR4 writer
follows the running platform too (`platform::rar4_host_os`, with the raw
`st_mode` in the attribute word on Unix), so against a native reference on the
same host the `host_os`, the `attr` word and the file-header checksum covering
them come out identical and `crates/rar/tests/format_parity.rs` compares those bytes like
any other. The allowance in `only_the_host_fields_may_follow_the_platform`
engages only when the two sides really name different hosts (a DOS build under
Wine on Linux) and then masks `host_os`, `attr` and that checksum, nothing more.

Which release serves which format (the _newest_ one that still supports it):

| format                                        | tool                     | why                                                                                                             |
| --------------------------------------------- | ------------------------ | --------------------------------------------------------------------------------------------------------------- |
| RAR 2.0 compressed (`-m0`-only v20 otherwise) | `2-90`                   | the 2.x line is the only one that still compresses v20                                                          |
| RAR 2.0 via `-ma4 -m0`                        | `6-23`                   | `-m0` writes `unp_ver 20` on every release up to 6.23                                                           |
| RAR 3.x (`unp_ver 29`)                        | `6-23`                   | newest release that still writes `-ma4`; 7.30 cannot write it                                                    |
| RAR 5                                         | `7-30`                   | same writer for `official_interop` and the generated RAR5 corpus                                                |
| CLI parity / RAR5 `-si` encrypted multi-volume stdin | `7-30`            | current behavior reference; 7.30 fixed `-si` volume checksums, pinned by `winrar_730_encrypted_multivolume_stdin_interop` (both directions) |
| `.rev` sets (`rv3`)                           | `4-20` / `3-93` / `3-00` | RAR5 dropped `rv3`; one writer per naming shape — 4.20 `.partN.rev`, 3.93 `<base>N.rev`, 3.00 `<base>4_3_N.rev` |
| per-file comments (`cf`)                      | `4-20`                   | `cf` was removed in 5.00                                                                                        |
| RAR 1.3/1.4, v26/v36, v70                     | our writer               | no release writes them (`-ma14`/`-ma15`; `-ma*` else patches `unp_ver`)                                         |

**Synthetic shapes.** Shapes no writer can emit — a 64-channel delta record, a
32-bit encoded VM control word, a mutated `.rev` header, a truncated payload —
are produced by byte-level mutations of generated output
(`generate::patch_unp_ver`, `tests/rar13_read.rs`) or by unit tests next to the
decoder. `crates/rar/tests/data/` holds the two raw payload corpora (no archives); both are
ours, and the provenance rows are in `THIRD_PARTY_LICENSES.md` under
`## Test data`. The generated one (`dense-x86-prefix.bin`) is rebuilt by
`scripts/dev/gen-x86-fixture.sh` from `scripts/fixtures/dense-x86-corpus.rs`
when its shape needs to change.

**Consequence for CI:** every job that needs the tools runs
`scripts/dev/fetch_winrar.py` first — `test`, `test-interop` and `test-napi` on
Linux, plus `test-windows`, `test-interop-windows` and
`test-napi-windows` on Windows every push. The interop jobs set
`SA_REQUIRE_OFFICIAL` / `SA_REQUIRE_WINRAR`, so a missing tool fails instead of
self-skipping; `test-windows` runs the generated corpus under `--all-features`
every push and keeps a release-shaped scalar (`default = []`) corpus step with
`SA_REQUIRE_WINRAR=1` on tags/dispatches (a missing tool or failed generation
fails the job), while `test` (Ubuntu) runs the corpus targets against the Linux
builds without that flag because 2.90/3.00 have no Linux release.
Fetch the tools before running `scripts/dev/wsl/ci-linux.sh` locally.

## Why test targets are optimized

```toml
[profile.test]
opt-level = 2
```

**Profile.** The compression paths (match finding, PPMd, AES) are pure CPU work
and ran an order of magnitude slower unoptimized: the full suite took ~9
minutes, now ~2. Only test targets are affected — `cargo build` keeps the debug
profile — and `debug-assertions`/`overflow-checks` are still inherited from
`dev`, so arithmetic panics and `debug_assert!` fire exactly as before.

## Measuring write resources

Use the [write resource cases](review-0.25.1.md#aef85c97-写入资源复审) to separate
creation, retention, replacement, verification and publication. For example,
these Linux commands exercise the batch cutoff and a low descriptor limit.
Run from the checkout root; use only disposable input for `-df`. The final
append is a **reproducer**, not a passing smoke test on `aef85c97`: it hits
`EMFILE`, checks the original volumes and input, and exits 1. After #164
it should succeed under the same limit.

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

## Profiling an encode

**Phase timers.** The encoder carries phase timers
(`crates/rar/src/codec/lzss_huff/encoder/profile.rs`), off unless
`RAR_RS_PROFILE` is set. They cost one `OnceLock` load per block or position and
are there because guessing which phase dominates was wrong twice:

```sh
RAR_RS_PROFILE=1 rar a -m3 -md32m -mt1 -idq -y /tmp/p.rar big.exe
# PROF counts positions=14704000 searches=13614703 short=6482254 lr=215237 verify=20838965
# PROF total        4412.7 ms
# PROF   prep        382.1 ms (  8.7%)
# PROF   collect    2913.1 ms ( 66.0%)
# PROF   dp          978.4 ms ( 22.2%)
# PROF   convert      29.3 ms (  0.7%)
# PROF emit          114.4 ms (  2.6%)
```

**Reading the output.** On `ntoskrnl.exe` (13.9 MB, `-m3`) the block collector
is two thirds of the parse and the priced DP one fifth — the DP was assumed to
be the hot spot. Counters are cumulative across the run (the last `total` line
is the whole run), phases are exclusive.

**Measurement seams.** Measurement seams next to it, all defaulting to the
shipped behaviour: `RAR_RS_CAP` caps how far a tree report is measured out
(`NICE_MATCH_LENGTH`), `RAR_RS_COMMIT` sets the length at which the parse stops
pricing covered bytes (64), `RAR_RS_NEAR` sets the near-window cap in KiBs
(8192) — which is also the size of the tree's `son` array, so lowering it is the
cheapest way to trade ratio for speed — and the existing `RAR_RS_SEQ_PRICE_TIER`
sets the tree's candidate budget for `-m2`..`-m5`.

**Snapshot semantics.** Every `RAR_RS_*` lookup goes through `crate::tuning`,
which snapshots the process environment on the first lookup and answers from
that snapshot for the rest of the process. Export knobs before starting the
process (or before the first call into the crate): a variable set later has no
effect, and no knob can change the bytes written halfway through an archive.
Each call site parses its own value and falls back to the built-in default when
it is absent or unparsable; presence-only flags count an empty value as set, as
`std::env` does.

## Where the time goes

Measured with `cargo nextest run` on a 16-core host, `--all-features`.
Re-measure rather than updating this table; it exists to tell you _which_ tests
dominate so you can filter them.

| Test                                                                | Time   | What it does                                                                                         |
| ------------------------------------------------------------------- | ------ | ---------------------------------------------------------------------------------------------------- |
| `codec::lzss_huff::mt_tests::matchless_fast_path_is_byte_identical` | ~7 min | 7 corpora (~89 MiB) × 9 (level, dictionary, variant) combos × 2 (fast path on/off): ~1.6 GiB encoded |
| `...::mt_tests::cli_like_external_chunking_serial_chain`            | ~20 s  | three 14 MiB members, chunked the way `add_file` does                                                |
| `...::mt_tests::sequential_solid_chain_random_shared_blocks`        | ~18 s  | three 13 MiB members against a 16 MiB dictionary                                                     |
| everything else (~1200 tests)                                       | ~60 s  |                                                                                                      |

**The first row is `#[ignore]`d on purpose, and nothing runs it automatically.**
On the reference box it alone was 85% of the suite's wall clock, so it is a
manual gate:

```sh
cargo test -p rar-rs --all-features -- --include-ignored   # default suite + the ~1.6 GiB codec guard
```

A cheap companion runs in the default suite:
`codec::lzss_huff::fast_path_tests::matchless_fast_path_smoke_is_byte_identical`
(~2 s) exercises the two things the matrix mostly pays for — the relaxed trigger
(dense accidental 4-byte collisions with a dead repeat cache) and a long-range
dictionary — compares both fast-path arms, and asserts the path actually _fired_
(a corpus that misses it would otherwise compare the full pricing passes against
themselves). The matrix stays for the full corpus × level × dictionary × variant
cross. Run it by hand when touching the relaxed gate, `collect_block_matches`,
or the pricing passes.

Do not shrink the matrix instead of ignoring it: the guard is that the fast path
never diverges from the full pricing passes on _any_ corpus, so a sampled prefix
would let a divergence in a later block through.

The other two heavy tests stay in the default suite: each guards a regression
that already shipped once — the persistent match-finder tree corrupting output
across chunk grows, and the solid chain losing its shared window past the second
member. The cost is wall clock; the coverage is the point.

For a faster local loop, filter rather than change the tests:

```sh
cargo test --package rar-rs --lib -- archive::
cargo nextest run -E 'not test(/mt_tests::/)'
```

## Traps

- **Concurrency is not free.** Compression tests build Rayon pools sized from
  `available_parallelism()`, so running every test at once can oversubscribe the
  machine: on a 16-core host the library test binary went from 104 s at 16
  concurrent tests to 6.5 s at 8 built without `parallel`; with `parallel` the
  difference is only ~8%. If a run looks pathologically slow, try
  `RUST_TEST_THREADS=8 cargo test …`. There is no committed default — CI hosts
  are small enough.
