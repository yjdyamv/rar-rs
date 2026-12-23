//! Write-side serialization of RAR5 block/header envelopes and the
//! extra-record / service-block builders.

#[cfg(unix)]
use crate::format::rar5::EXTRA_FILE_OWNER;
use crate::format::rar5::headers::{ArchiveHeader, EndOfArchiveHeader, FileHeader};
use crate::format::rar5::{
    ARCHIVE_FLAG_VOLUME, ARCHIVE_FLAG_VOLUME_NUM, BLOCK_FLAG_DATA_AREA, BLOCK_FLAG_EXTRA_DATA,
    BLOCK_FLAG_SKIP_IF_UNKNOWN, BLOCK_TYPE_ARCHIVE_HEADER, BLOCK_TYPE_END_ARCHIVE,
    BLOCK_TYPE_FILE_HEADER, BLOCK_TYPE_SERVICE_HEADER, COMP_INFO_DICT_SHIFT,
    COMP_INFO_METHOD_SHIFT, COMP_INFO_SOLID_BIT, EXTRA_ARCHIVE_METADATA, EXTRA_FILE_HASH,
    EXTRA_FILE_TIME, EXTRA_FILE_VERSION, FILE_FLAG_CRC32, FILE_FLAG_DIRECTORY, FILE_FLAG_TIME_UNIX,
};
use crate::vint;

/// Frame a plaintext RAR5 block body as the on-disk envelope
/// `[CRC32 LE][header size vint][body]`, with the CRC taken over the stored
/// size vint bytes plus the body. The single writer of the RAR5 block
/// envelope: every header builder below frames through it, and the
/// surgical-rewrite paths call it for rebuilt headers.
pub(crate) fn frame_block(body: &[u8]) -> Vec<u8> {
    let size_bytes = vint::encode(body.len() as u64);
    let mut content = Vec::with_capacity(size_bytes.len() + body.len());
    content.extend(&size_bytes);
    content.extend(body);
    let crc = crc32fast::hash(&content);
    let mut out = Vec::with_capacity(4 + content.len());
    out.extend(crc.to_le_bytes());
    out.extend(content);
    out
}

/// Encode `value` as a vint occupying at least `min` bytes. WinRAR writes the
/// member/service header size fields (`data_size`, `unpacked_size`,
/// `comp_info`) with a two-byte minimum, so a small value carries a redundant
/// zero continuation byte (`11` renders as `8b 00`); larger values keep their
/// natural width. The other header vints (`attributes`, `host_os`, the name
/// length, the extra-area size) stay minimal. (Measured against WinRAR 7.23.)
pub(crate) fn vint_at_least(value: u64, min: usize) -> Vec<u8> {
    let mut out = vint::encode(value);
    while out.len() < min {
        if let Some(last) = out.last_mut() {
            *last |= 0x80;
        }
        out.push(0);
    }
    out
}

/// The reserved field width WinRAR uses for an "STM" record's `data_size` and
/// `unpacked_size`: it emits the stream header before the stream's packed size
/// is known and reserves room for `unpacked_size << 12`, never fewer than two
/// bytes, then patches the real values in. (Measured against WinRAR 7.23: a
/// 4-byte stream reserves three bytes, 512 bytes four, 64 KiB five.) The
/// same archive's file headers use [`member_size_field_width`], not this
/// estimate.
fn stream_size_field_width(unpacked_size: u64) -> usize {
    vint::encoded_size(unpacked_size.saturating_mul(1 << 12)).max(2)
}

/// The width WinRAR reserves for a member header's `data_size` and
/// `unpacked_size`, as a function of the member's total unpacked size.
///
/// Above ~7.5 KiB WinRAR stops writing the minimal width and reserves extra
/// room, in single-volume archives as well as in every volume of a split member
/// (it emits the header before the member's packed size is known). Measured against
/// WinRAR 7.23: the table below holds for every split size tried (1 KiB ..
/// 64 MiB) and for unsplit members, and it follows the member's *unpacked* size
/// rather than its packed size (an 8 MiB member packed to 4 MiB still reserves
/// six bytes).
///
/// | member total           | width                            |
/// |------------------------|----------------------------------|
/// | < 7 680                | minimal, with the two-byte floor |
/// | 7 680 .. 1 048 063     | 3                                |
/// | 1 048 064 .. 1 048 575 | 4                                |
/// | 1 048 576 .. 8 388 607 | 5                                |
/// | >= 8 388 608           | 6 (still six at 256 MiB)         |
///
/// The three-byte step sits at `2^13 - 512` and the four-byte one at
/// `2^20 - 512`, while the last two steps sit on `2^20` and `2^23`, so the
/// widths are *not* a re-scaling of the value (four bytes cover a 512-byte
/// window only). Tabulated, not derived. The three-byte step is easy to miss:
/// it makes a 7.5 KiB member's header two bytes longer than the value alone
/// would need, which moved every later member of a volume by two bytes (and so
/// every quick-open offset with it) until it was pinned down. Service blocks
/// (QO/RR/CMT) follow the same tiers — measured: a >7.5 KiB RR payload widens
/// its header to three-byte size fields (header 25, not 23). The stream block
/// has its own rule in [`stream_size_field_width`].
fn member_size_field_width(total_unpacked: u64) -> usize {
    const THREE_BYTES: u64 = (1 << 13) - 512;
    const FOUR_BYTES: u64 = (1 << 20) - 512;
    const FIVE_BYTES: u64 = 1 << 20;
    const SIX_BYTES: u64 = 1 << 23;
    let tier = if total_unpacked >= SIX_BYTES {
        6
    } else if total_unpacked >= FIVE_BYTES {
        5
    } else if total_unpacked >= FOUR_BYTES {
        4
    } else if total_unpacked >= THREE_BYTES {
        3
    } else {
        0
    };
    vint::encoded_size(total_unpacked).max(2).max(tier)
}

