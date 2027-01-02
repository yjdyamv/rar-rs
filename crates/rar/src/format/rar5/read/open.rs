//! RAR5 block scanning, quick-open resolution and catalog building.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::engine::{EntryMetadata, ReadEngine, StreamRecord};
use crate::error::{RarError, RarResult};
use crate::format::dispatch::read::{
    MAX_CATALOG_ENTRIES, MAX_MEMBER_CHUNKS, check_chunk_cap, check_entry_cap,
};
use crate::format::rar5::headers::{
    ArchiveHeader, BlockMeta, RawBlock, parse_service_block_name, quick_open,
};
use crate::format::rar5::{
    BLOCK_FLAG_DATA_CONTINUE_TO, BLOCK_FLAG_DATA_CONTINUES, BLOCK_TYPE_ARCHIVE_HEADER,
    BLOCK_TYPE_ENCRYPT_HEADER, BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_FILE_HEADER,
    BLOCK_TYPE_SERVICE_HEADER, MAX_METADATA_BYTES, RAR5_SIGNATURE,
};
use crate::model::{DataChunk, FileHeader};

/// Builds the member catalog from one or more volume sources.
///
/// One block walk serves single-volume archives and volume sets: a
/// single-volume archive is a one-element source list, so continuation
/// merging, the entry/chunk ceilings and "STM" ownership behave identically
/// by volume count.
struct CatalogBuilder {
    entries: Vec<EntryMetadata>,
    streams: Vec<StreamRecord>,
    pending: Option<EntryMetadata>,
    /// Owner of a "STM" record that may appear after its member's final
    /// chunk (in any volume).
    last_file_index: Option<usize>,
    archive_solid: bool,
    quick_open_present: bool,
    header_encrypted: bool,
    max_entries: usize,
    max_chunks: usize,
    /// Key-derivation strength ceiling for the archive-level encryption record
    /// (see `ExtractOptions::max_kdf_strength`).
    max_kdf_strength: u8,
    /// Set when a salvage scan had to resync past a corrupt block.
    damaged: bool,
    /// Set when the main archive header's CRC failed but its body parsed.
    main_damaged: bool,
    /// Set when the end-of-archive block's CRC failed. The body still parses,
    /// so the walk stops normally; WinRAR reports `Corrupt header is found`
    /// and exits 3 instead of accepting the file.
    end_damaged: bool,
    /// Service record the scan could not finish because the file ended
    /// inside it.
    truncated_service: Option<String>,
    /// Set when the walk ran into the end of the source *inside* a block:
    /// a header cut short, or a declared data area past the file. A source
    /// that simply ends between two blocks is fine (WinRAR accepts a file
    /// whose end-of-archive block is missing entirely), so this can only be
    /// set where bytes were still expected.
    truncated_mid_block: bool,
    /// Set once a main archive header has been seen. A stream that never
    /// carries one (e.g. a file holding only the 8-byte signature) is not a
    /// valid archive; without this check it scanned to an empty catalog and
    /// `t`/`l` reported success on a corrupt file.
    saw_main: bool,
    /// The main header declares a volume set (bit 0) — set even when only
    /// one part is on disk, which is what the listing's `, volume` label
    /// needs.
    volume_set: bool,
    confirmed_volumes: usize,
    protected_volumes: usize,
    expects_next: bool,
}

impl CatalogBuilder {
    fn new(max_entries: usize, max_chunks: usize, max_kdf_strength: u8) -> Self {
        Self {
            entries: Vec::new(),
            streams: Vec::new(),
            pending: None,
            last_file_index: None,
            archive_solid: false,
            quick_open_present: false,
            header_encrypted: false,
            max_entries,
            max_chunks,
            max_kdf_strength,
            damaged: false,
            main_damaged: false,
            end_damaged: false,
            truncated_service: None,
            truncated_mid_block: false,
            saw_main: false,
            volume_set: false,
            confirmed_volumes: 0,
            protected_volumes: 0,
            expects_next: false,
        }
    }

