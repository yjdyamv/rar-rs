//! Listing table formatting and member rendering.

use super::extract::volume_number_from_name;
use super::*;

/// WinRAR's integer `Ratio` cell (`0%` for directories and empty members).
fn ratio_percent(size: u64, packed: u64) -> String {
    if size == 0 {
        "0%".to_string()
    } else {
        format!("{}%", u128::from(packed) * 100 / u128::from(size))
    }
}

/// The volume a listing was opened from: WinRAR's table listings show only
/// the members with data in that volume, with per-fragment columns for
/// members split across volumes.
#[derive(Clone, Copy)]
struct VolumeView {
    index: usize,
    count: usize,
    /// 1-based number of the volume the user named, as WinRAR prints it in a
    /// legacy set's totals row. The position in `discover_volumes` usually
    /// gives it, but discovery stops at a hole: `set.part4.rar` in a set that
    /// lost `part2` is not in the list at all, and its number has to come
    /// from the file name.
    number: usize,
}

impl VolumeView {
    fn of(archive: &str) -> Self {
        let path = std::path::Path::new(archive);
        let volumes = rar_rs::discover_volumes(path);
        let opened = path.file_name();
        let index = opened
            .and_then(|name| {
                let name = name.to_string_lossy();
                volumes.iter().position(|volume| {
                    volume.file_name().is_some_and(|candidate| {
                        candidate.to_string_lossy().eq_ignore_ascii_case(&name)
                    })
                })
            })
            .unwrap_or(0);
        let number = opened
            .and_then(|name| volume_number_from_name(&name.to_string_lossy()))
            .unwrap_or(index + 1);
        Self {
            index,
            count: volumes.len(),
            number,
        }
    }

    /// The chunk of `entry` that lives in the opened volume, with its
    /// position in the member's chunk list and its stored checksum; `None`
    /// when the member has no data in this volume (WinRAR omits it).
    fn fragment(&self, entry: &Entry<'_>) -> Option<(usize, u64, Option<u32>)> {
        let chunks = entry.chunks();
        if self.count <= 1 {
            let chunk = chunks.first()?;
            return Some((0, chunk.packed_size, chunk.crc32_val));
        }
        let position = chunks
            .iter()
            .position(|chunk| chunk.volume_index == self.index)?;
        let chunk = &chunks[position];
        Some((position, chunk.packed_size, chunk.crc32_val))
    }

    fn includes(&self, entry: &Entry<'_>) -> bool {
        self.count <= 1 || self.fragment(entry).is_some()
    }

    /// WinRAR's Ratio cell for a fragment: `-->`/`<->`/`<--` for members
    /// split across volumes, the integer percentage otherwise.
    fn ratio_cell(&self, entry: &Entry<'_>, position: usize, packed: u64) -> String {
        let chunks = entry.chunks();
        let leading_missing = entry.metadata().starts_in_earlier_volume();
        let continues = chunks.get(position).is_some_and(|chunk| !chunk.is_final);
        if leading_missing {
            return if continues {
                "<->".to_string()
            } else {
                "<--".to_string()
            };
        }
        if continues {
            return if position == 0 {
                "-->".to_string()
            } else {
                "<->".to_string()
            };
        }
        if position > 0 {
            return "<--".to_string();
        }
        ratio_percent(entry.unpacked_size(), packed)
    }

    /// Whether this fragment starts the member in the opened volume; the
    /// totals rows count only those members, like WinRAR.
    fn starts_here(&self, entry: &Entry<'_>, position: usize) -> bool {
        position == 0 && !entry.metadata().starts_in_earlier_volume()
    }

    /// Whether the fragment is the member's last chunk (the one carrying
    /// the whole-member checksum).
    fn is_final_fragment(&self, entry: &Entry<'_>, position: usize) -> bool {
        position + 1 == entry.chunks().len()
    }
}

/// The `Archive:` / `Details:` preamble of the table listings.
fn list_preamble(rar: &mut ArchiveReader, archive: &str, view: &VolumeView, technical: bool) {
    println!("Archive: {archive}");
    println!("Details: {}", archive_details(rar, view));
    if let Ok(Some(metadata)) = rar.archive_origin() {
        println!("Original name: {}", metadata.name);
        println!(
            "Original time: {}",
            archive_metadata_time(metadata.time, technical)
        );
    }
    println!();
}

