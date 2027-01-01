//! RAR 5.0 recovery volumes (`.rev` files).
//!
//! A `.rev` file stores Reed-Solomon parity for a set of multi-volume
//! archives, using the same 16-bit GF(2^16) Cauchy codec as the inline
//! recovery record (WinRAR's `-rv` switch). Each `.rev` file protects the
//! whole volume set; up to `NR` missing/corrupt volumes can be rebuilt.

use crate::error::{RarError, RarResult};
use crate::io::read_up_to;
use crate::recovery::inline::rar5::encode_parity_shards;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// REV5 file signature, distinct from the RAR archive marker.
pub const REV5_SIGNATURE: &[u8] = b"Rar!\x1aRev";

/// Fixed header-body fields (version, data count, recovery count, rev
/// number, payload CRC) preceding the 12-byte-per-volume table.
const REV5_BODY_FIXED_LEN: u64 = 11;

/// Bytes a header body may carry beyond the fixed fields and the
/// per-volume table. Keeps the allocation bound tolerant of unmodeled
/// fixed fields while still rejecting a hostile `hsize`.
const REV5_HEADER_SLACK: u64 = 64;

/// Stripe size of the streaming `.rev` builder and rebuilder: one stripe of
/// the shard space is read, coded and written before the next is touched, so
/// memory stays O(stripe x volumes) instead of O(volumes x volume size).
/// Tests lower it through the internal `*_chunked` entry points to exercise
/// multi-stripe runs on small volume sets.
const CHUNK: u64 = 1024 * 1024;

/// Refuse non-RAR5 volume sets: legacy RAR 1.5–4.x sets are dispatched to
/// [`crate::recovery::volumes::rar4`] before this check runs, so anything still
/// reaching it (e.g. a RAR 1.3/1.4 `RE~^` set) is unsupported here.
fn ensure_rar5_volume_set(first_volume: &Path) -> RarResult<()> {
    let mut head = [0u8; 8];
    let mut file = fs::File::open(first_volume)?;
    let read = file.read(&mut head)?;
    if read >= 7 && head[..7] == *crate::detect::RAR4_SIGNATURE {
        return Err(RarError::format(
            "legacy recovery volumes are handled by the RAR 1.5-4.x codec",
        ));
    }
    if read >= 4 && head[..4] == *crate::detect::RAR13_SIGNATURE {
        return Err(RarError::unsupported(
            "recovery volumes are not supported for RAR 1.3/1.4 archives",
        ));
    }
    Ok(())
}

/// Number of `.rev` files for `data_count` volumes at `rec_percent`
/// (0-100): `max(1, ceil(pct * ND / 100))`, capped at `ND`.
pub fn plan_recovery_volume_count(data_count: usize, rec_percent: u64) -> RarResult<usize> {
    if data_count == 0 {
        return Err(RarError::format("no data volumes for recovery volumes"));
    }
    let nd = data_count as u64;
    let pct = rec_percent.min(100);
    let nr = (pct * nd).div_ceil(100).max(1).min(nd);
    Ok(nr as usize)
}

/// Serialize the REV5 header body (everything after the 4-byte size field):
/// version, counts, rev number, payload CRC and the per-volume size/CRC
/// table.
fn rev5_header_body(
    rec_index: usize,
    rec_count: usize,
    volume_sizes: &[u64],
    volume_crcs: &[u32],
    payload_crc: u32,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(11 + 12 * volume_sizes.len());
    body.push(1u8); // version
    body.extend((volume_sizes.len() as u16).to_le_bytes()); // data count
    body.extend((rec_count as u16).to_le_bytes());
    body.extend(((volume_sizes.len() + rec_index) as u16).to_le_bytes()); // rev number
    body.extend(payload_crc.to_le_bytes()); // payload CRC32
    for (&size, &crc) in volume_sizes.iter().zip(volume_crcs) {
        body.extend(size.to_le_bytes());
        body.extend(crc.to_le_bytes());
    }
    body
}

/// The 4-byte size field followed by [`rev5_header_body`]; the stored
/// header CRC covers exactly these bytes.
fn rev5_header_content(body: &[u8]) -> Vec<u8> {
    let mut content = Vec::with_capacity(4 + body.len());
    content.extend((body.len() as u32).to_le_bytes());
    content.extend(body);
    content
}

/// Serialize one `.rev` file: signature, header (with the per-volume
/// metadata table) and the parity payload.
pub fn build_recovery_volume_file(
    rec_index: usize,
    rec_count: usize,
    volume_sizes: &[u64],
    volume_crcs: &[u32],
    payload: &[u8],
) -> Vec<u8> {
    let body = rev5_header_body(
        rec_index,
        rec_count,
        volume_sizes,
        volume_crcs,
        crc32fast::hash(payload),
    );
    let header_content = rev5_header_content(&body);
    let header_crc = crc32fast::hash(&header_content);

    let mut out = Vec::with_capacity(8 + 4 + header_content.len() + payload.len());
    out.extend(REV5_SIGNATURE);
    out.extend(header_crc.to_le_bytes());
    out.extend(header_content);
    out.extend(payload);
    out
}

/// Verify the header CRC32 of a `.rev` file over the exact writer coverage:
/// [`build_recovery_volume_file`] hashes `header_content`, i.e. the 4-byte
/// header-size field plus the header body (file bytes `12..16 + hsize`),
/// and stores the CRC right after the signature (bytes `8..12`).
fn verify_rev5_header(data: &[u8], path: &Path) -> RarResult<()> {
    if data.len() < 16 {
        return Err(RarError::format(format!(
            "{}: truncated recovery volume header",
            path.display()
        )));
    }
    let stored = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let hsize = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    let Some(content) = 16usize.checked_add(hsize).and_then(|end| data.get(12..end)) else {
        return Err(RarError::format(format!(
            "{}: truncated recovery volume header",
            path.display()
        )));
    };
    if crc32fast::hash(content) != stored {
        return Err(RarError::format(format!(
            "{}: recovery volume header CRC mismatch",
            path.display()
        )));
    }
    Ok(())
}

/// Parsed REV5 header. Only this bounded part (a 12-byte table entry per
/// data volume) of a `.rev` is held in memory; the parity payload is always
/// seeked and read stripe by stripe.
struct Rev5Header {
    data_count: usize,
    rec_count: usize,
    rec_index: usize,
    payload_crc: u32,
    /// Offset of the first payload byte.
    header_end: u64,
    volume_sizes: Vec<u64>,
    volume_crcs: Vec<u32>,
}

fn truncated_header(path: &Path) -> RarError {
    RarError::format(format!(
        "{}: truncated recovery volume header",
        path.display()
    ))
}