    /// Walk one source (a volume file, or the single-volume archive stream)
    /// positioned right after its signature. `volume_index` is recorded on
    /// every chunk so member data is read back from the right volume;
    /// `volume_len` bounds declared data areas against the real file.
    ///
    /// Returns when the source's end-of-archive block is reached, when a
    /// declared data area runs past the source, or at EOF.
    ///
    /// With `salvage`, a corrupt plaintext block header does not abort the
    /// walk: the scanner resyncs to the next structurally valid block and
    /// keeps whatever still parses, so a damaged archive yields the members
    /// around the damage (WinRAR's `rar r` behavior). Header-encrypted streams
    /// (where the block key is known) and real I/O errors still abort.
    /// Returns whether the walk stopped at the end-of-archive block, which is
    /// the only proof that no member follows the last one it parsed.
    fn scan_source<R: Read + Seek>(
        &mut self,
        stream: &mut R,
        volume_index: usize,
        volume_len: u64,
        password: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        salvage: bool,
    ) -> RarResult<bool> {
        // None until this source's plaintext archive-level encryption header
        // arrives (header-encrypted archives: every block after it is
        // `[IV][AES-256-CBC header]`; volume sets repeat the header on every
        // volume, so the key is re-derived per source).
        let mut encr_key: Option<[u8; 32]> = None;
        let expected = volume_index == 0 || std::mem::take(&mut self.expects_next);

        loop {
            let block_start = stream.stream_position()?;
            // A salvage walk reads headers tolerantly: a header whose CRC32
            // failed but whose body parses is damage to report, not a member
            // to drop (WinRAR keeps listing/extracting around it).
            let meta = match if salvage {
                crate::format::rar5::headers::read_block_tolerant(stream, encr_key.as_ref())
            } else {
                crate::format::rar5::headers::read_block(stream, encr_key.as_ref())
            } {
                Ok(Some(meta)) => meta,
                Ok(None) => {
                    if block_start < volume_len
                        && let Some(name) = classify_service_at(stream, block_start, volume_len)?
                    {
                        self.truncated_service = Some(name);
                    } else if block_start < volume_len {
                        // Bytes remain but no block header starts here: the
                        // file stops inside a block.
                        self.truncated_mid_block = true;
                    }
                    return Ok(false);
                }
                Err(error) => {
                    // A corrupt end-of-archive block is damage to report, not
                    // a reason to fall back to the salvage scan: official
                    // lists the archive and answers `Corrupt header is found`
                    // (3), while the salvage rescan would call it a truncated
                    // file (1). The strict reader rejects a bad CRC, so peek
                    // again tolerantly at the same offset.
                    if !salvage {
                        stream.seek(SeekFrom::Start(block_start))?;
                        let damaged_end = matches!(
                            crate::format::rar5::headers::read_block_tolerant(
                                stream,
                                encr_key.as_ref()
                            ),
                            Ok(Some(meta))
                                if meta.damaged && meta.block_type == BLOCK_TYPE_END_ARCHIVE
                        );
                        stream.seek(SeekFrom::Start(block_start))?;
                        if damaged_end {
                            self.damaged = true;
                            self.end_damaged = true;
                            return Ok(true);
                        }
                    }
                    // A header that ran out of bytes means the file ends
                    // inside a block (WinRAR's "Unexpected end of archive"),
                    // which is not the same as a corrupt block mid-file.
                    if stream.stream_position().unwrap_or(block_start) >= volume_len {
                        self.truncated_mid_block = true;
                    }
                    let salvageable =
                        salvage && encr_key.is_none() && !matches!(error, RarError::Io(_));
                    if !salvageable {
                        return Err(error);
                    }
                    // A corrupt block invalidates any pending continuation.
                    self.pending = None;
                    self.damaged = true;
                    match crate::format::rar5::headers::resync_plain_block(
                        stream,
                        block_start + 1,
                        volume_len,
                    )? {
                        Some(meta) => meta,
                        None => return Ok(false),
                    }
                }
            };
            if cancel.is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(RarError::Cancelled);
            }
            let raw = &meta.raw;
            let stream_pos = stream.stream_position()?;

            match raw.block_type {
                BLOCK_TYPE_ARCHIVE_HEADER => {
                    self.saw_main = true;
                    if meta.damaged {
                        self.damaged = true;
                        self.main_damaged = true;
                    }
                    let ah = ArchiveHeader::from_raw(raw)?;
                    if encr_key.is_some() && !meta.damaged && self.protected_volumes == volume_index
                    {
                        self.protected_volumes += 1;
                    }
                    if crate::format::rar5::headers::locator_quick_open_offset(&ah.extra_data)
                        .is_some_and(|offset| offset != 0)
                    {
                        self.quick_open_present = true;
                    }
                    if ah.flags & crate::format::rar5::ARCHIVE_FLAG_SOLID != 0 {
                        self.archive_solid = true;
                    }
                    if ah.flags & crate::format::rar5::ARCHIVE_FLAG_VOLUME != 0
                        || ah.volume_number.is_some()
                    {
                        self.volume_set = true;
                        if expected
                            && !meta.damaged
                            && self.confirmed_volumes == volume_index
                            && ah.flags & crate::format::rar5::ARCHIVE_FLAG_VOLUME != 0
                            && ah.volume_number.unwrap_or(0) == volume_index as u64
                        {
                            self.confirmed_volumes += 1;
                        }
                    }
                }
                BLOCK_TYPE_FILE_HEADER => {
                    check_entry_cap(self.entries.len(), self.max_entries)?;
                    let fh = FileHeader::from_raw(raw, stream_pos)?;
                    if meta.damaged {
                        // The header survived resync only because its body
                        // still parses; report it and keep the member.
                        self.damaged = true;
                    }
                    let continues_from = raw.flags & BLOCK_FLAG_DATA_CONTINUES != 0;
                    let continues_to = raw.flags & BLOCK_FLAG_DATA_CONTINUE_TO != 0;

                    let chunk = DataChunk {
                        volume_index,
                        data_offset: fh.data_offset,
                        packed_size: fh.packed_size,
                        crc32_val: fh.crc32_val,
                        is_final: !continues_to,
                        extra_data: fh.extra_data.clone(),
                    };

                    if continues_from {
                        if let Some(ref mut entry) = self.pending {
                            check_chunk_cap(
                                entry.chunks.len(),
                                self.max_chunks,
                                &entry.header.name,
                            )?;
                            entry.chunks.push(chunk);
                            if !continues_to {
                                // Final chunk: total packed size and the
                                // final chunk's CRC (MAC'd when encrypted).
                                // For encrypted members the final chunk also
                                // carries the full extra records (encryption
                                // with the hash-key MAC bit, BLAKE2sp hash,
                                // time); the reader must verify with those,
                                // so merge them in when present.
                                let total_packed: u64 =
                                    entry.chunks.iter().map(|c| c.packed_size).sum();
                                entry.header.packed_size = total_packed;
                                entry.header.unpacked_size = fh.unpacked_size;
                                entry.header.file_flags = fh.file_flags;
                                entry.header.crc32_val = fh.crc32_val;
                                if !fh.extra_data.is_empty() {
                                    entry.header.extra_data = fh.extra_data.clone();
                                    entry.header.hash_type = fh.hash_type;
                                    entry.header.hash_value = fh.hash_value;
                                    entry.header.mtime_ns = fh.mtime_ns;
                                    entry.header.owner = fh.owner.clone();
                                    entry.header.group = fh.group.clone();
                                    entry.header.version = fh.version;
                                }
                                self.entries.push(self.pending.take().unwrap());
                                self.last_file_index = Some(self.entries.len() - 1);
                            }
                        } else if salvage {
                            // A listing opened from a later volume after a
                            // missing part still shows the continuation's
                            // name/size: publish the observed chunks as an
                            // entry marked as starting in an earlier volume.
                            let mut entry = EntryMetadata {
                                header: fh,
                                chunks: vec![chunk],
                                damaged: meta.damaged,
                                leading_chunk_missing: true,
                            };
                            entry.header.packed_size =
                                entry.chunks.iter().map(|c| c.packed_size).sum();
                            if continues_to {
                                self.pending = Some(entry);
                            } else {
                                self.entries.push(entry);
                                self.last_file_index = Some(self.entries.len() - 1);
                            }
                        } else {
                            // A continuation fragment with no start: the volume
                            // holding the member's first part is missing (or the
                            // stream begins mid-member). Dropping it silently left
                            // `t`/`x` reporting success on a broken set. Mirrors
                            // RAR4's `SplitMerge` `ContinuationWithoutStart`.
                            return Err(RarError::missing_volume(
                                fh.name.clone(),
                                format!(
                                    "archive is missing a volume: member '{}' starts before the first volume",
                                    fh.name
                                ),
                            ));
                        }
                    } else if continues_to {
                        self.pending = Some(EntryMetadata {
                            header: fh,
                            chunks: vec![chunk],
                            damaged: meta.damaged,
                            leading_chunk_missing: false,
                        });
                    } else {
                        self.entries.push(EntryMetadata {
                            header: fh,
                            chunks: vec![chunk],
                            damaged: meta.damaged,
                            leading_chunk_missing: false,
                        });
                        self.last_file_index = Some(self.entries.len() - 1);
                    }
                }
                BLOCK_TYPE_SERVICE_HEADER
                    if raw.flags & crate::format::rar5::BLOCK_FLAG_DEPENDS_PREV != 0 =>
                {
                    // NTFS stream record ("STM") owned by the preceding
                    // member; the record can sit in a later volume than the
                    // start of that member's data, so both the owner index
                    // and the volume index are recorded.
                    let name = parse_service_block_name(&meta.raw.header_data)?;
                    if name.as_deref() == Some("STM")
                        && let Some(owner_index) = self.last_file_index
                    {
                        self.record_member_stream(&meta.raw, owner_index, volume_index)?;
                    }
                }
                BLOCK_TYPE_END_ARCHIVE => {
                    // Parsed for validation, like the volume-set walker
                    // always did; the walker stops at the end block.
                    let end = crate::format::rar5::headers::EndOfArchiveHeader::from_raw(raw)?;
                    self.expects_next =
                        !meta.damaged && end.flags & crate::format::rar5::END_FLAG_NEXT_VOLUME != 0;
                    if meta.damaged {
                        // The end block is read tolerantly like every other
                        // header, so a CRC failure only shows up here. WinRAR
                        // answers `Corrupt header is found` (3) rather than
                        // listing the archive silently.
                        self.damaged = true;
                        self.end_damaged = true;
                    }
                    return Ok(true);
                }
                BLOCK_TYPE_ENCRYPT_HEADER => {
                    self.header_encrypted = true;
                    encr_key = Some(crate::format::rar5::headers::derive_header_key(
                        raw,
                        password,
                        self.max_kdf_strength,
                    )?);
                }
                _ => {}
            }

            if raw.data_size > 0
                && !crate::format::dispatch::seek_past_data_area(stream, meta.data_end, volume_len)?
            {
                // The declared data area runs past the file: the member's
                // payload was cut, which WinRAR reports as a truncated
                // archive rather than a corrupt one.
                self.truncated_mid_block = true;
                return Ok(false);
            }
        }
    }

    /// Record one "STM" service block as an NTFS alternate data stream owned
    /// by `owner_index` and stored in `volume_index` (0 = the primary
    /// stream). `-p` streams carry their own ENCR record; the password is
    /// only needed at read time, so listing works on locked archives like it
    /// does for encrypted members.
    fn record_member_stream(
        &mut self,
        raw: &RawBlock,
        owner_index: usize,
        volume_index: usize,
    ) -> RarResult<()> {
        let extra = crate::format::rar5::headers::block_extra_area(&raw.header_data)?;
        if let Some(stream_name) = crate::format::rar5::headers::parse_service_subdata(&extra)
            && !stream_name.is_empty()
            && let Some((unpacked_size, method, dict_size_log, crc32)) =
                crate::format::rar5::headers::parse_stream_params(&raw.header_data)
        {
            let params = crate::crypto::parse_encryption_extra(&extra)?;
            self.streams.push(StreamRecord {
                owner_index,
                volume_index,
                name: String::from_utf8_lossy(&stream_name).into_owned(),
                data_offset: raw.data_offset,
                data_size: raw.data_size,
                unpacked_size,
                method,
                dict_size_log,
                crc32,
                params,
            });
        }
        Ok(())
    }
}

