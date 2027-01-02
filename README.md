# rar-rs

[![CI](https://github.com/yjdyamv/rar-rs/actions/workflows/CI.yml/badge.svg)](https://github.com/yjdyamv/rar-rs/actions/workflows/CI.yml)
[![Debian testing](https://img.shields.io/debian/v/rar-rs/testing?label=debian%20testing)](https://packages.debian.org/source/testing/rar-rs)
[![Debian unstable](https://img.shields.io/debian/v/rar-rs/unstable?label=debian%20unstable)](https://packages.debian.org/source/unstable/rar-rs)
[![crates.io](https://img.shields.io/crates/v/rar-rs)](https://crates.io/crates/rar-rs)
[![npm](https://img.shields.io/npm/v/@yjdyamv/rar-rs)](https://www.npmjs.com/package/@yjdyamv/rar-rs)

Create, extract, edit and repair RAR archives in Rust. Use the **Rust library**, the **`rar` and `unrar` commands**, or the **Node.js bindings**. No RARLAB executable is needed at runtime.

> RAR and WinRAR are registered trademarks of RARLAB. This is an independent project, not affiliated with or endorsed by RARLAB.

## Features

- **Formats** — read RAR 1.3 through RAR 7. Create RAR5 by default or select an older format or RAR7.
- **Compression** — solid archives, split volumes, filters and parallel compression.
- **Editing** — add, update, rename and delete members. RAR 1.3/1.4 archives can be created and read, but not edited.
- **Protection** — AES-256 data and header encryption for RAR5/7, integrity checks, recovery records and `.rev` volumes.
- **Extraction** — path checks, configurable resource limits, progress and cancellation.

Support varies by format. See the [compatibility table](docs/CAPABILITIES.md) before choosing a writer or recovery method.

## Install

| Interface | Install | Guide |
| --- | --- | --- |
| Command line | `cargo install rar-cli --locked` | [Commands and switches](docs/CLI.md) |
| Rust | `cargo add rar-rs` | [Recipes](docs/USAGE.md) · [API](https://docs.rs/rar-rs/) |
| Node.js | `npm install @yjdyamv/rar-rs` | [Native and WASI bindings](crates/rar-napi/README.md) |

No Rust toolchain? Download `rar-rs-cli.<platform>.tar.gz` from [GitHub Releases](https://github.com/yjdyamv/rar-rs/releases/latest). It contains `rar`, `unrar` and the `rar-sfx` self-extractor module.

## Usage

| Task | Command |
| --- | --- |
| Create or update | `rar a backup.rar src/` |
| List members | `unrar l backup.rar` |
| Test integrity | `unrar t backup.rar` |
| Extract with paths | `unrar x --dest out/ backup.rar` |
| Split into 100 MiB volumes | `rar a -v100m parts.rar src/` |
| Encrypt data and names (prompt for password) | `rar a -hp private.rar src/` |

### Rust

```rust,no_run
use rar_rs::{ArchiveReader, ArchiveWriter, RarResult};

fn main() -> RarResult<()> {
    let mut writer = ArchiveWriter::create("notes.rar")?;
    writer.add_bytes("hello.txt", b"Hello, world!")?;
    writer.finish()?;

    let mut reader = ArchiveReader::open("notes.rar")?;
    let id = reader.unique_entry("hello.txt")?;
    assert_eq!(reader.read_entry(id)?, b"Hello, world!");
    Ok(())
}
```

Call `finish()` to handle write errors. If names repeat, use `entries_named()` to select a specific member instead of `unique_entry()`.

## Development

Build with Rust 1.95 or newer: `cargo build --release --locked`. Try `cargo run -p rar-rs --example create_and_extract` or see the [documentation index](docs/README.md) for testing, architecture and release instructions.

Report security issues [privately](SECURITY.md).

## License

BSD-2-Clause — see [LICENSE](LICENSE) and [NOTICE](NOTICE). Adapted code retains its original terms, including Apache-2.0 for portions from `rars` and BSD-2-Clause for portions from libarchive. See [third-party licenses](THIRD_PARTY_LICENSES.md).
