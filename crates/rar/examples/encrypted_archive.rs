//! Create a header-encrypted archive and read it back with a password.
//!
//! Run with `cargo run --example encrypted_archive`.

use rar_rs::{ArchiveReader, ArchiveWriter, EntryWriteOptions, Password, WriterOptions};

fn main() -> rar_rs::RarResult<()> {
    let dir = std::env::temp_dir().join("rar-rs-encrypted-archive");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;

    let archive = dir.join("secret.rar");
    let password = Password::from("demo-password");
    let options = WriterOptions::new()
        .password(&password)
        .encrypt_headers(true);
    let mut writer = ArchiveWriter::create_with(&archive, options)?;
    writer.add_bytes_with(
        "secret.txt",
        b"only for the right password\n",
        EntryWriteOptions::new(),
    )?;
    writer.finish()?;

    let mut reader = ArchiveReader::open_with_password(&archive, &password)?;
    let id = reader.unique_entry("secret.txt")?;
    println!(
        "secret.txt: {}",
        String::from_utf8_lossy(&reader.read_entry(id)?)
    );
    Ok(())
}
