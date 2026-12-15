//! Write lifecycle: opening the write stream, the archive-header envelope,
//! finalization (quick-open / recovery records / end block) and volume
//! rolling. Methods on [RarArchive] in a sibling impl block (see
//! `crate::archive::mod` for the shared state). The RAR 1.3/1.4 and RAR 1.5–4.x
//! paths live in [`legacy`].

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::{
    Mode, PendingCommit, RarArchive, volume_base_of, volume_path, volume_path_padded,
    volume_path_rar4,
};
use crate::crypto;
use crate::detect::RAR5_SIGNATURE;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::EndOfArchiveHeader;
use crate::format::rar5::{
    ARCHIVE_FLAG_RECOVERY, ARCHIVE_FLAG_SOLID, ARCHIVE_FLAG_VOLUME, BLOCK_FLAG_EXTRA_DATA,
    END_FLAG_NEXT_VOLUME,
};
use crate::fs::atomic::{
    commit_files, create_staged_volume, create_temp, install_durable, parent_dir,
    read_write_create, recover_interrupted_commit,
};
use crate::vint;

mod finalize;
mod legacy;

/// Longest member data run a volume may hold without earning a quick-open
/// record (see [`crate::format::rar5::QUICK_OPEN_AUTO_THRESHOLD`]).
pub(super) use crate::format::rar5::QUICK_OPEN_AUTO_THRESHOLD;

/// Clear `ARCHIVE_FLAG_VOLUME` in a staged single-volume archive's main header
/// and recompute its CRC, in place. Used when a `-v` set turned out to hold a
/// single volume: WinRAR writes it as the plain archive you would get without
/// `-v`. Clearing only the low bit cannot change the flags vint's width, so the
/// header length (and every later offset) is stable.
fn clear_volume_flag(path: &Path) -> RarResult<()> {
    let mut bytes = std::fs::read(path)?;
    let sig = RAR5_SIGNATURE.len();
    let (size, size_len) = vint::decode_from_slice(&bytes, sig + 4)
        .map_err(|e| RarError::format(format!("volume main header size: {e}")))?;
    let mut p = sig + 4 + size_len;
    let (_ty, n) = vint::decode_from_slice(&bytes, p)?;
    p += n;
    let (block_flags, n) = vint::decode_from_slice(&bytes, p)?;
    p += n;
    if block_flags & BLOCK_FLAG_EXTRA_DATA != 0 {
        let (_extra, n) = vint::decode_from_slice(&bytes, p)?;
        p += n;
    }
    let (arch_flags, flags_len) = vint::decode_from_slice(&bytes, p)?;
    let cleared = vint::encode(arch_flags & !ARCHIVE_FLAG_VOLUME);
    let body_end = sig
        + 4
        + size_len
        + usize::try_from(size)
            .map_err(|_| RarError::format("volume main header size overflows usize"))?;
    if cleared.len() != flags_len || body_end > bytes.len() {
        return Ok(());
    }
    bytes[p..p + flags_len].copy_from_slice(&cleared);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[sig + 4..body_end]);
    bytes[sig..sig + 4].copy_from_slice(&hasher.finalize().to_le_bytes());
    std::fs::write(path, &bytes)?;
    Ok(())
}

impl RarArchive {
    // ── Lifecycle ──────────────────────────────────────────────────────────

