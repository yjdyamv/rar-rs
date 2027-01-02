# rar-rs-fuzz

Seven targets share the same [Rust runners](src/lib.rs) in standalone and libFuzzer builds. Run the examples from the repository root. No WinRAR installation is needed.

## Standalone (stable Rust, no extra toolchain)

```sh
FUZZ_ITERATIONS=5000 FUZZ_SEED=0xC0FFEE \
  cargo run --release --locked --manifest-path fuzz/Cargo.toml --bin parse
```

Replace `parse` with any target below. Omit `FUZZ_ITERATIONS` for the listed default. `FUZZ_SEED` accepts decimal or hex (default `0x5EED0001`). On a runner panic, the loop tries to save the input to `fuzz/crashes/<target>-crash-<seed>-<iteration>.bin` and exits nonzero.

| Target | Default iterations | Checks |
| --- | ---: | --- |
| `parse` | 200,000 | Open with and without a password, list and read entries, extract, locate SFX and discover volumes |
| `crypto` | 200,000 | Bounded key derivation, encryption parameters and AES-256-CBC round trips |
| `recovery` | 200,000 | Inline `{RB}` records, shard reconstruction, repair and `.rev` serialization |
| `rev` | 20,000 | Streaming repair and missing-volume rebuilds with REV5 headers and legacy REV3 trailers |
| `legacy` | 20,000 | Legacy headers, member reads and recovery scans |
| `write` | 20,000 | Single and split archives, solid mode, encryption, Quick Open, BLAKE2sp, recovery records and `rv`/`rc` round trips |
| `rewrite` | 20,000 | Delete, rename, append, comment and lock operations; compare surviving members byte for byte |

`write` also checks coverage after the loop. It requires at least one archive, at least `iterations / 10` multi-volume creations and at least `multi_volume / 2` rebuilds (integer division). A failure here is not a single crashing input.

## libFuzzer (nightly + Clang)

With Clang available, use nightly for sanitizer instrumentation. The standalone loop catches panics but does not provide sanitizer coverage.

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
cargo run --locked --manifest-path fuzz/Cargo.toml --bin seeds
cargo +nightly fuzz run parse --features fuzzing
```

[seeds](src/bin/seeds.rs) writes `seed-NN.bin` under `fuzz/corpus/<target>/` for **all seven targets**, including `write` and `rewrite`. libFuzzer updates these ignored directories. The standalone loop generates its own inputs and never reads them.

- `parse` starts with a generated RAR5 archive and the [tail-match regression payload](../THIRD_PARTY_LICENSES.md#test-data).
- The `legacy` corpus uses archives from the library's V15, V20 and V29 writers. The other five targets use the `parse` seeds plus the RAR5 signature. Standalone `legacy` also starts with that three-input set and generates legacy archives inside the runner.
- [Structured mutations](../crates/rar/tests/support/structured.rs) share checksum handling with the regression tests. Wire-level calls use `rar_rs::wire` ([ADR 0007](../docs/adr/0007-raw-feature-retired.md)).

## Notes

- **Limits:** `parse` sets 64 MiB per member, 128 MiB total for extraction and the library's default dictionary limit. `crypto` caps the KDF strength exponent at 14. That cap does not apply to `parse`; keep encrypted archives out of its seeds unless a separate cap is in place.
- **CI:** `fuzz/` is a separate workspace so the main workspace's `--all-features` does not pull in `libfuzzer-sys`. GitHub CI checks formatting and compiles both configurations; it does not run the targets.
- **Local smoke:** `REPO="$PWD" bash scripts/dev/wsl/ci-linux.sh 20 20` runs 5,000 iterations per target except `write` and `rewrite` (500 each), with overflow checks and debug assertions. [The script](../scripts/dev/wsl/ci-linux.sh) prints the seed and chooses one at random unless `FUZZ_SEED` is set.