impl ArchiveHeader {
    /// Serialize to RAR5 binary format (including CRC).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_ARCHIVE_HEADER));

        // Block-level flags (not archive-level flags). WinRAR marks the main
        // header skippable-if-unknown (0x04) as well, for every archive shape.
        let mut block_flags = BLOCK_FLAG_SKIP_IF_UNKNOWN;
        if !self.extra_data.is_empty() {
            block_flags |= BLOCK_FLAG_EXTRA_DATA;
        }
        body.extend(vint::encode(block_flags));

        if !self.extra_data.is_empty() {
            body.extend(vint::encode(self.extra_data.len() as u64));
        }

        // Archive-level flags
        let mut arch_flags = self.flags & 0xFFFF;
        if self.volume_number.is_some() {
            arch_flags |= ARCHIVE_FLAG_VOLUME | ARCHIVE_FLAG_VOLUME_NUM;
        }
        body.extend(vint::encode(arch_flags));

        // Volume number follows arch_flags when VOLUME_NUM is set
        if let Some(vol_num) = self.volume_number {
            body.extend(vint::encode(vol_num));
        }

        body.extend(&self.extra_data);

        frame_block(&body)
    }
}

impl FileHeader {
    /// Serialize to RAR5 binary format (including CRC).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_FILE_HEADER));

        let mut eff_file_flags = self.file_flags;
        if self.is_directory {
            eff_file_flags |= FILE_FLAG_DIRECTORY;
        }
        if self.crc32_val.is_none() {
            eff_file_flags &= !FILE_FLAG_CRC32;
        }

        let mut eff_block_flags = self.flags;
        if !self.extra_data.is_empty() {
            eff_block_flags |= BLOCK_FLAG_EXTRA_DATA;
        }
        // WinRAR writes the data area even for a directory's empty one
        // (`data_size` 0), so the flag follows the member kind, not its size.
        if self.packed_size > 0 || self.is_directory {
            eff_block_flags |= BLOCK_FLAG_DATA_AREA;
        }

        body.extend(vint::encode(eff_block_flags));

        if !self.extra_data.is_empty() {
            body.extend(vint::encode(self.extra_data.len() as u64));
        }
        // Both size fields share one width, keyed on the member's TOTAL
        // unpacked size: every volume of a split member repeats that total in
        // `unpacked_size`, and `data_size` keeps the same width even though it
        // only holds this volume's chunk (measured against 7.23: a 200 000-byte
        // member split into 32 KiB volumes writes the 3 793-byte last chunk in
        // three bytes; a 1 MiB member reserves a fourth, unsplit or not).
        // A directory's zero size fields are one byte wide in WinRAR; file
        // members keep the two-byte minimum above.
        let size_width = if self.is_directory {
            1
        } else {
            member_size_field_width(self.unpacked_size)
        };
        let unp_field = vint_at_least(self.unpacked_size, size_width);
        if eff_block_flags & BLOCK_FLAG_DATA_AREA != 0 {
            body.extend(vint_at_least(self.packed_size, size_width));
        }

        body.extend(vint::encode(eff_file_flags));
        body.extend(unp_field);
        body.extend(vint::encode(self.attributes));

        if eff_file_flags & FILE_FLAG_TIME_UNIX != 0 {
            body.extend(self.mtime.to_le_bytes());
        }
        if eff_file_flags & FILE_FLAG_CRC32 != 0
            && let Some(crc) = self.crc32_val
        {
            body.extend(crc.to_le_bytes());
        }

        // Compression info
        let mut comp_info: u64 = (self.comp_version as u64) & 0x3F;
        if self.comp_solid {
            comp_info |= COMP_INFO_SOLID_BIT;
        }
        comp_info |= ((self.comp_method as u64) & 0x07) << COMP_INFO_METHOD_SHIFT;
        if let Some(bytes) = self.dict_size_bytes {
            // RAR7 (v70): 5-bit dict field (bits 10-14) + 1/32 increment
            // (bits 15-19) encode non-power-of-two sizes up to 126 GiB;
            // the compression version is forced to 1.
            let mut n = 0u32;
            while (0x20000u64 << (n + 1)) <= bytes && n < 19 {
                n += 1;
            }
            let base = 0x20000u64 << n;
            let inc = ((bytes - base) * 32 / base).min(31);
            comp_info |= 1;
            comp_info |= (n as u64 & 0x1F) << COMP_INFO_DICT_SHIFT;
            comp_info |= (inc & 0x1F) << 15;
        } else {
            comp_info |= ((self.comp_dict_size as u64) & 0x0F) << COMP_INFO_DICT_SHIFT;
        }
        body.extend(vint_at_least(comp_info, 2));
        body.extend(vint::encode(self.host_os));

        let name_bytes = self.name.as_bytes();
        body.extend(vint::encode(name_bytes.len() as u64));
        body.extend(name_bytes);

        body.extend(&self.extra_data);

        frame_block(&body)
    }
}