    pub(super) fn open_write(&mut self) -> RarResult<()> {
        // Finish or roll back a multi-volume commit that a previous process
        // was killed in the middle of, before staging anything new.
        let parent = parent_dir(&self.path);
        recover_interrupted_commit(&parent, &volume_base_of(&self.path))?;
        if self.is_rar13() {
            return self.open_write_rar13();
        }
        if self.is_rar15_to40() {
            return self.open_write_rar4();
        }
        if let Some(volume_size) = self.write_ctx().output.volume_size {
            if volume_size == 0 {
                return Err(RarError::format("volume size must be greater than zero"));
            }
            let base = volume_base_of(&self.path);
            let parent = parent_dir(&self.path);
            // Stage the volumes under a temporary volume base hidden next to
            // the archive (`.{base}.tmp.part1.rar`); they are moved over the
            // final `{base}.partN.rar` names on close. The staged base is
            // budgeted so the widest part suffix still fits one component;
            // the final names are never shortened.
            let (tmp_base, f) =
                create_staged_volume(&base, |staged| volume_path(&parent, staged, 1))?;
            self.volume_paths = vec![volume_path(&parent, &base, 1)];
            self.write_ctx_mut().output.current_volume = 1;
            self.write_ctx_mut().output.pending = Some(PendingCommit::Volumes {
                parent: parent.clone(),
                tmp_base,
                final_base: base,
            });
            self.stream = Some(Box::new(f));
            self.write_signature()?;
            self.write_archive_encryption_header_if_needed()?;
            self.write_archive_header_vol(None)?;
            self.write_ctx_mut().output.bytes_written =
                self.stream.as_mut().unwrap().stream_position()?;
            return Ok(());
        }

        // Stage the archive under a temporary sibling name; it is moved
        // over the final path on close, so a failed or interrupted
        // creation never leaves a partial archive at the target path.
        self.volume_paths = vec![self.path.clone()];
        let (tmp_path, f) = create_temp(&self.path)?;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Single(tmp_path));
        self.stream = Some(Box::new(f));
        self.write_signature()?;
        self.write_archive_encryption_header_if_needed()?;
        self.write_archive_header()?;
        Ok(())
    }

    /// Write the plaintext archive-level encryption header block (type 0x04)
    /// when header encryption is on, generating the archive params once.
    ///
    /// WinRAR writes this header at the start of EVERY volume of a
    /// header-encrypted multi-volume set (same salt/check on each volume);
    /// every block after it is `[16-byte IV][AES-256-CBC encrypted header]`.
    pub(super) fn write_archive_encryption_header_if_needed(&mut self) -> RarResult<()> {
        if !self.header_encryption {
            return Ok(());
        }
        if self.archive_encr.is_none() {
            let password = self
                .password
                .as_ref()
                .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
            let (encr, keys) =
                crypto::EncryptionParams::generate_with_keys(password, self.kdf_strength);
            self.archive_encr = Some(encr);
            self.archive_keys = Some(keys);
        }
        let params = self.archive_encr.as_ref().expect("set just above");
        let block = crate::format::rar5::headers::build_archive_encrypt_header_block(params);
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&block)?;
        Ok(())
    }

    /// Finalize the archive (writes end-of-archive block in write mode).
    pub(crate) fn close(&mut self) -> RarResult<()> {
        self.check_cancel()?;
        // Finalization runs exactly once. A failure can leave the stream
        // positioned mid-header and may already have written service
        // records; re-running it (a second `close`, or `Drop`'s automatic
        // retry) would append a second quick-open/recovery record or patch
        // the wrong offset. The flag is set before the first trailing write,
        // so neither path can re-enter it.
        if self.finalize_started {
            return Err(RarError::invalid_state(
                "archive finalization was already attempted",
            ));
        }
        self.finish_writing()?;
        self.stream = None;
        // Move the staged files over their final paths: only now does the
        // archive become visible at the target path. Recovery volumes are
        // generated from the staged set and committed in the same
        // transaction, so a committed volume set always has its `.rev`
        // siblings (a failure before the commit leaves the previous set
        // untouched). On failure the staged files are left for [`Drop`] to
        // clean up.
        self.commit_pending()?;
        Ok(())
    }

    /// Write the trailing service records (quick-open, recovery) and the
    /// end-of-archive block. The stream is left open so a caller can take
    /// it back afterwards (in-memory sink seam).
    pub(super) fn finish_writing(&mut self) -> RarResult<()> {
        if self.finalize_started {
            return Err(RarError::invalid_state(
                "archive finalization was already attempted",
            ));
        }
        self.finalize_started = true;
        if self.is_rar13() {
            return self.finish_writing_rar13();
        }
        if self.is_rar15_to40() {
            return self.finish_writing_rar4();
        }
        if self.stream.is_some() && (self.mode == Mode::Write || self.mode == Mode::Append) {
            self.finish_volume(false)?;
            self.mode = Mode::Read; // prevent double-write
        }
        Ok(())
    }

    /// Write the trailing records and the end block of the volume currently
    /// being written: the quick-open record (single-volume archives only), the
    /// inline recovery record and the end-of-archive block, in that order.
    ///
    /// Every volume finishes through here — [`Self::start_next_volume`] for the
    /// volumes that fill up, [`Self::finish_writing`] for the last one — so a
    /// multi-volume set carries one inline recovery record *per volume*,
    /// matching WinRAR's `-rr` (each volume's record protects that volume's own
    /// prefix, its freshly patched main header included). The archive rewrite
    /// path reuses the same rules by simply setting `recovery_percent`.
    pub(super) fn finish_volume(&mut self, next_volume: bool) -> RarResult<()> {
        // Reserve for the record once the volume earns it, but only write it
        // when it actually caches a header: a volume of small members earns the
        // budget yet caches nothing, and WinRAR then writes no record (the
        // reserved tail stays zero padding).
        let quick_open = self.quick_open_record_wanted()
            && !self.write_ctx().locator.quick_open_entries.is_empty();
        let qo_offset = if quick_open {
            Some(self.write_quick_open_record()?)
        } else {
            None
        };
        let rr_offset = if self.recovery_percent.is_some() {
            Some(self.stream.as_mut().unwrap().stream_position()?)
        } else {
            None
        };
        // The locator itself is written whenever quick-open is on at all — in
        // automatic mode even for a volume that earns no record, where both
        // fields stay zero, exactly like WinRAR's default output.
        if rr_offset.is_some() || self.write_ctx().locator.quick_open {
            // The header of THIS volume (with its real QO/RR offsets) must be
            // in place before the parity is computed: the record protects the
            // raw volume bytes, its own main header included.
            self.patch_main_header_locator(qo_offset, rr_offset)?;
        }
        if rr_offset.is_some() {
            self.write_recovery_record()?;
        }
        self.write_end_block_flags(next_volume)?;
        self.pad_volume_tail(next_volume)
    }

    /// Finish writing and hand the underlying stream back (test seam for
    /// in-memory archives; the caller owns the sink afterwards).
    #[cfg(test)]
    pub(crate) fn finish_into_sink(mut self) -> RarResult<Box<dyn super::ArchiveStream>> {
        self.finish_writing()?;
        self.stream
            .take()
            .ok_or_else(|| RarError::format("no archive stream to take"))
    }

    /// Generate the `.rev` recovery-volume files for a multi-volume archive
    /// set (WinRAR `-rv` equivalent), reading the staged volume files that
    /// are about to be committed. Returns the staged `.rev` paths so the
    /// caller can install them in the same atomic commit as the data
    /// volumes; if the generation fails, no data volume is committed.
    ///
    /// WinRAR silently skips recovery volumes when `-v` produced a single
    /// volume (the data fit), and so do we.
    fn stage_recovery_volumes(
        &self,
        parent: &Path,
        tmp_base: &str,
        nd: usize,
    ) -> RarResult<Vec<PathBuf>> {
        if nd < 2 {
            return Ok(Vec::new());
        }
        // Exact count wins; the percent variant is converted at close time.
        // The count is taken as given, even above the data-volume count: WinRAR
        // writes `-rv9` over a four-volume set as nine `.rev` files, and the
        // caller asked for nine. The builder still bounds it by the format's
        // volume limits.
        let rec_count = if let Some(count) = self.recovery_volumes_count {
            count as usize
        } else if let Some(percent) = self.recovery_volumes_percent {
            crate::recovery::rev50::plan_recovery_volume_count(nd, percent as u64)?
        } else if let Some((rec, data)) = self.write_ctx().output.recovery_ratio {
            // A deferred multi-volume append carries the set's old ratio: scale
            // it to the new data-volume count (full protection stays full; a
            // partial set keeps its proportion).
            if data == 0 {
                0
            } else {
                ((rec as usize) * nd).div_ceil(data as usize)
            }
        } else {
            return Ok(Vec::new());
        };
        let staged: Vec<PathBuf> = (1..=nd)
            .map(|n| self.rar4_staged_volume_path(parent, tmp_base, n))
            .collect();
        crate::recovery::rev50::build_recovery_volumes_for_set(&staged, rec_count)
    }

    // ── Signature ──────────────────────────────────────────────────────────

    pub(super) fn write_signature(&mut self) -> RarResult<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(RAR5_SIGNATURE)?;
        Ok(())
    }

    // ── Writing ────────────────────────────────────────────────────────────

    /// Reserved width of the locator's QO/RR offset fields: the caller's size
    /// estimate selects a WinRAR-matching width, otherwise the default
    /// preallocated 5 bytes.
    pub(super) fn locator_offset_width(&self) -> usize {
        self.write_ctx()
            .locator
            .offset_width
            .unwrap_or(crate::format::rar5::headers::locator::DEFAULT_OFFSET_WIDTH)
    }

    /// Extra records to place in a main header before the locator: the
    /// `-ams` metadata record when the writer saves one, otherwise nothing.
    fn archive_metadata_extra(&self, volume_number: Option<u64>) -> Vec<u8> {
        let meta = &self.write_ctx().meta;
        if !meta.save_archive_metadata {
            return Vec::new();
        }
        let stored_name = meta.archive_metadata_base.clone().unwrap_or_else(|| {
            self.path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        });
        // A rebuild writes the staged set under its first volume's name
        // (`v.part1.rar`), but `-ams` must record the set's real base name.
        let stored_name = match stored_name.strip_suffix(".part1.rar") {
            Some(base) if stored_name != ".part1.rar" => format!("{base}.rar"),
            _ => stored_name,
        };
        let name = match volume_number {
            None => stored_name,
            Some(number) => {
                // The volume number field is one less than the part number
                // (`part2` carries 1), so the stored name uses `number + 1`.
                let part = number + 1;
                match stored_name.rsplit_once(".rar") {
                    Some((base, "")) => format!("{base}.part{part}.rar"),
                    _ => format!("{stored_name}.part{part}"),
                }
            }
        };
        let time = meta
            .archive_metadata_time
            .unwrap_or_else(std::time::SystemTime::now);
        crate::format::rar5::headers::archive_metadata_record(&name, time)
    }

    pub(super) fn write_archive_header(&mut self) -> RarResult<()> {
        if self.recovery_percent.is_some() || self.write_ctx().locator.quick_open {
            return self.write_archive_header_with_locators();
        }
        let flags = if self.write_ctx().solid.mode {
            ARCHIVE_FLAG_SOLID
        } else {
            0
        };
        let extra = self.archive_metadata_extra(None);
        let (hdr, _, _) = crate::format::rar5::headers::locator::build_main_header(
            flags,
            &extra,
            false,
            false,
            None,
            self.locator_offset_width(),
        );
        self.write_block_header(&hdr)
    }

    /// Write the main archive header with a locator record for the
    /// quick-open and/or recovery-record offsets, plus the archive flags
    /// (`MHFL_RECOVERY`, `MHFL_SOLID`) as needed.
    ///
    /// The offset fields are preallocated as fixed 5-byte vints so the
    /// header length never changes; the real offsets are patched in at
    /// close time.
    pub(super) fn write_archive_header_with_locators(&mut self) -> RarResult<()> {
        let quick_open = self.write_ctx().locator.quick_open;
        let recovery = self.recovery_percent.is_some();
        let mut arch_flags = 0u64;
        if recovery {
            arch_flags |= ARCHIVE_FLAG_RECOVERY;
        }
        if self.write_ctx().solid.mode {
            arch_flags |= ARCHIVE_FLAG_SOLID;
        }
        let extra = self.archive_metadata_extra(None);
        let (hdr, qo_field, rr_field) = crate::format::rar5::headers::locator::build_main_header(
            arch_flags,
            &extra,
            quick_open,
            recovery,
            None,
            self.locator_offset_width(),
        );

        self.write_locator_header(&hdr, qo_field, rr_field)
    }

    /// Write a built main header and remember where its locator fields sit, so
    /// [`Self::finish_volume`] can patch the quick-open and recovery-record
    /// offsets at close time. The fields are fixed-width vints, so the header
    /// length does not move when they are filled in.
    fn write_locator_header(
        &mut self,
        hdr: &[u8],
        qo_field: Option<usize>,
        rr_field: Option<usize>,
    ) -> RarResult<()> {
        // Read the position before writing: the patched offsets are absolute.
        let main_header_start = self.stream.as_mut().unwrap().stream_position()?;
        self.write_block_header(hdr)?;
        let ctx = self.write_ctx_mut();
        ctx.locator.main_header_start = Some(main_header_start);
        ctx.locator.qo_offset_field_pos = qo_field.map(|p| p as u64);
        ctx.locator.rr_offset_field_pos = rr_field.map(|p| p as u64);
        Ok(())
    }

    /// Write a non-first volume's main header (volume flag + number) with its
    /// own locator record when this archive carries an inline recovery
    /// record: WinRAR protects **every** volume of a set with one of its own,
    /// so each volume's header advertises `ARCHIVE_FLAG_RECOVERY` and carries
    /// the RR offset field that [`Self::finish_volume`] patches at close.
    pub(super) fn write_archive_header_vol(&mut self, volume_number: Option<u64>) -> RarResult<()> {
        let recovery = self.recovery_percent.is_some();
        let quick_open = self.write_ctx().locator.quick_open;
        let mut arch_flags = ARCHIVE_FLAG_VOLUME;
        if recovery {
            arch_flags |= ARCHIVE_FLAG_RECOVERY;
        }
        if self.write_ctx().solid.mode || self.archive_solid {
            arch_flags |= ARCHIVE_FLAG_SOLID;
        }
        let extra = self.archive_metadata_extra(volume_number);
        let (hdr, qo_field, rr_field) = crate::format::rar5::headers::locator::build_main_header(
            arch_flags,
            &extra,
            quick_open,
            recovery,
            volume_number,
            self.locator_offset_width(),
        );
        self.write_locator_header(&hdr, qo_field, rr_field)
    }

    pub(super) fn write_end_block(&mut self) -> RarResult<()> {
        self.write_end_block_flags(false)
    }

    pub(super) fn write_end_block_flags(&mut self, next_volume: bool) -> RarResult<()> {
        let flags = if next_volume { END_FLAG_NEXT_VOLUME } else { 0 };
        let eoa = EndOfArchiveHeader { flags };
        let hdr_bytes = eoa.to_bytes();
        self.write_block_header(&hdr_bytes)
    }
}

