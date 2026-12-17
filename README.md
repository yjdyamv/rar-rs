# rar-rs

> Last verified: 2026-12-17 @ `9e457a01`; implementation details are authoritative in the
> source. The public API cleanup follows
> [ADR 0013](docs/adr/0013-public-api-experience.md); see
> [docs/MIGRATION.md](docs/MIGRATION.md) for the old-to-new name table.

**Pure-Rust RAR archive library and command-line tools.** Create, read, extract,
and modify RAR5/RAR7 archives, read legacy RAR 1.3–4.x archives, and create RAR
1.3 / 1.4 / 1.5 / 2.x / 4.x archives with native Rust codecs. No external
RAR/UNRAR binary is required at runtime.

## Features

- **Formats** — RAR5 (v50) and RAR7 (v70) create / read / write; RAR 1.3–4.x
  read / extract; RAR 1.3 / 1.4 / 1.5 / 2.x / 4.x creation (`-ma13` / `-ma14` /
  `-ma15` / `-ma2` / `-ma4`), including legacy codecs, solid chains and volumes.
- **Compression** — native LZSS+Huffman and PPMd, levels 0–5, dictionary
  controls, delta/x86 filters, solid archives, parallel compression,
  verification and extraction. The multi-threaded ladder runs the same walk
  parser at every level: the fast rungs use a position-indexed table filled in
  one sequential pass, the ratio rungs a sorted index whose buckets read
  contiguously.
- **Performance** — every level stays within 1.1x of WinRAR 7.23 on a 13.9 MB
  binary, 9.2 MB of markdown and 5.5 MB of Rust source, except `-m1` on the
  large binary (1.5x). `-m1`/`-m2` pack smaller than the same official level,
  and `-m3`..`-m5` come within 3.2 pp (details in [`PLAN.md`](PLAN.md)).
- **Archive operations** — append, update, delete, rename, freshen, move, lock,
  comments, SFX handling, string search, symlinks and hardlinks.
- **Encryption** — file-level AES-256 with a chained HMAC-SHA256 KDF, plus
  header-level encryption (`-hp`).
- **Recovery** — inline recovery records and `.rev` recovery volumes (RAR5 REV5
  and legacy RAR 1.5–4.x), with bounded-memory repair paths. With `-v`, every
  data volume carries its own inline record protecting that volume (WinRAR's
  shape), and `-rv` recovery volumes may be combined with it; editing a
  protected set rebuilds those records instead of dropping them. When an archive
  has no record at all, `rar r` reconstructs `rebuilt.<name>` from the members
  that still decode and verify, resyncing past corrupt RAR5/RAR4 headers
  (plaintext headers) and exiting 3 (RAR5) or 0 (legacy) when a header was lost,
  like WinRAR.
- **Integrity** — CRC32, BLAKE2sp (`-htb`) and encrypted-data MACs.
- **Safe extraction** — path containment plus WinRAR-style name sanitization
  (Windows reserved names, trailing dots/spaces, `:`; `-oni` keeps device
  names), size limits (opt-in `--max-unpacked` / `--max-total-unpacked`), atomic
  staging, cooperative cancellation.
- **Bindings** — Node.js native and WASI bindings under `crates/rar-napi` (see
  [`crates/rar-napi/README.md`](crates/rar-napi/README.md)).

Behavior is validated against WinRAR/UnRAR; current status and next steps live
in [PLAN.md](PLAN.md), and the rules that must not be re-litigated in
[docs/PITFALLS.md](docs/PITFALLS.md).

## Install

```bash
cargo install rar-cli --locked   # rar, unrar, rar-sfx
npm install @yjdyamv/rar-rs     # Node.js native and WASI bindings
```

Prebuilt `rar`, `unrar` and `rar-sfx` for each released platform are attached to
its GitHub Release as `rar-rs-cli.<platform>.tar.gz`, beside the Node/WASI
artifacts.

## Build

To build from source, Rust 1.95 or newer (`rust-version` in `Cargo.toml`, quoted
from what the tree actually compiles with; the release build and the cross
targets use current stable). The floor is not cosmetic — `AtomicU32::try_update`
in the archive reader stabilized in 1.95 — and CI compiles it with exactly that
toolchain, so the number cannot rot.

```bash
cargo build --release --locked
# Binaries: target/release/rar, target/release/unrar, target/release/rar-sfx
```

