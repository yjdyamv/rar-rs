//! Typed, read-only archive API built on top of the internal `RarArchive`
//! engine.
//!
//! [`ArchiveReader`] exposes only listing, reading, verification-adjacent and
//! extraction operations, so creation and mutation cannot be reached through
//! this role; use [`ArchiveWriter`](crate::ArchiveWriter) for creation/append
//! and [`ArchiveEditor`](crate::ArchiveEditor) for edits.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::entries::{Entries, Entry, EntryId, EntryMatches};
use super::info::ArchiveInfo;
use super::open_options::{OpenOptions, RecoveryRecord, SalvageOptions};
use super::operation::OperationTarget;
use crate::archive::references::{References, is_payload_reference};
use crate::archive::{ExtractionReport, RarArchive};
use crate::error::{RarError, RarResult};
use crate::options::{
    DecodeSpec, ExtractOptions, ReadOptions, UnpackedLimitPhase, UnpackedSizeBudget,
};

/// Ownership evidence for the paths seen at open and during one recovery check.
///
/// This is not an integrity or completeness check. Discovery can stop at a gap,
/// and a scan need not have seen the last volume. Even an empty candidate list
/// and no diagnostics do not establish that every volume is present. Paths may
/// change after the snapshot was taken.
#[derive(Debug)]
#[non_exhaustive]
pub struct VolumeOwnershipReport {
    pub(in crate::archive) confirmed: Vec<PathBuf>,
    pub(in crate::archive) data_len: usize,
    pub(in crate::archive) unconfirmed_data: Vec<PathBuf>,
    pub(in crate::archive) unconfirmed_recovery: Vec<PathBuf>,
    pub(in crate::archive) recovery_check_attempted: bool,
    pub(in crate::archive) diagnostics: Vec<RarError>,
}

impl VolumeOwnershipReport {
    /// The same conservative projection as [`ArchiveReader::confirmed_volume_paths`],
    /// without another filesystem scan. Data paths precede recovery paths.
    pub fn confirmed_paths(&self) -> &[PathBuf] {
        &self.confirmed
    }

    /// The opened primary and the data prefix linked by scanned headers.
    /// Empty if the requested path was in an unconfirmed suffix.
    pub fn confirmed_data_paths(&self) -> &[PathBuf] {
        &self.confirmed[..self.data_len]
    }

    /// Recovery files matched to the data prefix by checksums or parity.
    pub fn confirmed_recovery_paths(&self) -> &[PathBuf] {
        &self.confirmed[self.data_len..]
    }

    /// Data paths discovered at open but not attributable to the requested archive.
    pub fn unconfirmed_data_paths(&self) -> &[PathBuf] {
        &self.unconfirmed_data
    }

    /// Recovery candidates encountered but not confirmed, including skipped,
    /// ambiguous and unreadable files. These paths may belong to another set.
    pub fn unconfirmed_recovery_paths(&self) -> &[PathBuf] {
        &self.unconfirmed_recovery
    }

    /// Whether recovery discovery was attempted, not whether it succeeded.
    /// Standalone files, unlinked sets and RAR 1.3/1.4 skip this step.
    pub const fn recovery_check_attempted(&self) -> bool {
        self.recovery_check_attempted
    }

    /// Errors encountered while checking recovery files. A candidate that
    /// simply did not match need not have an associated error.
    pub fn diagnostics(&self) -> &[RarError] {
        &self.diagnostics
    }
}

/// One member that failed archive verification.
#[derive(Debug)]
#[non_exhaustive]
pub struct VerificationFailure {
    entry_id: EntryId,
    error: RarError,
}

impl VerificationFailure {
    /// Return the identity of the member that failed verification.
    pub const fn entry_id(&self) -> EntryId {
        self.entry_id
    }

    /// Return the verification error for this member.
    pub const fn error(&self) -> &RarError {
        &self.error
    }

    /// Consume the failure and return its error.
    pub fn into_error(self) -> RarError {
        self.error
    }
}