/// Extra area of the RAR5 recovery-record ("RR") service header: one
/// service-data record (type `0x07`) carrying the requested percent as a
/// single byte.
fn recovery_record_subdata(percent: u8) -> Vec<u8> {
    let mut extra = Vec::new();
    extra.extend(vint::encode(2u64)); // record size: type vint + 1 data byte
    extra.extend(vint::encode(0x07u64)); // service data record type
    extra.push(percent);
    extra
}

/// Map the staged `.rev` files returned by the recovery-volume builder (named
/// after the staged volume base) to the canonical final names of the set.
///
/// The names are rebuilt from the generated files themselves: RAR5 uses the
/// zero-padded `<base>.partNN.rev` scheme (matching the data volumes),
/// while legacy (RAR 1.5–4.x) sets keep the rev3 name shape — including the
/// counts it embeds — for the final base.
fn recovery_install_paths(
    parent: &Path,
    final_base: &str,
    revs: &[PathBuf],
    part_width: usize,
) -> RarResult<Vec<(PathBuf, PathBuf)>> {
    if revs.is_empty() {
        return Ok(Vec::new());
    }
    let names =
        crate::recovery::rev3::canonical_recovery_names(final_base, revs, Some(part_width))?;
    Ok(revs
        .iter()
        .zip(names)
        .map(|(staged, name)| (staged.clone(), parent.join(name)))
        .collect())
}

