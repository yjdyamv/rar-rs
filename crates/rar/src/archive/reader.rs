//! Typed, read-only archive API built on top of the legacy `RarArchive`
//! facade.
//!
//! [`ArchiveReader`] exposes only listing, reading, verification-adjacent and
//! extraction operations, so creation and mutation cannot be reached through
//! this role; use [`ArchiveWriter`](crate::ArchiveWriter) for creation/append
//! and [`ArchiveEditor`](crate::ArchiveEditor) for edits.

use std::fmt;
use std::io::Write;
use std::iter::FusedIterator;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{ArchiveEntry, ExtractionReport, RarArchive};
use crate::error::{RarError, RarResult};
use crate::options::{ExtractOptions, Password};

static NEXT_CATALOG_TOKEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn allocate_catalog_token() -> RarResult<u64> {
    NEXT_CATALOG_TOKEN
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current != 0).then(|| current.checked_add(1).unwrap_or(0))
        })
        .map_err(|_| RarError::invalid_state("archive reader ID space is exhausted"))
}

/// Strength of an archive's inline recovery record.
///
/// RAR5 records are sized as a percentage of the protected prefix; legacy
/// (RAR 1.5–4.x) records are sized in 512-byte parity sectors. The variants
/// match the units [`ArchiveEditor`](crate::ArchiveEditor)'s recovery edits
/// take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryRecord {
    /// RAR5: percentage of the protected prefix covered by parity.
    Percent(u8),
    /// RAR 1.5–4.x: number of 512-byte parity sectors.
    Sectors(u32),
}

/// Controls how an [`ArchiveReader`] discovers archive entries while opening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScanStrategy {
    /// Scan the archive's blocks to build the complete entry catalog.
    #[default]
    Full,
    /// Prefer the RAR5 quick-open record and transparently fall back to a full
    /// scan when the record is unavailable or unusable.
    ///
    /// The record is not the whole member list: WinRAR caches a file header
    /// only for members whose packed data run exceeds 4 KiB, so directories,
    /// zero-byte and small members are missing from it. Use this only when
    /// the catalog is a stepping stone to reading named members (whose
    /// headers are cached by construction); a lister must use
    /// [`ScanStrategy::QuickOpenComplete`] instead.
    PreferQuickOpen,
    /// Prefer the quick-open record, then complete it with a header-only scan
    /// when the record may be partial.
    ///
    /// Cost is still O(record + headers) with no payload reads, and the
    /// catalog is guaranteed to match [`ScanStrategy::Full`] whenever the
    /// archive is intact (a scan that never reaches the end-of-archive block,
    /// e.g. a truncated archive, is not retried).
    QuickOpenComplete,
}

/// Options used by [`ArchiveReader::open_with`].
///
/// Fields are private so new options can be added without breaking struct
/// literals. Configure values through the builder methods.
#[derive(Clone, Default)]
pub struct OpenOptions {
    password: Option<Password>,
    scan_strategy: ScanStrategy,
    max_kdf_strength: Option<u8>,
}

impl OpenOptions {
    /// Create options using a full scan and no password.
    pub fn new() -> Self {
        Self::default()
    }

    /// Split into the values the archive shell installs before the scan.
    pub(crate) fn into_parts(self) -> (Option<Password>, ScanStrategy, Option<u8>) {
        (self.password, self.scan_strategy, self.max_kdf_strength)
    }

    /// Supply the password used to decrypt archive headers or member data.
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// Remove a previously configured password.
    #[must_use]
    pub fn without_password(mut self) -> Self {
        self.password = None;
        self
    }

    /// Select how the entry catalog is discovered.
    #[must_use]
    pub fn scan_strategy(mut self, strategy: ScanStrategy) -> Self {
        self.scan_strategy = strategy;
        self
    }

    /// Refuse an archive whose key-derivation strength exceeds `max` (see
    /// [`ExtractOptions::max_kdf_strength`](crate::options::ExtractOptions::max_kdf_strength)).
    ///
    /// Unset keeps the format maximum, so ordinary archives are unaffected.
    /// Lower it before opening archives from an untrusted source: the
    /// strength is a plain header byte, and at 24 the derivation is roughly
    /// 16M chained HMAC-SHA256 passes — seconds of CPU that would otherwise be
    /// spent before the caller can look at the archive.
    #[must_use]
    pub fn max_kdf_strength(mut self, max: u8) -> Self {
        self.max_kdf_strength = Some(max);
        self
    }
}