/// The archive's leading blocks: the parsed main archive header plus the
/// verbatim bytes of a leading plaintext encryption header (header-encrypted
/// archives), which rewrites re-emit.
pub(crate) struct MainHeader {
    /// The raw block envelope of the main archive header.
    pub(crate) meta: BlockMeta,
    /// The parsed archive-level fields.
    pub(crate) parsed: ArchiveHeader,
    /// Verbatim bytes of the leading plaintext encryption header, when the
    /// archive has one.
    pub(crate) encrypt_header: Option<Vec<u8>>,
}

/// Read the archive start: the optional plaintext encryption header
/// (verifying the password and keeping its key for the following blocks),
/// then the main archive header. `reader` may be positioned anywhere;
/// this seeks to the archive start (after any SFX stub) and leaves it
/// right after the main header.
///
/// Append, lock, rewrite planning and the locked check all read the start
/// through this opener, so the encryption branch and the missing-header
/// error exist once. A caller that already scanned an archive resets the
/// encryption state (`clear_archive_encryption`) before calling it.
pub(crate) fn read_main_header<R: Read + Seek>(
    cx: &mut dyn ReadEngine,
    reader: &mut R,
) -> RarResult<MainHeader> {
    reader.seek(SeekFrom::Start(
        cx.sfx_offset() + RAR5_SIGNATURE.len() as u64,
    ))?;
    let missing = || RarError::format("archive is missing the main header");
    // The leading block is always plaintext: an `-hp` archive starts with a
    // plaintext ENCR header (it carries the salt the key is derived from),
    // followed by the encrypted main header. Reading it with a key that an
    // earlier open already derived (e.g. when `lock()` re-reads the header)
    // would decrypt plaintext bytes and fail the header CRC.
    let first = crate::format::rar5::headers::read_block(reader, None)?.ok_or_else(missing)?;
    match first.block_type {
        BLOCK_TYPE_ENCRYPT_HEADER => {
            let params = crate::format::rar5::headers::parse_archive_encrypt_header(&first.raw)?;
            cx.handle_archive_encrypt_header(params)?;
            let meta = crate::format::rar5::headers::read_block(
                reader,
                crate::format::rar5::read::verify::archive_block_key(cx)?.as_ref(),
            )?
            .ok_or_else(missing)?;
            if meta.block_type != BLOCK_TYPE_ARCHIVE_HEADER {
                return Err(missing());
            }
            let parsed = ArchiveHeader::from_raw(&meta.raw)?;
            Ok(MainHeader {
                meta,
                parsed,
                encrypt_header: Some(first.header_bytes),
            })
        }
        BLOCK_TYPE_ARCHIVE_HEADER => {
            let parsed = ArchiveHeader::from_raw(&first.raw)?;
            Ok(MainHeader {
                meta: first,
                parsed,
                encrypt_header: None,
            })
        }
        _ => Err(missing()),
    }
}

/// Full RAR5 scan: one catalog walk serves single-volume archives and
/// volume sets.
pub(crate) fn open_read_rar5(cx: &mut dyn ReadEngine) -> RarResult<()> {
    rebuild_catalog(cx)
}

/// RAR5 quick-open: read only the main archive header, resolve the
/// quick-open record through the locator, and parse the cached file
/// headers. Falls back to a full scan when the archive has no usable
/// quick-open record (multi-volume, header-encrypted, no QO written,
/// or a corrupt record).
pub(crate) fn open_read_quick_rar5(cx: &mut dyn ReadEngine) -> RarResult<()> {
    if cx.volume_paths().len() > 1 {
        return rebuild_catalog(cx);
    }
    if !try_quick_open_entries(cx)? {
        // The full scan starts at the archive start again, so the
        // leading plaintext blocks the quick-open probe consumed (e.g.
        // a -hp encryption header) are seen.
        rebuild_catalog(cx)?;
    }
    Ok(())
}