// ── Write options: the one seam the format families are validated through ──

/// The subset of write options a format family validates.
///
/// Both write surfaces build this: the typed facade
/// ([`WriterOptions`](super::WriterOptions)) and the plain
/// [`CreateOptions`](crate::options::CreateOptions). Keeping the mapping in one
/// place is what stops the two surfaces from drifting, and it keeps the
/// format-specific rules (`format::{rar4,rar13}::create`) off the facades.
pub(super) struct WriteOptionFlags {
    quick_open: bool,
    blake2: bool,
    recovery_percent: Option<u8>,
    recovery_sectors: Option<u32>,
    recovery_volumes_percent: Option<u8>,
    recovery_volume_count: Option<u32>,
    save_owner: bool,
    save_streams: bool,
    has_dictionary: bool,
    /// RAR4 `-md` window bits (0..=6), if requested.
    rar4_dict_bits: Option<u8>,
    encrypt_headers: bool,
}

impl WriteOptionFlags {
    /// From the typed facade options.
    pub(super) fn from_writer(options: &super::writer::WriterOptions) -> Self {
        Self {
            quick_open: options.quick_open || options.quick_open_auto,
            blake2: options.meta.blake2,
            recovery_percent: options.recovery_percent,
            recovery_sectors: options.recovery_sectors.filter(|count| *count > 0),
            recovery_volumes_percent: options.recovery_volumes_percent,
            recovery_volume_count: options.recovery_volume_count,
            save_owner: options.meta.save_owner,
            save_streams: options.meta.save_streams,
            has_dictionary: options.dictionary_size.is_some(),
            rar4_dict_bits: options.rar4_dict_bits,
            encrypt_headers: options.encrypt_headers,
        }
    }