/// Options used by [`ArchiveReader::open_salvage_with`].
///
/// A salvage scan always reads the full block stream, so there is no
/// [`ScanStrategy`] here: the only knobs are the password and the ceiling on
/// the archive's header key-derivation strength.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SalvageOptions {
    password: Option<Password>,
    max_kdf_strength: u8,
}

impl Default for SalvageOptions {
    fn default() -> Self {
        Self {
            password: None,
            max_kdf_strength: crate::MAX_KDF_STRENGTH,
        }
    }
}

impl SalvageOptions {
    /// Create options with no password and the format's maximum KDF strength.
    pub fn new() -> Self {
        Self::default()
    }

    /// Supply the password used to decrypt archive headers or member data.
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// Refuse an archive whose header key-derivation strength exceeds `max`.
    /// The ceiling is installed before the first header is decrypted, exactly
    /// like [`ArchiveReader::open_with`].
    #[must_use]
    pub fn max_kdf_strength(mut self, max: u8) -> Self {
        self.max_kdf_strength = max;
        self
    }
}

impl fmt::Debug for OpenOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenOptions")
            .field("password", &self.password)
            .field("scan_strategy", &self.scan_strategy)
            .field("max_kdf_strength", &self.max_kdf_strength)
            .finish()
    }
}

/// Opaque identity of one member in an [`ArchiveReader`]'s entry catalog.
///
/// IDs distinguish duplicate member names and carry the member's packed-
/// payload position, so a catalog rebuild that only reorders entries (the
/// quick-open rescan before extraction) still resolves an ID to the member
/// it names. They are scoped to the reader or editor that created them:
/// using an ID with another facade returns [`RarError::StaleEntryId`], even
/// when both opened the same file. An ID whose member is no longer present
/// in the catalog fails the same way instead of addressing whatever member
/// now sits at its old index.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId {
    catalog_token: u64,
    index: usize,
    /// Packed-payload offset of the member's first chunk when the ID was
    /// minted (`None` only for degenerate entries without data chunks).
    data_offset: Option<u64>,
}

impl fmt::Debug for EntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EntryId(..)")
    }
}

impl EntryId {
    /// Mint an ID for `entry` at `index` in the catalog identified by
    /// `catalog_token`.
    pub(crate) fn mint(catalog_token: u64, index: usize, entry: &ArchiveEntry) -> Self {
        EntryId {
            catalog_token,
            index,
            data_offset: entry.chunks.first().map(|chunk| chunk.data_offset),
        }
    }

    /// Resolve this ID against a catalog: the token must match, and the
    /// member is located by its minted index when the catalog kept that
    /// order, otherwise by its packed-payload offset — a quick-open rescan
    /// can reorder the same member set under one token, and the offset keeps
    /// the ID pointing at the member it names.
    ///
    /// This is the one identity convention every facade (reader, editor)
    /// applies, so stale/valid semantics cannot differ between them.
    pub(crate) fn resolve(self, entries: &[ArchiveEntry], catalog_token: u64) -> RarResult<usize> {
        if self.catalog_token != catalog_token {
            return Err(RarError::StaleEntryId);
        }
        let matches_member = |entry: &ArchiveEntry| {
            entry.chunks.first().map(|chunk| chunk.data_offset) == self.data_offset
        };
        if let Some(entry) = entries.get(self.index)
            && matches_member(entry)
        {
            return Ok(self.index);
        }
        entries
            .iter()
            .position(matches_member)
            .ok_or(RarError::StaleEntryId)
    }
}

/// An archive entry paired with its reader-scoped [`EntryId`].
#[derive(Clone, Copy)]
pub struct EntryRef<'a> {
    id: EntryId,
    entry: &'a ArchiveEntry,
}

impl<'a> EntryRef<'a> {
    pub(crate) fn new(id: EntryId, entry: &'a ArchiveEntry) -> Self {
        EntryRef { id, entry }
    }

