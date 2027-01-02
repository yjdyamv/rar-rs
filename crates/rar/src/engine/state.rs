//! Archive read/write state owned by `RarArchive`.
//!
//! [`ReadState`]/[`WriteState`] carry everything that survives across the
//! calls of one operation: solid-chain decoders/encoders, extraction
//! options, member metadata policy, quick-open/recovery backfill positions
//! and the staged-commit target. The `RarArchive` engine facade and its
//! constructors live in `super`.

use std::path::PathBuf;

use crate::codec::lzss_huff::DecoderState;
use crate::crypto;

/// Decrypted member payload plus the key material needed for integrity
/// verification.
pub(crate) struct DecryptedPayload {
    pub(crate) data: Vec<u8>,
    pub(crate) params: Option<crypto::EncryptionParams>,
    pub(crate) keys: Option<crypto::DerivedKeys>,
    /// `(read, declared)` when the packed payload ran past its volume and the
    /// caller allowed a partial read (`-kb`); decoding writes the bytes that
    /// did arrive and the extraction then reports the truncation.
    pub(crate) truncated: Option<(usize, usize)>,
}

/// Persistent decoder state for legacy solid chains.
///
/// RAR 2.x and 1.5 decoders retain their window/predictor state across
/// members; a STORE member does not advance the window but does not break
/// the chain either (the decoder is simply not called). The variant *is* the
/// codec identity. Lives in `engine` (not in `format::rar4`) so the engine
/// state does not name a family module — `format` reaches it as
/// [`crate::engine`] vocabulary, exactly like [`LegacySolidEncoder`].
#[allow(clippy::large_enum_variant)]
pub(crate) enum LegacyDecoder {
    Rar29(crate::codec::legacy::rar29::Rar29Decoder),
    Rar20(Box<crate::codec::legacy::rar20::Rar20Decoder>),
    Rar15(Box<crate::codec::legacy::rar15::Rar15Decoder>),
}

impl LegacyDecoder {
    /// The codec this carrier holds: the variant *is* the codec identity.
    pub(crate) fn codec(&self) -> crate::version::LegacyCodec {
        match self {
            LegacyDecoder::Rar29(_) => crate::version::LegacyCodec::Rar29,
            LegacyDecoder::Rar20(_) => crate::version::LegacyCodec::Rar20,
            LegacyDecoder::Rar15(_) => crate::version::LegacyCodec::Rar15,
        }
    }

    /// A fresh decoder for `codec`, used when a solid chain changes codec
    /// generation (the chain keeps its own instance otherwise).
    pub(crate) fn new_for(codec: crate::version::LegacyCodec) -> Self {
        use crate::version::LegacyCodec;
        match codec {
            LegacyCodec::Rar29 => {
                LegacyDecoder::Rar29(crate::codec::legacy::rar29::Rar29Decoder::new())
            }
            LegacyCodec::Rar20 => LegacyDecoder::Rar20(Box::default()),
            LegacyCodec::Rar15 => LegacyDecoder::Rar15(Box::default()),
        }
    }
}

/// Legacy-family read state (RAR 1.5–4.x and RAR 1.3/1.4).
pub(crate) struct LegacyReadState {
    /// Persistent legacy decoder for solid chains (RAR 1.5/2.x/3.x).
    pub decoder: Option<LegacyDecoder>,
    /// Index of the last legacy-solid member decoded (-1 = none).
    pub decoded_through: isize,
    /// The legacy volume set used MHD_NEWNUMBERING (`.partN.rar` naming).
    pub new_numbering: bool,
    /// A RAR 1.5–4.x main header carried `MHD_PASSWORD`: headers are
    /// encrypted (`-hp`).
    pub header_encrypted: bool,
    /// A RAR4 `ENDARC_HEAD` block terminated the last volume. RAR 3.0+ writes
    /// it, RAR 2.x does not; it distinguishes a modern container holding
    /// `unp_ver 20` STORE members from a real RAR 2.0 archive when appending.
    pub saw_endarc: bool,
    /// RAR 1.3/1.4 main-header flags of the first opened volume (`RE~^`
    /// family; comment/volume/solid bits).
    pub rar13_flags: u8,
    /// RAR 1.3/1.4 main-header extension bytes (archive comment or the
    /// authenticity-verification payload).
    pub rar13_extra: Vec<u8>,
}