/// Result of verifying every non-directory member in an archive.
#[derive(Debug)]
#[non_exhaustive]
pub struct VerificationReport {
    checked: usize,
    failures: Vec<VerificationFailure>,
}

impl VerificationReport {
    /// Number of non-directory members checked.
    pub const fn checked(&self) -> usize {
        self.checked
    }

    /// Number of members that passed verification.
    pub fn passed(&self) -> usize {
        self.checked - self.failures.len()
    }

    /// Number of members that failed verification.
    pub fn failed(&self) -> usize {
        self.failures.len()
    }

    /// Whether every checked member passed verification.
    pub fn is_ok(&self) -> bool {
        self.failures.is_empty()
    }

    /// Return per-member failures in archive order.
    pub fn failures(&self) -> &[VerificationFailure] {
        &self.failures
    }

    /// Consume the report and return its per-member failures.
    pub fn into_failures(self) -> Vec<VerificationFailure> {
        self.failures
    }
}

/// A requested slot starts empty; verification failures and metadata-only
/// references must never be mistaken for the digest of an empty file.
type DigestSlots = std::collections::HashMap<EntryId, Option<[u8; 32]>>;

/// Verify `ids` on the pool.
///
/// `None` means the archive is ineligible (solid chain, progress callbacks, or
/// a set below the parallel threshold); the caller's serial loop handles those
/// unchanged, including the cancellation behaviour. Only `parallel` builds have
/// a pool, so this fn does not exist otherwise.
#[cfg(feature = "parallel")]
fn verify_parallel(
    reader: &mut ArchiveReader,
    ids: &[EntryId],
    spec: &DecodeSpec,
    digests: &mut DigestSlots,
) -> RarResult<Option<VerificationReport>> {
    let mut failures = Vec::new();
    let resolved: Option<Vec<usize>> = ids.iter().map(|id| reader.resolve_id(*id).ok()).collect();
    let Some(indices) = resolved else {
        return Ok(None);
    };
    if indices
        .iter()
        .any(|&i| is_payload_reference(&reader.archive.entries[i]))
    {
        return Ok(None);
    }
    let requested: Vec<_> = ids.iter().map(|id| digests.contains_key(id)).collect();
    let Some(results) = reader
        .archive
        .verify_members_parallel(&indices, spec, &requested)?
    else {
        return Ok(None);
    };
    if results.len() != ids.len() {
        return Err(RarError::invalid_state("incomplete parallel verification"));
    }
    for (slot, (idx, result)) in results.into_iter().enumerate() {
        if indices[slot] != idx {
            return Err(RarError::invalid_state(
                "parallel verification order changed",
            ));
        }
        let id = ids[slot];
        match result {
            Ok(Some(digest)) => {
                digests.insert(id, Some(digest));
            }
            Ok(None) => {}
            Err(error) => {
                if matches!(error, RarError::Cancelled) || error.memory_usage_limit().is_some() {
                    return Err(error);
                }
                failures.push(VerificationFailure {
                    entry_id: id,
                    error,
                });
            }
        }
    }
    Ok(Some(VerificationReport {
        checked: ids.len(),
        failures,
    }))
}

/// Read-only archive role with duplicate-safe member identities.
///
/// This type wraps the existing `RarArchive` implementation but deliberately
/// exposes no creation, append, rewrite or locking operations. IDs embed both
/// the catalog generation and the member's packed-payload position, so a
/// catalog rebuild that only reorders entries (a quick-open rescan before
/// extraction) still resolves every issued ID to the member it names; only
/// IDs from another catalog — or for members the rebuilt catalog no longer
/// contains — fail as [`RarError::StaleEntryId`].
pub struct ArchiveReader {
    pub(in crate::archive) archive: RarArchive,
}

impl std::fmt::Debug for ArchiveReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveReader")
            .field("path", &self.archive.path)
            .field("entries", &self.archive.entries.len())
            .finish_non_exhaustive()
    }
}

impl ArchiveReader {
    /// Open an archive with a full scan and no password.
    pub fn open(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::open_with(path, OpenOptions::default())
    }