/// Read and verify the header of the `.rev` file `file` (of length `len`)
/// through bounded reads, without materializing the payload.
fn read_rev5_header(file: &mut fs::File, path: &Path, len: u64) -> RarResult<Rev5Header> {
    let mut fixed = [0u8; 16];
    file.seek(SeekFrom::Start(0))?;
    let got = read_up_to(file, &mut fixed)?;
    if got < 12 || fixed[..8] != *REV5_SIGNATURE {
        return Err(RarError::format(format!(
            "{}: not a RAR5 recovery volume",
            path.display()
        )));
    }
    if got < 16 || len < 16 {
        return Err(truncated_header(path));
    }
    let hsize = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as u64;
    let Some(header_end) = 16u64.checked_add(hsize) else {
        return Err(truncated_header(path));
    };
    if header_end > len {
        return Err(truncated_header(path));
    }
    if hsize < REV5_BODY_FIXED_LEN {
        return Err(truncated_header(path));
    }
    // `hsize` is attacker-controlled and only bounded by the file length: a
    // hostile file could claim gigabytes and drive `vec![0u8; hsize]`
    // before any consistency check. The body cannot exceed its own
    // per-volume table (12 bytes per data volume, u16 count) plus the fixed
    // fields, so read the count first and bound the allocation.
    let mut prefix = [0u8; REV5_BODY_FIXED_LEN as usize];
    file.seek(SeekFrom::Start(16))?;
    let got = read_up_to(file, &mut prefix)?;
    if got < prefix.len() {
        return Err(truncated_header(path));
    }
    let table_count = usize::from(u16::from_le_bytes(prefix[1..3].try_into().unwrap()));
    let max_hsize =
        REV5_BODY_FIXED_LEN + (table_count as u64).saturating_mul(12) + REV5_HEADER_SLACK;
    if hsize > max_hsize {
        return Err(RarError::format(format!(
            "{}: recovery volume header size {hsize} exceeds its volume table",
            path.display()
        )));
    }
    let mut data = Vec::with_capacity(header_end as usize);
    data.extend_from_slice(&fixed);
    let mut body = vec![0u8; hsize as usize];
    file.seek(SeekFrom::Start(16))?;
    file.read_exact(&mut body)?;
    data.extend_from_slice(&body);
    verify_rev5_header(&data, path)?;

    let body = &data[16..];
    if body.len() < 11 {
        return Err(truncated_header(path));
    }
    if body[0] != 1 {
        return Err(RarError::format("unsupported recovery volume version"));
    }
    let data_count = usize::from(u16::from_le_bytes(body[1..3].try_into().unwrap()));
    let rec_count = usize::from(u16::from_le_bytes(body[3..5].try_into().unwrap()));
    if data_count == 0 || rec_count == 0 || rec_count > 65535 - data_count {
        return Err(RarError::format("implausible recovery volume parameters"));
    }
    let number = usize::from(u16::from_le_bytes(body[5..7].try_into().unwrap()));
    let rec_index = number
        .checked_sub(data_count)
        .filter(|&i| i < rec_count)
        .ok_or_else(|| RarError::format("out-of-range recovery volume number"))?;
    let payload_crc = u32::from_le_bytes(body[7..11].try_into().unwrap());
    let table_len = data_count.saturating_mul(12);
    let Some(table) = body.get(11..11 + table_len) else {
        return Err(truncated_header(path));
    };
    let mut volume_sizes = Vec::with_capacity(data_count);
    let mut volume_crcs = Vec::with_capacity(data_count);
    for entry in table.as_chunks::<12>().0 {
        volume_sizes.push(u64::from_le_bytes(entry[..8].try_into().unwrap()));
        volume_crcs.push(u32::from_le_bytes(entry[8..].try_into().unwrap()));
    }
    Ok(Rev5Header {
        data_count,
        rec_count,
        rec_index,
        payload_crc,
        header_end,
        volume_sizes,
        volume_crcs,
    })
}

/// CRC32 of exactly `len` bytes from the current position.
fn crc32_exact(
    file: &mut fs::File,
    len: u64,
    buf: &mut [u8],
    check_cancel: &impl Fn() -> RarResult<()>,
) -> RarResult<u32> {
    let mut hasher = crc32fast::Hasher::new();
    let mut remaining = len;
    while remaining > 0 {
        check_cancel()?;
        let want = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    Ok(hasher.finalize())
}

struct VolumeParts {
    rev5_width: Option<usize>,
    data: BTreeMap<usize, PathBuf>,
    recovery: Vec<(usize, PathBuf)>,
}

fn volume_parts(entry: &Path, base: &str, width: usize, direct: bool) -> RarResult<VolumeParts> {
    let mut parts = scan_volume_parts(entry, base, width, None)?;
    if direct {
        parts
            .recovery
            .sort_by_key(|(_, path)| path.file_name() != entry.file_name());
    }
    if parts.recovery.is_empty() || (direct && parts.recovery[0].1.file_name() != entry.file_name())
    {
        return Err(RarError::format(format!(
            "{}: no recovery volumes found",
            entry.display()
        )));
    }
    Ok(parts)
}

/// Keep the actual spelling of each data volume and the entry's padding so
/// similarly named sets cannot supply each other's data or parity.
fn scan_volume_parts(
    entry: &Path,
    base: &str,
    width: usize,
    mut scan: Option<&mut super::RecoveryScan>,
) -> RarResult<VolumeParts> {
    // An unpadded multi-digit entry gives only an upper bound: part10
    // belongs to both part1..part10 and part01..part10. Shorter siblings
    // disambiguate it. Never combine incompatible padding schemes.
    let infer_width = scan.is_none()
        && width > 1
        && entry
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.as_bytes()[stem.len() - width] != b'0');
    let mut max_width = width;
    let mut padding = if infer_width { 1 } else { width };
    let mut data = BTreeMap::new();
    let mut recovery = BTreeMap::new();
    for item in fs::read_dir(crate::fs::atomic::parent_dir(entry))? {
        let path = item?.path();
        let sfx = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("sfx"));
        let is_recovery = match path.extension() {
            Some(ext) if ext.eq_ignore_ascii_case("rev") => true,
            Some(ext) if ext.eq_ignore_ascii_case("rar") || sfx => false,
            _ => continue,
        };
        let Some(suffix) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(base))
        else {
            continue;
        };
        let Some((marker, digits)) = suffix.split_at_checked(5) else {
            continue;
        };
        if !marker.eq_ignore_ascii_case(".part") {
            continue;
        }
        let Ok(part) = digits.parse::<u16>() else {
            continue;
        };
        if part == 0 || (sfx && part != 1) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if infer_width && digits.len() <= width {
            max_width = max_width.min(digits.len());
            if digits.starts_with('0') {
                padding = padding.max(digits.len());
            }
        } else if digits != format!("{part:0width$}") {
            continue;
        }
        let parts = if is_recovery {
            if let Some(scan) = &mut scan {
                scan.candidates.insert(path.clone());
            }
            &mut recovery
        } else {
            &mut data
        };
        if parts.insert(usize::from(part) - 1, path).is_some() {
            return Err(RarError::format(format!(
                "ambiguous volume name for {base}.part{part:0width$}"
            )));
        }
    }
    Ok(VolumeParts {
        // Only REV5 requires the same padding for data and recovery rows.
        // Keep scanning for mixed families before deciding which codec owns them.
        rev5_width: (padding <= max_width).then_some(padding),
        data,
        recovery: recovery.into_iter().collect(),
    })
}

struct RevStream {
    index: usize,
    file: fs::File,
    header_end: u64,
}