impl Default for LegacyReadState {
    fn default() -> Self {
        Self {
            decoder: None,
            decoded_through: -1,
            new_numbering: false,
            header_encrypted: false,
            saw_endarc: false,
            rar13_flags: 0,
            rar13_extra: Vec::new(),
        }
    }
}

/// Read-side state for extraction and listing.
///
/// Groups fields exclusively used by read/extract paths (extract.rs).
/// Owned as `Option<ReadState>` inside `RarArchive`; `None` when the
/// archive is opened for writing only.
pub(crate) struct ReadState {
    /// Persistent decoder state for RAR5 solid archive chains.
    pub solid_state: Option<DecoderState>,
    /// Index of the last file decoded in the solid chain (-1 = none).
    pub solid_decoded_through: isize,
    /// Legacy-family decode state (solid decoder, numbering, RAR13 header).
    pub legacy: LegacyReadState,
    /// Session-level safety limits established at open time (the KDF ceiling
    /// and default metadata budget); per-call read/extract options are kept
    /// separate from these facts.
    pub read_limits: crate::options::ReadLimits,
    /// NTFS alternate data streams ("STM" service records) attached to
    /// members, in archive order.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub streams: Vec<StreamRecord>,
    /// True when the RAR5 main header's locator declares a quick-open
    /// record (a non-zero offset). Unlike `quick_open_catalog` this is a
    /// property of the archive itself: a full scan never consults the
    /// record, but can still report that one is declared.
    pub quick_open_present: bool,
    /// True while `entries` came from the quick-open record rather than a
    /// full block scan. The QO payload caches file headers only, so it
    /// carries no "STM" service records; extraction replaces such a
    /// catalog with a full scan first (see `ensure_full_catalog`).
    pub quick_open_catalog: bool,
    /// Whether the scan saw a RAR5 archive-level encryption header (`-hp`).
    /// Recorded during the scan so [`crate::ArchiveInfo`] can be read without
    /// opening the file again.
    pub header_encrypted: bool,
    /// True once a full scan walked this archive (or one of its volumes)
    /// all the way to the end-of-archive block, so `entries` provably holds
    /// every member. The quick-open record is only a summary of the members
    /// that earned a cache slot — WinRAR caches nothing below 4 KiB of
    /// packed data, which drops directories, empty and small members — so a
    /// catalog built from it is never complete. Listing must check this
    /// (see `ensure_complete_catalog`): `t`/`x` already force a full scan,
    /// but `l`/`lb`/`lt` report the catalog as-is.
    pub catalog_complete: bool,
    /// True when the full scan ran out of bytes before the end-of-archive
    /// block, so `entries` holds only the members whose headers came before
    /// the cut. Distinct from [`ReadState::truncated_service`] (the file ends
    /// inside a service block, which the writer pads) and from a missing
    /// volume (the scan refuses that outright): this is a single source that
    /// simply stops. WinRAR prints `Unexpected end of archive` for it on `l`
    /// and exits 1, where exit 0 would read as a complete listing.
    pub catalog_truncated: bool,
    /// Set by a salvage scan when it had to resync past a corrupt block. The
    /// damaged member never enters the catalog, so this is how `rar r` still
    /// reports the loss (and exits 3).
    pub salvage_damaged: bool,
    /// Set when the main archive header itself failed its CRC but the body
    /// still parsed: WinRAR reports `Corrupt header is found` +
    /// `Main archive header is corrupt` and keeps going.
    pub main_header_damaged: bool,
    /// Set when the end-of-archive block's CRC failed but its body parsed.
    /// WinRAR reports `Corrupt header is found` and exits 3.
    pub end_header_damaged: bool,
    /// Set when a RAR4 scan stopped on a trailing partial block header at
    /// EOF (fewer than 7 bytes left, or a header size past EOF). WinRAR
    /// reports `Corrupt header is found` and exits 3 for this, distinct from
    /// a member payload cut short (`Unexpected end of archive`).
    pub trailing_header_damaged: bool,
    /// Name of a service block (quick-open record, recovery record, …) that
    /// the scan could not finish because the file ended inside it. WinRAR
    /// reports `Truncated at the service block: <name>` and treats the
    /// archive as damaged even when every member is intact.
    pub truncated_service: Option<String>,
    /// True when the main header declares a volume set (`MHD_VOLUME` for
    /// RAR 1.5–4.x, the volume-number bit for RAR5). The listing's
    /// `Details: …, volume` label and the totals row's `volume N` cell key
    /// off this, not off the number of volumes that happen to be on disk: a
    /// set with a missing part still is a volume set, and WinRAR keeps
    /// labelling it as one.
    pub volume_set: bool,
    /// Leading data volumes linked by the scanned headers, not merely by name.
    pub confirmed_volumes: usize,
    /// Leading volumes whose main headers confirmed protection during a full scan.
    /// `header_encrypted` alone only proves that at least one volume used it.
    pub protected_volumes: usize,
    /// Discovery candidates beyond the format's end marker. Never read or retired.
    pub ignored_volumes: Vec<PathBuf>,
}

