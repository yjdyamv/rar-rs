//! In-crate test helpers on the engine.
//!
//! These used to be `#[cfg(test)] pub fn` on `RarArchive` inside
//! `format/dispatch/read/read.rs` and `format/dispatch/write/mod.rs`. They
//! are engine-side test support — the public surface reads through
//! [`ArchiveReader`](crate::ArchiveReader) and writes through
//! [`ArchiveWriter`](crate::ArchiveWriter) — and the archive tests call
//! them as methods, so they stay methods here and delegate to the family
//! free functions.

use crate::error::{RarError, RarResult};

use crate::archive::RarArchive;

impl RarArchive {
    /// Write one RAR4 member from in-memory bytes. In-crate test helper for
    /// the RAR4 repack suites (attribute byte included).
    #[allow(clippy::too_many_arguments)]
    pub fn add_rar4_data(
        &mut self,
        name: String,
        data: Vec<u8>,
        level: u8,
        mtime: u32,
        mtime_ns: u32,
        comment: Option<Vec<u8>>,
        attr: Option<u32>,
    ) -> RarResult<()> {
        crate::format::rar4::write::add::add_rar4_data(
            self,
            name,
            data,
            level,
            mtime,
            mtime_ns,
            comment,
            // Callers pass DOS bits, so this helper models a Windows-authored
            // archive; the Unix shape (host 3 + the raw `st_mode`) is exercised
            // through the writer itself in `crates/rar/tests/rar4_attributes.rs`.
            attr.map(|value| crate::platform::Rar4Attributes { host_os: 2, value }),
            None,
            None,
        )
    }

    /// Read a member with explicit limits (see [`crate::ExtractOptions`]).
    /// In-crate test helper: the public surface reads through
    /// [`ArchiveReader`](crate::ArchiveReader).
    pub fn read_with_options(
        &mut self,
        name: &str,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<Vec<u8>> {
        let target_idx = self
            .entries
            .iter()
            .position(|e| e.name() == name)
            .ok_or_else(|| RarError::member_not_found(name.to_string()))?;
        let spec = crate::options::DecodeSpec::from_extract_options(&opts);
        crate::format::dispatch::read::lookup::read_entry_at(self, target_idx, &spec)
    }

    /// Test the integrity of every member (like `rar t`): each member is
    /// decoded and its CRC32/BLAKE2sp verified without writing anything.
    /// Returns `(checked, failed)`; a nonzero `failed` is still `Ok` so
    /// callers can report per-member failures. Directories are skipped.
    /// In-crate test helper: the public surface uses
    /// [`ArchiveReader::verify`](crate::ArchiveReader::verify).
    pub fn test(&mut self) -> RarResult<(usize, usize)> {
        let mut checked = 0usize;
        let mut failed = 0usize;
        for index in 0..self.entries.len() {
            self.check_cancel()?;
            if self.entries[index].is_dir() {
                continue;
            }
            checked += 1;
            if crate::format::dispatch::read::lookup::read_entry_at(
                self,
                index,
                &crate::options::DecodeSpec::default(),
            )
            .is_err()
            {
                failed += 1;
            }
        }
        Ok((checked, failed))
    }
}