    /// Whether the archive is locked (`rar k`), including a RAR4/RAR5 volume
    /// set whose first volume carries the lock flag.
    pub fn is_locked(&mut self) -> RarResult<bool> {
        self.archive.is_locked()
    }

    /// Open an archive using explicit password and catalog scan options.
    pub fn open_with(path: impl AsRef<Path>, options: OpenOptions) -> RarResult<Self> {
        let OpenOptions {
            password,
            scan_strategy,
            max_kdf_strength,
            cancel,
        } = options;
        let archive = RarArchive::open_capped(
            path,
            password.as_deref(),
            scan_strategy,
            max_kdf_strength.unwrap_or(crate::MAX_KDF_STRENGTH),
            cancel,
        )?;
        Ok(Self { archive })
    }

    /// Open an archive with a password, a shortcut for
    /// [`ArchiveReader::open_with`] with only a password set. Accepts `&str`,
    /// `String` or [`Password`](crate::Password).
    ///
    /// An empty password opens the archive as if none were supplied, matching
    /// [`ArchiveEditor::open_with_password`](crate::ArchiveEditor::open_with_password).
    pub fn open_with_password(
        path: impl AsRef<Path>,
        password: impl Into<crate::Password>,
    ) -> RarResult<Self> {
        // `OpenOptions::password` treats an empty password as no password,
        // matching `open`.
        Self::open_with(path, OpenOptions::new().password(password))
    }

    /// Open a damaged archive without a password, tolerating corrupt
    /// plaintext block headers.
    ///
    /// The RAR5 and RAR4 scans resync past a header whose CRC does not match
    /// and keep the members that still parse, which is what WinRAR does for
    /// every read command: it prints `Corrupt header is found` and lists or
    /// extracts the members around the damage (exit 3). RAR 1.3/1.4 has no
    /// tolerant header walk; its salvage scan still publishes split-member
    /// fragments at a missing-volume boundary (used to list a volume suffix),
    /// while corrupt headers and header-encrypted archives fail exactly like
    /// [`ArchiveReader::open`]. [`ArchiveReader::salvage_damaged`] reports
    /// whether the scan actually had to resync, so a caller can decide between
    /// a warning and a clean result.
    pub fn open_salvage(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::open_salvage_with(path, SalvageOptions::new())
    }

    /// Open a damaged archive with a password, a shortcut for
    /// [`ArchiveReader::open_salvage_with`] with only a password set.
    ///
    /// An empty password opens the archive as if none were supplied, matching
    /// [`ArchiveReader::open_with_password`].
    pub fn open_salvage_with_password(
        path: impl AsRef<Path>,
        password: impl Into<crate::Password>,
    ) -> RarResult<Self> {
        // An empty password is no password (`SalvageOptions::password`).
        Self::open_salvage_with(path, SalvageOptions::new().password(password))
    }

    /// [`ArchiveReader::open_salvage`] with [`SalvageOptions`].
    ///
    /// Salvage always rescans the full block stream; the
    /// [`SalvageOptions::max_kdf_strength`] ceiling applies before the first
    /// header is decrypted, like [`ArchiveReader::open_with`].
    pub fn open_salvage_with(path: impl AsRef<Path>, options: SalvageOptions) -> RarResult<Self> {
        Ok(Self {
            archive: RarArchive::open_salvage_with(
                path,
                options.password.as_deref(),
                options.max_kdf_strength,
                options.cancel,
            )?,
        })
    }

    /// Effective archive version, not a physical format identifier or a
    /// guarantee that this version is writable. Use [`Self::family`] for
    /// the container and [`crate::EntryMetadata::version`] for individual entries.
    /// RAR 1.3/1.4 reports `V14`; RAR 1.5–4.x uses member versions and the
    /// end header. `V50` and `V70` share the same RAR5 container.
    pub fn container_version(&self) -> crate::version::ArchiveVersion {
        self.archive.container_version()
    }

    /// Original archive name and creation time saved by `-ams`, if the
    /// archive carries the main-header metadata record.
    pub fn archive_origin(&mut self) -> RarResult<Option<super::ArchiveOrigin>> {
        self.archive.archive_origin()
    }