impl Default for ReadState {
    fn default() -> Self {
        Self {
            solid_state: None,
            solid_decoded_through: -1,
            legacy: LegacyReadState::default(),
            read_limits: crate::options::ReadLimits::default(),
            streams: Vec::new(),
            quick_open_present: false,
            quick_open_catalog: false,
            header_encrypted: false,
            catalog_complete: false,
            catalog_truncated: false,
            salvage_damaged: false,
            main_header_damaged: false,
            end_header_damaged: false,
            trailing_header_damaged: false,
            truncated_service: None,
            volume_set: false,
            confirmed_volumes: 0,
            protected_volumes: 0,
            ignored_volumes: Vec::new(),
        }
    }
}

/// Persistent encoder for solid RAR 1.5/2.x chains (unp_ver 15/20): the
/// encoder instance carries the adaptive tables (and `Unpack20Encoder`'s
/// sliding window) across the members of a solid run, mirroring rars'
/// `solid_encoder` reuse. RAR29 solid chains use a separate
/// `rar4_solid_encoder` slot; only one is active per archive since member
/// versions are fixed at create time.
pub(crate) enum LegacySolidEncoder {
    Rar15(Box<crate::codec::legacy::rar15::encoder::Unpack15Encoder>),
    Rar20(crate::codec::legacy::rar20::encoder::Unpack20Encoder),
}

/// Write-side state for creation, append, and rewrite.
///
/// Groups fields exclusively used by write/create/append paths
/// (write/mod.rs + transaction.rs). Owned as `Option<WriteState>` inside
/// `RarArchive`; `None` when the archive is opened for reading only.
///
/// The fields are grouped by role: [`SolidChain`] carries the shared LZ
/// window and its reset policy, [`Rar4Append`] the legacy append
/// bookkeeping, [`CompressionSettings`] the `-mt`/`-md` knobs,
/// [`MetadataSettings`] the `-ts*`/`-ow`/`-os`/`-htb` policy,
/// [`LocatorState`] the quick-open/recovery offset backfill and
/// [`OutputState`] the staged commit and volume counters.
#[derive(Default)]
pub(crate) struct WriteState {
    pub solid: SolidChain,
    pub rar4: Rar4Append,
    pub compression: CompressionSettings,
    pub meta: MetadataSettings,
    pub locator: LocatorState,
    pub output: OutputState,
}