/// Serialize a VERSION extra record (`EXTRA_FILE_VERSION`) for an old file
/// version (WinRAR `-ver`): `[flags vint][version vint]`. The flags field is
/// reserved and always zero (libarchive's reader discards it).
pub(crate) fn version_extra_record(version: u64) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend(vint::encode(0u64)); // reserved flags
    body.extend(vint::encode(version));
    let mut out = Vec::with_capacity(3 + body.len());
    out.extend(vint::encode((1 + body.len()) as u64));
    out.extend(vint::encode(EXTRA_FILE_VERSION));
    out.extend(body);
    out
}

/// Serialize a BLAKE2sp hash extra record for file headers.
pub fn hash_extra_record(value: [u8; 32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(1 + 32);
    body.extend(vint::encode(0u64)); // hash type: BLAKE2sp
    body.extend_from_slice(&value);
    let type_bytes = vint::encode(EXTRA_FILE_HASH);
    let rec_size = type_bytes.len() + body.len();
    let mut out = Vec::with_capacity(rec_size + 1 + body.len());
    out.extend(vint::encode(rec_size as u64));
    out.extend(type_bytes);
    out.extend(body);
    out
}

impl EndOfArchiveHeader {
    /// Serialize to RAR5 binary format.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_END_ARCHIVE));
        // Block-level flags. This is a real block-flags field: 7-Zip
        // parses it as such, so the endarc flags must NOT be placed here
        // (a next-volume flag of 1 reads as HFL_EXTRA, making 7-Zip
        // consume the endarc flags as an extra-area size and fail
        // multi-volume sets with "data after the end of archive").
        // WinRAR writes HFL_SKIP_IF_UNKNOWN (0x04) here.
        body.extend(vint::encode(BLOCK_FLAG_SKIP_IF_UNKNOWN));
        body.extend(vint::encode(self.flags));

        frame_block(&body)
    }
}

/// Serialize a file redirection (EXTRA_FILE_REDIRECT) extra record.
pub(crate) fn redirect_extra_bytes(redir_type: u64, target: &str) -> Vec<u8> {
    let mut record = Vec::new();
    record.extend(vint::encode(redir_type));
    record.extend(vint::encode(0u64)); // flags
    record.extend(vint::encode(target.len() as u64));
    record.extend_from_slice(target.as_bytes());
    let mut out = Vec::new();
    out.extend(vint::encode((1 + record.len()) as u64));
    out.extend(vint::encode(0x05u64)); // EXTRA_FILE_REDIRECT
    out.extend(record);
    out
}
/// Serialize a FILE_TIME (HTIME) extra record, matching the official `rar`
/// format: `[flags vint][per present time: sec u32][if ns: per present
/// time: ns u32]`. Flag bits: 0x01 unix format, 0x02 mtime, 0x04 ctime,
/// 0x08 atime, 0x10 nanosecond precision. All present times share one
/// precision, so all-zero ns selects the 1-second form.
pub(crate) fn file_time_extra_record(
    mtime: Option<(u64, u32)>,
    ctime: Option<(u64, u32)>,
    atime: Option<(u64, u32)>,
) -> Vec<u8> {
    let ns_precision = mtime.is_some_and(|(_, ns)| ns != 0)
        || ctime.is_some_and(|(_, ns)| ns != 0)
        || atime.is_some_and(|(_, ns)| ns != 0);
    let mut flags = 0x0001u64; // unix format
    if ns_precision {
        flags |= 0x0010;
    }
    if mtime.is_some() {
        flags |= 0x0002;
    }
    if ctime.is_some() {
        flags |= 0x0004;
    }
    if atime.is_some() {
        flags |= 0x0008;
    }
    let mut record = Vec::with_capacity(13);
    record.extend(vint::encode(flags));
    // Segment layout (like WinRAR): all second fields first, then all
    // nanosecond fields, in mtime/ctime/atime order.
    for (secs, _) in [mtime, ctime, atime].into_iter().flatten() {
        // HTIME holds whole seconds in a 4-byte field: clamp past 2106 rather
        // than silently wrap the timestamp.
        record.extend_from_slice(&u32::try_from(secs).unwrap_or(u32::MAX).to_le_bytes());
    }
    if ns_precision {
        for (_, ns) in [mtime, ctime, atime].into_iter().flatten() {
            record.extend_from_slice(&ns.to_le_bytes());
        }
    }

    let mut out = Vec::with_capacity(12 + record.len());
    out.extend(vint::encode((1 + record.len()) as u64));
    out.extend(vint::encode(EXTRA_FILE_TIME));
    out.extend(record);
    out
}

/// The same FILE_TIME record in WinRAR's Windows form: the `unix format` and
/// `nanosecond precision` bits are clear and every present time is one 8-byte
/// Windows FILETIME (100 ns ticks since 1601), in mtime/ctime/atime order.
/// WinRAR on Windows writes this whenever it is not truncating times to whole
/// seconds (`-ts1`), and clears `FILE_FLAG_TIME_UNIX` on the header so the
/// 4-byte Unix mtime field is absent — the record is the only time carrier.
pub(crate) fn file_time_extra_record_windows(
    mtime: Option<(i64, u32)>,
    ctime: Option<(i64, u32)>,
    atime: Option<(i64, u32)>,
) -> Vec<u8> {
    let mut flags = 0u64;
    if mtime.is_some() {
        flags |= 0x0002;
    }
    if ctime.is_some() {
        flags |= 0x0004;
    }
    if atime.is_some() {
        flags |= 0x0008;
    }
    let mut record = Vec::with_capacity(1 + 24);
    record.extend(vint::encode(flags));
    for (secs, ns) in [mtime, ctime, atime].into_iter().flatten() {
        record.extend_from_slice(&unix_to_filetime(secs, ns).to_le_bytes());
    }

    let mut out = Vec::with_capacity(12 + record.len());
    out.extend(vint::encode((1 + record.len()) as u64));
    out.extend(vint::encode(EXTRA_FILE_TIME));
    out.extend(record);
    out
}