/// Try to populate the catalog from the quick-open record.
/// Returns `Ok(false)` when the archive has no usable record (the
/// caller falls back to the full scan). QO-specific corruption falls
/// back too; only genuine I/O errors propagate.
fn try_quick_open_entries(cx: &mut dyn ReadEngine) -> RarResult<bool> {
    // Header-encrypted archives keep the record's header and data area under
    // the archive key, so the leading `ENCR` block has to be resolved before
    // anything else can be read.
    let start = cx_sfx_start(cx)?;
    let first = {
        let stream = cx.stream_mut()?;
        stream.seek(SeekFrom::Start(start))?;
        crate::format::rar5::headers::read_block(stream, None)?
    };
    let Some(first) = first else {
        return Ok(false);
    };
    let (ah, main_start, key) = if first.block_type == BLOCK_TYPE_ENCRYPT_HEADER {
        cx.read_ctx_mut().header_encrypted = true;
        let params = crate::format::rar5::headers::parse_archive_encrypt_header(&first.raw)?;
        let Some(password) = cx.password() else {
            return Ok(false);
        };
        if !params.verify_password(password) {
            return Ok(false);
        }
        let key = params.derive_keys(password)?.key;
        let main = {
            let stream = cx.stream_mut()?;
            stream.seek(SeekFrom::Start(first.data_end))?;
            crate::format::rar5::headers::read_block(stream, Some(&key))?
        };
        let Some(main) = main else {
            return Ok(false);
        };
        if main.block_type != BLOCK_TYPE_ARCHIVE_HEADER {
            return Ok(false);
        }
        (
            ArchiveHeader::from_raw(&main.raw)?,
            main.block_start,
            Some(key),
        )
    } else if first.block_type == BLOCK_TYPE_ARCHIVE_HEADER {
        (
            ArchiveHeader::from_raw(&first.raw)?,
            first.block_start,
            None,
        )
    } else {
        return Ok(false);
    };
    if ah.flags & crate::format::rar5::ARCHIVE_FLAG_SOLID != 0 {
        cx.set_archive_solid(true);
    }
    if ah.flags & crate::format::rar5::ARCHIVE_FLAG_VOLUME != 0 || ah.volume_number.is_some() {
        cx.read_ctx_mut().volume_set = true;
    }
    let Some(qo_rel) = crate::format::rar5::headers::locator_quick_open_offset(&ah.extra_data)
    else {
        return Ok(false);
    };
    // Locator offsets are relative to the start of the main header block,
    // which sits behind the ENCR block when headers are encrypted.
    let qo_abs = main_start.saturating_add(qo_rel);
    let stream = cx.stream_mut()?;
    let file_len = crate::format::dispatch::stream_len(stream)?;
    stream.seek(SeekFrom::Start(qo_abs))?;
    // A corrupt QO block (bad CRC, malformed header) must fall back to
    // the full scan like a corrupt payload does; only I/O errors
    // propagate.
    let qo = match crate::format::rar5::headers::read_block(stream, key.as_ref()) {
        Ok(Some(qo)) => qo,
        Ok(None) => {
            if qo_abs < file_len {
                cx.read_ctx_mut().truncated_service =
                    classify_service_at(stream, qo_abs, file_len)?;
            }
            return Ok(false);
        }
        Err(RarError::Io(error)) => return Err(RarError::Io(error)),
        Err(_) => {
            if qo_abs < file_len {
                cx.read_ctx_mut().truncated_service =
                    classify_service_at(stream, qo_abs, file_len)?;
            }
            return Ok(false);
        }
    };
    if qo.block_type != BLOCK_TYPE_SERVICE_HEADER {
        return Ok(false);
    }
    // The QO payload must fit entirely in memory; a hand-made header can
    // declare any size, so it is capped like every other service payload.
    if qo.raw.data_size > MAX_METADATA_BYTES {
        return Ok(false);
    }
    stream.seek(SeekFrom::Start(qo.data_offset))?;
    // Grown by the read rather than pre-sized: `take` bounds how much can
    // arrive, so the declared size alone never drives an allocation.
    let mut payload = Vec::new();
    stream
        .take(qo.raw.data_size)
        .read_to_end(&mut payload)
        .map_err(RarError::Io)?;
    if payload.len() as u64 != qo.raw.data_size {
        if qo_abs < file_len {
            cx.read_ctx_mut().truncated_service = classify_service_at(stream, qo_abs, file_len)?;
        }
        return Ok(false);
    }
    if let Some(key) = key.as_ref() {
        payload = match unseal_service_payload(&payload, key) {
            Some(plain) => plain,
            None => return Ok(false),
        };
    }
    match parse_quick_open_payload(&payload, qo_abs) {
        Ok(entries) if !entries.is_empty() => {
            cx.read_ctx_mut().solid_cursor = None;
            cx.replace_catalog(entries);
            cx.read_ctx_mut().quick_open_present = true;
            cx.read_ctx_mut().quick_open_catalog = true;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Guarantee that the catalog came from a full block scan, so the
/// service records the quick-open payload does not cache ("STM" NTFS
/// streams) are discovered. No-op unless the catalog came from the
/// quick-open record. The scan reads headers only: payload areas are
/// skipped with seeks, never loaded.
///
/// The scan can reorder members relative to the cached catalog, and the
/// catalog token is deliberately *not* rotated here: [`crate::EntryId`]s
/// carry the member's packed-payload offset and are re-resolved by
/// identity (see `EntryId::resolve`), so IDs issued from the
/// cached listing survive the reorder while an ID whose member the scan
/// no longer contains still fails as stale.
pub(crate) fn ensure_full_catalog(cx: &mut dyn ReadEngine) -> RarResult<()> {
    if !cx.read_ctx().quick_open_catalog {
        return Ok(());
    }
    rebuild_catalog(cx)
}

/// Replace a catalog that is only a partial view with the complete one.
///
/// The quick-open record is not the whole member list: WinRAR caches a file
/// header only when the member's packed data run exceeds a threshold
/// (4 KiB), so directories, zero-byte members and small files are missing
/// from it — and so are archives whose members are all small. A catalog
/// built from it is therefore fine for extracting a named member (its
/// header is cached by construction) but wrong for listing, and also wrong
/// for a full extraction, which is what [`ensure_full_catalog`] already
/// guards.
///
/// Unlike that guard this one keys off whether a scan reached the
/// end-of-archive block ([`crate::engine::ReadState::catalog_complete`]),
/// not off the catalog's origin: a truncated archive ends the scan early
/// and stays incomplete rather than being rescanned forever.
pub(crate) fn ensure_complete_catalog(cx: &mut dyn ReadEngine) -> RarResult<()> {
    if cx.read_ctx().catalog_complete {
        return Ok(());
    }
    match rebuild_catalog(cx) {
        Ok(()) => Ok(()),
        // The record exists precisely to answer this command when the block
        // walk cannot: WinRAR lists a `-qo` archive whose real file header is
        // corrupt, because the cached copy of that header is still intact
        // (and exits 0). Keep the cached catalog instead of failing the
        // listing. Header-encrypted archives carry a sealed QO record, but a
        // wrong or missing password keeps the key from being derived, so the
        // follow-up scan reports the password error rather than masking it.
        //
        // A set with a missing part lands here too, and listing it is right:
        // official `l` prints the members the present volumes carry and exits 0
        // while `t`/`x` report the absent part and exit 6 (measured on 6.23 and
        // 7.30). The refusal lives in the CLI's strict opener, not here.
        Err(_) if cx.read_ctx().quick_open_catalog => Ok(()),
        Err(error) => Err(error),
    }
}

/// Rebuild the catalog from every volume (a single-volume archive is one
/// source): the single-volume stream is rewound to the archive start,
/// while volume sets are reopened from the volume paths.
fn rebuild_catalog(cx: &mut dyn ReadEngine) -> RarResult<()> {
    rebuild_catalog_capped(cx, MAX_CATALOG_ENTRIES, MAX_MEMBER_CHUNKS, false)
}

/// [`rebuild_catalog`] tolerating corrupt block headers: the scanner resyncs
/// past them and the catalog keeps the members that still parse. Used by
/// `rar r`'s reconstruct fallback on a damaged archive.
pub(crate) fn rebuild_catalog_salvage(cx: &mut dyn ReadEngine) -> RarResult<()> {
    rebuild_catalog_capped(cx, MAX_CATALOG_ENTRIES, MAX_MEMBER_CHUNKS, true)
}

/// [`rebuild_catalog`] with explicit entry/chunk ceilings. A crafted
/// volume set can keep adding FILE_HEAD blocks while the catalog grows
/// without bound (the headers on disk are tiny, the entry objects are
/// not), and a single continuing member is likewise bounded so its chunk
/// vector cannot grow without limit.
/// Detect a file that ends inside the quick-open record.
///
/// The record lives at a locator-declared offset, after the member data and
/// the end block, so the sequential scan never reaches it. This check reads
/// the main header for that offset and compares the record's declared size
/// with the bytes actually present, which is what WinRAR reports.
fn detect_qo_truncation(cx: &mut dyn ReadEngine) -> RarResult<Option<String>> {
    let base = cx.sfx_offset() + RAR5_SIGNATURE.len() as u64;
    let stream = cx.stream_mut()?;
    let saved = stream.stream_position()?;
    let result = (|| {
        stream.seek(SeekFrom::Start(base))?;
        let Some(meta) = crate::format::rar5::headers::read_block(stream, None)? else {
            return Ok(None);
        };
        if meta.block_type != BLOCK_TYPE_ARCHIVE_HEADER {
            return Ok(None);
        }
        let ah = ArchiveHeader::from_raw(&meta.raw)?;
        let Some(rel) = crate::format::rar5::headers::locator_quick_open_offset(&ah.extra_data)
        else {
            return Ok(None);
        };
        let qo_abs = base.saturating_add(rel);
        let len = crate::format::dispatch::stream_len(stream)?;
        if qo_abs >= len {
            return Ok(None);
        }
        stream.seek(SeekFrom::Start(qo_abs))?;
        match crate::format::rar5::headers::read_block(stream, None) {
            Ok(Some(record)) if record.block_type == BLOCK_TYPE_SERVICE_HEADER => {
                let end = record.data_offset.saturating_add(record.raw.data_size);
                if end > len {
                    classify_service_at(stream, qo_abs, len)
                } else {
                    Ok(None)
                }
            }
            Ok(Some(_)) => Ok(None),
            Ok(None) | Err(_) => classify_service_at(stream, qo_abs, len),
        }
    })();
    let _ = stream.seek(SeekFrom::Start(saved));
    result
}

/// Name the service record a cut archive ends inside.
///
/// The block header may itself be incomplete, so its type and name fields
/// cannot be parsed; the file tail usually still carries the record's name
/// bytes, which is what WinRAR prints.
fn classify_service_at<R: Read + Seek>(
    stream: &mut R,
    block_start: u64,
    file_len: u64,
) -> RarResult<Option<String>> {
    const TAIL: u64 = 256;
    let start = block_start.min(file_len);
    let len = (file_len - start).min(TAIL) as usize;
    if len == 0 {
        return Ok(None);
    }
    stream.seek(SeekFrom::Start(start))?;
    let mut tail = vec![0u8; len];
    stream.read_exact(&mut tail)?;
    let name = if tail.windows(3).any(|w| w == b"CMT") {
        "archive comment"
    } else if tail.windows(2).any(|w| w == b"QO") {
        "quick open information"
    } else if tail.windows(2).any(|w| w == b"RR") {
        "recovery record"
    } else if tail.windows(3).any(|w| w == b"STM") {
        "NTFS stream"
    } else {
        "service information"
    };
    Ok(Some(name.to_string()))
}

fn rebuild_catalog_capped(
    cx: &mut dyn ReadEngine,
    max_entries: usize,
    max_chunks: usize,
    salvage: bool,
) -> RarResult<()> {
    let kdf_cap = cx.read_ctx().read_limits.max_kdf_strength;
    let mut builder = CatalogBuilder::new(max_entries, max_chunks, kdf_cap);
    let mut saw_end_block = false;

    if cx.volume_paths().len() > 1 {
        let volume_paths = cx.volume_paths().to_vec();
        for (vol_idx, vol_path) in volume_paths.iter().enumerate() {
            if vol_idx > 0 && saw_end_block && !builder.expects_next {
                crate::format::dispatch::read::open::keep_volume_prefix(cx, vol_idx)?;
                break;
            }
            let mut stream = File::open(vol_path)?;
            // Bound declared data areas against this volume's real size
            // (see `seek_past_data_area`: an out-of-range skip seek fails
            // on Linux).
            let volume_len = stream.metadata().map_err(RarError::Io)?.len();

            // Verify signature. The first volume may be an SFX stub, so
            // the archive begins at `sfx_offset` there; later volumes
            // start at 0.
            if vol_idx == 0 && cx.sfx_offset() > 0 {
                stream.seek(SeekFrom::Start(cx.sfx_offset()))?;
            }
            let mut sig = [0u8; 8];
            stream.read_exact(&mut sig)?;
            if sig != *RAR5_SIGNATURE {
                return Err(RarError::format(format!(
                    "volume {} has bad signature",
                    vol_path.display()
                )));
            }
            // Only the last volume's walk can prove the set complete: a
            // volume that ends because its data area ran past the end has no
            // end block, so the walk stops early and the flag goes back to
            // false. Every volume's walk therefore has to report its own
            // verdict instead of the set keeping an earlier `true`.
            let cancel_token = cx.cancel_token();
            let cancel = cancel_token
                .as_ref()
                .map(crate::hooks::CancelToken::as_atomic);
            let scanned = builder.scan_source(
                &mut stream,
                vol_idx,
                volume_len,
                cx.password(),
                cancel,
                salvage,
            );
            saw_end_block = match scanned {
                Ok(saw) => saw,
                Err(error) => {
                    if builder.truncated_mid_block {
                        cx.read_ctx_mut().catalog_truncated = true;
                    }
                    return Err(error);
                }
            };
            if vol_idx == 0 && !builder.volume_set {
                crate::format::dispatch::read::open::keep_standalone_path(cx)?;
                break;
            }
        }
        // Keep the first volume open as the default stream.
        let primary = cx.volume_paths()[0].clone();
        cx.set_stream(Box::new(File::open(&primary)?));
    } else {
        // A rebuild always starts at the archive start, wherever the
        // stream was left (the quick-open probe and earlier scans move
        // it). Declared data areas are bounded against the real file: a
        // hostile vint size can exceed the filesystem's maximum offset,
        // where the skip seek fails on Linux instead of hitting EOF.
        let volume_len = crate::format::dispatch::stream_len(cx.stream_mut()?)?;
        let password = cx.password().map(str::to_owned);
        let cancel_token = cx.cancel_token();
        let cancel = cancel_token
            .as_ref()
            .map(crate::hooks::CancelToken::as_atomic);
        let start = cx.sfx_offset() + RAR5_SIGNATURE.len() as u64;
        cx.stream_mut()?.seek(SeekFrom::Start(start))?;
        saw_end_block = {
            let scanned = builder.scan_source(
                cx.stream_mut()?,
                0,
                volume_len,
                password.as_deref(),
                cancel,
                salvage,
            );
            match scanned {
                Ok(saw) => saw,
                Err(error) => {
                    // The quick-open record may still list the members, so the
                    // CLI has to be able to warn instead of reporting success
                    // (see `ensure_complete_catalog`, which keeps the cached
                    // catalog on this error path).
                    if builder.truncated_mid_block {
                        cx.read_ctx_mut().catalog_truncated = true;
                    }
                    return Err(error);
                }
            }
        };
    }

    // A stream that never carried a main archive header (signature only, or
    // truncated before it) is corrupt: report it instead of publishing an
    // empty catalog that makes `t`/`l` look successful. The salvage scan
    // tolerates the missing header because it exists to recover a damaged one.
    if !salvage && !builder.saw_main {
        return Err(RarError::format("archive is missing the main header"));
    }

    // A member whose data continues past the last scanned volume (a volume set
    // with a missing part, or a truncated single stream) must not be dropped
    // silently: dropping it left `t` reporting "0 OK" and `x` "No files to
    // extract" (exit 0) on a broken set, where the official tools fail with
    // "Cannot open <volume>". RAR4's `SplitMerge::finish` already rejects this;
    // mirror it here. Salvage keeps whatever parsed.
    // A salvaged scan publishes it instead, mirroring RAR4's `SplitMerge`:
    // the entry keeps the chunks of the volumes that are present, so `p` can
    // stream their payload before reporting the missing part.
    if let Some(pending) = builder.pending.take() {
        if !salvage {
            return Err(RarError::missing_volume(
                pending.header.name.clone(),
                format!(
                    "archive is missing a volume: member '{}' continues past the last volume",
                    pending.header.name
                ),
            ));
        }
        builder.entries.push(pending);
    }

    cx.read_ctx_mut().volume_set = builder.volume_set;
    cx.read_ctx_mut().confirmed_volumes = builder.confirmed_volumes;
    cx.read_ctx_mut().protected_volumes = builder.protected_volumes;
    // A QO rescan can insert uncached members before the decoded prefix.
    cx.read_ctx_mut().solid_cursor = None;
    cx.replace_catalog(builder.entries);
    let streams = builder.streams;
    cx.read_ctx_mut().streams = streams;
    cx.read_ctx_mut().quick_open_catalog = false;
    // The quick-open record is only a summary of the members that earned a
    // cache slot, so a catalog built from it can be incomplete. Remember
    // whether a full scan actually saw the end block: only then does the
    // catalog provably hold every member of the archive (see
    // [`ensure_complete_catalog`]).
    cx.read_ctx_mut().catalog_complete = saw_end_block;
    if builder.truncated_service.is_none() {
        builder.truncated_service = detect_qo_truncation(cx)?;
    }
    // A scan that ran out of bytes without reaching the end block parsed only
    // the members whose headers came before the cut, so the catalog is a
    // prefix rather than a listing. WinRAR reports that on `l` and exits 1,
    // while a missing part (refused above) and a truncated service block (its
    // own report) both have their own diagnostics; a bare `-v` listing walks
    // non-final volumes on their own, which never carry the end block.
    //
    // `pending` deliberately does not gate this: a solid member whose data
    // area runs past the end of a single-volume file leaves the member
    // pending too, and that is exactly the truncation official reports.
    cx.read_ctx_mut().catalog_truncated = builder.truncated_mid_block
        && builder.truncated_service.is_none()
        && cx.volume_paths().len() <= 1;
    cx.read_ctx_mut().quick_open_present = builder.quick_open_present;
    cx.read_ctx_mut().header_encrypted = builder.header_encrypted;
    cx.read_ctx_mut().salvage_damaged = builder.damaged;
    cx.read_ctx_mut().main_header_damaged = builder.main_damaged;
    cx.read_ctx_mut().end_header_damaged = builder.end_damaged;
    cx.read_ctx_mut().truncated_service = builder.truncated_service;
    let solid = cx.archive_solid() || builder.archive_solid;
    cx.set_archive_solid(solid);
    Ok(())
}

/// Parse a quick-open record payload into archive entries.
///
/// The payload layout lives in [`crate::format::rar5::headers::quick_open`],
/// which verifies the entry CRCs and returns `(relative offset, header
/// bytes)` pairs. Here the cached headers are parsed into [`EntryMetadata`]s:
/// the `qo_abs` → data-area offset arithmetic, the entry/chunk ceilings and
/// the header-block checks stay on this side.
///
/// `qo_abs` is the absolute position of the QO record; each entry's
/// `relative offset` points back to its original file header, from which
/// the data-area offset follows. Returns an error for any structural,
/// CRC or entry-count violation (the caller falls back to a full scan).
/// Archive start after any SFX stub.
fn cx_sfx_start(cx: &dyn ReadEngine) -> RarResult<u64> {
    Ok(cx.sfx_offset() + crate::format::rar5::RAR5_SIGNATURE.len() as u64)
}

/// Decrypt a service payload kept under the archive key: the first 16 bytes
/// are the IV, the rest is padded AES-CBC ciphertext. The plaintext is
/// returned verbatim: trailing NULs may be the zero-fill block padding, but
/// they may equally be a real final byte of the last cached header (under
/// `-hp` that header ends in the member's random encryption record), so the
/// padding is left for the catalog codec to recognize instead of stripping
/// NULs by count here.
fn unseal_service_payload(payload: &[u8], key: &[u8; 32]) -> Option<Vec<u8>> {
    if payload.len() < 16 {
        return None;
    }
    let iv: [u8; 16] = payload[..16].try_into().ok()?;
    crate::crypto::decrypt_data(&payload[16..], key, &iv).ok()
}

fn parse_quick_open_payload(payload: &[u8], qo_abs: u64) -> RarResult<Vec<EntryMetadata>> {
    parse_quick_open_payload_capped(payload, qo_abs, MAX_CATALOG_ENTRIES)
}

/// [`parse_quick_open_payload`] with an explicit entry ceiling. The payload
/// is capped at [`MAX_METADATA_BYTES`], but its entries are tiny: without
/// the ceiling a crafted record expands into millions of entry objects.
/// The ceiling is enforced inside the codec, before each entry is decoded.
fn parse_quick_open_payload_capped(
    payload: &[u8],
    qo_abs: u64,
    max_entries: usize,
) -> RarResult<Vec<EntryMetadata>> {
    let catalog = quick_open::decode_payload(payload, max_entries)?;
    let mut entries = Vec::with_capacity(catalog.len());
    for (rel, header_bytes) in catalog {
        let raw = crate::format::rar5::headers::parse_block_bytes(&header_bytes)?;
        if raw.block_type != BLOCK_TYPE_FILE_HEADER {
            return Err(RarError::format("quick-open: unexpected block type"));
        }
        // The original file header sat `rel` bytes before the QO record;
        // its data area starts right after the header envelope.
        let header_abs = qo_abs.checked_sub(rel).ok_or_else(|| {
            RarError::format("quick-open: relative offset points past the archive start")
        })?;
        let data_offset = header_abs + header_bytes.len() as u64;
        // `stream_pos` carries the data-area offset, matching the full scan.
        let fh = FileHeader::from_raw(&raw, data_offset)?;
        let continues_from = raw.flags & BLOCK_FLAG_DATA_CONTINUES != 0;
        let continues_to = raw.flags & BLOCK_FLAG_DATA_CONTINUE_TO != 0;
        let chunk = DataChunk {
            volume_index: 0,
            data_offset,
            packed_size: fh.packed_size,
            crc32_val: fh.crc32_val,
            is_final: !continues_to,
            extra_data: fh.extra_data.clone(),
        };
        entries.push(EntryMetadata {
            header: fh,
            chunks: vec![chunk],
            damaged: false,
            leading_chunk_missing: continues_from,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::RarArchive;
    use crate::engine::discover_volumes;
    use crate::format::rar5::headers::EndOfArchiveHeader;
    use crate::vint;

    /// One quick-open entry, through the shared codec.
    fn qo_entry(header: &[u8], rel: u64) -> Vec<u8> {
        quick_open::encode_entry(rel, header)
    }

    #[test]
    fn quick_open_entry_cap_rejects_beyond_the_ceiling() {
        let header = FileHeader {
            name: "a.txt".into(),
            ..Default::default()
        }
        .to_bytes();
        let mut payload = qo_entry(&header, 10);
        payload.extend(qo_entry(&header, 11));
        assert!(parse_quick_open_payload_capped(&payload, 100, 2).is_ok());
        let err = parse_quick_open_payload_capped(&payload, 100, 1).unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");
    }

    #[test]
    fn catalog_entry_cap_matches_the_bound() {
        assert!(check_entry_cap(MAX_CATALOG_ENTRIES - 1, MAX_CATALOG_ENTRIES).is_ok());
        assert!(check_entry_cap(MAX_CATALOG_ENTRIES, MAX_CATALOG_ENTRIES).is_err());
    }

    #[test]
    fn multivolume_scan_enforces_the_entry_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cap.rar");
        // Incompressible-ish payload so the store-level member cannot fit a
        // single 30 KB volume; mirrors the existing multi-volume tests.
        let mut data = vec![0u8; 102400];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i.wrapping_mul(7) ^ (i >> 3)) as u8;
        }
        {
            let mut ar = RarArchive::create_with_options(
                &path,
                crate::options::CreateOptions {
                    volume_size: Some(30_000),
                    ..Default::default()
                },
            )
            .unwrap();
            ar.add_bytes("a.bin", &data, 0).unwrap();
            ar.add_bytes("b.bin", b"second member", 0).unwrap();
            ar.close().unwrap();
        }
        let vols = discover_volumes(&path);
        assert!(vols.len() > 1, "precondition: multiple volumes");

        let mut ar = RarArchive::open(&vols[0]).unwrap();
        assert_eq!(ar.entries.len(), 2, "precondition: two catalog entries");

        let err = crate::format::rar5::read::open::rebuild_catalog_capped(
            &mut ar,
            1,
            MAX_MEMBER_CHUNKS,
            false,
        )
        .unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");

        crate::format::rar5::read::open::rebuild_catalog_capped(
            &mut ar,
            2,
            MAX_MEMBER_CHUNKS,
            false,
        )
        .unwrap();
        assert_eq!(ar.entries.len(), 2);
    }

    /// A one-volume archive holding `blocks` FILE_HEAD blocks of a single
    /// continuing member (the first opens the member, the last closes it),
    /// each without a data area.
    fn crafted_continuation_archive(blocks: usize) -> Vec<u8> {
        use crate::format::rar5::{BLOCK_FLAG_DATA_CONTINUE_TO, BLOCK_FLAG_DATA_CONTINUES};

        let mut out = RAR5_SIGNATURE.to_vec();
        out.extend_from_slice(
            &ArchiveHeader {
                flags: 0,
                extra_data: Vec::new(),
                volume_number: None,
                original_name: None,
                original_time: None,
            }
            .to_bytes(),
        );
        for i in 0..blocks {
            let mut fh = FileHeader {
                name: "member.bin".into(),
                ..Default::default()
            };
            fh.flags = match i {
                0 => BLOCK_FLAG_DATA_CONTINUE_TO,
                i if i + 1 == blocks => BLOCK_FLAG_DATA_CONTINUES,
                _ => BLOCK_FLAG_DATA_CONTINUES | BLOCK_FLAG_DATA_CONTINUE_TO,
            };
            out.extend_from_slice(&fh.to_bytes());
        }
        out.extend_from_slice(&EndOfArchiveHeader { flags: 0 }.to_bytes());
        out
    }

    #[test]
    fn multivolume_scan_enforces_the_chunk_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chunks.rar");
        std::fs::write(&path, crafted_continuation_archive(4)).unwrap();

        let mut ar = RarArchive::open(&path).unwrap();
        let err = crate::format::rar5::read::open::rebuild_catalog_capped(
            &mut ar,
            MAX_CATALOG_ENTRIES,
            3,
            false,
        )
        .unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");

        crate::format::rar5::read::open::rebuild_catalog_capped(
            &mut ar,
            MAX_CATALOG_ENTRIES,
            4,
            false,
        )
        .unwrap();
        assert_eq!(
            ar.entries.len(),
            1,
            "the continuation blocks are one member"
        );
        assert_eq!(ar.entries[0].chunks.len(), 4);
    }

    /// The unified catalog walker merges `DATA_CONTINUES` headers for a
    /// single-volume archive exactly as for a volume set; the volume-count
    /// split used to yield one entry per header block here.
    #[test]
    fn single_volume_continuation_headers_merge_into_one_member() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one-volume-chunks.rar");
        std::fs::write(&path, crafted_continuation_archive(4)).unwrap();

        let ar = RarArchive::open(&path).unwrap();
        assert_eq!(ar.entries.len(), 1, "continuation blocks are one member");
        assert_eq!(ar.entries[0].chunks.len(), 4);
    }

    /// The one opener reads both plain and header-encrypted archives and
    /// reports the verbatim encryption header for rewrites.
    #[test]
    fn read_main_header_parses_plain_and_header_encrypted_archives() {
        let dir = tempfile::tempdir().unwrap();

        let plain = dir.path().join("plain.rar");
        {
            let mut ar =
                RarArchive::create_with_options(&plain, crate::options::CreateOptions::default())
                    .unwrap();
            ar.add_bytes("a.bin", b"a", 0).unwrap();
            ar.close().unwrap();
        }
        let mut ar = RarArchive::open(&plain).unwrap();
        let mut reader = File::open(&plain).unwrap();
        let main = crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader).unwrap();
        assert_eq!(main.meta.block_type, BLOCK_TYPE_ARCHIVE_HEADER);
        assert!(main.encrypt_header.is_none());
        assert!(!ar.header_encryption);

        let encrypted = dir.path().join("encrypted.rar");
        {
            let mut ar = RarArchive::create_with_options(
                &encrypted,
                crate::options::CreateOptions {
                    encrypt_headers: true,
                    password: Some("secret".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            ar.add_bytes("a.bin", b"a", 0).unwrap();
            ar.close().unwrap();
        }
        let mut ar = RarArchive::open_with_password(&encrypted, "secret").unwrap();
        let bytes = std::fs::read(&encrypted).unwrap();
        let mut reader = File::open(&encrypted).unwrap();
        let main = crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader).unwrap();
        assert_eq!(main.meta.block_type, BLOCK_TYPE_ARCHIVE_HEADER);
        let encrypt = main.encrypt_header.expect("header-encrypted archive");
        assert_eq!(
            encrypt.as_slice(),
            &bytes[RAR5_SIGNATURE.len()..RAR5_SIGNATURE.len() + encrypt.len()],
            "the encryption header must round-trip verbatim"
        );
        assert!(ar.header_encryption);
    }

    /// An encrypted stream whose ENCR block is followed by a non-archive
    /// block must be rejected with the shared missing-main-header error.
    #[test]
    fn read_main_header_rejects_a_non_archive_second_block() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted = dir.path().join("encrypted.rar");
        {
            let mut ar = RarArchive::create_with_options(
                &encrypted,
                crate::options::CreateOptions {
                    encrypt_headers: true,
                    password: Some("secret".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            ar.add_bytes("a.bin", b"a", 0).unwrap();
            ar.close().unwrap();
        }
        let mut ar = RarArchive::open_with_password(&encrypted, "secret").unwrap();
        let mut reader = File::open(&encrypted).unwrap();
        let enc = crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader)
            .unwrap()
            .encrypt_header
            .unwrap();

        // Encrypt a file header with the archive key so the block parses,
        // then place it where the main header should be.
        let file_header = FileHeader {
            name: "a.bin".into(),
            ..Default::default()
        }
        .to_bytes();
        let key = ar.archive_encr.as_ref().unwrap().get_key("secret").unwrap();
        let iv = [0x5Au8; 16];
        let mut bytes = RAR5_SIGNATURE.to_vec();
        bytes.extend_from_slice(&enc);
        bytes.extend_from_slice(&iv);
        bytes.extend_from_slice(&crate::crypto::encrypt_data(&file_header, &key, &iv));

        // Re-reading an already-keyed archive resets the encryption state
        // first (like the locked check): the leading ENCR block is plaintext
        // and must parse as such.
        ar.clear_archive_encryption();
        let mut reader = std::io::Cursor::new(bytes);
        let err = match crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader) {
            Err(error) => error,
            Ok(_) => panic!("a non-archive second block must be rejected"),
        };
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");
        assert!(err.to_string().contains("missing the main header"));
    }

    /// A stream whose first block is not the archive header is rejected by
    /// the opener (every caller shares this error path).
    #[test]
    fn read_main_header_requires_the_archive_header_first() {
        let dir = tempfile::tempdir().unwrap();
        // A valid archive supplies the engine handle; the no-main stream is
        // fed to `read_main_header` directly (the catalog scan now rejects
        // such a stream itself, so it can no longer be opened).
        let valid = dir.path().join("valid.rar");
        {
            let mut ar =
                RarArchive::create_with_options(&valid, crate::options::CreateOptions::default())
                    .unwrap();
            ar.add_bytes("a.bin", b"a", 0).unwrap();
            ar.close().unwrap();
        }
        let mut ar = RarArchive::open(&valid).unwrap();

        let mut bytes = RAR5_SIGNATURE.to_vec();
        bytes.extend_from_slice(
            &FileHeader {
                name: "a.bin".into(),
                ..Default::default()
            }
            .to_bytes(),
        );
        bytes.extend_from_slice(&EndOfArchiveHeader { flags: 0 }.to_bytes());
        let mut reader = std::io::Cursor::new(bytes);

        let err = match crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader) {
            Err(error) => error,
            Ok(_) => panic!("a stream without a main header must be rejected"),
        };
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");
        assert!(err.to_string().contains("missing the main header"));
    }

    /// A failed rebuild must leave the quick-open flag alone: clearing it up
    /// front would make a retry (`ensure_full_catalog`) a silent no-op over
    /// the stale quick-open catalog.
    #[test]
    fn failed_rebuild_keeps_the_quick_open_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two.rar");
        {
            let mut ar =
                RarArchive::create_with_options(&path, crate::options::CreateOptions::default())
                    .unwrap();
            ar.add_bytes("a.bin", b"a", 0).unwrap();
            ar.add_bytes("b.bin", b"b", 0).unwrap();
            ar.close().unwrap();
        }
        let mut ar = RarArchive::open(&path).unwrap();
        ar.read_ctx_mut().quick_open_catalog = true;

        let err = crate::format::rar5::read::open::rebuild_catalog_capped(
            &mut ar,
            1,
            MAX_MEMBER_CHUNKS,
            false,
        )
        .unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");
        assert!(
            ar.read_ctx().quick_open_catalog,
            "the flag must survive a failed rebuild"
        );
    }

    #[test]
    fn chunk_cap_matches_the_bound() {
        assert!(check_chunk_cap(MAX_MEMBER_CHUNKS - 1, MAX_MEMBER_CHUNKS, "m").is_ok());
        assert!(check_chunk_cap(MAX_MEMBER_CHUNKS, MAX_MEMBER_CHUNKS, "m").is_err());
    }

    #[test]
    fn quick_open_rejects_oversized_declared_sizes() {
        // Body size beyond u32: truncated to `N` by `as usize` on 32-bit
        // targets, out of range on every target.
        let mut payload = Vec::new();
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend(vint::encode(u64::from(u32::MAX) + 10));
        let err = parse_quick_open_payload_capped(&payload, 1000, 4).unwrap_err();
        assert!(
            matches!(err, RarError::Format(_) | RarError::LimitExceeded { .. }),
            "unexpected: {err:?}"
        );

        // Header size beyond u32 inside a CRC-valid body.
        let header = FileHeader {
            name: "a.txt".into(),
            ..Default::default()
        }
        .to_bytes();
        let mut body = Vec::new();
        body.extend(vint::encode(0));
        body.extend(vint::encode(10));
        body.extend(vint::encode(u64::from(u32::MAX) + 10));
        body.extend_from_slice(&header);
        let mut payload = Vec::new();
        // The entry checksum covers the body-size field together with the body.
        let mut tail = Vec::new();
        tail.extend(vint::encode(body.len() as u64));
        tail.extend_from_slice(&body);
        payload.extend_from_slice(&crc32fast::hash(&tail).to_le_bytes());
        payload.extend(tail);
        let err = parse_quick_open_payload_capped(&payload, 1000, 4).unwrap_err();
        assert!(
            matches!(err, RarError::Format(_) | RarError::LimitExceeded { .. }),
            "unexpected: {err:?}"
        );
    }
}