/// Shared solid-chain state for one run (RAR5 and the legacy codecs).
pub(crate) struct SolidChain {
    /// Create a solid archive (shared LZ window across compressed members).
    pub mode: bool,
    /// How the solid chain is split (WinRAR `-s` modifiers `-sd`/`-sv`/`-se`).
    pub reset: crate::options::SolidReset,
    /// File extension of the last member added to the solid chain; used by
    /// `SolidReset::PerExtension` to detect when to reset the statistics.
    pub last_ext: Option<String>,
    /// Persistent RAR5 encoder state for solid archives.
    pub encoder_state: Option<crate::codec::lzss_huff::EncoderState>,
    /// Dictionary parameters `(comp_dict_size, dict_size_bytes)` of the
    /// current RAR5 solid chain's first member. The shared decoder window
    /// is fixed there (the reader builds one `DecoderState` from the chain
    /// head), so later members of the run are clamped to it; cleared by
    /// `RarArchive::reset_solid_chain`.
    pub chain_dict: Option<(u8, Option<u64>)>,
    /// Persistent RAR4 LZSS encoder for solid archives; the sliding window
    /// and Huffman table state carry across the members of a solid run.
    pub rar4_encoder: Option<crate::codec::legacy::rar29::encoder::Unpack29Encoder>,
    /// Persistent legacy (RAR 1.5/2.x) encoder for solid archives; see
    /// [`LegacySolidEncoder`]. `None` when the run has not started (STORE
    /// members and solid-extension resets drop it, rebuilding the chain).
    pub legacy_encoder: Option<LegacySolidEncoder>,
    /// The legacy member `unp_ver` the RAR4 write pipeline emits for this
    /// archive: 29 (RAR29, default) when the archive targets `v29`/`v36`,
    /// 20 for `v20`, 15 for `v15`. Drives member-codec dispatch in
    /// `add_rar4_data` and stamps every FILE_HEAD it writes.
    pub rar4_unp_ver: u8,
    /// True once the current RAR4 solid run has emitted a member, so the next
    /// compressed member is flagged as a chain continuation (`FHD_SOLID`).
    pub rar4_run_has_member: bool,
    /// WinRAR's archive-wide `FHD` dictionary/window bits for a RAR4 archive
    /// (see `format::rar4::write::dict_bits`), computed once a batch of
    /// members is known (`add_batch`) so every FILE_HEAD declares the same
    /// window WinRAR would. `None` when the member set is not known upfront
    /// (single-add streaming); emission then falls back to a per-member safe
    /// value.
    pub rar4_dict_bits: Option<u8>,
    /// Caller-requested RAR4 `-md` cap (FHD bits 0..=6), applied as
    /// `min(computed, cap)`; `None` keeps the size-based window.
    pub rar4_dict_bits_cap: Option<u8>,
}

impl Default for SolidChain {
    fn default() -> Self {
        Self {
            mode: false,
            reset: crate::options::SolidReset::Continuous,
            last_ext: None,
            encoder_state: None,
            chain_dict: None,
            rar4_encoder: None,
            legacy_encoder: None,
            rar4_unp_ver: 29,
            rar4_run_has_member: false,
            rar4_dict_bits: None,
            rar4_dict_bits_cap: None,
        }
    }
}

/// One member buffered for a deferred solid-archive append (RAR4 `-s`
/// continuation, which the writer cannot stream and repacks at close).
pub(crate) struct SolidAppendEntry {
    pub name: String,
    pub data: Vec<u8>,
    pub level: u8,
    pub ctime: Option<(u32, u32)>,
    pub atime: Option<(u32, u32)>,
    pub mtime: u32,
    pub mtime_ns: u32,
    /// Original host OS and raw attributes to re-emit with the member.
    pub attr: crate::platform::Rar4Attributes,
}