/// `-ams` timestamp cell: `l` prints minutes (`YYYY-MM-DD HH:MM`), `lt` adds
/// seconds and the ninth-digit nanosecond field WinRAR shows.
fn archive_metadata_time(time: std::time::SystemTime, technical: bool) -> String {
    let since_epoch = time
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = u32::try_from(since_epoch.as_secs()).unwrap_or(u32::MAX);
    let stamp = crate::cli::time::format_local_time(secs);
    if technical {
        format!("{stamp},{:09}", since_epoch.subsec_nanos())
    } else {
        stamp[..16].to_string()
    }
}

/// WinRAR's `Details:` container label with its `, solid` / `, volume`
/// annotations.
fn archive_details(rar: &mut ArchiveReader, view: &VolumeView) -> String {
    let first = rar.entries().next();
    let version = first.map(|entry| entry.version());
    let mut details = match version {
        Some(rc) if rc.is_rar13() => "RAR 1.4",
        // The whole legacy RAR 1.5–4.x container reports as one family
        // (`RAR 4`), whatever the member `unp_ver`: verified against UnRAR
        // 6.23, which labels `-ma15`/`-ma2`/`-ma4` archives alike.
        Some(rc) if rc.is_rar15_to40() => "RAR 4",
        Some(ArchiveVersion::V70)
            if first
                .and_then(|entry| entry.dict_size_bytes())
                .is_some_and(|size| size > 4 << 30) =>
        {
            "RAR 7"
        }
        _ => "RAR 5",
    }
    .to_string();
    if rar.is_solid() {
        details.push_str(", solid");
    }
    let has_recovery = rar.recovery_record().ok().flatten().is_some();
    if has_recovery {
        details.push_str(", recovery record");
    }
    if rar.headers_encrypted() {
        details.push_str(", encrypted headers");
    }
    // A set that lost a part still is a volume set: WinRAR keeps the label.
    if view.count > 1 || rar.is_volume_set() {
        let rar5 = matches!(version, Some(rc) if rc.is_rar50_plus());
        if rar5 {
            details.push_str(&format!(", volume {}", view.number));
        } else {
            details.push_str(", volume");
        }
    }
    details
}

/// DOS/Windows attribute flags in WinRAR's `lt` column order: `I` (not
/// content indexed), `A`, `D`, `S`, `H`, `R`.
pub fn dos_attributes(attrs: u32) -> String {
    let mut chars = [b'.'; 7];
    if attrs & 0x2000 != 0 {
        chars[0] = b'I';
    }
    if attrs & 0x20 != 0 {
        chars[2] = b'A';
    }
    if attrs & 0x10 != 0 {
        chars[3] = b'D';
    }
    if attrs & 0x04 != 0 {
        chars[4] = b'S';
    }
    if attrs & 0x02 != 0 {
        chars[5] = b'H';
    }
    if attrs & 0x01 != 0 {
        chars[6] = b'R';
    }
    String::from_utf8(chars.to_vec()).expect("ascii attribute cells")
}

