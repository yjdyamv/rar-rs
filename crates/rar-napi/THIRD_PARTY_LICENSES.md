# Third-Party Source Inventory

Where the non-original code and test data in this repository came from, and
under what terms. Not legal advice, and not a substitute for
[`LICENSE`](LICENSE), [`NOTICE`](NOTICE) or the upstream license texts
([`LICENSES/`](LICENSES/)).

The repository-wide SPDX expression is `BSD-2-Clause`: the `Cargo.toml`
`[workspace.package] license` (inherited by all three crates and mirrored in
`crates/rar-napi/package.json`) states the project's **own** contributions.
Portions derived from other projects keep their own terms — the `rars`-derived
files below are `Apache-2.0` — and are documented here and in `NOTICE` rather
than folded into that field, so a redistributor has to satisfy both.

## `rars` ports

Ported from [bitplane/rars](https://github.com/bitplane/rars). The baseline
revision is `c08a17b` (2026-06-30), whose workspace metadata declared
`MIT OR Apache-2.0`; these portions are used here under `Apache-2.0`. The RAR5
optimal parse and BT4 tree match finder were ported later, from the code in
upstream `v0.9.4` (2026-09-05); the `Revision` column names the snapshot that
contains each ported file. Later upstream metadata is `Apache-2.0` (see the
`COPYING` history in `NOTICE`). Each port carries an Apache-2.0 provenance note
in its own header (or in the module header for the grouped submodules below).
The table records which upstream file it came from. A row is the in-tree claim:
the port is checked behaviourally against official WinRAR, not line-by-line
against a checked-out `rars` tree.

| Our file                                                                                | Upstream (`rars`)                                                                                | Revision  |
| --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ | --------- |
| `crates/rar/src/codec/legacy/encode_core.rs`                                            | `codec/rar20.rs`, `codec/rar29.rs` (shared slot/level-table helpers)                             | `c08a17b` |
| `crates/rar/src/codec/legacy/lz.rs`                                                     | `codec/rar20.rs`, `codec/rar29.rs` (shared bit reader/Huffman/history)                           | `c08a17b` |
| `crates/rar/src/codec/legacy/rar15/decoder.rs`                                          | `codec/rar13.rs` (decode half, `Rar15Decoder`)                                                   | `c08a17b` |
| `crates/rar/src/codec/legacy/rar15/encoder.rs`                                          | `codec/rar13.rs` (encode half, `Unpack15Encoder`)                                                | `c08a17b` |
| `crates/rar/src/codec/legacy/rar15_tables.rs`                                           | `codec/rar13.rs` (code tables and `corr_huff`)                                                   | `c08a17b` |
| `crates/rar/src/codec/legacy/rar20/decoder.rs`                                          | `codec/rar20.rs` (decode half)                                                                   | `c08a17b` |
| `crates/rar/src/codec/legacy/rar20/encoder.rs`                                          | `codec/rar20.rs` (encode half, `Unpack20Encoder`)                                                | `c08a17b` |
| `crates/rar/src/codec/legacy/rar29/decoder.rs`                                          | `codec/rar29.rs` (decode half), `codec/ppmd.rs`                                                  | `c08a17b` |
| `crates/rar/src/codec/legacy/rar29/encoder/` (implementation submodules)                | `codec/rar29.rs` (encode half: `Unpack29Encoder`, filters, PPMd)                                 | `c08a17b` |
| `crates/rar/src/codec/legacy/ppmd.rs`                                                   | `codec/ppmd.rs`                                                                                  | `c08a17b` |
| `crates/rar/src/codec/legacy/rarvm.rs`                                                  | `codec/rarvm.rs` (generic filter bytecode interpreter)                                           | `c08a17b` |
| `crates/rar/src/codec/primitives/match_finder.rs`                                       | `codec/match_finder.rs` (`TreeMatchFinder` only; hash-chain and long-range finders are original) | `v0.9.4`  |
| `crates/rar/src/codec/primitives/filters.rs`                                            | `codec/filters.rs`, `x86_filter_scan.rs`, `rar15_40/write.rs` (audio gate)                       | `c08a17b` |
| `crates/rar/src/codec/lzss_huff/encoder/filter.rs`                                      | `codec/rar50.rs` (filter-block limit constant)                                                   | `c08a17b` |
| `crates/rar/src/codec/lzss_huff/encoder/parse/` (submodules, covered by `parse/mod.rs`) | `codec/rar50.rs` (optimal parse, pricing, block splitter)                                        | `v0.9.4`  |
| `crates/rar/src/format/rar13/mod.rs`, `read.rs`                                         | `rar13.rs` (container read and parse)                                                            | `c08a17b` |
| `crates/rar/src/format/rar13/write.rs`                                                  | `rar13.rs` (encode half: header layout, member write)                                            | `c08a17b` |
| `crates/rar/src/format/rar4/mod.rs`                                                     | `rar15_40.rs` (RAR 1.5–4.x header parsing and serialisation)                                     | `c08a17b` |
| `crates/rar/src/format/rar4/read/decode.rs`                                             | `rar15_40.rs` (encrypted-payload error mapping)                                                  | `c08a17b` |
| `crates/rar/src/format/rar4/write/encode.rs`                                            | `rar15_40/write.rs` (level ladders and encoder option tuning)                                    | `c08a17b` |
| `crates/rar/src/format/rar5/blake2sp.rs`                                                | `crates/rars/src/rar50/blake2sp.rs`                                                              | `c08a17b` |
| `crates/rar/src/crypto/rar13.rs`                                                        | `crypto/rar13.rs`                                                                                | `c08a17b` |
| `crates/rar/src/crypto/rar15.rs`                                                        | `crypto/rar15.rs`                                                                                | `c08a17b` |
| `crates/rar/src/crypto/rar20.rs`                                                        | `crypto/rar20.rs`                                                                                | `c08a17b` |
| `crates/rar/src/crypto/rar4.rs`                                                         | `crypto/rar30.rs`                                                                                | `c08a17b` |
| `crates/rar/src/crypto/rar5.rs`                                                         | `crypto/rar50.rs` (RAR5 KDF / hash-key MAC patterns)                                             | `c08a17b` |
| `crates/rar/src/recovery/inline/rar4.rs`                                                | `rar15_40.rs` (`repair_protect_head_bytes`)                                                      | `c08a17b` |
| `crates/rar/src/recovery/inline/rar5/{mod,gf16,plan,encode,repair}.rs`                  | `recovery/rar5.rs` (inline recovery-record codec)                                                | `c08a17b` |
| `crates/rar/src/recovery/volumes/rar4/rs8.rs`                                           | `recovery/rar3.rs` (GF(2^8) RS codec)                                                            | `c08a17b` |
| `crates/rar/src/hooks/progress.rs`                                                      | `write_progress.rs` (progress event and reporter types)                                          | `v0.4.5`  |

The `.rev` on-disk layouts in `recovery/volumes/rar4/` other than the `rs8`
codec are this repository's own work (reverse-engineered against WinRAR).

## Test data

The raw byte fixtures the tests read from disk (everything else is generated at
run time). Two files today, and a new one needs a row here before it is
committed — see `AGENTS.md`.

| Path                                         | Source          | Terms          | How it is produced                                                                                                           |
| -------------------------------------------- | --------------- | -------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `crates/rar/tests/data/dense-x86-prefix.bin` | This repository | `BSD-2-Clause` | `scripts/dev/gen-x86-fixture.sh` compiles `scripts/fixtures/dense-x86-corpus.rs` and keeps the first 129,400 bytes of the PE |
| `crates/rar/tests/data/tail-match-362.bin`   | This repository | `BSD-2-Clause` | Written for the tail-match test: a 362-byte JSON configuration fragment (rule names and globs only, no code)                 |

`dense-x86-prefix.bin` used to be the first 129,400 bytes of a real Windows
kernel image. That is Microsoft's bytes, not ours, and it had no license to
offer (issue #2), so it was replaced by the generated corpus in 2026-11 and the
file was deleted; it is still present in source tarballs up to `v0.15.0`.

## Other sources

- **libarchive RAR5 reader** (Copyright (c) 2018 Grzegorz Antoniak,
  BSD-2-Clause): analysis reference for the RAR5 bitstream. BSD-2-Clause
  notices: `codec/mod.rs`, `codec/lzss_huff/mod.rs`,
  `codec/lzss_huff/encoder/mod.rs`, `codec/lzss_huff/decoder/mod.rs`, and
  `codec/primitives/huffman.rs`.
- **RAR/WinRAR tools**: black-box interoperability references only; no code or
  binaries from them are included.

Registry, npm and build-time dependencies are pinned in `Cargo.lock`,
`fuzz/Cargo.lock` and `crates/rar-napi/package-lock.json`, which are the
authoritative lists; `cargo deny` checks their licenses against `deny.toml`.

When adding copied code, test data or a dependency: record the source and exact
revision, keep the upstream notices, and update the lockfile.