    /// From the plain options struct.
    pub(super) fn from_create(options: &crate::options::CreateOptions) -> Self {
        Self {
            quick_open: options.quick_open || options.quick_open_auto,
            blake2: options.blake2,
            // `new_with_options` already dropped a zero percent ("no record",
            // like WinRAR's `-rr0%`), so both write surfaces arrive here with
            // `Some(1..=100)` or `None`.
            recovery_percent: options.recovery_percent,
            recovery_sectors: options.recovery_sectors.filter(|count| *count > 0),
            recovery_volumes_percent: options.recovery_volumes_percent,
            recovery_volume_count: options.recovery_volume_count,
            save_owner: options.save_owner,
            save_streams: options.save_streams,
            // The legacy pipeline picks its own per-member window, so either
            // dictionary field would be silently ignored — reject both.
            has_dictionary: options.dict_size_log.is_some() || options.dict_size_bytes.is_some(),
            rar4_dict_bits: options.rar4_dict_bits,
            encrypt_headers: options.encrypt_headers,
        }
    }
}

/// Reject append metadata/filter options the archive's container cannot
/// express, so an append never silently ignores a requested policy.
pub(super) fn validate_append_settings(
    version: crate::version::ArchiveVersion,
    settings: &crate::options::AppendSettings,
) -> RarResult<()> {
    if let Some(channels) = settings.filters.delta_channels
        && !(1..=31).contains(&channels)
    {
        return Err(RarError::invalid_option(format!(
            "delta filter channels must be in 1..=31, got {channels}"
        )));
    }
    if settings.save_archive_metadata && version.is_rar15_to40() {
        return Err(RarError::invalid_option(
            "archive-origin metadata (-ams) is only supported for RAR5 archives",
        ));
    }
    validate_write_options(
        version,
        &WriteOptionFlags {
            quick_open: false,
            blake2: settings.blake2,
            recovery_percent: None,
            recovery_sectors: None,
            recovery_volumes_percent: None,
            recovery_volume_count: None,
            save_owner: settings.save_owner,
            save_streams: settings.save_streams,
            has_dictionary: settings.dictionary_size.is_some(),
            rar4_dict_bits: None,
            encrypt_headers: false,
        },
    )
}