/// Legacy (RAR 1.5–4.x) append bookkeeping.
#[derive(Default)]
pub(crate) struct Rar4Append {
    /// Appending to an existing RAR4 archive that carried a NEWSUB recovery
    /// record: rebuild the record at close with this parity-sector count
    /// (the record's original strength; sector counts are not recoverable
    /// from a percent).
    pub rr_sectors: Option<u32>,
    /// Appending to a SOLID RAR4 archive defers to a whole-archive repack
    /// at close: the added members are buffered here (they cannot be
    /// streamed after a solid chain). `solid_append_entries` holds the
    /// buffered additions.
    pub solid_append: bool,
    /// Buffered additions for a deferred solid-append (see
    /// [`Self::solid_append`]).
    pub solid_append_entries: Vec<SolidAppendEntry>,
    /// Appending to a multi-volume RAR4 set defers to a whole-set repack at
    /// close (like [`Self::solid_append`], but the fresh archive keeps the
    /// set's volume size, numbering, solid flag and per-volume recovery
    /// records). The additions are buffered in `solid_append_entries`.
    pub multivolume_append: bool,
    /// Archive-comment text queued for a RAR4 create/repack writer: emitted
    /// as a NEWSUB `CMT` block right before the first member (create writes
    /// members to a stream, so the comment must be queued before the first
    /// add). `None` = no comment.
    pub writer_comment: Option<Vec<u8>>,
    /// Byte offset and raw bytes of the main header this writer emitted. A
    /// legacy (`unp_ver < 29`) archive keeps its comment *inside* that
    /// header, so a comment queued after creation has to be spliced in by
    /// rewriting it — legal only while nothing follows the header.
    pub main_header: Option<(u64, [u8; 13])>,
}

/// Compression knobs (`-mt`, `-md`, and the RAR7 test seam).
#[derive(Default)]
pub(crate) struct CompressionSettings {
    /// Per-archive compression thread count (`-mt`); `None` = process-global
    /// default. The compression pool is selected per thread count, so
    /// concurrent archives with different values never interfere.
    pub threads: Option<usize>,
    /// Requested dictionary log for compression (WinRAR `-md`);
    /// `None` = default selection.
    pub dict_size_log: Option<u8>,
    /// Requested dictionary size in bytes for RAR7 (v70) members
    /// (WinRAR `-md` above 4 GiB, up to the 126 GiB encoding limit).
    pub dict_size_bytes: Option<u64>,
    /// Force RAR7 (v70) member headers even below the 4 GiB threshold
    /// (test seam; see `CreateOptions::force_v70`).
    pub force_v70: bool,
    /// Largest member input size of the current batch (`add_batch`), in bytes.
    ///
    /// WinRAR sizes a solid chain's shared dictionary from the **largest**
    /// member of the set, not the first member written: the reader builds one
    /// window from the chain head's declared dictionary, so a head-sized
    /// window starves every later (larger) member. `None` for the single-member
    /// streaming API, which keeps each member's own selection.
    pub dict_basis: Option<u64>,
    /// Compression filter policy (`-mc`): automatic, disabled or forced
    /// delta / x86 filters.
    pub filters: crate::options::FilterOptions,
}

/// Member metadata policy (`-ts*`, `-ow`, `-os`, `-htb`).
pub(crate) struct MetadataSettings {
    /// Save creation/change time in the FILE_TIME extra record (`-tsc`).
    pub ctime: bool,
    /// Save last access time in the FILE_TIME extra record (`-tsa`).
    pub atime: bool,
    /// Access times observed before source hashing, keyed by input path
    /// (not by archive name: distinct inputs may occupy equal-name slots).
    pub original_atimes: std::collections::HashMap<PathBuf, std::time::SystemTime>,
    /// Save the modification time (`-tsm`; false with `-tsm-`/`-ts-`).
    pub mtime: bool,
    /// Save owner/group on Unix (`-ow`).
    pub owner: bool,
    /// Save NTFS alternate data streams (`-os`; Windows only).
    pub streams: bool,
    /// Ignore filesystem attributes and store predefined ones (`-ai`).
    pub ignore_attributes: bool,
    /// Save the archive's original name and creation time (`-ams`).
    pub save_archive_metadata: bool,
    /// Time to store in that record; `None` means the moment of writing.
    pub archive_metadata_time: Option<std::time::SystemTime>,
    /// The archive name a rebuild should record with `-ams`, since the staged
    /// volume set is written under a temporary first volume's name.
    pub archive_metadata_base: Option<String>,
    /// Store timestamps at 1-second precision (`-ts...1`).
    pub time_precision_seconds: bool,
    /// Write BLAKE2sp hash records for members.
    pub blake2: bool,
}

