//! Rebuild an archive that carries no recovery record.
//!
//! WinRAR's `rar r` does not give up when an archive has no `.rev` volumes and
//! no inline recovery record: it reconstructs a new archive from the members
//! it can still read. Decoded members must pass verification. Only a verbatim
//! RAR5 copy may also retain encrypted blocks without a working password.
//!
//! For a RAR5 source, a member that passes is then copied **verbatim**, block
//! and all, instead of being decoded, re-stored and re-headered: that is what
//! WinRAR does, and it is the difference between a rebuilt archive that keeps
//! the members' compression, timestamps and attributes and one that keeps none
//! of them. Legacy sources still re-store, deliberately (it makes a legacy
//! member carry the official `-m0` `unp_ver`), and so does a RAR5 rebuild that
//! cannot be verified.
//!
//! It lives in the `archive` layer (not `recovery`) because it orchestrates
//! the reader and writer roles, and `recovery` must not depend on `archive`.

mod verbatim;

use std::path::Path;

use super::facade::open_options::{OpenOptions, SalvageOptions};
use super::{
    ArchiveReader, ArchiveWriter, CompressionLevel, EntryId, EntryWriteOptions, WriterOptions,
};
use crate::error::{ErrorCode, RarError, RarResult};
use crate::options::{CancelToken, ReadOptions};
use crate::recovery::RecoveryOptions;
use crate::version::ArchiveVersion;

/// What a reconstruct run recovered and dropped.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ReconstructReport {
    recovered: Vec<String>,
    dropped: Vec<String>,
    damaged: bool,
    legacy: bool,
}

impl ReconstructReport {
    /// Names kept in archive order, including encrypted RAR5 blocks that
    /// were copied verbatim without a working password.
    pub fn recovered(&self) -> &[String] {
        &self.recovered
    }

    /// Names of the members that failed to decode or verify.
    pub fn dropped(&self) -> &[String] {
        &self.dropped
    }

    /// Number of recovered members.
    pub fn recovered_count(&self) -> usize {
        self.recovered.len()
    }

    /// Number of dropped members.
    pub fn dropped_count(&self) -> usize {
        self.dropped.len()
    }

    /// Whether the run recovered every catalogued, intact-header member with
    /// no scan damage: the rebuilt archive carries everything that could have
    /// been kept.
    pub fn is_ok(&self) -> bool {
        self.dropped.is_empty() && !self.damaged
    }

    /// Whether the run recovered or dropped nothing.
    pub fn is_empty(&self) -> bool {
        self.recovered.is_empty() && self.dropped.is_empty()
    }

    /// Whether the scan had to resync past a corrupt header, losing members
    /// that never reached the catalog. `dropped` cannot name those.
    pub fn skipped_damage(&self) -> bool {
        self.damaged
    }

    /// Whether the source was a legacy (RAR 1.5–4.x) archive, whose rebuilt
    /// container is RAR4.
    pub fn legacy(&self) -> bool {
        self.legacy
    }
}

/// Rebuild `src` into a separate `dst`, like WinRAR's `rar r` when no
/// recovery record is present. A tolerant scan may recover members around
/// damaged headers. The source and destination must be distinct paths.
///
/// Where possible, RAR5 file blocks are copied verbatim, retaining compression
/// and metadata. Encrypted blocks may be kept without a working password;
/// their contents cannot be verified in that case. The fallback preserves
/// directory entries and stores decodable files uncompressed without their
/// original attributes or timestamps, in RAR4 (legacy sources) or RAR5.
/// It returns an unsupported-format error rather than writing encrypted
/// headers or members in plaintext. A whole member may be held in memory.
pub fn reconstruct_archive(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
) -> RarResult<ReconstructReport> {
    reconstruct_archive_with(src, dst, RecoveryOptions::new())
}

/// [`reconstruct_archive`] with a password, cancellation and progress
/// reporting through [`RecoveryOptions`].
pub fn reconstruct_archive_with(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    options: RecoveryOptions,
) -> RarResult<ReconstructReport> {
    reconstruct_archive_impl(src.as_ref(), dst.as_ref(), &options)
}

fn check_cancel(cancel: Option<&CancelToken>) -> RarResult<()> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        Err(RarError::Cancelled)
    } else {
        Ok(())
    }
}