/// A Unix time (seconds + nanoseconds) as a Windows FILETIME: 100 ns ticks
/// since 1601-01-01, the epoch NTFS and WinRAR's FILE_TIME record use.
/// Serialize the main-header metadata record (`-am[s]`): the archive's
/// original name and creation time.
///
/// Layout (matches WinRAR 6.23 byte for byte): `[flags][name len][name]
/// [FILETIME]` with flags `0x0003` (name + time present, Windows time
/// format). The FILETIME is little-endian 100 ns units since 1601, so the
/// stored sub-second remainder is `ns / 100`.
pub(crate) fn archive_metadata_record(name: &str, time: std::time::SystemTime) -> Vec<u8> {
    let (secs, ns) = crate::civil_time::system_time_to_unix_signed(time).unwrap_or((0, 0));
    let filetime = unix_to_filetime(secs, ns);
    let name = name.as_bytes();
    let mut body = Vec::with_capacity(4 + name.len() + 8);
    body.extend(vint::encode(EXTRA_ARCHIVE_METADATA));
    body.extend(vint::encode(0x0003));
    body.extend(vint::encode(name.len() as u64));
    body.extend(name);
    body.extend(filetime.to_le_bytes());
    let mut record = vint::encode(body.len() as u64);
    record.extend(body);
    record
}

/// Parse the main-header metadata record out of an extra area: the original
/// archive name (UTF-8) and its creation time as signed Unix `(seconds,
/// nanoseconds)`, so pre-1970 Windows times stay negative. Returns
/// `(None, None)` when the record is absent or malformed; the archive is
/// still readable in that case.
pub(crate) fn parse_archive_metadata(extra: &[u8]) -> (Option<String>, Option<(i64, u32)>) {
    let Some(record) = crate::format::rar5::headers::extra_records(extra)
        .find(|record| record.record_type == EXTRA_ARCHIVE_METADATA)
    else {
        return (None, None);
    };
    let body = record.body;
    let mut p = 0usize;
    let Ok((flags, fl)) = vint::decode_from_slice(body, p) else {
        return (None, None);
    };
    p += fl;
    let mut name = None;
    if flags & 0x0001 != 0 {
        let Ok((len, ln)) = vint::decode_from_slice(body, p) else {
            return (None, None);
        };
        p += ln;
        let Ok(len) = usize::try_from(len) else {
            return (None, None);
        };
        let Some(end) = p.checked_add(len).filter(|end| *end <= body.len()) else {
            return (None, None);
        };
        // WinRAR counts the C terminator in the name length but prints
        // the name without it.
        name = String::from_utf8(body[p..end].to_vec())
            .ok()
            .map(|name| name.trim_end_matches('\0').to_string());
        p = end;
    }
    let mut time = None;
    if flags & 0x0002 != 0 {
        if flags & 0x0004 != 0 {
            // Unix format: seconds, optionally with a nanosecond field.
            let Ok((secs, sn)) = vint::decode_from_slice(body, p) else {
                return (None, None);
            };
            p += sn;
            let mut ns = 0u32;
            if flags & 0x0008 != 0 {
                let Ok((value, _)) = vint::decode_from_slice(body, p) else {
                    return (None, None);
                };
                ns = u32::try_from(value.min(u64::from(u32::MAX))).unwrap_or(0);
            }
            time = Some((i64::try_from(secs).unwrap_or(i64::MAX), ns));
        } else if p + 8 <= body.len() {
            // Windows FILETIME: 100 ns units since 1601-01-01.
            let ft = u64::from_le_bytes(body[p..p + 8].try_into().unwrap());
            let secs = i64::try_from(ft / 10_000_000).unwrap_or(i64::MAX) - 11_644_473_600;
            let ns = u32::try_from((ft % 10_000_000) * 100).unwrap_or(0);
            time = Some((secs, ns));
        }
    }
    (name, time)
}

fn unix_to_filetime(secs: i64, ns: u32) -> u64 {
    /// Seconds from 1601-01-01 to 1970-01-01.
    const EPOCH_DELTA_SECS: i128 = 11_644_473_600;
    let ticks = (i128::from(secs) + EPOCH_DELTA_SECS) * 10_000_000 + i128::from(ns / 100);
    u64::try_from(ticks).unwrap_or(if ticks < 0 { 0 } else { u64::MAX })
}