    /// Return the reader-scoped identity of this entry.
    pub fn id(self) -> EntryId {
        self.id
    }

    /// Return the entry metadata exposed by the legacy [`ArchiveEntry`] API.
    pub fn metadata(self) -> &'a ArchiveEntry {
        self.entry
    }
}

impl fmt::Debug for EntryRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryRef")
            .field("id", &self.id)
            .field("entry", self.entry)
            .finish()
    }
}

impl std::ops::Deref for EntryRef<'_> {
    type Target = ArchiveEntry;

    fn deref(&self) -> &Self::Target {
        self.entry
    }
}

/// Iterator over every member in archive order.
pub struct Entries<'a> {
    catalog_token: u64,
    entries: std::iter::Enumerate<std::slice::Iter<'a, ArchiveEntry>>,
}

impl<'a> Entries<'a> {
    pub(crate) fn new(catalog_token: u64, entries: &'a [ArchiveEntry]) -> Self {
        Entries {
            catalog_token,
            entries: entries.iter().enumerate(),
        }
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = EntryRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next().map(|(index, entry)| EntryRef {
            id: EntryId::mint(self.catalog_token, index, entry),
            entry,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

impl DoubleEndedIterator for Entries<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries.next_back().map(|(index, entry)| EntryRef {
            id: EntryId::mint(self.catalog_token, index, entry),
            entry,
        })
    }
}

impl ExactSizeIterator for Entries<'_> {}
impl FusedIterator for Entries<'_> {}

/// Iterator over all entries whose stored name exactly matches a query.
///
/// Unlike the legacy name-based operations, this iterator does not collapse
/// duplicate names; each match carries its own [`EntryId`].
pub struct EntryMatches<'reader, 'query> {
    catalog_token: u64,
    name: &'query str,
    entries: std::iter::Enumerate<std::slice::Iter<'reader, ArchiveEntry>>,
}

impl<'reader, 'query> EntryMatches<'reader, 'query> {
    pub(crate) fn new(
        catalog_token: u64,
        name: &'query str,
        entries: &'reader [ArchiveEntry],
    ) -> Self {
        EntryMatches {
            catalog_token,
            name,
            entries: entries.iter().enumerate(),
        }
    }
}

impl<'reader> Iterator for EntryMatches<'reader, '_> {
    type Item = EntryRef<'reader>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.find_map(|(index, entry)| {
            (entry.name() == self.name).then_some(EntryRef {
                id: EntryId::mint(self.catalog_token, index, entry),
                entry,
            })
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, self.entries.size_hint().1)
    }
}

impl DoubleEndedIterator for EntryMatches<'_, '_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .rfind(|(_, entry)| entry.name() == self.name)
            .map(|(index, entry)| EntryRef {
                id: EntryId::mint(self.catalog_token, index, entry),
                entry,
            })
    }
}

impl FusedIterator for EntryMatches<'_, '_> {}