On Windows the binding crate (`crates/rar-napi`) needs an **MSVC** target — Node
is MSVC-built, and `napi-build`'s `windows-gnu` path wants a `libnode.dll` that
no Node distribution ships — so a host whose rustup default is GNU should build
it as `cargo build -p rar-rs-napi --target x86_64-pc-windows-msvc`, or produce
the `.node` with `npx napi build --platform` (see
[docs/testing.md](docs/testing.md)).

## Quick start

### Command line

```bash
# Create an archive (-m0..-m5; -ma5 default, -ma7 forces RAR7)
rar a -m5 backup.rar src/ notes.txt

# List / extract
rar l backup.rar
unrar x --dest out/ backup.rar

# Delete a member without rebuilding
rar d backup.rar old.log

# Encrypt (file-level, or -hp for header encryption)
rar a -pSecret secret.rar docs/
```

Full command and switch reference: [docs/CLI.md](docs/CLI.md).

### Library

```rust
use rar_rs::{ArchiveReader, ArchiveWriter};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Create — `finish()` consumes the writer and commits the archive
    let mut writer = ArchiveWriter::create("backup.rar")?;
    writer.add_path("src/")?;
    writer.add_bytes("notes.txt", b"Some notes")?;
    writer.finish()?;

    // Extract
    let mut reader = ArchiveReader::open("backup.rar")?;
    reader.extract_all("/tmp/output/")?;

    // Read a single member
    let mut reader = ArchiveReader::open("backup.rar")?;
    let id = reader.unique_entry("notes.txt")?;
    let data = reader.read_entry(id)?;
    println!("{} bytes", data.len());
    Ok(())
}
```

Per-archive and per-run tuning follows the same shape:
`WriterOptions::thread_count` / `AppendOptions::thread_count` for writers,
`ExtractOptions::thread_count` (or `ReadOptions::thread_count` for verify/reads)
for one operation (all fall back to `set_compression_threads` /
`set_extraction_threads`), and per-call `with_cancel` / `with_progress` for one
run. For a whole command, create a `CancelToken` and pass it to `OpenOptions` /
`WriterOptions` / `AppendOptions` / `EditOptions` / `RecoveryOptions`; handles
no longer carry imperative `set_cancel_flag` or `set_progress_callback` setters.
`ExtractOptions` and the other operation options are private-field builders;
fixed value types such as `FilterOptions` and `MarkOfTheWeb` keep public fields
with `..Default::default()`.

Runnable examples (short and focused): `cargo run --example create_and_extract`
(create, list, read, extract), `cargo run --example edit_archive` (rename,
delete, comment), `cargo run --example encrypted_archive` (password-protected
archive), and `cargo run --example repair_archive` (recovery record and repair).
Developer benchmark/probe harnesses live under `crates/rar/benches/` and run
with `cargo bench --bench <name>`.

Module map and design invariants: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Documentation

Index: **[docs/README.md](docs/README.md)**. Reading order:

1. This file — build and quick start.
2. [docs/CLI.md](docs/CLI.md) — commands, switches and exit codes.
3. [docs/USAGE.md](docs/USAGE.md) — library recipes: creating/appending,
   reading, extracting, progress/cancellation, editing, recovery, codec.
4. [docs/MIGRATION.md](docs/MIGRATION.md) — old-to-new public API table.
5. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — module map and design notes.
6. [CONTEXT.md](CONTEXT.md) — domain vocabulary.
7. [PLAN.md](PLAN.md) — next steps and open issues.
8. [docs/PITFALLS.md](docs/PITFALLS.md) — long-lived rules; read before changing
   behavior.
9. [docs/rar4-creation-spec.md](docs/rar4-creation-spec.md) — RAR4 creation at
   byte level.

## Legal

Independent implementation for software conservancy and education, with
separately identified upstream portions. The `license` field (`Cargo.toml`
`[workspace.package]`, inherited by all three crates and mirrored in
`crates/rar-napi/package.json`) stays `BSD-2-Clause`: it states the project's
**own** contributions. Portions derived from other projects keep their own terms
instead of being folded into it — the `rars`-derived files are `Apache-2.0`, the
libarchive-derived ones BSD-2-Clause — so a redistributor has to satisfy both
sets. [NOTICE](NOTICE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)
record which files came from where; [`LICENSES/`](LICENSES/) holds the standard
texts. Full text: [LICENSE](LICENSE).

Markdown keeps to 80 columns where it can; conventions in
[docs/README.md](docs/README.md). `dprint` is a local convenience
(`npx dprint fmt`), not a CI gate.
