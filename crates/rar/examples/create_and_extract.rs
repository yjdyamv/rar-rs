//! Create a RAR archive, list its members, read one member, and extract all.
//!
//! Run with `cargo run --example create_and_extract`.

use rar_rs::{ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions};

fn main() -> rar_rs::RarResult<()> {
    let dir = std::env::temp_dir().join("rar-rs-create-and-extract");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;

    // Create an archive from a file on disk and from in-memory bytes.
    let source = dir.join("hello.txt");
    std::fs::write(&source, b"hello from rar-rs\n")?;
    let archive = dir.join("example.rar");
    let mut writer = ArchiveWriter::create(&archive)?;
    writer.add_path_as_with(
        &source,
        "hello.txt",
        EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
    )?;
    writer.add_bytes_with(
        "notes.txt",
        b"bonus member\n",
        EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
    )?;
    let report = writer.finish()?;
    println!("created {}", report.primary_path().display());

    // List members and read one by name. `unique_entry` fails if the name is
    // missing or matches more than one member.
    let mut reader = ArchiveReader::open(&archive)?;
    println!("members:");
    for entry in reader.entries() {
        println!(
            "  {} ({} bytes, {} packed, {})",
            entry.name(),
            entry.unpacked_size(),
            entry.packed_size(),
            entry.method_name()
        );
    }
    let id = reader.unique_entry("hello.txt")?;
    let data = reader.read_entry(id)?;
    println!("hello.txt: {}", String::from_utf8_lossy(&data));

    // Extract the whole archive into a destination directory.
    let output = dir.join("output");
    let extracted = reader.extract_all(&output)?;
    println!(
        "extracted {} file(s) to {}",
        extracted.written_count(),
        output.display()
    );
    Ok(())
}