/// A catalog snapshot is shared by both strategies. Names are not identities:
/// even two adjacent, identically named files can have different damage.
struct Member {
    id: EntryId,
    name: String,
    encrypted: bool,
    is_dir: bool,
    end: u64,
}

struct Reconstruction<'a> {
    src: &'a Path,
    dst: &'a Path,
    options: &'a RecoveryOptions,
    cancel: Option<CancelToken>,
    read: ReadOptions,
    version: ArchiveVersion,
    members: Vec<Member>,
    damaged: bool,
}

/// Only a verbatim copy can keep a locked member without decoding it.
enum Payload {
    Directory,
    Decoded(Vec<u8>),
    Locked,
}

fn reconstruct_archive_impl(
    src: &Path,
    dst: &Path,
    options: &RecoveryOptions,
) -> RarResult<ReconstructReport> {
    let cancel = options.cancel_token();
    check_cancel(cancel.as_ref())?;
    if src == dst || (dst.try_exists()? && src.canonicalize()? == dst.canonicalize()?) {
        return Err(RarError::invalid_option(
            "reconstruction requires a separate destination",
        ));
    }
    let mut reader = open_source(src, options)?;
    let mut read = ReadOptions::new().unlimited_unpacked_bytes();
    if let Some(token) = cancel.clone() {
        read = read.with_cancel(token);
    }
    let mut version = ArchiveVersion::V50;
    let mut members = Vec::new();
    let mut end = 0u64;
    for entry in reader.entries() {
        if entry.version().is_rar13_to40() {
            version = ArchiveVersion::V29;
        }
        // Never bake an untrusted name from a damaged header into the output.
        if !entry.damaged() {
            if !entry.is_dir() {
                end = end.saturating_add(entry.unpacked_size());
            }
            members.push(Member {
                id: entry.id(),
                name: entry.name().to_owned(),
                encrypted: entry.is_encrypted(),
                is_dir: entry.is_dir(),
                end,
            });
        }
    }
    let run = Reconstruction {
        src,
        dst,
        options,
        cancel,
        read,
        version,
        members,
        damaged: reader.salvage_damaged(),
    };
    let mut callback = options.progress_callback();
    let total = run.members.last().map_or(0, |member| member.end);
    let mut reported = None;
    let mut progress = |done| {
        if reported.is_none_or(|previous| done > previous) {
            callback(done, total);
            reported = Some(done);
        }
    };
    if version.is_rar50_plus()
        && !reader.headers_encrypted()
        && !reader.is_volume_set()
        && let Some(report) = run.try_verbatim(&mut reader, &mut progress)?
    {
        return Ok(report);
    }
    run.store(&mut reader, &mut progress)
}

fn open_options(options: &RecoveryOptions) -> OpenOptions {
    let mut open = OpenOptions::new();
    if let Some(password) = options.password_str() {
        open = open.password(password);
    }
    if let Some(cancel) = options.cancel_token() {
        open = open.with_cancel(cancel);
    }
    open
}

fn open_source(src: &Path, options: &RecoveryOptions) -> RarResult<ArchiveReader> {
    let strict = match ArchiveReader::open_with(src, open_options(options)) {
        Ok(reader) => return Ok(reader),
        Err(error) if error.code() == ErrorCode::Cancelled => return Err(error),
        Err(error) => error,
    };
    // Retry tolerantly for damaged headers. Preserve the strict diagnostic
    // if the family cannot salvage this source, but never hide cancellation.
    let mut salvage = SalvageOptions::new();
    if let Some(password) = options.password_str() {
        salvage = salvage.password(password);
    }
    if let Some(cancel) = options.cancel_token() {
        salvage = salvage.with_cancel(cancel);
    }
    ArchiveReader::open_salvage_with(src, salvage).map_err(|error| {
        if error.code() == ErrorCode::Cancelled {
            error
        } else {
            strict
        }
    })
}