#[cfg(test)]
mod encrypted_quick_open_tests {
    use crate::ScanStrategy;
    use crate::archive::RarArchive;

    /// The quick-open record is written and read under header encryption:
    /// the catalog must come from the seeded record, not a fallback scan.
    #[test]
    fn quick_open_catalog_survives_header_encryption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qo-hp.rar");
        {
            let mut ar = RarArchive::create_with_options(
                &path,
                crate::options::CreateOptions {
                    quick_open: crate::options::QuickOpenPolicy::Always,
                    encrypt_headers: true,
                    password: Some("pw".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            ar.add_bytes("a.bin", &vec![7u8; 5000], 0).unwrap();
            ar.add_bytes("b.bin", &vec![9u8; 5000], 0).unwrap();
            ar.close().unwrap();
        }
        let ar = RarArchive::open_capped(
            &path,
            Some("pw"),
            ScanStrategy::PreferQuickOpen,
            crate::crypto::MAX_KDF_COUNT_LOG,
            None,
        )
        .unwrap();
        assert!(
            ar.read_ctx().quick_open_catalog,
            "the catalog must come from the encrypted quick-open record"
        );
        let names: Vec<_> = ar.entries.iter().map(|e| e.name().to_string()).collect();
        assert_eq!(names, ["a.bin", "b.bin"]);
    }

    /// `unseal_service_payload` must keep a real trailing NUL byte: the last
    /// cached header (under `-hp`, a member's random encryption record) can
    /// legitimately end in 0x00, and stripping NULs by count there destroys
    /// the catalog's final entry, silently forcing the fallback scan.
    #[test]
    fn unseal_keeps_a_real_trailing_nul() {
        let key = [0x5Au8; 32];
        let iv = [0x33u8; 16];
        // One full block plus a final NUL: the sealer zero-fills to 32 bytes,
        // and that extra 0x00 is real data, not padding.
        let mut plain = vec![0xABu8; 16];
        plain.push(0x00);
        let mut sealed = iv.to_vec();
        sealed.extend(crate::crypto::encrypt_data(&plain, &key, &iv));

        let out = super::unseal_service_payload(&sealed, &key).unwrap();
        let clone = plain.clone();
        let mut expected = clone;
        expected.resize(
            crate::crypto::zero_padded_len(plain.len() as u64) as usize,
            0,
        );
        assert_eq!(
            out, expected,
            "the real trailing NUL byte must survive decryption"
        );
    }
}