impl From<&crate::options::CreateOptions> for MetadataSettings {
    fn from(opts: &crate::options::CreateOptions) -> Self {
        Self {
            ctime: opts.save_ctime,
            atime: opts.save_atime,
            original_atimes: Default::default(),
            mtime: opts.save_mtime,
            owner: opts.save_owner,
            streams: opts.save_streams,
            ignore_attributes: opts.ignore_attributes,
            save_archive_metadata: opts.save_archive_metadata,
            archive_metadata_time: opts.archive_metadata_time,
            archive_metadata_base: opts.archive_metadata_base.clone(),
            time_precision_seconds: opts.time_precision == crate::options::TimePrecision::Seconds,
            blake2: opts.blake2,
        }
    }
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            ctime: false,
            atime: false,
            original_atimes: Default::default(),
            mtime: true,
            owner: false,
            streams: false,
            ignore_attributes: false,
            save_archive_metadata: false,
            archive_metadata_time: None,
            archive_metadata_base: None,
            time_precision_seconds: false,
            blake2: false,
        }
    }
}

/// Quick-open headers for a single volume. All insertion paths (new,
/// copied, or imported on append) use the same budget as a full scan.
#[derive(Default)]
pub(crate) struct QuickOpenCatalog {
    entries: Vec<(u64, Vec<u8>)>,
    reserved: u64,
    #[cfg(test)]
    visits: std::sync::atomic::AtomicUsize,
}

impl QuickOpenCatalog {
    pub(crate) fn cache(&mut self, offset: u64, header: &[u8], cost: u64) {
        self.entries.push((offset, header.to_vec()));
        self.reserved += cost;
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.reserved = 0;
    }