/// Skip only malformed rows. Filesystem failures, cancellation and a valid
/// header identifying a different row must not be treated as erasures.
fn next_recovery_part(
    parts: &mut impl Iterator<Item = (usize, PathBuf)>,
    expected: Option<&Rev5Header>,
    mut buf: Option<&mut [u8]>,
    check_cancel: &impl Fn() -> RarResult<()>,
) -> RarResult<Option<(Rev5Header, RevStream)>> {
    let mut first_header = None;
    let mut legacy = false;
    let mixed = || RarError::format("mixed legacy and RAR5 recovery volumes");
    for (index, path) in parts {
        check_cancel()?;
        if !path.symlink_metadata()?.is_file() {
            return Err(RarError::format("not a regular recovery volume"));
        }
        let mut file = fs::File::open(&path)?;
        let len = file.metadata()?.len();
        let header = match read_rev5_header(&mut file, &path, len) {
            Ok(header) => header,
            Err(RarError::Format(_)) => {
                // Raw legacy parity has no signature. A verified trailer
                // identifies it even when no data volumes remain.
                if super::rar4::has_valid_trailer(&mut file)? {
                    if expected.is_some() || first_header.is_some() {
                        return Err(mixed());
                    }
                    legacy = true;
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        if legacy {
            return Err(mixed());
        }
        if index != header.rec_index {
            return Err(RarError::format(
                "recovery volume number does not match its name",
            ));
        }
        // A checked header still identifies the set even if its payload is bad.
        if let Some(other) = expected.or(first_header.as_ref())
            && (header.rec_count != other.rec_count
                || header.volume_sizes != other.volume_sizes
                || header.volume_crcs != other.volume_crcs)
        {
            return Err(RarError::format("inconsistent recovery volume set"));
        }
        // Once enough usable rows are open, only verify the remaining
        // headers. Spare payloads are neither hashed nor kept open.
        let Some(buf) = buf.as_deref_mut() else {
            continue;
        };
        let payload_len = len - header.header_end;
        let max_len = header.volume_sizes.iter().copied().max().unwrap_or(0);
        if max_len.checked_next_multiple_of(2) != Some(payload_len)
            || crc32_exact(&mut file, payload_len, buf, check_cancel)? != header.payload_crc
        {
            if expected.is_none() {
                first_header = Some(header);
            }
            continue;
        }
        let stream = RevStream {
            index: header.rec_index,
            file,
            header_end: header.header_end,
        };
        return Ok(Some((header, stream)));
    }
    Ok(None)
}

/// [`crate::recovery::rebuild_missing_volumes`] with a cancellation flag and progress
/// reporting. `progress` receives `(rebuilt_bytes, total_bytes)`, strictly
/// non-decreasing up to `total` on success; `cancel` is polled per chunk.
pub fn rebuild_missing_volumes_with(
    first_volume: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: Option<&mut dyn FnMut(u64, u64)>,
) -> RarResult<Vec<PathBuf>> {
    rebuild_missing_volumes_chunked(first_volume, cancel, progress, CHUNK)
}

/// [`rebuild_missing_volumes_with`] with an explicit stripe size (tests
/// lower it to exercise multi-stripe runs on small volume sets).
fn rebuild_missing_volumes_chunked(
    first_volume: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut progress: Option<&mut dyn FnMut(u64, u64)>,
    chunk: u64,
) -> RarResult<Vec<PathBuf>> {
    use crate::recovery::inline::rar5::reconstruct_data_shards;

    let check_cancel = || -> RarResult<()> {
        if cancel.is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(RarError::Cancelled);
        }
        Ok(())
    };

    check_cancel()?;
    let direct = first_volume
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rev"));
    let rebuild_legacy =
        |progress| super::rar4::rebuild_missing_volumes(first_volume, cancel, progress);
    let name = first_volume.file_name().and_then(|name| name.to_str());
    let numbered = name.and_then(crate::fs::volume::extract_volume_base);
    if direct && numbered.is_none() {
        return rebuild_legacy(progress);
    }
    // Roll back before even probing the entry's signature. The journal
    // can restore both the data volumes and the recovery rows.
    let (base, width) = numbered.unwrap_or_else(|| {
        let base = name
            .and_then(crate::fs::volume::legacy_volume_base)
            .unwrap_or_else(|| crate::fs::volume::volume_base_of(first_volume));
        (base, 1)
    });
    let parent = first_volume.parent().unwrap_or(Path::new("."));
    let mut set = crate::fs::atomic::StagedSet::new(parent, &base)?;
    if !direct {
        if super::rar4::is_legacy_rev_set(first_volume)? {
            return rebuild_legacy(progress);
        }
        ensure_rar5_volume_set(first_volume)?;
    }
    let candidates = volume_parts(first_volume, &base, width, direct)?;
    let data = candidates.data;
    let entry_index = candidates.recovery[0].0;
    let mut parts = candidates.recovery.into_iter();
    let mut buf = vec![0u8; chunk as usize];
    let Some((header, first)) =
        next_recovery_part(&mut parts, None, Some(&mut buf), &check_cancel)?
    else {
        if direct && super::rar4::is_legacy_rev_set(first_volume)? {
            return rebuild_legacy(progress);
        }
        return Err(RarError::format("no valid recovery volumes found"));
    };
    let width = candidates
        .rev5_width
        .ok_or_else(|| RarError::format("ambiguous volume padding"))?;
    if direct && entry_index >= header.rec_count {
        return Err(RarError::format("out-of-range recovery volume number"));
    }
    let data_count = header.data_count;
    if !direct
        && !data
            .range(..data_count)
            .any(|(_, path)| path.file_name() == first_volume.file_name())
    {
        return Err(RarError::format(
            "requested data volume is not part of the recovery set",
        ));
    }
    let volume_sizes = &header.volume_sizes;
    let volume_crcs = &header.volume_crcs;
    // The checked payload length above guarantees rounding cannot overflow.
    let padded_max = volume_sizes
        .iter()
        .copied()
        .max()
        .unwrap()
        .next_multiple_of(2);
    // An existing part is a survivor only if both its length and its
    // whole-volume checksum match. Read errors are not erasures.
    let mut survivors = Vec::with_capacity(data_count);
    let mut missing = Vec::new();
    let mut targets = Vec::new();
    // Executable extensions belong only to an existing first volume.
    let extension = data
        .values()
        .filter_map(|path| path.extension())
        .find(|ext| ext.eq_ignore_ascii_case("rar"))
        .unwrap_or("rar".as_ref());
    for i in 0..data_count {
        check_cancel()?;
        let vol = data.get(&i).cloned().unwrap_or_else(|| {
            parent
                .join(format!("{base}.part{:0width$}.rar", i + 1))
                .with_extension(extension)
        });
        let damaged = match vol.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
            Ok(meta) => {
                if !meta.is_file() {
                    return Err(RarError::format(format!(
                        "{}: not a regular volume",
                        vol.display()
                    )));
                }
                ensure_rar5_volume_set(&vol)?;
                if meta.len() == volume_sizes[i]
                    && crc32_exact(
                        &mut fs::File::open(&vol)?,
                        meta.len(),
                        &mut buf,
                        &check_cancel,
                    )? == volume_crcs[i]
                {
                    survivors.push(Some(vol));
                    continue;
                }
                true
            }
        };
        survivors.push(None);
        missing.push(i);
        targets.push((vol, damaged));
    }
    // Only the selected rows are needed. Preserve their actual indices
    // in the Cauchy matrix even when earlier recovery volumes are absent.
    let mut rev_streams = vec![first];
    while rev_streams.len() < missing.len() {
        let Some((_, stream)) =
            next_recovery_part(&mut parts, Some(&header), Some(&mut buf), &check_cancel)?
        else {
            break;
        };
        rev_streams.push(stream);
    }
    next_recovery_part(&mut parts, Some(&header), None, &check_cancel)?;
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    if missing.len() > rev_streams.len() {
        return Err(RarError::format(format!(
            "{} volume(s) missing or damaged but only {} recovery volume(s) available",
            missing.len(),
            rev_streams.len()
        )));
    }

    struct RebuiltOutput {
        index: usize,
        tmp: PathBuf,
        file: fs::File,
        written: u64,
    }
    let mut outputs: Vec<RebuiltOutput> = Vec::with_capacity(missing.len());
    for (&index, (final_path, _)) in missing.iter().zip(&targets) {
        let (tmp, file) = crate::fs::atomic::create_temp(final_path)?;
        set.track(tmp.clone(), final_path);
        outputs.push(RebuiltOutput {
            index,
            tmp,
            file,
            written: 0,
        });
    }

    let mut offset = 0u64;
    let result = (|| -> RarResult<()> {
        while offset < padded_max {
            check_cancel()?;
            if let Some(p) = progress.as_deref_mut() {
                p(offset, padded_max);
            }
            let want = (padded_max - offset).min(chunk) as usize;
            let mut data_shards: Vec<Option<Vec<u8>>> = Vec::with_capacity(data_count);
            for (i, vol) in survivors.iter().enumerate() {
                let Some(path) = vol else {
                    data_shards.push(None);
                    continue;
                };
                let mut buf = vec![0u8; want];
                let size = volume_sizes[i];
                if offset < size {
                    let to_read = (size - offset).min(want as u64) as usize;
                    let mut f = std::fs::File::open(path)?;
                    f.seek(SeekFrom::Start(offset))?;
                    let mut limited = f.take(to_read as u64);
                    limited.read_exact(&mut buf[..to_read])?;
                }
                data_shards.push(Some(buf));
            }
            let data_refs: Vec<Option<&[u8]>> = data_shards.iter().map(|s| s.as_deref()).collect();
            let mut rev_bufs = Vec::with_capacity(rev_streams.len());
            for rev in &mut rev_streams {
                let mut buf = vec![0u8; want];
                rev.file.seek(SeekFrom::Start(rev.header_end + offset))?;
                rev.file.read_exact(&mut buf)?;
                rev_bufs.push((rev.index, buf));
            }
            let recovery_shards: Vec<(usize, &[u8])> = rev_bufs
                .iter()
                .map(|(index, buf)| (*index, buf.as_slice()))
                .collect();
            let all = reconstruct_data_shards(&data_refs, &recovery_shards)
                .map_err(|e| RarError::format(format!("recovery volume reconstruction: {e}")))?;
            for (slot, &index) in missing.iter().enumerate() {
                outputs[slot].file.write_all(&all[index])?;
                outputs[slot].written += all[index].len() as u64;
            }
            offset += want as u64;
            if let Some(p) = progress.as_deref_mut() {
                p(offset.min(padded_max), padded_max);
            }
        }
        Ok(())
    })();
    result?;

    // Validate each rebuilt volume against its recorded size and CRC32
    // before anything is installed: a corrupt reconstruction must never
    // replace a volume.
    for output in outputs {
        let RebuiltOutput {
            index,
            tmp,
            file,
            written,
            ..
        } = output;
        let size = volume_sizes[index];
        let expected_crc = volume_crcs[index];
        // The closure owns the write handle (it must close before install);
        // the temp path is read back for its CRC check.
        let tmp_for_check = tmp;
        let step = (|| -> RarResult<()> {
            check_cancel()?;
            if written < padded_max {
                return Err(RarError::format(format!(
                    "reconstructed volume {} is shorter than expected",
                    index + 1
                )));
            }
            file.set_len(size)?;
            file.sync_all()?;
            drop(file);
            let actual_crc = crc32_exact(
                &mut fs::File::open(&tmp_for_check)?,
                size,
                &mut buf,
                &check_cancel,
            )?;
            if actual_crc != expected_crc {
                return Err(RarError::crc(
                    expected_crc,
                    actual_crc,
                    format!("reconstructed volume {}", index + 1),
                ));
            }
            Ok(())
        })();
        // A failure leaves the set uncommitted: drop sweeps every temp.
        step?;
    }

    // Install the validated set as one transaction: either every rebuilt
    // volume lands or none does, so a failure cannot leave a half-rebuilt
    // set behind.
    let mut rebuilt = Vec::with_capacity(targets.len());
    for (path, damaged) in targets {
        super::prepare_rebuilt_volume(&mut set, &path, damaged)?;
        rebuilt.push(path);
    }
    check_cancel()?;
    set.commit()?;
    Ok(rebuilt)
}

/// Only return rows whose checksummed table identifies these exact data files.
pub(crate) fn matching_recovery_volumes(
    paths: &[PathBuf],
    check_cancel: impl Fn() -> RarResult<()>,
    scan: &mut super::RecoveryScan,
) -> RarResult<Vec<PathBuf>> {
    let base = crate::fs::volume::volume_base_of(&paths[0]);
    let width = crate::fs::volume::volume_part_width(&paths[0]);
    let parts = scan_volume_parts(&paths[0], &base, width, Some(scan))?;
    if parts.recovery.is_empty() {
        return Ok(Vec::new());
    }
    let mut buf = vec![0; CHUNK as usize];
    let mut sizes = Vec::new();
    let mut crcs = Vec::new();
    let mut matched = Vec::new();
    for (index, path) in parts.recovery {
        let mut row = std::iter::once((index, path.clone()));
        let checked =
            next_recovery_part(&mut row, None, Some(&mut buf), &check_cancel).and_then(|row| {
                row.ok_or_else(|| RarError::format("invalid recovery header or payload"))
            });
        let header = match checked {
            Ok((header, _)) => header,
            Err(error) => {
                check_cancel()?;
                scan.diagnostics
                    .push(RarError::context(path.display().to_string(), error));
                continue;
            }
        };
        if header.data_count != paths.len() {
            continue;
        }
        if sizes.is_empty() {
            for data in paths {
                let mut file = fs::File::open(data)?;
                let len = file.metadata()?.len();
                sizes.push(len);
                crcs.push(crc32_exact(&mut file, len, &mut buf, &check_cancel)?);
            }
        }
        if header.volume_sizes == sizes && header.volume_crcs == crcs {
            matched.push(path);
        }
    }
    Ok(matched)
}

/// Build `.rev` recovery volumes for an existing multi-volume set,
/// streaming all volumes in lockstep chunks (memory stays bounded at
/// O(chunk × volume count)).
///
/// `rec_count` is the exact number of `.rev` files to produce; it is
/// clamped to `10 × volume count` (WinRAR's `rv[N]` cap) and to the
/// 65535 total-volume limit of the format. The `.rev` files are named
/// after the set with the same zero-padding as the volumes
/// (`<base>.partNN.rev`), matching WinRAR. Each file is built under a
/// temporary sibling and installed only once the whole set is complete,
/// so a failure leaves existing `.rev` files untouched. Returns the
/// final paths.
pub fn build_recovery_volumes_for_set(
    volume_paths: &[PathBuf],
    rec_count: usize,
) -> RarResult<Vec<PathBuf>> {
    build_parity(
        volume_paths,
        rec_count,
        CHUNK,
        crate::recovery::parity::ParityTarget::Install,
    )
}

pub(crate) fn stage_recovery_volumes_for_set(
    volume_paths: &[PathBuf],
    rec_count: usize,
) -> RarResult<Vec<PathBuf>> {
    build_parity(
        volume_paths,
        rec_count,
        CHUNK,
        crate::recovery::parity::ParityTarget::Stage,
    )
}

#[cfg(test)]
/// [`build_recovery_volumes_for_set`] with an explicit stripe size (tests
/// lower it to exercise multi-stripe runs on small volume sets).
fn build_recovery_volumes_for_set_chunked(
    volume_paths: &[PathBuf],
    rec_count: usize,
    chunk: u64,
) -> RarResult<Vec<PathBuf>> {
    build_parity(
        volume_paths,
        rec_count,
        chunk,
        crate::recovery::parity::ParityTarget::Install,
    )
}

fn build_parity(
    volume_paths: &[PathBuf],
    rec_count: usize,
    chunk: u64,
    target: crate::recovery::parity::ParityTarget,
) -> RarResult<Vec<PathBuf>> {
    let nd = volume_paths.len();
    if nd == 0 {
        return Err(RarError::format("no volumes for recovery volumes"));
    }
    // A count of zero asks for no recovery volumes, not the format minimum.
    if rec_count == 0 {
        return Ok(Vec::new());
    }
    let base = crate::fs::volume::volume_base_of(&volume_paths[0]);
    let parent = volume_paths[0].parent().unwrap_or(Path::new("."));
    let mut set = crate::recovery::parity::ParitySet::new(parent, &base, target)?;
    // Legacy RAR 1.5–4.x sets use their own recovery-volume codec.
    if crate::recovery::volumes::rar4::is_legacy_rev_set(&volume_paths[0])? {
        return super::rar4::build_parity(volume_paths, rec_count, set);
    }
    ensure_rar5_volume_set(&volume_paths[0])?;
    if nd > 65535 {
        return Err(RarError::format(format!(
            "too many volumes ({nd}) for recovery volumes; maximum is 65535"
        )));
    }
    let rec_count = rec_count.min(nd * 10).max(1);
    if nd + rec_count > 65535 {
        return Err(RarError::format(format!(
            "data ({nd}) + recovery ({rec_count}) volumes exceed the 65535 limit"
        )));
    }

    // Stream all volumes in lockstep stripes: per-stripe Reed-Solomon
    // parity keeps memory bounded at O(stripe x volumes) and CRCs are
    // computed in the same pass.
    let mut volume_sizes = Vec::with_capacity(nd);
    let mut readers = Vec::with_capacity(nd);
    let mut crcs = Vec::with_capacity(nd);
    for vol in volume_paths {
        let size = fs::metadata(vol)?.len();
        volume_sizes.push(size);
        readers.push(fs::File::open(vol)?);
        crcs.push(crc32fast::Hasher::new());
    }
    let max_len = *volume_sizes.iter().max().unwrap_or(&0);
    let padded_max = if max_len % 2 == 0 {
        max_len
    } else {
        max_len + 1
    };

    // `.rev` names must carry the same padding as the volume set (which
    // comes from the file names, not the discovered count: a set with a
    // missing middle volume is discovered as a prefix but keeps its
    // original padding).
    let pad = crate::fs::volume::volume_part_width(&volume_paths[0]).max(1);

    // Create the `.rev` files as temporary siblings and fill them stripe
    // by stripe; the header is backfilled in place once the volume CRCs
    // and the payload CRC are known. The whole set installs as one
    // transaction (see ParitySet), so a failure leaves existing `.rev`
    // files untouched and no temps behind.
    struct RevOutput {
        file: fs::File,
        /// Header body with placeholder CRCs (finalized in place later).
        body: Vec<u8>,
        payload_crc: crc32fast::Hasher,
    }
    let zero_crcs = vec![0u32; nd];
    let mut outputs: Vec<RevOutput> = Vec::with_capacity(rec_count);
    for k in 0..rec_count {
        let rev_path = parent.join(format!("{base}.part{:0pad$}.rev", k + 1, pad = pad));
        let body = rev5_header_body(k, rec_count, &volume_sizes, &zero_crcs, 0);
        let header_content = rev5_header_content(&body);
        let (_tmp, mut file) = set.stage(&rev_path)?;
        file.write_all(REV5_SIGNATURE)?;
        file.write_all(&0u32.to_le_bytes())?; // header CRC placeholder
        file.write_all(&header_content)?;
        outputs.push(RevOutput {
            file,
            body,
            payload_crc: crc32fast::Hasher::new(),
        });
    }

    let result = (|| -> RarResult<()> {
        let mut offset = 0u64;
        while offset < padded_max {
            let want = (padded_max - offset).min(chunk) as usize;
            let mut chunk_bufs: Vec<Vec<u8>> = Vec::with_capacity(nd);
            for (i, reader) in readers.iter_mut().enumerate() {
                let mut buf = vec![0u8; want];
                if offset < volume_sizes[i] {
                    let to_read = (volume_sizes[i] - offset).min(want as u64) as usize;
                    let n = read_up_to(reader, &mut buf[..to_read])?;
                    if n != to_read {
                        return Err(RarError::Io(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!(
                                "volume {} shrank while building recovery volumes",
                                volume_paths[i].display()
                            ),
                        )));
                    }
                    crcs[i].update(&buf[..to_read]);
                    buf[to_read..].fill(0); // zero-pad to the stripe length
                }
                chunk_bufs.push(buf);
            }
            let refs: Vec<&[u8]> = chunk_bufs.iter().map(|b| b.as_slice()).collect();
            let parity = encode_parity_shards(&refs, rec_count)
                .map_err(|e| RarError::format(format!("recovery volumes encode: {e}")))?;
            for (output, bytes) in outputs.iter_mut().zip(parity.iter()) {
                output.payload_crc.update(bytes);
                output.file.write_all(bytes)?;
            }
            offset += want as u64;
        }

        // Backfill the final header now that every CRC is known. The
        // payload length is fixed by the stripe loop, so rewriting the
        // header in place does not change the file layout.
        let volume_crcs: Vec<u32> = crcs.into_iter().map(|h| h.finalize()).collect();
        for output in outputs.iter_mut() {
            let payload_crc =
                std::mem::replace(&mut output.payload_crc, crc32fast::Hasher::new()).finalize();
            output.body[7..11].copy_from_slice(&payload_crc.to_le_bytes());
            for (i, crc) in volume_crcs.iter().enumerate() {
                let at = 11 + i * 12 + 8;
                output.body[at..at + 4].copy_from_slice(&crc.to_le_bytes());
            }
            let header_content = rev5_header_content(&output.body);
            let header_crc = crc32fast::hash(&header_content);
            output.file.seek(SeekFrom::Start(8))?;
            output.file.write_all(&header_crc.to_le_bytes())?;
            output.file.seek(SeekFrom::Start(12))?;
            output.file.write_all(&header_content)?;
        }
        Ok(())
    })();
    result?;

    // The whole parity set is built: close the staged files and install the
    // set as one transaction (ParitySet refuses a non-file final and sweeps
    // the temps on failure), so a failure cannot leave a half-replaced
    // parity set.
    for output in outputs {
        drop(output.file);
    }
    set.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_crc_is_verified_but_does_not_cover_payload() {
        let payload = vec![0x5au8; 512];
        let file = build_recovery_volume_file(0, 1, &[1024], &[0xdead_beef], &payload);
        let path = Path::new("set.part1.rev");

        // Positive control: the freshly built header verifies.
        verify_rev5_header(&file, path).unwrap();

        // A flipped header content byte (here the version field) is caught.
        let mut corrupted = file.clone();
        corrupted[16] ^= 0x40;
        let err = verify_rev5_header(&corrupted, path).unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "got {err}");

        // A flipped stored CRC is caught too.
        let mut corrupted = file.clone();
        corrupted[8] ^= 0x01;
        assert!(matches!(
            verify_rev5_header(&corrupted, path).unwrap_err(),
            RarError::Format(_)
        ));

        // The parity payload lies outside the verified header.
        let mut payload_flip = file;
        let last = payload_flip.len() - 1;
        payload_flip[last] ^= 0xff;
        verify_rev5_header(&payload_flip, path).unwrap();
    }

    #[test]
    fn truncated_header_is_rejected() {
        let file = build_recovery_volume_file(0, 1, &[1024], &[0xdead_beef], &[0u8; 64]);
        let err = verify_rev5_header(&file[..20], Path::new("x.rev")).unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "got {err}");
    }

    /// Deterministic non-RAR5 byte patterns: the builders only inspect
    /// volume contents, so plain files exercise the `.rev` codec directly.
    fn write_fake_volumes(dir: &Path, sizes: &[u64]) -> Vec<PathBuf> {
        write_fake_volumes_padded(dir, sizes, 1)
    }

    /// [`write_fake_volumes`] with an explicit part-number padding.
    fn write_fake_volumes_padded(dir: &Path, sizes: &[u64], padding: usize) -> Vec<PathBuf> {
        let mut volumes = Vec::with_capacity(sizes.len());
        for (i, &size) in sizes.iter().enumerate() {
            let path = dir.join(format!(
                "set.part{:0padding$}.rar",
                i + 1,
                padding = padding
            ));
            let mut bytes = vec![0u8; size as usize];
            let mut state = 0x1234_5678u32.wrapping_add(i as u32 + 1);
            for byte in &mut bytes {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                *byte = (state >> 16) as u8;
            }
            fs::write(&path, &bytes).unwrap();
            volumes.push(path);
        }
        volumes
    }

    /// Staging temp names the builder may have leaked into `dir`.
    fn temp_leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| std::path::Path::new(name).extension() == Some("tmp".as_ref()))
            .collect()
    }

    /// Commit-transaction names (`.commit.j`, `.commit.done`, `.bak`) left in `dir`.
    fn commit_leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| {
                name.contains(".commit.")
                    || std::path::Path::new(name).extension() == Some("bak".as_ref())
            })
            .collect()
    }

    /// Buffered reference for the streaming builder: the same lockstep
    /// parity computed by holding full zero-padded volume shards in memory.
    fn buffered_reference(volumes: &[PathBuf], rec_count: usize) -> Vec<Vec<u8>> {
        let sizes: Vec<u64> = volumes
            .iter()
            .map(|path| fs::metadata(path).unwrap().len())
            .collect();
        let max_len = *sizes.iter().max().unwrap();
        let padded_max = if max_len.is_multiple_of(2) {
            max_len
        } else {
            max_len + 1
        } as usize;
        let shards: Vec<Vec<u8>> = volumes
            .iter()
            .map(|path| {
                let mut bytes = fs::read(path).unwrap();
                bytes.resize(padded_max, 0);
                bytes
            })
            .collect();
        let refs: Vec<&[u8]> = shards.iter().map(Vec::as_slice).collect();
        let parity = encode_parity_shards(&refs, rec_count).unwrap();
        let crcs: Vec<u32> = volumes
            .iter()
            .map(|path| crc32fast::hash(&fs::read(path).unwrap()))
            .collect();
        (0..rec_count)
            .map(|k| build_recovery_volume_file(k, rec_count, &sizes, &crcs, &parity[k]))
            .collect()
    }

    #[test]
    fn streaming_build_matches_buffered_reference_over_stripes() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1024, 701, 1023, 100]);
        let expected = buffered_reference(&volumes, 8);

        // A 64-byte stripe makes the 1024-byte shard space span 16 stripes.
        let written = build_recovery_volumes_for_set_chunked(&volumes, 8, 64).unwrap();
        assert_eq!(written.len(), 8);
        for (k, path) in written.iter().enumerate() {
            assert_eq!(
                path.file_name().unwrap().to_string_lossy(),
                format!("set.part{}.rev", k + 1),
                "the builder must return the final paths"
            );
            assert_eq!(fs::read(path).unwrap(), expected[k], "rev {k}");
        }
        assert!(
            temp_leftovers(dir.path()).is_empty(),
            "successful build left temps: {:?}",
            temp_leftovers(dir.path())
        );
    }

    #[test]
    fn streaming_build_failure_leaves_existing_revs_and_removes_temps() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[512, 400]);
        // A pre-existing `.rev` for the second output: the failed build
        // must leave it byte-identical.
        let existing = dir.path().join("set.part2.rev");
        let keep = b"pre-existing parity".to_vec();
        fs::write(&existing, &keep).unwrap();
        // Occupy the first final path with a directory so installing the
        // first completed temp fails after the whole parity set is built.
        fs::create_dir(dir.path().join("set.part1.rev")).unwrap();

        let error = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap_err();
        assert!(matches!(error, RarError::Io(_)), "got {error}");
        assert_eq!(
            fs::read(&existing).unwrap(),
            keep,
            "the pre-existing .rev must survive the failed build"
        );
        assert!(
            temp_leftovers(dir.path()).is_empty(),
            "temps left behind: {:?}",
            temp_leftovers(dir.path())
        );
    }

    /// The partial-install regression: with the conflict on a *later* final
    /// path, the old loop had already replaced the first pre-existing `.rev`
    /// when the install failed. The transactional install must leave it
    /// byte-identical and remove every temp.
    #[test]
    fn streaming_build_partial_install_rolls_back_existing_revs() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[512, 400]);
        let existing = dir.path().join("set.part1.rev");
        let keep = b"pre-existing parity one".to_vec();
        fs::write(&existing, &keep).unwrap();
        // Occupy the second final path so the install cannot complete after
        // the first `.rev` would have been replaced.
        fs::create_dir(dir.path().join("set.part2.rev")).unwrap();

        let error = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap_err();
        assert!(matches!(error, RarError::Io(_)), "got {error}");
        assert_eq!(
            fs::read(&existing).unwrap(),
            keep,
            "the first .rev must be rolled back"
        );
        assert!(
            dir.path().join("set.part2.rev").is_dir(),
            "the conflicting directory must stay untouched"
        );
        assert!(
            temp_leftovers(dir.path()).is_empty(),
            "temps left behind: {:?}",
            temp_leftovers(dir.path())
        );
        assert!(
            commit_leftovers(dir.path()).is_empty(),
            "commit leftovers: {:?}",
            commit_leftovers(dir.path())
        );
    }

    /// A failure inside the install transaction (the journal temp path is
    /// occupied) leaves every pre-existing `.rev` untouched and sweeps all
    /// staged temps.
    #[test]
    fn streaming_build_commit_failure_keeps_existing_revs_and_removes_temps() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[512, 400]);
        let first = dir.path().join("set.part1.rev");
        let second = dir.path().join("set.part2.rev");
        let keep_first = b"pre-existing parity one".to_vec();
        let keep_second = b"pre-existing parity two".to_vec();
        fs::write(&first, &keep_first).unwrap();
        fs::write(&second, &keep_second).unwrap();
        // `commit_files` writes its journal through this exact sibling name.
        fs::create_dir(dir.path().join(".set.commit.j.tmp")).unwrap();

        let error = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap_err();
        assert!(matches!(error, RarError::Io(_)), "got {error}");
        assert_eq!(fs::read(&first).unwrap(), keep_first);
        assert_eq!(fs::read(&second).unwrap(), keep_second);
        // Drop the planted conflict so only transaction leftovers remain.
        fs::remove_dir(dir.path().join(".set.commit.j.tmp")).unwrap();
        assert!(
            temp_leftovers(dir.path()).is_empty(),
            "temps left behind: {:?}",
            temp_leftovers(dir.path())
        );
        assert!(
            commit_leftovers(dir.path()).is_empty(),
            "commit leftovers: {:?}",
            commit_leftovers(dir.path())
        );
    }

    /// The width used for `.rev` probing and rebuilt data-volume lookups
    /// comes from the entry path, so `.part00001.rev` resolves to width 5.
    #[test]
    fn width_helper_reads_padded_part_numbers() {
        assert_eq!(
            crate::fs::volume::volume_part_width(Path::new("set.part00001.rar")),
            5
        );
        assert_eq!(
            crate::fs::volume::volume_part_width(Path::new("set.part00001.rev")),
            5
        );
        assert_eq!(
            crate::fs::volume::volume_part_width(Path::new("set.part01.rar")),
            2
        );
    }

    /// A set of >= 10000 volumes names its parts with five digits: `rc`
    /// must find `.part00001.rev` (a fixed 1..=4 probe misses it) and use
    /// width 5 for the rebuilt data volume too.
    #[test]
    fn five_digit_part_width_rebuilds_from_padded_rev_names() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes_padded(dir.path(), &[1200, 900, 1100], 5);
        assert_eq!(
            volumes[0].file_name().unwrap().to_string_lossy(),
            "set.part00001.rar"
        );
        let original = fs::read(&volumes[1]).unwrap();
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        assert_eq!(
            revs[0].file_name().unwrap().to_string_lossy(),
            "set.part00001.rev"
        );

        fs::remove_file(&volumes[1]).unwrap();
        let rebuilt = rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).unwrap();
        assert_eq!(rebuilt, vec![volumes[1].clone()]);
        assert_eq!(fs::read(&volumes[1]).unwrap(), original);
    }

    /// A hostile `hsize` beyond the header's own volume table must be
    /// rejected before the body is allocated or read.
    #[test]
    fn oversized_header_size_is_rejected_before_the_body_read() {
        let mut bytes = Vec::new();
        bytes.extend(REV5_SIGNATURE);
        bytes.extend(0u32.to_le_bytes()); // stored header CRC: not reached
        let oversized: u32 = 16 * 1024 * 1024;
        bytes.extend(oversized.to_le_bytes());
        bytes.push(1); // version
        bytes.extend(1u16.to_le_bytes()); // one data volume in the table
        bytes.extend(0u16.to_le_bytes());
        bytes.extend(0u16.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        assert_eq!(bytes.len(), 27);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("set.part1.rev");
        fs::write(&path, &bytes).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        // The caller-supplied length would let the old code allocate and
        // read the 16 MiB body; the table bound must fire first.
        let err = read_rev5_header(&mut file, &path, 16 + u64::from(oversized))
            .err()
            .expect("oversized header size accepted");
        assert!(
            matches!(&err, RarError::Format(message) if message.contains("exceeds its volume table")),
            "got {err}"
        );
    }

    #[test]
    fn streaming_rebuild_recovers_missing_volume_across_stripes() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900, 1100]);
        let original = fs::read(&volumes[1]).unwrap();
        build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();

        fs::remove_file(&volumes[1]).unwrap();
        let rebuilt = rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).unwrap();
        assert_eq!(rebuilt, vec![volumes[1].clone()]);
        assert_eq!(fs::read(&volumes[1]).unwrap(), original);
    }

    #[test]
    fn damaged_parts_are_parked_only_after_sparse_reconstruction_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1501, 901, 1100]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 3, 64).unwrap();
        let original = fs::read(&volumes[1]).unwrap();
        let last = fs::read(&volumes[2]).unwrap();
        let mut damaged = original.clone();
        damaged[700] ^= 1;
        fs::write(&volumes[1], &damaged).unwrap();
        fs::write(&volumes[2], b"short").unwrap();
        let bad = volumes[1].with_added_extension("bad");
        fs::write(&bad, b"older backup").unwrap();
        fs::remove_file(&revs[0]).unwrap();
        let parity = fs::read(&revs[2]).unwrap();
        fs::remove_file(&revs[2]).unwrap();
        assert!(rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).is_err());
        assert_eq!(fs::read(&volumes[1]).unwrap(), damaged);
        assert_eq!(fs::read(&volumes[2]).unwrap(), b"short");
        assert!(!volumes[1].with_added_extension("bad2").exists());

        fs::write(&revs[2], parity).unwrap();
        let rebuilt = rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).unwrap();
        assert_eq!(rebuilt, volumes[1..]);
        assert_eq!(fs::read(&volumes[1]).unwrap(), original);
        assert_eq!(fs::read(&volumes[2]).unwrap(), last);
        assert_eq!(fs::read(bad).unwrap(), b"older backup");
        assert_eq!(
            fs::read(volumes[1].with_added_extension("bad2")).unwrap(),
            damaged
        );
        assert_eq!(
            fs::read(volumes[2].with_added_extension("bad")).unwrap(),
            b"short"
        );
    }

    #[test]
    fn rebuild_does_not_replace_a_new_arrival_at_a_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        build_recovery_volumes_for_set_chunked(&volumes, 1, 64).unwrap();
        fs::remove_file(&volumes[1]).unwrap();
        let mut progress = |done, total| {
            if done == total {
                fs::write(&volumes[1], b"new file").unwrap();
            }
        };
        assert!(
            rebuild_missing_volumes_chunked(&volumes[0], None, Some(&mut progress), 64).is_err()
        );
        assert_eq!(fs::read(&volumes[1]).unwrap(), b"new file");
        assert!(temp_leftovers(dir.path()).is_empty());
    }

    #[test]
    fn rebuild_rejects_mixed_parity_before_parking_damaged_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900, 1100]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        let first_row = fs::read(&revs[0]).unwrap();
        // Both individual parity files are valid, but row 2 now describes
        // a different set with the same lengths and counts.
        fs::write(&volumes[1], vec![3; 900]).unwrap();
        build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        fs::write(&revs[0], first_row).unwrap();
        fs::remove_file(&volumes[2]).unwrap();
        let err = rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).unwrap_err();
        assert!(matches!(err, RarError::Format(message) if message.contains("inconsistent")));
        assert_eq!(fs::read(&volumes[1]).unwrap(), vec![3; 900]);
        assert!(!volumes[1].with_added_extension("bad").exists());
        assert!(!volumes[2].exists());
    }

    #[test]
    fn spare_row_conflicts_even_when_the_first_row_would_repair_everything() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        let first_row = fs::read(&revs[0]).unwrap();
        fs::write(&volumes[1], vec![3; 900]).unwrap();
        build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        fs::write(&revs[0], first_row).unwrap();
        // Row one would replace the intact second volume; row two would
        // return early with nothing to do. Both must see the conflict.
        for entry in &revs {
            let error = rebuild_missing_volumes_chunked(entry, None, None, 64).unwrap_err();
            assert!(matches!(error, RarError::Format(msg) if msg.contains("inconsistent")));
            assert_eq!(fs::read(&volumes[1]).unwrap(), vec![3; 900]);
            assert!(!volumes[1].with_added_extension("bad").exists());
            assert!(temp_leftovers(dir.path()).is_empty());
        }
    }

    #[test]
    fn direct_rebuild_uses_only_rows_restored_by_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        let mut backups = Vec::new();
        let mut installs = Vec::new();
        let mut originals = Vec::new();
        for path in revs.iter().chain(&volumes[1..]) {
            originals.push(fs::read(path).unwrap());
            backups.push((path.with_added_extension("bak"), path.clone()));
            installs.push((path.with_added_extension("tmp"), path.clone()));
            fs::rename(path, path.with_added_extension("bak")).unwrap();
        }
        fs::write(&volumes[1], vec![3; 900]).unwrap();
        build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        // Put the two generations back at their pre-publication paths so
        // the real journal captures the identities of both sets.
        for (temp, dest) in &installs {
            fs::rename(dest, temp).unwrap();
        }
        for (old, dest) in &backups {
            fs::rename(old, dest).unwrap();
        }
        crate::fs::atomic::write_commit_journal(dir.path(), "set", &backups, &installs, &[])
            .unwrap();
        for (old, dest) in &backups {
            fs::rename(dest, old).unwrap();
        }
        for (temp, dest) in &installs {
            fs::rename(temp, dest).unwrap();
        }
        let rebuilt = rebuild_missing_volumes_chunked(&revs[0], None, None, 64).unwrap();
        assert!(rebuilt.is_empty());
        for (path, original) in revs.iter().chain(&volumes[1..]).zip(originals) {
            assert_eq!(fs::read(path).unwrap(), original);
        }
        assert!(!volumes[1].with_added_extension("bad").exists());
        assert!(commit_leftovers(dir.path()).is_empty());
    }

    #[test]
    fn standalone_parity_uses_only_data_restored_by_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let expected = buffered_reference(&volumes, 1);
        let stage = dir.path().join("stage");
        let backup = dir.path().join("data.bak");
        fs::write(&stage, vec![3; 900]).unwrap();
        crate::fs::atomic::write_commit_journal(
            dir.path(),
            "set",
            &[(backup.clone(), volumes[1].clone())],
            &[(stage.clone(), volumes[1].clone())],
            &[],
        )
        .unwrap();
        fs::rename(&volumes[1], backup).unwrap();
        fs::rename(stage, &volumes[1]).unwrap();
        let rows = build_recovery_volumes_for_set_chunked(&volumes, 1, 64).unwrap();
        assert_eq!(fs::read(&rows[0]).unwrap(), expected[0]);
    }

    #[test]
    fn rollback_restores_the_entry_before_format_detection() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 1, 64).unwrap();
        let original = fs::read(&volumes[1]).unwrap();
        fs::remove_file(&volumes[1]).unwrap();
        crate::fs::atomic::write_commit_journal(
            dir.path(),
            "set",
            &[(dir.path().join("row.bak"), revs[0].clone())],
            &[],
            &[],
        )
        .unwrap();
        fs::rename(&revs[0], dir.path().join("row.bak")).unwrap();
        rebuild_missing_volumes_chunked(&revs[0], None, None, 64).unwrap();
        assert_eq!(fs::read(&volumes[1]).unwrap(), original);
    }

    #[test]
    fn multi_digit_recovery_row_uses_the_sets_actual_padding() {
        for width in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            let volumes = write_fake_volumes_padded(dir.path(), &[1500, 900], width);
            let revs = build_recovery_volumes_for_set_chunked(&volumes, 11, 64).unwrap();
            let original = fs::read(&volumes[1]).unwrap();
            fs::remove_file(&volumes[1]).unwrap();
            let rebuilt = rebuild_missing_volumes_chunked(&revs[9], None, None, 64).unwrap();
            assert_eq!(rebuilt, volumes[1..]);
            assert_eq!(fs::read(&volumes[1]).unwrap(), original);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 13);
        }
    }

    #[test]
    fn multi_digit_entry_refuses_incompatible_padding_and_does_not_invent_padding() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 11, 64).unwrap();
        let padded = dir.path().join("set.part01.rar");
        fs::rename(&volumes[0], &padded).unwrap();
        fs::remove_file(&volumes[1]).unwrap();
        let err = rebuild_missing_volumes_chunked(&revs[9], None, None, 64).unwrap_err();
        assert!(matches!(err, RarError::Format(message) if message.contains("padding")));
        assert!(padded.exists());
        assert!(!volumes[1].exists());

        // With only rows 10 and 11 left, no leading zero was observed.
        fs::remove_file(&padded).unwrap();
        for row in &revs[..9] {
            fs::remove_file(row).unwrap();
        }
        let rebuilt = rebuild_missing_volumes_chunked(&revs[9], None, None, 64).unwrap();
        assert_eq!(rebuilt, volumes);
        assert!(!padded.exists());
    }

    fn independent_archive(version: crate::ArchiveVersion) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.rar");
        let options = crate::WriterOptions::new().compression(version);
        let mut writer = crate::ArchiveWriter::create_with(&path, options).unwrap();
        writer
            .add_bytes("other.txt", b"independent archive")
            .unwrap();
        writer.finish().unwrap();
        fs::read(path).unwrap()
    }

    #[test]
    fn out_of_range_data_entry_cannot_rebuild_a_shorter_set() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        build_recovery_volumes_for_set_chunked(&volumes, 1, 64).unwrap();
        let other = independent_archive(crate::ArchiveVersion::V50);
        let entry = dir.path().join("set.part10.rar");
        fs::write(&entry, &other).unwrap();
        fs::write(&volumes[1], &other).unwrap();

        let err = crate::rebuild_missing_volumes(&entry).unwrap_err();
        assert!(matches!(err, RarError::Format(msg) if msg.contains("data volume")));
        assert_eq!(fs::read(&volumes[1]).unwrap(), other);
        assert_eq!(fs::read(entry).unwrap(), other);
        assert!(!volumes[1].with_added_extension("bad").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn legacy_data_blocks_rev5_rebuild_from_data_and_recovery_entries() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[900; 10]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 1, 64).unwrap();
        let original = fs::read(&volumes[0]).unwrap();
        let legacy = independent_archive(crate::ArchiveVersion::V29);
        fs::write(&volumes[0], &legacy).unwrap();
        for entry in [&volumes[9], &revs[0]] {
            let err = crate::rebuild_missing_volumes(entry).unwrap_err();
            assert!(matches!(err, RarError::Format(msg) if msg.contains("legacy")));
            assert_eq!(fs::read(&volumes[0]).unwrap(), legacy);
            assert!(!volumes[0].with_added_extension("bad").exists());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 11);
        }

        fs::remove_file(&volumes[0]).unwrap();
        let rebuilt = crate::rebuild_missing_volumes(&volumes[9]).unwrap();
        assert_eq!(rebuilt, volumes[..1]);
        assert_eq!(fs::read(&volumes[0]).unwrap(), original);
    }

    fn build_legacy_trailers(volumes: &[PathBuf], count: usize) -> Vec<PathBuf> {
        for volume in volumes {
            let mut bytes = fs::read(volume).unwrap();
            bytes[..7].copy_from_slice(crate::detect::RAR4_SIGNATURE);
            bytes.extend_from_slice(&[0; 7]);
            fs::write(volume, bytes).unwrap();
        }
        build_recovery_volumes_for_set_chunked(volumes, count, 64).unwrap()
    }

    #[test]
    fn legacy_multi_digit_row_allows_different_data_and_recovery_padding() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes_padded(dir.path(), &[900; 2], 2);
        let revs = build_legacy_trailers(&volumes, 10);
        for (index, row) in revs[..9].iter().enumerate() {
            fs::rename(row, dir.path().join(format!("set.part{}.rev", index + 1))).unwrap();
        }
        let original = fs::read(&volumes[1]).unwrap();
        fs::remove_file(&volumes[1]).unwrap();
        let rebuilt = crate::rebuild_missing_volumes(&revs[9]).unwrap();
        assert_eq!(rebuilt, volumes[1..]);
        assert_eq!(fs::read(&volumes[1]).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 12);
    }

    #[test]
    fn legacy_base_ending_in_part_rebuilds_from_numbered_trailer() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = [dir.path().join("x.part.rar"), dir.path().join("x.part.r00")];
        let options = crate::WriterOptions::new()
            .compression(crate::ArchiveVersion::V29)
            .volume_size(4096)
            .old_numbering(true);
        let mut writer = crate::ArchiveWriter::create_with(&volumes[0], options).unwrap();
        writer
            .add_bytes_with(
                "payload",
                &[42; 6000],
                crate::EntryWriteOptions::new().compression_level(crate::CompressionLevel::STORE),
            )
            .unwrap();
        writer.finish().unwrap();
        let revs = build_recovery_volumes_for_set(&volumes, 1).unwrap();
        assert_eq!(revs[0], dir.path().join("x.part1.rev"));
        for (victim, survivor) in [(&volumes[0], &volumes[1]), (&volumes[1], &volumes[0])] {
            let original = fs::read(victim).unwrap();
            for entry in [&revs[0], survivor] {
                fs::remove_file(victim).unwrap();
                let rebuilt = crate::rebuild_missing_volumes(entry).unwrap();
                assert_eq!(rebuilt, std::slice::from_ref(victim));
                assert_eq!(fs::read(victim).unwrap(), original);
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
            }
        }
    }

    #[test]
    fn legacy_trailers_and_rev5_rows_cannot_replace_each_others_missing_set() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 4, 64).unwrap();
        let legacy = build_legacy_trailers(&volumes, 2);
        assert_eq!(legacy, revs[..2]);
        for volume in &volumes {
            fs::remove_file(volume).unwrap();
        }
        for entry in [&revs[0], &revs[2]] {
            let error = rebuild_missing_volumes_chunked(entry, None, None, 64).unwrap_err();
            assert!(matches!(error, RarError::Format(msg) if msg.contains("mixed")));
            assert!(volumes.iter().all(|path| !path.exists()));
            assert!(temp_leftovers(dir.path()).is_empty());
        }
    }

    #[test]
    fn rebuild_uses_the_actual_case_of_a_rolled_back_volume() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        build_recovery_volumes_for_set_chunked(&volumes, 1, 64).unwrap();
        let upper = volumes[1].with_extension("RAR");
        let parked = upper.with_added_extension("bad");
        fs::rename(&volumes[1], &upper).unwrap();
        crate::fs::atomic::write_commit_journal(
            dir.path(),
            "set",
            &[],
            &[],
            &[(parked.clone(), upper.clone())],
        )
        .unwrap();
        fs::rename(&upper, &parked).unwrap();
        let rebuilt = rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).unwrap();
        assert!(rebuilt.is_empty());
        assert!(upper.exists());
        assert!(!parked.exists());
    }

    #[test]
    fn next_recovery_part_propagates_io_and_cancellation_with_spare_rows() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 3, 64).unwrap();
        let parts = || revs.iter().cloned().enumerate();
        fs::remove_file(&revs[0]).unwrap();
        assert!(matches!(
            next_recovery_part(&mut parts(), None, Some(&mut [0; 64]), &|| Ok(())),
            Err(RarError::Io(_))
        ));

        fs::write(&revs[0], []).unwrap();
        let polls = std::cell::Cell::new(0);
        let cancel_during_payload = || {
            polls.set(polls.get() + 1);
            if polls.get() == 3 {
                return Err(RarError::Cancelled);
            }
            Ok(())
        };
        assert!(matches!(
            next_recovery_part(
                &mut parts(),
                None,
                Some(&mut [0; 64]),
                &cancel_during_payload
            ),
            Err(RarError::Cancelled)
        ));
    }

    #[test]
    fn damaged_payload_does_not_hide_a_conflicting_set_header() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        let mut damaged = fs::read(&revs[0]).unwrap();
        damaged.pop();
        fs::write(&volumes[1], vec![3; 900]).unwrap();
        build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();
        fs::write(&revs[0], damaged).unwrap();
        fs::remove_file(&volumes[1]).unwrap();
        let error = rebuild_missing_volumes_chunked(&revs[0], None, None, 64).unwrap_err();
        assert!(matches!(error, RarError::Format(message) if message.contains("inconsistent")));
        assert!(!volumes[1].exists());
    }

    #[test]
    fn streaming_rebuild_skips_bad_payload_only_with_valid_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let volumes = write_fake_volumes(dir.path(), &[1500, 900, 1100]);
        let revs = build_recovery_volumes_for_set_chunked(&volumes, 2, 64).unwrap();

        let mut damaged = fs::read(&revs[0]).unwrap();
        let last = damaged.len() - 1;
        damaged[last] ^= 0xff;
        fs::write(&revs[0], &damaged).unwrap();
        let original = fs::read(&volumes[1]).unwrap();
        fs::remove_file(&volumes[1]).unwrap();
        rebuild_missing_volumes_chunked(&revs[0], None, None, 64).unwrap();
        assert_eq!(fs::read(&volumes[1]).unwrap(), original);

        fs::remove_file(&volumes[1]).unwrap();
        fs::remove_file(&revs[1]).unwrap();
        let error = rebuild_missing_volumes_chunked(&volumes[0], None, None, 64).unwrap_err();
        assert!(matches!(error, RarError::Format(_)), "got {error}");
        assert!(!volumes[1].exists());
    }
}
