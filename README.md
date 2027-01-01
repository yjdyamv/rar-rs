# rar-rs

[![CI](https://github.com/yjdyamv/rar-rs/actions/workflows/CI.yml/badge.svg)](https://github.com/yjdyamv/rar-rs/actions/workflows/CI.yml)
[![Debian testing](https://img.shields.io/debian/v/rar-rs/testing?label=debian%20testing)](https://packages.debian.org/source/testing/rar-rs)
[![Debian unstable](https://img.shields.io/debian/v/rar-rs/unstable?label=debian%20unstable)](https://packages.debian.org/source/unstable/rar-rs)

**Pure-Rust RAR archive library and command-line tools.** Create, read, extract,
test, modify and repair RAR5/RAR7 archives, read legacy RAR 1.3–4.x, and create
RAR 1.3/1.4/1.5/2.x/4.x archives with native Rust codecs — no external
`rar`/`unrar` binary at runtime.

> RAR and WinRAR are registered trademarks of RARLAB; this project is not
> affiliated with or endorsed by RARLAB.

## Features

- **Formats** — RAR5 (v50) / RAR7 (v70) create, read and write; RAR 1.3–4.x
  read/extract; RAR 1.3/1.4/1.5/2.x/4.x creation (`-ma13`, `-ma14`, `-ma15`,
  `-ma2`, `-ma4`).
- **Compression** — native LZSS+Huffman and PPMd, levels 0–5, dictionary
  controls, delta/x86 filters, solid archives, parallel compression.
- **Archive operations** — append, update, delete, rename, freshen, move, lock,
  comments, SFX, search, symlinks and hardlinks.
- **Encryption & recovery** — AES-256 file/header encryption (`-hp`), CRC32 and
  BLAKE2sp (`-htb`), inline recovery records, `.rev` volumes, bounded-memory
  repair.
- **Safe extraction** — path containment, WinRAR-style name sanitization, size
  limits, atomic staging, cooperative cancellation.
- **Interoperability** — RAR/UnRAR 7.30 is the current reference. Tests use
  RAR 6.23 to produce legacy `-ma4` fixtures that 7.30 cannot create.
- **Historical performance** — within 1.1× of WinRAR 7.23 on the reference corpus (`-m1`
  on the large binary is 1.5×; 7.23 benchmark snapshot); details in
  [PLAN.md](PLAN.md).

## Install

```bash
cargo add rar-rs                 # library
cargo install rar-cli --locked   # rar, unrar, rar-sfx
npm install @yjdyamv/rar-rs      # Node.js native + WASI bindings
```

Prebuilt `rar`, `unrar` and `rar-sfx` for each platform are attached to each
GitHub Release as `rar-rs-cli.<platform>.tar.gz`, beside the Node/WASI
artifacts.

## Usage

| Action          | How                                   |
| --------------- | ------------------------------------- |
| Create          | `rar a -m5 backup.rar src/ notes.txt` |
| List            | `rar l backup.rar`                    |
| Extract         | `unrar x --dest out/ backup.rar`      |
| Delete a member | `rar d backup.rar old.log`            |
| Encrypt         | `rar a -pSecret secret.rar docs/`     |

Full command and switch reference: [docs/CLI.md](docs/CLI.md).

### Library

```rust,no_run
use rar_rs::{ArchiveReader, ArchiveWriter};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Create — `finish()` consumes the writer and commits the archive
    let mut writer = ArchiveWriter::create("backup.rar")?;
    writer.add_path("src/")?;
    writer.add_bytes("notes.txt", b"Some notes")?;
    writer.finish()?;

    // Extract
    let mut reader = ArchiveReader::open("backup.rar")?;
    reader.extract_all("out/")?;

    // Read a single member
    let mut reader = ArchiveReader::open("backup.rar")?;
    let id = reader.unique_entry("notes.txt")?;
    let data = reader.read_entry(id)?;
    println!("{} bytes", data.len());
    Ok(())
}
```

Runnable examples: `create_and_extract`, `edit_archive`, `encrypted_archive` and
`repair_archive` (`cargo run --example <name>`). Options are builder-based with
per-call progress/cancellation; see [docs/USAGE.md](docs/USAGE.md).

## Packages

| Package                                                            | What it provides                                                       |
| ------------------------------------------------------------------ | ---------------------------------------------------------------------- |
| [`rar-rs`](https://crates.io/crates/rar-rs)                        | Rust library: reader, writer and editor facades                        |
| [`rar-cli`](https://crates.io/crates/rar-cli)                      | WinRAR-compatible `rar`, `unrar` and `rar-sfx` tools                   |
| [`@yjdyamv/rar-rs`](https://www.npmjs.com/package/@yjdyamv/rar-rs) | Node.js native and WASI bindings ([README](crates/rar-napi/README.md)) |

## Documentation

| Document                                     | Contents                                                       |
| -------------------------------------------- | -------------------------------------------------------------- |
| [docs/CLI.md](docs/CLI.md)                   | Commands, switches and exit codes                              |
| [docs/USAGE.md](docs/USAGE.md)               | Library recipes: create/edit, read/extract, progress, recovery |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Module map and design invariants                               |
| [CONTEXT.md](CONTEXT.md)                     | Domain vocabulary                                              |
| [PLAN.md](PLAN.md)                           | Status, benchmarks and next steps                              |
| [docs/PITFALLS.md](docs/PITFALLS.md)         | Long-lived rules; read before changing behavior                |
| [docs/README.md](docs/README.md)             | Full documentation index (migration, testing, ADRs, RAR4 spec) |

## Development

Rust 1.95+. Build with `cargo build --release --locked`; run the suite with
`cargo test --workspace --all-features`. See [docs/testing.md](docs/testing.md)
for test details and Windows MSVC notes.

## License

BSD-2-Clause — see [LICENSE](LICENSE). Portions derived from other projects keep
their own terms: [NOTICE](NOTICE) and
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) record provenance, and
[`LICENSES/`](LICENSES/) holds the standard texts. In particular, `rars`-derived
files are Apache-2.0 and libarchive-derived files are BSD-2-Clause.
