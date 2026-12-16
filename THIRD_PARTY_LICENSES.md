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

Ported from [bitplane/rars](https://github.com/bitplane/rars) at revision
`c08a17b`, licensed `Apache-2.0`. Each file states this in its own header, and
the table records which upstream file it came from. A row is the in-tree claim:
the port is checked behaviourally against official WinRAR, not line-by-line
against a checked-out `rars` tree.

| Our file                                                 | Upstream (`rars` @ `c08a17b`)                                             |
| -------------------------------------------------------- | ------------------------------------------------------------------------- |
| `crates/rar/src/codec/legacy/rar15/decoder.rs`                   | decode half, `codec/rar13.rs`                                             |
| `crates/rar/src/codec/legacy/rar15/encoder.rs`           | encode half, `codec/rar13.rs`                                             |
| `crates/rar/src/codec/legacy/rar20/decoder.rs`                   | decode half, `codec/rar20.rs`                                             |
| `crates/rar/src/codec/legacy/rar20/encoder.rs`           | encode half                                                               |
| `crates/rar/src/codec/legacy/rar29/decoder.rs`                   | decode half, `codec/rar29.rs`                                             |
| `crates/rar/src/codec/legacy/rar29/encoder/mod.rs`           | encode half                                                               |
| `crates/rar/src/codec/legacy/ppmd.rs`                    | `codec/ppmd.rs`                                                           |
| `crates/rar/src/codec/legacy/rarvm.rs`                   | `codec/rarvm.rs` (generic filter bytecode interpreter)                    |
| `crates/rar/src/format/rar13/mod.rs`                     | `rar13.rs` (decode half: container read)                                  |
| `crates/rar/src/format/rar13/write.rs`                   | `rar13.rs` (encode half: header layout, member write)                     |
| `crates/rar/src/crypto/rar13.rs`                         | `crypto/rar13.rs`                                                         |
| `crates/rar/src/recovery/volumes/rar4/rs8.rs`                    | `recovery/rar3.rs` (GF(2^8) RS codec)                                     |
| `crates/rar/src/recovery/volumes/rar4/mod.rs`                    | `recovery/rar3.rs` + `.rev` layout knowledge                              |
| `crates/rar/src/codec/primitives/match_finder.rs`            | `codec/match_finder.rs` (LZMA BT4)                                        |
| `crates/rar/src/codec/primitives/filters.rs`                 | `codec/filters.rs`, `x86_filter_scan.rs`, RAR4 audio gate                 |
| `crates/rar/src/codec/lzss_huff/encoder/parse.rs` | `codec/rar50.rs` (`optimal_tokens` / `TokenPrices`)                       |
| `crates/rar/src/format/rar5/blake2sp.rs`                 | `crates/rars/src/rar50/blake2sp.rs`                                       |
| `crates/rar/src/crypto/rar50.rs`                         | RAR5 KDF / hash-key MAC patterns                                          |
| `crates/rar/src/recovery/inline/rar5/`                         | inline recovery-record codec (`codec/rar50.rs`; ported core in `gf16.rs`) |
| `crates/rar/src/recovery/inline/rar4.rs`                      | `repair_protect_head_bytes`                                               |

## Test data

The raw byte fixtures the tests read from disk (everything else is generated at
run time). Two files today, and a new one needs a row here before it is
committed — see `AGENTS.md`.

| Path                                         | Source          | Terms          | How it is produced                                                                                                       |
| -------------------------------------------- | --------------- | -------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `crates/rar/tests/data/dense-x86-prefix.bin` | This repository | `BSD-2-Clause` | `scripts/gen-x86-fixture.sh` compiles `scripts/fixtures/dense-x86-corpus.rs` and keeps the first 129,400 bytes of the PE |
| `crates/rar/tests/data/tail-match-362.bin`   | This repository | `BSD-2-Clause` | Written for the tail-match test: a 362-byte JSON configuration fragment (rule names and globs only, no code)             |

`dense-x86-prefix.bin` used to be the first 129,400 bytes of a real Windows
kernel image. That is Microsoft's bytes, not ours, and it had no license to
offer (issue #2), so it was replaced by the generated corpus in 2026-11 and the
file was deleted; it is still present in source tarballs up to `v0.15.0`.

## Other sources

- **libarchive RAR5 reader** (Grzegorz Antoniak, 2018, BSD-2-Clause): analysis
  reference for the RAR5 bitstream. BSD-2-Clause notices: `codec/mod.rs`,
  `codec/lzss_huff/{mod,encoder,decoder}`, and `codec/primitives/huffman.rs`
  (stated as a basis rather than a license line).
- **RAR/WinRAR tools**: black-box interoperability references only; no code or
  binaries from them are included.

Registry, npm and build-time dependencies are pinned in `Cargo.lock`,
`fuzz/Cargo.lock` and `crates/rar-napi/package-lock.json`, which are the
authoritative lists; `cargo deny` checks their licenses against `deny.toml`.

When adding copied code, test data or a dependency: record the source and exact
revision, keep the upstream notices, and update the lockfile.