/// POSIX mode string (`-rw-r--r--`) for Unix-host members.
fn unix_attributes(attrs: u64) -> String {
    // RAR5 stores the mode directly; RAR 1.5–4.x keeps it in the high word.
    let mode = if attrs & 0o170000 != 0 {
        attrs
    } else {
        attrs >> 16
    };
    let mut out = String::with_capacity(10);
    out.push(match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o010000 => 'p',
        0o020000 => 'c',
        0o060000 => 'b',
        _ => '-',
    });
    for (shift, special) in [(6u32, 0o4000u64), (3, 0o2000), (0, 0o1000)] {
        let bits = (mode >> shift) & 7;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        let exec = bits & 1 != 0;
        let flagged = mode & special != 0;
        out.push(match (exec, flagged) {
            (true, true) if shift == 0 => 't',
            (true, true) => 's',
            (false, true) if shift == 0 => 'T',
            (false, true) => 'S',
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    out
}

fn attributes_cell(entry: &Entry<'_>) -> String {
    let unix_host = if entry.version().is_rar13() {
        false
    } else if entry.version().is_rar15_to40() {
        // Raw RAR4 host table: 3 = Unix, 4 = Mac.
        matches!(entry.host_os_raw(), 3 | 4)
    } else {
        entry.host_os() == 1
    };
    if unix_host {
        unix_attributes(entry.attributes())
    } else {
        dos_attributes(entry.attributes() as u32)
    }
}

/// WinRAR omits `Host OS` for RAR 1.3/1.4 members; legacy members show
/// their raw host (DOS/OS-2/Windows/Unix/Mac).
fn host_os_cell(entry: &Entry<'_>) -> Option<&'static str> {
    if entry.version().is_rar13() {
        return None;
    }
    Some(entry.host_os_name())
}

fn format_byte_count(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes.is_multiple_of(GIB) {
        format!("{}g", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{}m", bytes / MIB)
    } else if bytes.is_multiple_of(KIB) {
        format!("{}k", bytes / KIB)
    } else {
        format!("{bytes}")
    }
}

/// Dictionary size for the `-md=` suffix, per container family.
fn dictionary_size(entry: &Entry<'_>) -> Option<String> {
    if entry.is_dir() {
        return None;
    }
    let version = entry.version();
    if version.is_rar13() {
        return Some("64k".to_string());
    }
    if version.is_rar15_to40() {
        // Window-bits field (7 marks a directory, handled above).
        let bits = entry.comp_dict_size();
        if bits > 6 {
            return None;
        }
        return Some(format_byte_count((64 * 1024) << bits));
    }
    let bytes = entry
        .dict_size_bytes()
        .unwrap_or((128 * 1024) << entry.comp_dict_size());
    Some(format_byte_count(bytes))
}

/// WinRAR's `Compression:` cell (`RAR 5.0(v50) -m3 -md=4m`).
fn compression_cell(entry: &Entry<'_>) -> String {
    let version = entry.version();
    let (family, tag) = if version.is_rar13() {
        // WinRAR labels the RAR 1.3/1.4 codec "RAR 5.0(v13)".
        ("RAR 5.0", "v13")
    } else if version.is_rar15_to40() {
        ("RAR 1.5", version.as_str())
    } else if version == ArchiveVersion::V70
        && entry.dict_size_bytes().is_some_and(|size| size > 4 << 30)
    {
        ("RAR 7.0", "v70")
    } else {
        ("RAR 5.0", "v50")
    };
    let mut cell = format!("{family}({tag}) -m{}", entry.method());
    if let Some(dict) = dictionary_size(entry) {
        cell.push_str(" -md=");
        cell.push_str(&dict);
    }
    cell
}

/// The date/time column pair (`YYYY-MM-DD`, `HH:MM`) WinRAR prints;
/// `????-??-??` / `??:??` when the member carries no time.
fn list_stamp(entry: &Entry<'_>) -> (String, String) {
    if !entry.has_mtime() {
        return ("????-??-??".to_string(), "??:??".to_string());
    }
    let stamp = member_stamp(entry);
    (stamp[..10].to_string(), stamp[11..16].to_string())
}

/// Member timestamp in the container's own time convention: RAR5 stores UTC
/// (rendered local), RAR 1.3–4.x stores DOS local time (rendered as-is).
fn member_stamp(entry: &Entry<'_>) -> String {
    member_stamp_at(entry, entry.raw_mtime())
}

/// A member timestamp in the container's own time convention (see
/// [`member_stamp`]); used for `Created:`/`Accessed:` too.
fn member_stamp_at(entry: &Entry<'_>, secs: u32) -> String {
    let version = entry.version();
    if version.is_rar13_to40() {
        crate::cli::time::format_civil_time(secs)
    } else {
        crate::cli::time::format_local_time(secs)
    }
}

/// Signed variant for ctime/atime, which may be before 1970 on RAR5 Windows.
fn member_stamp_at_signed(entry: &Entry<'_>, secs: i64) -> String {
    let version = entry.version();
    if version.is_rar13_to40() {
        crate::cli::time::format_civil_time(u32::try_from(secs).unwrap_or(0))
    } else {
        crate::cli::time::format_local_time_signed(secs)
    }
}

/// Member name as WinRAR displays it: separators translated to the platform
/// convention while the stored form stays `/`.
pub fn display_name(name: &str) -> String {
    if cfg!(windows) {
        name.replace('/', "\\")
    } else {
        name.to_string()
    }
}

/// The name WinRAR prints for a member: the stored name, plus `;version` when
/// the VERSION extra record marks it as an old version (WinRAR `-ver`). The
/// record is what distinguishes an old version from a plain member, so the
/// suffix comes from the header, not from the stored name. Version 0 is the
/// current member (WinRAR writes the record for it too) and prints bare.
fn entry_display_name(entry: &rar_rs::EntryMetadata) -> String {
    match entry.file_version() {
        Some(version) if version > 0 => display_name(&format!("{};{version}", entry.name())),
        _ => display_name(entry.name()),
    }
}

/// Whether a member passes the requested name filter (empty = everything).
pub fn matches_filter(member: &str, names: &[String]) -> bool {
    names.is_empty()
        || names
            .iter()
            .any(|selector| crate::cli::selector::name_matches(member, selector))
}

/// Bare list (`lb` / `vb`): member names only (of the opened volume).
/// Which service records a listing renders: WinRAR's technical modes show
/// NTFS alternate data streams by default, and its `a` list modifier asks for
/// them on the single-line modes (`la`/`va`/`lba`/`vba`).
#[derive(Clone, Copy, Default, Debug)]
pub struct ServiceListing {
    /// Render NTFS alternate data stream rows.
    pub streams: bool,
    /// Render the trailing `Service: EOF` marker (`lta`/`vta`).
    pub eof_marker: bool,
}

/// The requested member's streams, grouped by owner catalog index.
fn streams_by_owner(
    rar: &ArchiveReader,
    service: ServiceListing,
) -> std::collections::HashMap<usize, Vec<rar_rs::StreamInfo>> {
    let mut by_owner: std::collections::HashMap<usize, Vec<rar_rs::StreamInfo>> =
        std::collections::HashMap::new();
    if service.streams {
        for stream in rar.streams() {
            by_owner.entry(stream.owner_index).or_default().push(stream);
        }
    }
    by_owner
}

/// `RAR 5.0(v50) -m3 -md=128k` for a stream block.
fn stream_compression_cell(stream: &rar_rs::StreamInfo) -> String {
    format!(
        "RAR 5.0(v50) -m{} -md={}",
        stream.method,
        format_byte_count((128 * 1024) << stream.dict_size_log)
    )
}

pub fn list_bare(rar: &ArchiveReader, archive: &str, names: &[String], service: ServiceListing) {
    if listing_quiet() {
        return;
    }
    let view = VolumeView::of(archive);
    let streams = streams_by_owner(rar, service);
    for (index, entry) in rar.entries().enumerate() {
        if !matches_filter(entry.name(), names) || !view.includes(&entry) {
            continue;
        }
        println!("{}", entry_display_name(&entry));
        for stream in streams.get(&index).into_iter().flatten() {
            println!("STM{}", stream.name);
        }
    }
}

/// Standard list (`l`), or the verbose variant with the packed/ratio/CRC
/// columns (`v`), in WinRAR's table shape. On a volume set only the members
/// with data in the opened volume are listed, with per-fragment columns.
pub fn list_entries(
    rar: &mut ArchiveReader,
    archive: &str,
    names: &[String],
    verbose: bool,
    service: ServiceListing,
) {
    if listing_quiet() {
        return;
    }
    let view = VolumeView::of(archive);
    let streams = streams_by_owner(rar, service);
    list_preamble(rar, archive, &view, false);

    let mut total_size = 0u64;
    let mut total_packed = 0u64;
    let mut shown = 0usize;
    let mut row = |entry: &Entry<'_>, position: usize, packed: u64, fragment_crc: Option<u32>| {
        let (date, time) = list_stamp(entry);
        let attrs = attributes_cell(entry);
        let name = entry_display_name(entry);
        if verbose {
            let checksum = if entry.version().is_rar13() {
                if entry.is_dir() {
                    String::new()
                } else {
                    "????????".to_string()
                }
            } else if view.is_final_fragment(entry, position) {
                entry
                    .crc32()
                    .map(|crc| format!("{crc:08X}"))
                    .unwrap_or_default()
            } else {
                fragment_crc
                    .map(|crc| format!("{crc:08X}"))
                    .unwrap_or_default()
            };
            println!(
                "{attrs:>11} {:>10} {:>10} {:>4}  {date} {time}  {checksum:>8}  {name}",
                entry.unpacked_size(),
                packed,
                view.ratio_cell(entry, position, packed),
            );
        } else {
            println!(
                "{attrs:>11} {:>10}  {date} {time}  {name}",
                entry.unpacked_size(),
            );
        }
        if view.starts_here(entry, position) {
            total_size += entry.unpacked_size();
            shown += 1;
        }
        total_packed += packed;
    };

    if verbose {
        println!(" Attributes       Size     Packed Ratio    Date    Time   Checksum  Name");
        println!("----------- ---------- ---------- ----- ---------- -----  --------  ----");
    } else {
        println!(" Attributes       Size     Date    Time   Name");
        println!("----------- ----------  ---------- -----  ----");
    }
    for (index, entry) in rar.entries().enumerate() {
        if !matches_filter(entry.name(), names) || !view.includes(&entry) {
            continue;
        }
        let (position, packed, fragment_crc) = view.fragment(&entry).expect("included above");
        row(&entry, position, packed, fragment_crc);
        // WinRAR's `la`/`va` add one row per stream, after its owner.
        for stream in streams.get(&index).into_iter().flatten() {
            println!(
                "{:>11} {:>10}  {:>10} {:>5}  STM{}",
                ".B", stream.unpacked_size, "", "", stream.name
            );
        }
    }
    // RAR 1.5–4.x sets annotate the totals row like WinRAR (`volume N`);
    // RAR 1.3/1.4, RAR5 and RAR7 leave the cell empty. A set missing a part
    // keeps the annotation, which is why this asks the container rather than
    // the number of files found.
    let legacy = matches!(rar.family(), rar_rs::detect::ArchiveFamily::Rar15To40);
    let volume_cell = (legacy && (view.count > 1 || rar.is_volume_set()))
        .then(|| format!("volume {}", view.number));
    let volume_cell = volume_cell.as_deref().unwrap_or("");
    let total_ratio = ratio_percent(total_size, total_packed);
    if verbose {
        println!("----------- ---------- ---------- ----- ---------- -----  --------  ----");
        println!(
            "{:>11} {:>10} {:>10} {:>4}  {volume_cell:<10} {:>5}  {:>8}  {shown}",
            "", total_size, total_packed, total_ratio, "", ""
        );
    } else {
        println!("----------- ----------  ---------- -----  ----");
        println!(
            "{:>11} {:>10}  {volume_cell:<10} {:>5}  {shown}",
            "", total_size, ""
        );
    }
    println!();
}

/// Technical list (`lt` / `vt`): WinRAR's per-member block shape (fragment
/// values when listing one volume of a set).
pub fn list_technical(
    rar: &mut ArchiveReader,
    archive: &str,
    names: &[String],
    service: ServiceListing,
) {
    if listing_quiet() {
        return;
    }
    let view = VolumeView::of(archive);
    let streams = streams_by_owner(rar, service);
    list_preamble(rar, archive, &view, true);
    for (index, entry) in rar.entries().enumerate() {
        if !matches_filter(entry.name(), names) || !view.includes(&entry) {
            continue;
        }
        let (position, packed, fragment_crc) = view.fragment(&entry).expect("included above");
        println!("{:>12}: {}", "Name", entry_display_name(&entry));
        println!("{:>12}: {}", "Type", member_type_cell(&entry));
        if let Some(redirect) = entry.redirect() {
            println!("{:>12}: {}", "Target", redirect.target);
        }
        if !entry.is_dir() {
            println!("{:>12}: {}", "Size", entry.unpacked_size());
            println!("{:>12}: {}", "Packed size", packed);
            println!(
                "{:>12}: {}",
                "Ratio",
                view.ratio_cell(&entry, position, packed)
            );
        }
        if entry.has_mtime() {
            println!(
                "{:>12}: {},{:09}",
                "Modified",
                member_stamp(&entry),
                entry.raw_mtime_ns().unwrap_or(0)
            );
        }
        // WinRAR lists the creation and access times after the modification
        // time when the archive carries them (RAR5 FILE_TIME records and RAR
        // 1.5-4.x extended-time fields alike).
        if let Some((secs, ns)) = entry.raw_ctime() {
            println!(
                "{:>12}: {},{:09}",
                "Created",
                member_stamp_at_signed(&entry, secs),
                ns
            );
        }
        if let Some((secs, ns)) = entry.raw_atime() {
            println!(
                "{:>12}: {},{:09}",
                "Accessed",
                member_stamp_at_signed(&entry, secs),
                ns
            );
        }
        println!("{:>12}: {}", "Attributes", attributes_cell(&entry));
        // RAR 1.5-4.x per-member comment (`rar cf`); WinRAR 4.20 prints it as a
        // `Comment:` line under the member. RAR5 has no such block.
        if let Some(comment) = entry.comment()
            && !comment.is_empty()
        {
            println!("{:>12}: {}", "Comment", String::from_utf8_lossy(comment));
        }
        if !entry.version().is_rar13() {
            let is_final = view.is_final_fragment(&entry, position);
            let label = if is_final { "CRC32" } else { "Pack-CRC32" };
            let crc = if is_final {
                entry.crc32()
            } else {
                fragment_crc
            };
            if let Some(crc) = crc {
                println!("{:>12}: {crc:08X}", label);
            }
        }
        if let Some(host) = host_os_cell(&entry) {
            println!("{:>12}: {host}", "Host OS");
        }
        println!("{:>12}: {}", "Compression", compression_cell(&entry));
        if let Some(version) = entry.file_version().filter(|version| *version > 0) {
            println!("{:>12}: {version}", "File version");
        }
        if entry.comp_solid() && !entry.version().is_rar13() {
            // WinRAR marks chain continuations, with a trailing space after
            // the value.
            println!("{:>12}: solid ", "Flags");
        }
        println!();
        // Technical listings show the member's NTFS streams as their own
        // blocks, like WinRAR's `lt`/`vt`.
        for stream in streams.get(&index).into_iter().flatten() {
            println!("{:>12}: STM", "Name");
            println!("{:>12}: NTFS alternate data stream", "Type");
            println!("{:>12}: {}", "Target", stream.name);
            println!("{:>12}: {}", "Size", stream.unpacked_size);
            println!("{:>12}: {}", "Packed size", stream.compressed_size);
            println!(
                "{:>12}: {}",
                "Ratio",
                ratio_percent(stream.unpacked_size, stream.compressed_size)
            );
            println!("{:>12}: .B", "Attributes");
            if let Some(crc) = stream.crc32 {
                println!("{:>12}: {crc:08X}", "CRC32");
            }
            if let Some(host) = host_os_cell(&entry) {
                println!("{:>12}: {host}", "Host OS");
            }
            println!("{:>12}: {}", "Compression", stream_compression_cell(stream));
            println!();
        }
    }
    if service.eof_marker {
        println!("{:>12}: EOF", "Service");
        println!();
    }
}

/// WinRAR's `Type:` cell: redirect members carry their link kind, other
/// entries are files or directories.
fn member_type_cell(entry: &Entry<'_>) -> &'static str {
    match entry.redirect().map(|redirect| redirect.kind) {
        Some(rar_rs::RedirectType::UnixSymlink) => "Unix symbolic link",
        Some(rar_rs::RedirectType::WindowsSymlink) => "Windows symbolic link",
        Some(rar_rs::RedirectType::WindowsJunction) => "NTFS junction point",
        Some(rar_rs::RedirectType::Hardlink) => "Hard link",
        Some(rar_rs::RedirectType::FileCopy) => "File copy",
        _ if entry.is_dir() => "Directory",
        _ => "File",
    }
}