/// Serialize an OWNER extra record (`EXTRA_FILE_OWNER`) with owner and
/// group names: `[flags][owner len][owner][group len][group]`. Flag bits
/// 0x01 = owner present, 0x02 = group present (mirrors the parser).
#[cfg(unix)]
pub(crate) fn build_owner_extra_record(owner: &str, group: &str) -> Vec<u8> {
    let mut flags = 0u64;
    if !owner.is_empty() {
        flags |= 0x01;
    }
    if !group.is_empty() {
        flags |= 0x02;
    }
    let mut body = Vec::with_capacity(4 + owner.len() + group.len());
    body.extend(vint::encode(flags));
    if !owner.is_empty() {
        body.extend(vint::encode(owner.len() as u64));
        body.extend(owner.as_bytes());
    }
    if !group.is_empty() {
        body.extend(vint::encode(group.len() as u64));
        body.extend(group.as_bytes());
    }
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend(vint::encode((1 + body.len()) as u64));
    out.extend(vint::encode(EXTRA_FILE_OWNER));
    out.extend(body);
    out
}
/// Serialize a "CMT" archive comment service block (type 3, name "CMT",
/// comment bytes in the data area), matching the official `rar c` format.
///
/// Returns the block header frame plus the exact bytes of the data area that
/// must follow it. Splitting them is what lets header encryption (`-hp`) wrap
/// only the header.
///
/// `encryption` is `Some` for a header-encrypted archive: WinRAR encrypts the
/// comment data area too (a plaintext comment inside a `-hp` archive leaks it
/// and the official `rar cw` prints mojibake for ours), carrying the
/// per-record salt/IV in an encryption record in the extra area. The stored
/// CRC32 stays the plaintext checksum and the unpacked size stays the
/// plaintext length, exactly like an `STM` stream record.
pub(crate) fn build_comment_block(
    comment: &[u8],
    encryption: Option<&crate::crypto::MemberEncryption>,
) -> (Vec<u8>, Vec<u8>) {
    let payload = match encryption {
        Some(session) => session.encrypt(comment),
        None => comment.to_vec(),
    };
    let extra = encryption
        .map(|session| session.extra_bytes())
        .unwrap_or_default();

    let mut body = Vec::new();
    body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
    let mut flags = BLOCK_FLAG_DATA_AREA;
    if !extra.is_empty() {
        flags |= BLOCK_FLAG_EXTRA_DATA;
    }
    body.extend(vint::encode(flags));
    if !extra.is_empty() {
        body.extend(vint::encode(extra.len() as u64)); // extra area size
    }
    body.extend(vint_at_least(payload.len() as u64, 2)); // data size
    body.extend(vint::encode(FILE_FLAG_CRC32));
    body.extend(vint_at_least(comment.len() as u64, 2)); // unpacked size
    body.extend(vint::encode(0u64)); // attributes
    body.extend(crc32fast::hash(comment).to_le_bytes());
    body.extend(vint_at_least(0, 2)); // compression info (store)
    // Service blocks describe the writer's host too: official rar stamps the
    // platform it ran on, so a hardcoded Unix value breaks byte parity with a
    // Windows build.
    body.extend(vint::encode(crate::platform::host_os()));
    body.extend(vint::encode(3u64)); // name length
    body.extend(b"CMT");
    body.extend(extra);

    (frame_block(&body), payload)
}
/// Serialize a "QO"/"RR"/"STM"-style service block: type 3, the given
/// name, an extra area holding the service-data record (`subdata`),
/// `data_size` bytes of payload following the header, plus extra block
/// flags (`BLOCK_FLAG_SKIP_IF_UNKNOWN` for "QO"/"RR",
/// `BLOCK_FLAG_DEPENDS_PREV` for "STM" stream records).
pub(crate) fn build_service_block(
    name: &str,
    subdata: &[u8],
    data_size: u64,
    extra_flags: u64,
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
    // The extra area only exists when the service has a SUBDATA record to put
    // in it: WinRAR 7.23's "QO" block carries none (flags `0x06`, no extra
    // area), while "RR" carries the percent byte (flags `0x07`).
    let mut flags = BLOCK_FLAG_DATA_AREA | extra_flags;
    if !subdata.is_empty() {
        flags |= BLOCK_FLAG_EXTRA_DATA;
    }
    body.extend(vint::encode(flags));
    if !subdata.is_empty() {
        body.extend(vint::encode(subdata.len() as u64)); // extra area size
    }
    // WinRAR applies the member `data_size`/`unpacked_size` width tiers here
    // too: an RR payload above ~7.5 KiB carries the three-byte width (its
    // on-disk header is 25, not 23). Small QO/CMT payloads stay at the floor.
    let size_width = member_size_field_width(data_size);
    body.extend(vint_at_least(data_size, size_width)); // data size
    body.extend(vint::encode(0u64)); // file flags
    body.extend(vint_at_least(data_size, size_width)); // unpacked size
    body.extend(vint::encode(0u64)); // attributes
    body.extend(vint_at_least(0, 2)); // compression info (store)
    body.extend(vint::encode(crate::platform::host_os()));
    body.extend(vint::encode(name.len() as u64));
    body.extend(name.as_bytes());
    body.extend(subdata);

    frame_block(&body)
}
/// Serialize an "STM" NTFS-stream service block: the same envelope as
/// [`build_service_block`], but carrying the plaintext CRC32 over the
/// decoded stream bytes, the stream's compression info, and the full
/// extra area (optional encryption record plus the SUBDATA stream name).
pub(crate) fn build_stream_block(
    packed_size: u64,
    unpacked_size: u64,
    stream_crc32: u32,
    method: u8,
    dict_log: u8,
    extra: &[u8],
) -> Vec<u8> {
    use crate::format::rar5::{BLOCK_FLAG_DEPENDS_PREV, OS_WINDOWS};

    let mut body = Vec::new();
    body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
    body.extend(vint::encode(
        BLOCK_FLAG_EXTRA_DATA | BLOCK_FLAG_DATA_AREA | BLOCK_FLAG_DEPENDS_PREV,
    ));
    body.extend(vint::encode(extra.len() as u64)); // extra area size
    let size_width = stream_size_field_width(unpacked_size);
    body.extend(vint_at_least(packed_size, size_width)); // data size
    body.extend(vint::encode(FILE_FLAG_CRC32)); // file flags
    body.extend(vint_at_least(unpacked_size, size_width));
    body.extend(vint::encode(0u64)); // attributes
    body.extend(stream_crc32.to_le_bytes());
    body.extend(vint_at_least(
        (u64::from(dict_log) << COMP_INFO_DICT_SHIFT)
            | (u64::from(method) << COMP_INFO_METHOD_SHIFT),
        2,
    ));
    body.extend(vint::encode(OS_WINDOWS));
    body.extend(vint::encode(3u64)); // name length
    body.extend(b"STM");
    body.extend_from_slice(extra);

    frame_block(&body)
}

