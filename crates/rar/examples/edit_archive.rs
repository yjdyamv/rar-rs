//! Rename and delete members and update the archive comment in one atomic edit.
//!
//! Run with `cargo run --example edit_archive`.

use rar_rs::{ArchiveEditor, ArchiveReader, ArchiveWriter, EditPlan, EntryWriteOptions};

fn main() -> rar_rs::RarResult<()> {
    let dir = std::env::temp_dir().join("rar-rs-edit-archive");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;

    let archive = dir.join("example.rar");
    let mut writer = ArchiveWriter::create(&archive)?;
    let opts = EntryWriteOptions::new();
    writer.add_bytes_with("old-name.txt", b"keep this\n", opts)?;
    writer.add_bytes_with("remove-me.txt", b"delete this\n", opts)?;
    writer.finish()?;

    // `ArchiveEditor` addresses members by IDs from its current catalog. One
    // `EditPlan` applies every operation in a single rewrite, so re-resolve
    // names after applying it.
    let mut editor = ArchiveEditor::open(&archive)?;
    let rename = editor.unique_entry("old-name.txt")?;
    let delete = editor.unique_entry("remove-me.txt")?;
    let report = editor.apply(
        EditPlan::new()
            .rename(rename, "new-name.txt")
            .delete(delete)
            .set_comment(b"updated by the example\n"),
    )?;
    println!(
        "renamed {} member(s), deleted {} member(s)",
        report.renamed(),
        report.deleted()
    );
    drop(editor);

    let mut reader = ArchiveReader::open(&archive)?;
    println!("members:");
    for entry in reader.entries() {
        println!("  {}", entry.name());
    }
    println!(
        "comment: {}",
        String::from_utf8_lossy(&reader.comment()?.unwrap_or_default())
    );
    Ok(())
}