/// Family-specific policy for the option set `flags` describes. The rules
/// belong to the family that cannot express them, so this layer carries no
/// duplicated rule set — it only routes.
pub(super) fn validate_write_options(
    version: crate::version::ArchiveVersion,
    flags: &WriteOptionFlags,
) -> RarResult<()> {
    // The RAR4 dictionary window is a fixed-width `-ma4` field; reject it for
    // every other family instead of silently ignoring it.
    if flags.rar4_dict_bits.is_some() && !version.is_rar15_to40() {
        return Err(RarError::invalid_option(
            "RAR4 dictionary bits are only supported for -ma4 archives",
        ));
    }
    if version.is_rar15_to40() {
        crate::format::rar4::create::validate_rar4_only(
            crate::format::rar4::create::Rar4WriteOptions {
                quick_open: flags.quick_open,
                blake2: flags.blake2,
                save_owner: flags.save_owner,
                save_streams: flags.save_streams,
                has_dictionary: flags.has_dictionary,
                rar4_dict_bits: flags.rar4_dict_bits,
            },
        )?;
    }
    if version.is_rar13() {
        crate::format::rar13::create::validate_rar13_only(
            crate::format::rar13::create::Rar13WriteOptions {
                quick_open: flags.quick_open,
                blake2: flags.blake2,
                recovery_percent: flags.recovery_percent,
                recovery_sectors: flags.recovery_sectors.filter(|count| *count > 0),
                recovery_volumes_percent: flags.recovery_volumes_percent,
                recovery_volume_count: flags.recovery_volume_count,
                save_owner: flags.save_owner,
                save_streams: flags.save_streams,
                has_dictionary: flags.has_dictionary,
                encrypt_headers: flags.encrypt_headers,
            },
        )?;
    }
    // Parity sectors are the legacy RAR4 record's native unit; a RAR5 record is
    // sized by percent, so an exact count would otherwise be dropped silently.
    if flags.recovery_sectors.is_some_and(|count| count > 0) && version.is_rar50_plus() {
        return Err(RarError::invalid_option(
            "an exact recovery-sector count is a legacy RAR4 option; a RAR5 recovery record is sized by percent",
        ));
    }
    Ok(())
}

/// RAR5 dictionary fields for the requested size. Dictionary mapping is owned
/// by the RAR5 format module; legacy versions take no dictionary.
pub(super) fn rar5_dictionary_fields(
    v70: bool,
    size: Option<crate::options::DictionarySize>,
) -> (Option<u8>, Option<u64>) {
    crate::format::rar5::create::dictionary_fields(v70, size)
}