/// Encode `value` as a fixed `width`-byte RAR5 vint (LSB-first, continuation
/// bit on every byte except the last). WinRAR preallocates the locator offset
/// fields this way (see [`crate::format::rar5::headers::locator`]); the caller
/// must ensure `value` fits in `7 * width` bits, since a wrapped value would
/// name arbitrary bytes.
pub(crate) fn vint_fixed(value: u64, width: usize) -> Vec<u8> {
    let mut out = vec![0x80u8; width];
    let mut v = value;
    for (i, byte) in out.iter_mut().enumerate() {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if i + 1 < width {
            b |= 0x80;
        }
        *byte = b;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_file_time_record_preserves_pre_epoch_times() {
        let secs = -315_619_200i64; // 1960-01-01
        let record = file_time_extra_record_windows(Some((secs, 0)), Some((secs, 0)), None);
        let parsed = crate::format::rar5::headers::signed_file_times(&record).expect("HTIME");
        assert_eq!(parsed.mtime, Some((secs, 0)));
        assert_eq!(parsed.ctime, Some((secs, 0)));
        assert_eq!(parsed.atime, None);

        let header = FileHeader {
            format_version: 5,
            file_flags: 0,
            ctime: Some((secs, 0)),
            extra_data: record,
            ..Default::default()
        };
        assert_eq!(
            crate::format::dispatch::entry_view::file_header_modified_time(&header),
            crate::format::dispatch::entry_view::signed_unix_time(secs, 0)
        );
        assert_eq!(
            crate::format::dispatch::entry_view::file_header_created_time(&header),
            crate::format::dispatch::entry_view::signed_unix_time(secs, 0)
        );
    }

    #[test]
    fn archive_metadata_preserves_pre_epoch_creation_time() {
        let time = std::time::UNIX_EPOCH - std::time::Duration::from_secs(315_619_200);
        let record = archive_metadata_record("a.rar", time);
        assert_eq!(
            parse_archive_metadata(&record),
            (Some("a.rar".to_string()), Some((-315_619_200, 0)))
        );
    }

    /// The `-ams` record matches Rar.exe 6.23: `[size][type=0x02]`
    /// `[flags=0x03][name len][name][FILETIME]`, where the size counts the
    /// type byte plus the body.
    #[test]
    fn archive_metadata_record_round_trips_and_matches_winrar_layout() {
        let time = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_700);
        let record = archive_metadata_record("saved.rar", time);
        assert_eq!(record[0], 20, "size counts type + body for a 9-byte name");
        assert_eq!(record[1], 0x02);
        let parsed = parse_archive_metadata(&record);
        assert_eq!(parsed.0.as_deref(), Some("saved.rar"));
        let (secs, ns) = parsed.1.expect("time");
        assert_eq!(secs, 1_700_000_000, "FILETIME keeps 100 ns units");
        assert!(ns.abs_diff(123_456_700) <= 100, "ns {ns}");
    }

    /// A Unix-format record (flags 0x04/0x08) is accepted too: WinRAR writes
    /// it from the Unix tools, and third-party writers use it.
    #[test]
    fn archive_metadata_strips_winrar_name_terminator() {
        // WinRAR 7.23 stores the name with its C terminator counted in the
        // length (name_len 14 for "off.part1.rar").
        let mut record = Vec::new();
        record.extend(vint::encode((1 + 1 + 1 + 14) as u64));
        record.extend(vint::encode(EXTRA_ARCHIVE_METADATA));
        record.extend(vint::encode(0x0001));
        record.extend(vint::encode(14));
        record.extend_from_slice(b"off.part1.rar\0");
        assert_eq!(
            parse_archive_metadata(&record),
            (Some("off.part1.rar".to_string()), None)
        );
    }

    #[test]
    fn archive_metadata_parses_unix_time_format() {
        let mut body = vec![0x02, 0x0F];
        body.extend_from_slice(&[4, b'u', b'n', b'i', b'x']);
        body.extend_from_slice(&[0xE8, 0x07]); // 1000
        body.extend_from_slice(&[0x2A]); // 42 ns
        let mut record = vec![u8::try_from(body.len()).unwrap()];
        record.extend_from_slice(&body);
        let (name, time) = parse_archive_metadata(&record);
        assert_eq!(name.as_deref(), Some("unix"));
        assert_eq!(time, Some((1000, 42)));
    }

    /// The VERSION extra record is byte-identical to WinRAR's: `[size=3]
    /// [type=0x04][flags=0][version]`.
    #[test]
    fn version_record_bytes_match_winrar() {
        assert_eq!(version_extra_record(1), vec![0x03, 0x04, 0x00, 0x01]);
        assert_eq!(version_extra_record(2), vec![0x03, 0x04, 0x00, 0x02]);
        assert_eq!(version_extra_record(0), vec![0x03, 0x04, 0x00, 0x00]);
    }

    #[test]
    fn rar7_max_dictionary_roundtrips_exactly() {
        let header = FileHeader {
            name: "max-dict.bin".into(),
            comp_version: 1,
            dict_size_bytes: Some(crate::options::MAX_RAR7_DICTIONARY_BYTES),
            ..Default::default()
        };

        let raw = crate::format::rar5::headers::parse_block_bytes(&header.to_bytes()).unwrap();
        let parsed = FileHeader::from_raw(&raw, raw.data_offset).unwrap();
        assert_eq!(
            parsed.dict_size_bytes,
            Some(crate::options::MAX_RAR7_DICTIONARY_BYTES)
        );
    }

    #[test]
    fn frame_block_emits_the_read_side_envelope() {
        let body = [1u8, 2, 3, 4, 5];
        let framed = frame_block(&body);

        let raw = crate::format::rar5::headers::parse_block_bytes(&framed).unwrap();
        assert_eq!(raw.header_data, body, "the body must round-trip verbatim");
        assert_eq!(raw.data_offset, framed.len() as u64);

        // The CRC covers the stored size vint plus the body, and nothing
        // else (no trailing data area in this call).
        let content = &framed[4..];
        assert_eq!(
            u32::from_le_bytes(framed[..4].try_into().unwrap()),
            crc32fast::hash(content)
        );
        assert_eq!(content[0] as usize, body.len());
    }

    /// Decode one vint and advance the cursor.
    fn next(body: &[u8], off: &mut usize) -> (u64, usize) {
        let (v, n) = vint::decode_from_slice(body, *off).unwrap();
        *off += n;
        (v, n)
    }

    #[test]
    fn vint_at_least_pads_small_values() {
        assert_eq!(vint_at_least(0, 2), vec![0x80, 0x00]);
        assert_eq!(vint_at_least(11, 2), vec![0x8b, 0x00]);
        assert_eq!(vint_at_least(127, 2), vec![0xff, 0x00]);
        assert_eq!(vint_at_least(128, 2), vec![0x80, 0x01]);
        // Already two bytes or wider: the natural width is kept.
        assert_eq!(vint_at_least(128, 2), vint::encode(128));
        assert_eq!(vint_at_least(16384, 2), vint::encode(16384));
        for v in [0u64, 1, 11, 127, 128, 16383, 16384, u32::MAX as u64] {
            let encoded = vint_at_least(v, 2);
            let (decoded, n) = vint::decode_from_slice(&encoded, 0).unwrap();
            assert_eq!(decoded, v);
            assert!(n >= 2, "value {v} must occupy at least two bytes");
        }
    }

    #[test]
    fn stream_size_field_width_matches_winrar() {
        assert_eq!(stream_size_field_width(0), 2);
        assert_eq!(stream_size_field_width(1), 2);
        assert_eq!(stream_size_field_width(3), 2);
        assert_eq!(stream_size_field_width(4), 3);
        assert_eq!(stream_size_field_width(511), 3);
        assert_eq!(stream_size_field_width(512), 4);
        assert_eq!(stream_size_field_width(65535), 4);
        assert_eq!(stream_size_field_width(65536), 5);
        assert_eq!(stream_size_field_width(1 << 23), 6);
        // Saturates rather than wrapping for absurd sizes.
        assert_eq!(stream_size_field_width(u64::MAX), 10);
    }

    #[test]
    fn member_size_fields_use_a_two_byte_minimum() {
        let header = FileHeader {
            name: "a.txt".into(),
            unpacked_size: 11,
            packed_size: 11,
            crc32_val: Some(0x1234_5678),
            ..Default::default()
        };
        let raw = crate::format::rar5::headers::parse_block_bytes(&header.to_bytes()).unwrap();
        let body = &raw.header_data;
        let mut off = 0usize;
        let (_ty, _) = next(body, &mut off);
        let (flags, _) = next(body, &mut off);
        assert_eq!(flags & crate::format::rar5::BLOCK_FLAG_EXTRA_DATA, 0);
        let (ds, ds_n) = next(body, &mut off);
        let (ff, _) = next(body, &mut off);
        let (us, us_n) = next(body, &mut off);
        let (_at, _) = next(body, &mut off);
        if ff & crate::format::rar5::FILE_FLAG_TIME_UNIX != 0 {
            off += 4;
        }
        if ff & crate::format::rar5::FILE_FLAG_CRC32 != 0 {
            off += 4;
        }
        let (ci, ci_n) = next(body, &mut off);
        assert_eq!((ds, ds_n), (11, 2), "data_size must occupy two bytes");
        assert_eq!((us, us_n), (11, 2), "unpacked_size must occupy two bytes");
        assert_eq!((ci, ci_n), (0, 2), "comp_info must occupy two bytes");
        // ...and the padded header still parses back to the same values.
        let parsed = FileHeader::from_raw(&raw, raw.data_offset).unwrap();
        assert_eq!(parsed.packed_size, 11);
        assert_eq!(parsed.unpacked_size, 11);
        assert_eq!(parsed.crc32_val, Some(0x1234_5678));
    }

    /// Every volume of a split member repeats the member's TOTAL unpacked
    /// size, and WinRAR gives `data_size` the same field width as that total
    /// instead of the width this volume's chunk would need.
    #[test]
    fn split_volume_data_size_uses_the_member_total_width() {
        let split = FileHeader {
            name: "big.bin".into(),
            unpacked_size: 200_000,
            packed_size: 3_793,
            crc32_val: Some(0x1234_5678),
            flags: crate::format::rar5::BLOCK_FLAG_DATA_CONTINUE_TO,
            ..Default::default()
        };
        let raw = crate::format::rar5::headers::parse_block_bytes(&split.to_bytes()).unwrap();
        let body = &raw.header_data;
        let mut off = 0usize;
        let (_ty, _) = next(body, &mut off);
        let (_flags, _) = next(body, &mut off);
        let (ds, ds_n) = next(body, &mut off);
        let (_ff, _) = next(body, &mut off);
        let (us, us_n) = next(body, &mut off);
        assert_eq!(us, 200_000);
        assert_eq!((ds, ds_n), (3_793, us_n));
        assert_eq!(ds_n, 3, "3 793 fits in two bytes; the total forces three");

        // The same member stored whole keeps the same width: the field follows
        // the total, not the value it holds (measured against 7.23, a
        // 200 000-byte member compressed to 63 bytes still writes `data_size`
        // in three bytes).
        let whole = FileHeader {
            name: "big.bin".into(),
            unpacked_size: 200_000,
            packed_size: 63,
            crc32_val: Some(0x1234_5678),
            ..Default::default()
        };
        let raw = crate::format::rar5::headers::parse_block_bytes(&whole.to_bytes()).unwrap();
        let body = &raw.header_data;
        let mut off = 0usize;
        let (_ty, _) = next(body, &mut off);
        let (_flags, _) = next(body, &mut off);
        let (ds, ds_n) = next(body, &mut off);
        assert_eq!((ds, ds_n), (63, 3));
    }

    /// Above ~1 MiB the reservation jumps in tiers, still keyed on the member
    /// total and still applied to both size fields.
    #[test]
    fn member_size_fields_use_the_reserved_width_tiers() {
        assert_eq!(member_size_field_width(0), 2);
        assert_eq!(member_size_field_width(7_679), 2);
        assert_eq!(member_size_field_width(7_680), 3);
        assert_eq!(member_size_field_width(16_383), 3);
        assert_eq!(member_size_field_width(200_000), 3);
        assert_eq!(member_size_field_width(1_048_063), 3);
        assert_eq!(member_size_field_width(1_048_064), 4);
        assert_eq!(member_size_field_width(1_048_575), 4);
        assert_eq!(member_size_field_width(1_048_576), 5);
        assert_eq!(member_size_field_width(2_097_152), 5);
        assert_eq!(member_size_field_width(8_388_607), 5);
        assert_eq!(member_size_field_width(8_388_608), 6);
        assert_eq!(member_size_field_width(256 << 20), 6);
        // Absurd sizes keep widening instead of wrapping.
        assert_eq!(member_size_field_width(u64::MAX), 10);

        let member = FileHeader {
            name: "huge.bin".into(),
            unpacked_size: 1_200_000,
            packed_size: 32_758,
            crc32_val: Some(0x1234_5678),
            flags: crate::format::rar5::BLOCK_FLAG_DATA_CONTINUES,
            ..Default::default()
        };
        let raw = crate::format::rar5::headers::parse_block_bytes(&member.to_bytes()).unwrap();
        let body = &raw.header_data;
        let mut off = 0usize;
        let (_ty, _) = next(body, &mut off);
        let (_flags, _) = next(body, &mut off);
        let (ds, ds_n) = next(body, &mut off);
        let (_ff, _) = next(body, &mut off);
        let (us, us_n) = next(body, &mut off);
        assert_eq!((ds, ds_n), (32_758, 5));
        assert_eq!((us, us_n), (1_200_000, 5));
        // ...and the padded header still parses back to the same values.
        let parsed = FileHeader::from_raw(&raw, raw.data_offset).unwrap();
        assert_eq!(parsed.packed_size, 32_758);
        assert_eq!(parsed.unpacked_size, 1_200_000);
    }

    #[test]
    fn service_block_size_fields_use_a_two_byte_minimum() {
        let framed = build_service_block("QO", &[1, 0x07], 5, 0);
        let raw = crate::format::rar5::headers::parse_block_bytes(&framed).unwrap();
        let body = &raw.header_data;
        let mut off = 0usize;
        let (_ty, _) = next(body, &mut off);
        let (_flags, _) = next(body, &mut off);
        let (_esz, _) = next(body, &mut off); // extra area size (present)
        let (ds, ds_n) = next(body, &mut off);
        let (_ff, _) = next(body, &mut off);
        let (us, us_n) = next(body, &mut off);
        let (_at, _) = next(body, &mut off);
        let (ci, ci_n) = next(body, &mut off);
        assert_eq!((ds, ds_n), (5, 2));
        assert_eq!((us, us_n), (5, 2));
        assert_eq!((ci, ci_n), (0, 2));
    }

    #[test]
    fn stream_block_size_fields_use_the_reserved_width() {
        let framed = build_stream_block(4, 4, 0, 0, 0, &[]);
        let raw = crate::format::rar5::headers::parse_block_bytes(&framed).unwrap();
        let body = &raw.header_data;
        let mut off = 0usize;
        let (_ty, _) = next(body, &mut off);
        let (_flags, _) = next(body, &mut off);
        let (_esz, _) = next(body, &mut off); // extra area size
        let (ds, ds_n) = next(body, &mut off);
        let (ff, _) = next(body, &mut off);
        let (us, us_n) = next(body, &mut off);
        let (_at, _) = next(body, &mut off);
        if ff & crate::format::rar5::FILE_FLAG_CRC32 != 0 {
            off += 4;
        }
        let (ci, ci_n) = next(body, &mut off);
        assert_eq!((ds, ds_n), (4, 3), "a 4-byte stream reserves three bytes");
        assert_eq!((us, us_n), (4, 3));
        assert_eq!((ci, ci_n), (0, 2));
    }
}