    /// Cheap scan snapshot of this archive; reading it performs no I/O.
    pub fn info(&self) -> ArchiveInfo {
        self.archive.info()
    }

    /// Path the archive was opened from.
    pub fn path(&self) -> &Path {
        &self.archive.path
    }

    /// Iterate over all entries in archive order.
    pub fn entries(&self) -> Entries<'_> {
        Entries::new(self.archive.catalog_token(), &self.archive.entries)
    }

    /// NTFS alternate data streams (`-os`) attached to members, in archive
    /// order. Metadata only — the payload is not decoded, so this is safe to
    /// call for a listing (and works with a wrong password, like WinRAR's
    /// technical listing of a locked archive).
    pub fn streams(&self) -> Vec<crate::StreamInfo> {
        self.archive
            .read_ctx()
            .streams
            .iter()
            .map(|stream| crate::StreamInfo {
                owner_index: stream.owner_index,
                name: stream.name.clone(),
                compressed_size: stream.data_size,
                unpacked_size: stream.unpacked_size,
                method: stream.method,
                dict_size_log: stream.dict_size_log,
                crc32: stream.crc32,
            })
            .collect()
    }

    /// Whether the main header declares a volume set.
    ///
    /// Unlike the discovered volume list this does not depend on which parts
    /// are on disk: a set with a missing volume still answers `true`,
    /// which is what the listing's `Details: …, volume` label and the
    /// totals row's `volume N` cell need (WinRAR keeps both for a set it
    /// cannot read whole).
    pub fn is_volume_set(&self) -> bool {
        self.archive.read_ctx().volume_set
    }

    /// The opened primary file and its confirmed data and recovery volumes.
    /// Unlike name-based discovery this stops at the end of the scanned set.
    /// This may read all volumes to verify parity; unreadable or ambiguous
    /// recovery files are omitted. The returned paths are a snapshot only.
    pub fn confirmed_volume_paths(&self) -> Vec<PathBuf> {
        self.volume_ownership_report().confirmed
    }

    /// Report confirmed paths, unconfirmed candidates and recovery diagnostics.
    /// Uses the existing data scan and may read all volumes to check recovery
    /// files. Use the report's accessors to reuse the result without more I/O.
    pub fn volume_ownership_report(&self) -> VolumeOwnershipReport {
        self.archive.volume_ownership_report()
    }

    /// Whether a legacy volume set used the newer `.partN.rar` numbering
    /// (`MHD_NEWNUMBERING`); display-only.
    pub fn is_new_numbering(&self) -> bool {
        self.archive.read_ctx().legacy.new_numbering
    }

    /// The container family the archive belongs to.
    ///
    /// Read commands need this to word their damage report: the RAR5 walk
    /// prints `Corrupt header is found` before the per-member line, legacy
    /// containers print only the per-member line. A catalog of damaged
    /// headers is not a reliable way to tell them apart, so ask the reader.
    pub fn family(&self) -> crate::detect::ArchiveFamily {
        self.archive.family
    }

    /// Whether the catalog came from a salvage scan
    /// ([`ArchiveReader::open_salvage`]) that had to resync past a corrupt
    /// block.
    ///
    /// A resync skips whatever it could not read, so this is the flag a
    /// caller checks to warn that part of the archive was unreadable. A
    /// corrupt *file* header is not the same thing: the walk keeps it as a
    /// damaged entry (see [`crate::EntryMetadata::damaged`]) so the member stays
    /// listable and, when its data survived, readable.
    pub fn salvage_damaged(&self) -> bool {
        self.archive.read_ctx().salvage_damaged
    }

    /// Whether the last full scan ended before the end-of-archive block, so
    /// [`ArchiveReader::entries`] holds only the members declared before the
    /// cut. WinRAR prints `Unexpected end of archive` for such an archive on
    /// `l` and exits 1 (warning), the same shape as a truncated service block.
    pub fn catalog_truncated(&self) -> bool {
        self.archive.read_ctx().catalog_truncated
    }

    /// Whether the main archive header failed its CRC (WinRAR still lists and
    /// extracts the members but exits 3).
    pub fn main_header_damaged(&self) -> bool {
        self.archive.read_ctx().main_header_damaged
    }

    /// True when the end-of-archive block's CRC failed while its body still
    /// parsed. Commands report it like any other damaged header.
    pub fn end_header_damaged(&self) -> bool {
        self.archive.read_ctx().end_header_damaged
    }

    /// True when a legacy archive ended with an incomplete block header
    /// after the last complete block (WinRAR's `Corrupt header is found`).
    pub fn trailing_header_damaged(&self) -> bool {
        self.archive.read_ctx().trailing_header_damaged
    }

    /// Name of the service block the file ends inside, if the scan stopped
    /// mid-record. WinRAR reports `Truncated at the service block: <name>`
    /// and treats such an archive as damaged even with every member intact.
    pub fn truncated_service(&self) -> Option<&str> {
        self.archive.read_ctx().truncated_service.as_deref()
    }

    /// Whether any catalogued member came from a header whose checksum
    /// failed ([`crate::EntryMetadata::damaged`]).
    ///
    /// This is WinRAR's `Corrupt header is found` condition: the members are
    /// all there, but at least one header had to be trusted anyway, so a read
    /// command reports the damage and exits 3.
    pub fn any_damaged(&self) -> bool {
        self.archive.any_member_damaged()
    }

    /// Whether the RAR5 main header declares a quick-open record.
    ///
    /// This is a property of the archive, not of how it was opened: the
    /// default [`ScanStrategy::Full`](crate::ScanStrategy::Full) never reads the record, but still
    /// reports its presence here. RAR4 archives, header-encrypted archives
    /// and archives written without quick-open information return `false`.
    /// A corrupt record still counts as declared; opening with
    /// [`ScanStrategy::PreferQuickOpen`](crate::ScanStrategy::PreferQuickOpen) falls back to a full scan in that
    /// case.
    pub fn has_quick_open(&self) -> bool {
        self.archive.read_ctx().quick_open_present
    }

    /// Whether the archive is solid: the main header carries the
    /// archive-level solid flag (legacy `MHD_SOLID`) and/or a member
    /// continues a solid chain (`FHD_SOLID`/`LHD_SOLID`).
    pub fn is_solid(&self) -> bool {
        self.archive.archive_solid
            || self
                .archive
                .entries
                .iter()
                .any(|entry| entry.header.comp_solid)
    }

    /// Resolve an entry ID to metadata.
    ///
    /// Returns [`RarError::StaleEntryId`] when the ID came from another
    /// reader or no longer identifies an entry in this catalog.
    pub fn entry(&self, id: EntryId) -> RarResult<Entry<'_>> {
        let index = self.resolve_id(id)?;
        Ok(Entry {
            id,
            entry: &self.archive.entries[index],
        })
    }

    /// Iterate over every entry with the exact stored `name`.
    pub fn entries_named<'reader, 'query>(
        &'reader self,
        name: &'query str,
    ) -> EntryMatches<'reader, 'query> {
        EntryMatches::new(self.archive.catalog_token(), name, &self.archive.entries)
    }

    /// Resolve exactly one entry with the stored `name`.
    ///
    /// Missing names return [`RarError::MemberNotFound`]; duplicate names
    /// return [`RarError::AmbiguousMember`] with the number of matches.
    pub fn unique_entry(&self, name: &str) -> RarResult<EntryId> {
        self.entries_named(name).unique()
    }

    /// Read one member into memory with the safe default limits.
    pub fn read_entry(&mut self, id: EntryId) -> RarResult<Vec<u8>> {
        self.read_entry_with(id, ReadOptions::default())
    }

    /// Read one member into memory with explicit read options.
    pub fn read_entry_with(&mut self, id: EntryId, options: ReadOptions) -> RarResult<Vec<u8>> {
        self.with_read_operation(options, |reader, spec| {
            let index = reader.resolve_id(id)?;
            reader.archive.read_entry_at(index, spec)
        })
    }

    /// Stream one member into `writer` with the safe default limits.
    pub fn copy_entry_to(&mut self, id: EntryId, writer: &mut dyn Write) -> RarResult<u64> {
        self.copy_entry_to_with(id, writer, ReadOptions::default())
    }

    /// Stream one member into `writer` with explicit read options.
    pub fn copy_entry_to_with(
        &mut self,
        id: EntryId,
        writer: &mut dyn Write,
        options: ReadOptions,
    ) -> RarResult<u64> {
        self.with_read_operation(options, |reader, spec| {
            let index = reader.resolve_id(id)?;
            reader.archive.copy_entry_to_index(index, writer, spec)
        })
    }

    /// Extract one member into the `destination` directory, returning the
    /// path written, with safe default options.
    pub fn extract_entry(
        &mut self,
        id: EntryId,
        destination: impl AsRef<Path>,
    ) -> RarResult<PathBuf> {
        self.extract_entry_with(id, destination, ExtractOptions::default())
    }

    /// Extract one member into the `destination` directory, returning the
    /// path written, with explicit options.
    pub fn extract_entry_with(
        &mut self,
        id: EntryId,
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<PathBuf> {
        self.with_extract_operation(options, |reader, options| {
            let index = reader.resolve_id(id)?;
            reader.archive.extract_entry_at(index, destination, options)
        })
    }

    /// Verify every non-directory member with safe default limits.
    ///
    /// Member-specific errors are retained in the returned report so callers
    /// can identify duplicate-name failures by ID. Cancellation aborts the
    /// operation immediately instead of being recorded as a member failure.
    pub fn verify(&mut self) -> RarResult<VerificationReport> {
        self.verify_with(ReadOptions::default())
    }

    /// Verify every non-directory member using explicit read options.
    pub fn verify_with(&mut self, options: ReadOptions) -> RarResult<VerificationReport> {
        self.verify_with_digests(options, &mut DigestSlots::new())
    }

    pub(crate) fn verify_with_digests(
        &mut self,
        options: ReadOptions,
        digests: &mut DigestSlots,
    ) -> RarResult<VerificationReport> {
        for slot in digests.values_mut() {
            *slot = None;
        }
        self.with_read_operation(options, |reader, spec| {
            reader.verify_selection(None, spec, digests)
        })
    }

    /// Verify only the listed member IDs with safe default limits.
    ///
    /// A hard link or file copy must resolve to an earlier regular member in
    /// the full catalog. Verifying the reference checks that relationship;
    /// include the target ID to verify its data as well.
    pub fn verify_ids(&mut self, ids: &[EntryId]) -> RarResult<VerificationReport> {
        self.verify_ids_with(ids, ReadOptions::default())
    }

    /// Verify only the listed member IDs (used by filtered `t` runs).
    pub fn verify_ids_with(
        &mut self,
        ids: &[EntryId],
        options: ReadOptions,
    ) -> RarResult<VerificationReport> {
        self.with_read_operation(options, |reader, spec| {
            reader.verify_selection(Some(ids), spec, &mut DigestSlots::new())
        })
    }

    fn verify_selection(
        &mut self,
        selected: Option<&[EntryId]>,
        spec: &DecodeSpec,
        digests: &mut DigestSlots,
    ) -> RarResult<VerificationReport> {
        // Preflight before decoding. Explicit IDs count in caller order, including
        // repeats; only whole-archive verification filters out directories.
        let mut budget = UnpackedSizeBudget::new(spec.limits.max_total_unpacked_bytes);
        let mut charge = |entry: Entry<'_>| {
            budget.charge(
                entry.unpacked_size(),
                entry.name(),
                UnpackedLimitPhase::Verifying,
            )
        };
        if let Some(ids) = selected {
            for &id in ids {
                charge(self.entry(id)?)?;
            }
            return self.verify_ids_inner(ids, spec, digests);
        }

        let mut ids = Vec::new();
        for entry in self.entries().filter(|entry| !entry.is_dir()) {
            charge(entry)?;
            ids.push(entry.id());
        }
        self.verify_ids_inner(&ids, spec, digests)
    }

    fn verify_ids_inner(
        &mut self,
        ids: &[EntryId],
        spec: &DecodeSpec,
        digests: &mut DigestSlots,
    ) -> RarResult<VerificationReport> {
        let mut failures = Vec::new();

        // The parallel verifier decodes members on the Rayon pool after
        // reading their payloads through the single engine cursor. It
        // reports `None` for ineligible archives (solid chains, progress
        // callbacks, oversized sets) and the serial loop below handles those
        // unchanged, including the cancellation behaviour.
        #[cfg(feature = "parallel")]
        if let Some(report) = verify_parallel(self, ids, spec, digests)? {
            return Ok(report);
        }

        let bytes_sink = spec.hooks.member_progress.clone();
        let mut references = None;

        for &id in ids {
            // Verification decodes into `sink`; wrap it so a progress display
            // can still see in-flight bytes for one large member. The index
            // and size come from the catalog entry the id resolves to.
            let index = match self.resolve_id(id) {
                Ok(index) => index,
                Err(error) => {
                    failures.push(VerificationFailure {
                        entry_id: id,
                        error,
                    });
                    continue;
                }
            };
            let entry = &self.archive.entries[index];
            let member_size = entry.unpacked_size();
            if is_payload_reference(entry) {
                self.archive.check_cancel()?;
                let refs =
                    references.get_or_insert_with(|| References::resolve(&self.archive.entries));
                if let Err(error) = refs.binding(index) {
                    failures.push(VerificationFailure {
                        entry_id: id,
                        error,
                    });
                    continue;
                }
                // A valid reference has logical length but no second payload.
                // Never bypass a nonempty data area.
                if entry.packed_size() == 0 {
                    crate::hooks::report_member_done(&spec.hooks.progress, member_size);
                    continue;
                }
            }
            let result =
                crate::fs::evidence::HashSink::optional(digests.contains_key(&id), |sink| {
                    let mut counted = crate::hooks::MemberByteCounter::new(
                        sink,
                        bytes_sink.clone(),
                        index,
                        member_size,
                    );
                    self.archive.copy_entry_to_index(index, &mut counted, spec)
                });
            match result {
                Ok(digest) => {
                    if let Some(digest) = digest {
                        digests.insert(id, Some(digest));
                    }
                    // The byte counter stops one byte short (the CRC check has
                    // not run yet); a clean decode is the member's completion.
                    crate::hooks::report_member_done(&spec.hooks.progress, member_size);
                }
                Err(error) => {
                    if matches!(error, RarError::Cancelled) || error.memory_usage_limit().is_some()
                    {
                        return Err(error);
                    }
                    failures.push(VerificationFailure {
                        entry_id: id,
                        error,
                    });
                }
            }
        }

        Ok(VerificationReport {
            checked: ids.len(),
            failures,
        })
    }

    /// Read the archive-level comment (the `CMT` service block), if any.
    ///
    /// Returns the raw comment bytes as stored in the archive; `None` when
    /// the archive carries no comment.
    pub fn comment(&mut self) -> RarResult<Option<Vec<u8>>> {
        self.archive.get_comment()
    }

    /// Whether the archive's headers are encrypted (`-hp`).
    ///
    /// This is the flag recorded by the scan and never touches the file again.
    /// RAR 1.5–4.x reports the main-header `MHD_PASSWORD` flag; RAR5 records
    /// the leading plaintext `ENCR` block during the scan. RAR 1.3/1.4 has no
    /// header encryption and reports `false`.
    pub fn headers_encrypted(&self) -> bool {
        self.archive.headers_encrypted()
    }

    pub(crate) fn protected_volumes(&self) -> usize {
        self.archive.read_ctx().protected_volumes
    }

    /// Strength of the archive's inline recovery record, if it carries one.
    ///
    /// `None` means the archive has no record (or RAR 1.3/1.4, which cannot
    /// carry one). The scan reads only block headers, so a multi-GiB archive
    /// is inspected with bounded memory.
    pub fn recovery_record(&mut self) -> RarResult<Option<RecoveryRecord>> {
        self.archive.inline_recovery_record()
    }

    /// Extract all archive entries with safe default options.
    pub fn extract_all(&mut self, destination: impl AsRef<Path>) -> RarResult<ExtractionReport> {
        self.extract_all_with(destination, ExtractOptions::default())
    }

    /// Extract all archive entries with explicit options, returning what was
    /// written and what the skip-existing policy left untouched.
    pub fn extract_all_with(
        &mut self,
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        self.with_extract_operation(options, |reader, options| {
            reader.archive.extract_all(destination, options)
        })
    }

    /// Extract the listed member IDs with safe default options.
    pub fn extract_ids(
        &mut self,
        ids: &[EntryId],
        destination: impl AsRef<Path>,
    ) -> RarResult<ExtractionReport> {
        self.extract_ids_with(ids, destination, ExtractOptions::default())
    }

    /// Extract the listed member IDs with explicit options, returning what
    /// was written and what the skip-existing policy left untouched. The CLI
    /// routes every `x`/`e` run through it, filtered or not.
    ///
    /// The listed members are checked against `max_total_unpacked_bytes`
    /// up front (before anything is written), unlike a whole-archive
    /// extraction, which checks the running total member by member — the
    /// limit is the same, the failure point is not.
    ///
    /// `ExtractOptions::with_progress` and `error_policy` apply here exactly
    /// as they do to [`Self::extract_all_with`]: the reported total is
    /// the summed size of the **listed** members (so a filtered run still
    /// reaches 100%), and `Collect` records a failing member in
    /// [`ExtractionReport::failures`] instead of ending the run.
    pub fn extract_ids_with(
        &mut self,
        ids: &[EntryId],
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        self.with_extract_operation(options, |reader, options| {
            reader.extract_ids_inner(ids, destination, options)
        })
    }

    fn extract_ids_inner(
        &mut self,
        ids: &[EntryId],
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        let destination = destination.as_ref();
        std::fs::create_dir_all(destination)
            .map_err(|e| RarError::io_context_with("create directory", destination, e))?;
        // Complete a quick-open catalog before resolving identities so the
        // selected indices stay stable for the whole run.
        self.archive.ensure_extraction_catalog()?;
        let indexes: Vec<usize> = ids
            .iter()
            .map(|&id| self.resolve_id(id))
            .collect::<RarResult<_>>()?;
        // The whole catalog in order is the common case (no name filter):
        // take the whole-archive path so its parallel heuristic applies.
        if indexes.len() == self.archive.entries.len()
            && indexes.iter().enumerate().all(|(i, &idx)| i == idx)
        {
            return self.archive.extract_all(destination, options);
        }
        self.archive.extract_indices(&indexes, destination, options)
    }

    /// Extract members by name with safe default options.
    ///
    /// Each name must identify exactly one member; a missing name fails with
    /// [`RarError::MemberNotFound`] and a
    /// duplicate one with [`RarError::AmbiguousMember`]
    /// before anything is written. Names are resolved against the current
    /// catalog, so call this while the catalog is still valid (entry IDs from
    /// [`Self::unique_entry`] go stale after an edit).
    pub fn extract_names<I, S>(
        &mut self,
        names: I,
        destination: impl AsRef<Path>,
    ) -> RarResult<ExtractionReport>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.extract_names_with(names, destination, ExtractOptions::default())
    }

    /// Extract members by name with explicit options; see
    /// [`Self::extract_names`] and [`Self::extract_ids_with`].
    pub fn extract_names_with<I, S>(
        &mut self,
        names: I,
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let ids = names
            .into_iter()
            .map(|name| self.unique_entry(name.as_ref()))
            .collect::<RarResult<Vec<EntryId>>>()?;
        self.extract_ids_with(&ids, destination, options)
    }

    fn resolve_id(&self, id: EntryId) -> RarResult<usize> {
        self.archive.entries.resolve(id)
    }
}

impl OperationTarget for ArchiveReader {
    fn archive_mut(&mut self) -> &mut RarArchive {
        &mut self.archive
    }
}