impl Reconstruction<'_> {
    fn check_cancel(&self) -> RarResult<()> {
        check_cancel(self.cancel.as_ref())
    }

    /// The sole source-decoding loop. A strategy accepts a decoded or locked
    /// member, or declines it. Output errors always abort the entire transaction.
    fn recover(
        &self,
        reader: &mut ArchiveReader,
        progress: &mut impl FnMut(u64),
        mut accept: impl FnMut(usize, &Member, Payload) -> RarResult<bool>,
    ) -> RarResult<ReconstructReport> {
        let mut report = ReconstructReport {
            damaged: self.damaged,
            legacy: self.version == ArchiveVersion::V29,
            ..Default::default()
        };
        for (index, member) in self.members.iter().enumerate() {
            self.check_cancel()?;
            let kept = if member.is_dir {
                accept(index, member, Payload::Directory)?
            } else {
                match reader.read_entry_with(member.id, self.read.clone()) {
                    Ok(data) => accept(index, member, Payload::Decoded(data))?,
                    Err(RarError::Encrypted(_) | RarError::WrongPassword) if member.encrypted => {
                        accept(index, member, Payload::Locked)?
                    }
                    Err(error) if error.code() == ErrorCode::Cancelled => return Err(error),
                    Err(_) => false,
                }
            };
            if kept {
                report.recovered.push(member.name.clone());
            } else {
                report.dropped.push(member.name.clone());
            }
            if !member.is_dir {
                progress(member.end);
            }
        }
        self.check_cancel()?;
        Ok(report)
    }

    fn store(
        &self,
        reader: &mut ArchiveReader,
        progress: &mut impl FnMut(u64),
    ) -> RarResult<ReconstructReport> {
        // STORE cannot preserve encrypted headers or payloads. Refuse before
        // creating even a staged plaintext archive, including after a failed copy.
        if reader.headers_encrypted() || self.members.iter().any(|member| member.encrypted) {
            return Err(RarError::unsupported(
                "STORE reconstruction cannot preserve archive encryption",
            ));
        }
        let mut options = WriterOptions::default()
            .compression(self.version)
            .ignore_attributes(true);
        if let Some(cancel) = self.cancel.clone() {
            options = options.with_cancel(cancel);
        }
        let mut writer =
            ArchiveWriter::create_with(self.dst, options).map_err(|error| match error {
                RarError::Io(io) => RarError::io_context_with("create", self.dst, io),
                other => other,
            })?;
        let store = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
        // The directory writer needs a real metadata source. Use a known
        // directory with default attributes, never a path from the catalog.
        let parent = crate::fs::atomic::parent_dir(self.dst);
        let report = self.recover(reader, progress, |_, member, payload| {
            match payload {
                Payload::Directory => writer.add_directory_as(&parent, &member.name)?,
                Payload::Decoded(data) => writer.add_bytes_with(&member.name, &data, store)?,
                Payload::Locked => return Ok(false),
            }
            Ok(true)
        })?;
        // ArchiveWriter aborts on drop; finish is the only commit point.
        writer.finish()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rebuild copies the intact members' blocks instead of decoding and
    /// re-storing them, so the result keeps the members' compression: an
    /// archive whose packed form is far smaller than its members comes back at
    /// roughly its own size, not at the members' unpacked total.
    #[test]
    fn rebuild_keeps_the_members_compression() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.rar");
        let dst = dir.path().join("rebuilt.rar");
        let data: Vec<u8> = b"the quick brown fox jumps over the lazy dog\n".repeat(20_000);
        {
            let mut writer = ArchiveWriter::create(&src).unwrap();
            writer
                .add_bytes_with("text.txt", &data, EntryWriteOptions::new())
                .unwrap();
            writer.finish().unwrap();
        }
        let packed = std::fs::metadata(&src).unwrap().len();
        assert!(packed < data.len() as u64 / 4, "the fixture must compress");

        let report = reconstruct_archive(&src, &dst).unwrap();
        assert_eq!(report.recovered(), ["text.txt"]);
        assert!(report.dropped().is_empty());

        let rebuilt = std::fs::metadata(&dst).unwrap().len();
        assert!(
            rebuilt < data.len() as u64 / 4,
            "the rebuild re-stored the member: {rebuilt} bytes for {} unpacked",
            data.len()
        );

        let mut reader = ArchiveReader::open(&dst).unwrap();
        let id = reader.unique_entry("text.txt").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), data);
    }
}
