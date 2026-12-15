//! Protect a RAR4 archive with a recovery record, damage one byte, and repair it.
//!
//! Run with `cargo run --example repair_archive`.

use rar_rs::{
    ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions, WriterOptions,
    repair_legacy_archive_path,
};

fn main() -> rar_rs::RarResult<()> {
    let dir = std::env::temp_dir().join("rar-rs-repair-archive");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;

    // RAR4 includes a recovery record when `recovery_percent` is set. It can
    // rebuild damaged 512-byte sectors without recompressing the archive.
    let archive = dir.join("protected.rar");
    let options = WriterOptions::new()
        .compression(ArchiveVersion::V29)
        .recovery_percent(15);
    let payload: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let mut writer = ArchiveWriter::create_with(&archive, options)?;
    writer.add_bytes(
        "report.txt",
        &payload,
        EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
    )?;
    writer.finish()?;

    // Corrupt one byte in the stored payload to demonstrate recovery. This is
    // only for the example; real callers pass an archive damaged on disk.
    let damaged = dir.join("damaged.rar");
    let mut bytes = std::fs::read(&archive)?;
    bytes[256] ^= 0xff;
    std::fs::write(&damaged, &bytes)?;

    let repaired = dir.join("repaired.rar");
    let report = repair_legacy_archive_path(&damaged, &repaired)?;
    println!(
        "repaired: {}, damaged sectors: {}",
        report.repaired,
        report.sectors.len()
    );
    println!("output: {}", repaired.display());
    Ok(())
}