    pub(crate) fn reserved(&self) -> u64 {
        self.reserved
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &(u64, Vec<u8>)> {
        let entries = self.entries.iter();
        #[cfg(test)]
        let entries = entries.inspect(|_| {
            self.visits
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        });
        entries
    }

    #[cfg(test)]
    pub(crate) fn visits(&self) -> usize {
        self.visits.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Quick-open and recovery locator backfill positions.
#[derive(Default)]
pub(crate) struct LocatorState {
    /// Write a quick-open ("QO") service record at close time.
    pub quick_open: bool,
    /// Only write that record when the volume earns it: WinRAR's default,
    /// where a record is emitted iff some member's data run in the volume is
    /// longer than 4096 bytes. The main header still reserves its locator,
    /// exactly as WinRAR does when nothing is cached.
    pub quick_open_auto: bool,
    /// Whether the volume being written has already earned its record (the
    /// auto rule above). Cleared for every new volume by
    /// `start_next_volume`, since no entry of one volume is visible from the
    /// next.
    pub quick_open_hit: bool,
    /// Member data (packed) written to the current volume so far. The automatic
    /// rule keys on the volume's *total* run, so many small members can still
    /// earn the record; reset per volume by `start_next_volume`.
    pub volume_data_run: u64,
    /// Reserved width of the QO/RR offset fields, when the caller supplied a
    /// size estimate (WinRAR's byte layout); `None` uses the default.
    pub offset_width: Option<usize>,
    /// Cached (offset, full header bytes) of file headers for quick-open.
    pub quick_open_entries: QuickOpenCatalog,
    /// File offset of the quick-open offset vint inside the main header's
    /// locator record (preallocated, patched at close time).
    pub qo_offset_field_pos: Option<u64>,
    /// File offset of the main archive header (for the recovery-record
    /// locator patch written at close time).
    pub main_header_start: Option<u64>,
    /// File offset of the recovery-record offset vint inside the main
    /// header's locator record (preallocated, patched at close time).
    pub rr_offset_field_pos: Option<u64>,
}

/// Only the final fragment on the current RAR 1.4 volume can still be
/// linked to a successor. The empty continuation keeps the file checksum;
/// the old header will need the cumulative on-disk checksum instead.
pub(crate) struct Rar13TailPatch {
    pub volume_index: usize,
    pub header_offset: u64,
    pub flags: u8,
    pub packed_checksum: u16,
    pub continuation_header: Vec<u8>,
}

/// RAR 1.5/2.x have no ENDARC either. Keep only the last FILE_HEAD,
/// not the payload, for a possible empty continuation on the next volume.
pub(crate) struct LegacyTailPatch {
    pub offset: u64,
    pub header: Vec<u8>,
    pub packed_crc: u32,
}

/// Staged-commit and volume counters.
#[derive(Default)]
pub(crate) struct OutputState {
    /// Staged write target during an uncommitted create/append: the data
    /// goes to temporary sibling files and is moved over the final paths
    /// only after `close` succeeds, so a failed or interrupted operation
    /// never leaves a partial archive at the final path.
    pub pending: Option<PendingCommit>,
    /// Volume size limit for multi-volume creation (None = single volume).
    /// When `volume_sizes` is non-empty, this is the *current* volume's size
    /// and is refreshed by `RarArchive::advance_volume_size`.
    pub volume_size: Option<u64>,
    /// WinRAR's repeated `-v`: per-volume sizes, the last one repeating.
    pub volume_sizes: Vec<u64>,
    /// RAR5 only: the `.rev` protection ratio carried over by a deferred
    /// multi-volume append as `(recovery volumes, data volumes)`. Used at
    /// close to rescale the regenerated recovery set to the new volume count
    /// instead of dropping it (or keeping the old, now-wrong count).
    pub recovery_ratio: Option<(u32, u32)>,
    /// RAR4 only (WinRAR `-vn`): name the volume set the old way —
    /// `{base}.rar`/`{base}.rNN` instead of the zero-padded
    /// `{base}.partNN.rar` — and leave `MHD_NEWNUMBERING` clear. RAR 1.3/1.4
    /// always use the old names and ignore this.
    pub old_numbering: bool,
    /// Internal: demote a `-v` set that turns out to hold a single volume to
    /// the plain `{base}.rar` (no volume flag, short `ENDARC`). `true` for a
    /// user create; the RAR4 multi-volume edit/append repack clears it so the
    /// set keeps its `.partNN.rar` shape (see
    /// [`crate::options::CreateOptions::demote_single_volume`]).
    pub demote_single_volume: bool,
    /// Current volume number during creation (1-indexed).
    pub current_volume: usize,
    /// Bytes written in the current volume during creation.
    pub bytes_written: u64,
    /// RAR 1.3/1.4 create: the signature is written at open and the main
    /// header is deferred until the archive comment is known (first member
    /// or close).
    pub rar13_header_pending: bool,
    pub rar13_tail_patch: Option<Rar13TailPatch>,
    pub legacy_tail_patch: Option<LegacyTailPatch>,
}

/// An NTFS alternate data stream ("STM" service record) attached to an
/// archive member: the member index, the stream name (with the leading
/// colon, e.g. `:Zone.Identifier`), the stream payload location and its
/// compression parameters (the payload may be RAR5-compressed).
///
/// Fields are only read back on Windows (extraction restores streams via
/// `file:name`); on other platforms they are parsed and stored but never
/// consumed, so dead-code linting is relaxed there.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone)]
pub(crate) struct StreamRecord {
    pub owner_index: usize,
    /// Volume file holding the "STM" block (0 = the primary stream); a
    /// multi-volume write can push the record into a later volume.
    pub volume_index: usize,
    pub name: String,
    pub data_offset: u64,
    pub data_size: u64,
    pub unpacked_size: u64,
    pub method: u8,
    pub dict_size_log: u8,
    /// Stored CRC32 over the decoded stream payload.
    pub crc32: Option<u32>,
    /// Encryption parameters from the stream block's ENCR extra record.
    pub params: Option<crypto::EncryptionParams>,
}

/// Staged write target: new archive data is written to temporary sibling
/// files first and moved over the final paths on successful close.
pub(crate) enum PendingCommit {
    /// Single-volume write: the temporary file staged for the final path.
    Single(PathBuf),
    /// Multi-volume write: volumes are staged as `{tmp_base}.partN.rar`
    /// (in `parent`) and moved to `{final_base}.partN.rar` on close.
    Volumes {
        parent: PathBuf,
        tmp_base: String,
        final_base: String,
    },
}