/// One member that failed archive verification.
#[derive(Debug)]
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
    archive: RarArchive,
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

    /// Open an archive using explicit password and catalog scan options.
    pub fn open_with(path: impl AsRef<Path>, options: OpenOptions) -> RarResult<Self> {
        let OpenOptions {
            password,
            scan_strategy,
            max_kdf_strength,
        } = options;
        let archive = RarArchive::open_capped(
            path,
            password.as_deref(),
            scan_strategy,
            max_kdf_strength.unwrap_or(crate::MAX_KDF_STRENGTH),
        )?;
        Ok(Self { archive })
    }

    /// Open an archive with a password, a shortcut for
    /// [`ArchiveReader::open_with`] with only a password set.
    ///
    /// An empty password opens the archive as if none were supplied, matching
    /// [`ArchiveEditor::open_with_password`](crate::ArchiveEditor::open_with_password).
    pub fn open_with_password(path: impl AsRef<Path>, password: &str) -> RarResult<Self> {
        if password.is_empty() {
            Self::open(path)
        } else {
            Self::open_with(path, OpenOptions::new().password(password))
        }
    }

    /// Open a damaged archive, tolerating corrupt plaintext block headers.
    ///
    /// The RAR5 scan resyncs past a header whose CRC does not match and keeps
    /// the members that still parse, which is what WinRAR does for every read
    /// command: it prints `Corrupt header is found` and lists or extracts the
    /// members around the damage (exit 3). Legacy containers and
    /// header-encrypted archives have no tolerant walk and fail exactly like
    /// [`ArchiveReader::open`]. [`ArchiveReader::salvage_damaged`] reports
    /// whether the scan actually had to resync, so a caller can decide between
    /// a warning and a clean result.
    pub fn open_salvage(path: impl AsRef<Path>, password: Option<&str>) -> RarResult<Self> {
        let mut options = SalvageOptions::new();
        if let Some(password) = password {
            options = options.password(password);
        }
        Self::open_salvage_with(path, options)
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
            )?,
        })
    }

    /// Install the interactive overwrite prompt. When
    /// [`ExtractOptions::prompt_overwrite`](crate::options::ExtractOptions::prompt_overwrite)
    /// is set, the extraction loop calls this for each existing destination
    /// and acts on the returned
    /// [`OverwriteChoice`](crate::options::OverwriteChoice). The library never
    /// reads the terminal itself, so a front end supplies the prompt (and any
    /// "all" state) here. `None` removes it (the default).
    pub fn set_overwrite_prompt(&mut self, prompt: Option<Arc<crate::options::OverwritePrompt>>) {
        self.archive.read_ctx_mut().overwrite_prompt = prompt;
    }

    /// The container version a rewrite should target when re-emitting this
    /// archive's members (RAR 1.5–4 only; RAR5 returns `V50`).
    pub fn container_version(&self) -> crate::version::ArchiveVersion {
        self.archive.container_version()
    }

    /// Original archive name and creation time saved by `-ams`, if the
    /// archive carries the main-header metadata record.
    pub fn archive_metadata(&mut self) -> RarResult<Option<(String, std::time::SystemTime)>> {
        self.archive.archive_metadata()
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
                data_size: stream.data_size,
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
    /// damaged entry (see [`ArchiveEntry::damaged`]) so the member stays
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

    /// Name of the service block the file ends inside, if the scan stopped
    /// mid-record. WinRAR reports `Truncated at the service block: <name>`
    /// and treats such an archive as damaged even with every member intact.
    pub fn truncated_service(&self) -> Option<&str> {
        self.archive.read_ctx().truncated_service.as_deref()
    }

    /// Whether any catalogued member came from a header whose checksum
    /// failed ([`ArchiveEntry::damaged`]).
    ///
    /// This is WinRAR's `Corrupt header is found` condition: the members are
    /// all there, but at least one header had to be trusted anyway, so a read
    /// command reports the damage and exits 3.
    pub fn any_damaged(&self) -> bool {
        self.archive.entries.iter().any(ArchiveEntry::damaged)
    }

    /// Whether the archive headers are encrypted (`-hp`), which WinRAR
    /// reports as `Details: …, encrypted headers`.
    pub fn has_encrypted_headers(&self) -> bool {
        self.archive.header_encryption
    }

    /// Whether the RAR5 main header declares a quick-open record.
    ///
    /// This is a property of the archive, not of how it was opened: the
    /// default [`ScanStrategy::Full`] never reads the record, but still
    /// reports its presence here. RAR4 archives, header-encrypted archives
    /// and archives written without quick-open information return `false`.
    /// A corrupt record still counts as declared; opening with
    /// [`ScanStrategy::PreferQuickOpen`] falls back to a full scan in that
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
    pub fn entry(&self, id: EntryId) -> RarResult<EntryRef<'_>> {
        let index = self.resolve_id(id)?;
        Ok(EntryRef {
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
        let mut matches = self.entries_named(name);
        let first = matches
            .next()
            .ok_or_else(|| RarError::member_not_found(name.to_string()))?;
        let additional = matches.count();
        if additional != 0 {
            return Err(RarError::ambiguous_member(name.to_string(), additional + 1));
        }
        Ok(first.id())
    }

    /// Read one member into memory with the safe default limits.
    pub fn read_entry(&mut self, id: EntryId) -> RarResult<Vec<u8>> {
        self.read_entry_with_options(id, ExtractOptions::default())
    }

    /// Read one member into memory using explicit extraction limits.
    pub fn read_entry_with_options(
        &mut self,
        id: EntryId,
        options: ExtractOptions,
    ) -> RarResult<Vec<u8>> {
        options.validate()?;
        let restore = self.install_run_cancel(&options);
        let result = self
            .resolve_id(id)
            .and_then(|index| self.archive.read_at_index_with_options(index, options));
        self.restore_cancel(restore);
        result
    }

    /// Stream one member into `writer` with the safe default limits.
    pub fn copy_entry_to(&mut self, id: EntryId, writer: &mut dyn Write) -> RarResult<u64> {
        self.copy_entry_to_with_options(id, writer, ExtractOptions::default())
    }

    /// Stream one member into `writer` using explicit extraction limits.
    pub fn copy_entry_to_with_options(
        &mut self,
        id: EntryId,
        writer: &mut dyn Write,
        options: ExtractOptions,
    ) -> RarResult<u64> {
        options.validate()?;
        let restore = self.install_run_cancel(&options);
        let result = self.resolve_id(id).and_then(|index| {
            self.archive
                .read_to_writer_at_index_with_options(index, writer, options)
        });
        self.restore_cancel(restore);
        result
    }

    /// Extract one member to `destination` with safe default options.
    pub fn extract_entry(
        &mut self,
        id: EntryId,
        destination: impl AsRef<Path>,
    ) -> RarResult<PathBuf> {
        self.extract_entry_with_options(id, destination, ExtractOptions::default())
    }

    /// Extract one member to `destination` with explicit options.
    pub fn extract_entry_with_options(
        &mut self,
        id: EntryId,
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<PathBuf> {
        options.validate()?;
        let restore = self.install_run_cancel(&options);
        let result = self.resolve_id(id).and_then(|index| {
            self.archive
                .extract_at_index_with_options(index, destination, options)
        });
        self.restore_cancel(restore);
        result
    }

    /// Verify every non-directory member with safe default limits.
    ///
    /// Member-specific errors are retained in the returned report so callers
    /// can identify duplicate-name failures by ID. Cancellation aborts the
    /// operation immediately instead of being recorded as a member failure.
    pub fn verify(&mut self) -> RarResult<VerificationReport> {
        self.verify_with_options(ExtractOptions::default())
    }

    /// Verify every non-directory member using explicit extraction limits.
    pub fn verify_with_options(
        &mut self,
        options: ExtractOptions,
    ) -> RarResult<VerificationReport> {
        options.validate()?;
        let mut ids = Vec::new();
        let mut total_unpacked = 0u64;
        for entry in self.entries().filter(|entry| !entry.is_dir()) {
            total_unpacked = total_unpacked.checked_add(entry.size()).ok_or_else(|| {
                RarError::limit_exceeded(
                    options.max_total_unpacked_bytes.unwrap_or(u64::MAX),
                    "total unpacked size overflow while verifying archive",
                )
            })?;
            if let Some(limit) = options.max_total_unpacked_bytes
                && total_unpacked > limit
            {
                return Err(RarError::limit_exceeded(
                    limit,
                    format!(
                        "total unpacked size {total_unpacked} exceeds limit while verifying {}",
                        entry.name()
                    ),
                ));
            }
            ids.push(entry.id());
        }
        self.verify_ids_with_options(&ids, options)
    }

    /// Verify only the listed member IDs (used by filtered `t` runs).
    pub fn verify_ids_with_options(
        &mut self,
        ids: &[EntryId],
        options: ExtractOptions,
    ) -> RarResult<VerificationReport> {
        options.validate()?;
        let mut total_unpacked = 0u64;
        for &id in ids {
            let entry = self.entry(id)?;
            total_unpacked = total_unpacked.checked_add(entry.size()).ok_or_else(|| {
                RarError::limit_exceeded(
                    options.max_total_unpacked_bytes.unwrap_or(u64::MAX),
                    "total unpacked size overflow while verifying archive",
                )
            })?;
            if let Some(limit) = options.max_total_unpacked_bytes
                && total_unpacked > limit
            {
                return Err(RarError::limit_exceeded(
                    limit,
                    format!(
                        "total unpacked size {total_unpacked} exceeds limit while verifying {}",
                        entry.name()
                    ),
                ));
            }
        }

        let mut failures = Vec::new();

        // The parallel verifier decodes members on the Rayon pool after
        // reading their payloads through the single engine cursor. It
        // reports `None` for ineligible archives (solid chains, progress
        // callbacks, oversized sets) and the serial loop below handles those
        // unchanged, including the cancellation behaviour.
        #[cfg(feature = "parallel")]
        {
            let resolved: Option<Vec<usize>> =
                ids.iter().map(|id| self.resolve_id(*id).ok()).collect();
            if let Some(indices) = resolved
                && indices.len() == ids.len()
                && let Some(results) = self.archive.verify_indices_parallel(&indices, &options)?
            {
                for (idx, result) in results {
                    if let Err(error) = result {
                        if matches!(error, RarError::Cancelled) {
                            return Err(error);
                        }
                        let id = indices
                            .iter()
                            .position(|candidate| *candidate == idx)
                            .map(|slot| ids[slot])
                            .ok_or_else(|| {
                                RarError::invalid_state(
                                    "parallel verification reported an unknown member",
                                )
                            })?;
                        failures.push(VerificationFailure {
                            entry_id: id,
                            error,
                        });
                    }
                }
                return Ok(VerificationReport {
                    checked: ids.len(),
                    failures,
                });
            }
        }

        let mut sink = std::io::sink();
        let bytes_sink = options.on_member_bytes.clone();

        for &id in ids {
            // Verification decodes into `sink`; wrap it so a progress display
            // can still see in-flight bytes for one large member. The index
            // and size come from the catalog entry the id resolves to.
            let (index, member_size) = match self.resolve_id(id) {
                Ok(index) => (
                    index,
                    self.entries().nth(index).map_or(0, |entry| entry.size()),
                ),
                Err(_) => (0, 0),
            };
            let mut counted = crate::extract_progress::MemberByteCounter::new(
                &mut sink,
                bytes_sink.clone(),
                index,
                member_size,
            );
            match self.copy_entry_to_with_options(id, &mut counted, options.clone()) {
                Ok(_) => {
                    // The byte counter stops one byte short (the CRC check has
                    // not run yet); a clean decode is the member's completion.
                    drop(counted);
                    crate::extract_progress::report_member_done(&options.on_progress, member_size);
                }
                Err(error) => {
                    if matches!(error, RarError::Cancelled) {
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
    /// The catalog scan clears the cached encryption state after reading, so
    /// the engine falls back to probing the container start: an `-hp` RAR5
    /// archive always begins with a plaintext `ENCR` block. Legacy archives
    /// report `false`.
    pub fn headers_encrypted(&self) -> bool {
        self.archive.headers_encrypted()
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
        self.archive
            .extract_all_with_options(destination, ExtractOptions::default())
    }

    /// Extract all archive entries with explicit options, returning what was
    /// written and what the skip-existing policy left untouched.
    pub fn extract_all_with_options(
        &mut self,
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        options.validate()?;
        let restore = self.install_run_cancel(&options);
        let result = self.archive.extract_all_with_options(destination, options);
        self.restore_cancel(restore);
        result
    }

    /// Extract the listed member IDs, returning what was written and what the
    /// skip-existing policy left untouched. The CLI routes every `x`/`e` run
    /// through it, filtered or not.
    ///
    /// The listed members are checked against `max_total_unpacked_bytes`
    /// up front (before anything is written), unlike a whole-archive
    /// extraction, which checks the running total member by member — the
    /// limit is the same, the failure point is not.
    ///
    /// `ExtractOptions::on_progress` and `error_policy` apply here exactly as
    /// they do to [`Self::extract_all_with_options`]: the reported total is
    /// the summed size of the **listed** members (so a filtered run still
    /// reaches 100%), and `Collect` records a failing member in
    /// [`ExtractionReport::failures`] instead of ending the run.
    pub fn extract_ids_with_options(
        &mut self,
        ids: &[EntryId],
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        options.validate()?;
        let restore = self.install_run_cancel(&options);
        let result = self.extract_ids_inner(ids, destination, options);
        self.restore_cancel(restore);
        result
    }

    fn extract_ids_inner(
        &mut self,
        ids: &[EntryId],
        destination: impl AsRef<Path>,
        options: ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        let mut total_unpacked = 0u64;
        for &id in ids {
            let entry = self.entry(id)?;
            total_unpacked = total_unpacked.checked_add(entry.size()).ok_or_else(|| {
                RarError::limit_exceeded(
                    options.max_total_unpacked_bytes.unwrap_or(u64::MAX),
                    "total unpacked size overflow",
                )
            })?;
            if let Some(limit) = options.max_total_unpacked_bytes
                && total_unpacked > limit
            {
                return Err(RarError::limit_exceeded(
                    limit,
                    format!(
                        "total unpacked size {total_unpacked} exceeds limit while extracting {}",
                        entry.name()
                    ),
                ));
            }
        }

        let destination = destination.as_ref();
        std::fs::create_dir_all(destination).map_err(RarError::Io)?;
        let indexes: Vec<usize> = ids
            .iter()
            .map(|&id| self.resolve_id(id))
            .collect::<RarResult<_>>()?;
        // The whole catalog in order is the common case (no name filter):
        // take the whole-archive path so its parallel heuristic applies.
        if indexes.len() == self.archive.entries.len()
            && indexes.iter().enumerate().all(|(i, &idx)| i == idx)
        {
            return self.archive.extract_all_with_options(destination, options);
        }

        let progress = self
            .archive
            .start_extraction_progress(options.on_progress.clone(), total_unpacked);
        let mut report = ExtractionReport::default();
        for &id in ids {
            // Resolve freshly per member: the first extraction can rebuild a
            // quick-open catalog, which may reorder the indexes.
            let index = self.resolve_id(id)?;
            let entry = self.archive.entries[index].clone();
            let outcome = self.archive.extract_index_with_options(
                index,
                destination,
                options.clone(),
                &mut report,
            );
            // Keyed by the catalog index, not the position in `ids`:
            // `ExtractionFailure::index` is documented as the member's
            // archive-order position, and it is unique within the run too, so
            // the progress baseline needs no separate identity.
            self.archive.record_extraction_outcome(
                index,
                entry.name(),
                entry.header.unpacked_size,
                outcome,
                &options,
                &mut report,
                progress.as_ref(),
            )?;
        }
        Ok(report)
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
        self.extract_names_with_options(names, destination, ExtractOptions::default())
    }

    /// Extract members by name with explicit options; see
    /// [`Self::extract_names`] and [`Self::extract_ids_with_options`].
    pub fn extract_names_with_options<I, S>(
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
        self.extract_ids_with_options(&ids, destination, options)
    }

    /// Install or clear a caller-owned cooperative cancellation flag.
    ///
    /// Prefer [`ExtractOptions::with_cancel`]:
    /// a flag installed here lives as long as the reader and is shared by
    /// every extraction through it, while the per-call flag is scoped to one
    /// run and restored afterwards.
    #[deprecated(
        note = "pass the flag through ExtractOptions::with_cancel for per-run cancellation"
    )]
    pub fn set_cancel_flag(&mut self, flag: Option<Arc<AtomicBool>>) {
        self.archive.set_cancel_flag(flag);
    }

    /// Install the per-call cancellation flag, remembering what to restore.
    ///
    /// `None` means the caller did not ask for per-run cancellation, so the
    /// reader keeps its flag untouched.
    fn install_run_cancel(&mut self, options: &ExtractOptions) -> Option<Option<Arc<AtomicBool>>> {
        let flag = options.cancel.clone()?;
        let previous = self.archive.cancel.clone();
        self.archive.set_cancel_flag(Some(flag));
        Some(previous)
    }

    fn restore_cancel(&mut self, previous: Option<Option<Arc<AtomicBool>>>) {
        if let Some(previous) = previous {
            self.archive.set_cancel_flag(previous);
        }
    }

    fn resolve_id(&self, id: EntryId) -> RarResult<usize> {
        id.resolve(&self.archive.entries, self.archive.catalog_token())
    }
}
