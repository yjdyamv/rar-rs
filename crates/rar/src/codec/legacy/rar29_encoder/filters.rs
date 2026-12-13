//! The standard VM filters (E8/E8E9, Delta, Audio, RGB, Itanium): bytecode
//! writers, predictors, and filtered-member block encoding.

//! RAR 2.9 VM filter records (E8 / E8E9 / Delta / Audio / RGB / Itanium).

use super::*;

// ═══════════════════════════════════════════════════════════════════════════
//  RAR 2.9 VM filter records (E8 / E8E9 / Delta) — Phase 3
// ═══════════════════════════════════════════════════════════════════════════
//
// A filtered member is coded in two parts: the member's bytes are first
// transformed (x86 call-relative / delta), then the LZ layer compresses the
// transformed bytes while the transform itself travels as a VM-filter
// record (LZ main symbol 257) at the head of the block the filter's range
// starts in. The decoder replays the record and inverse-transforms. The
// wire record layout mirrors `rar29.rs`'s `read_vm_code`/`parse_vm_code`
// (ported from rars). E8/E8E9/Delta reuse the shared RAR5 transform
// primitives (`codec/filters.rs`): the RAR3 standard filters are the same
// transforms, recognised by bytecode fingerprint on the read side.

/// RAR3 standard-filter bytecode for E8/E8E9/Delta (length + CRC32 = the
/// fingerprints `rar29.rs::identify_standard_filter` recognises). Kept
/// verbatim from rars so writer output and reader recognition use the same
/// wire identity.
const RAR3_E8_FILTER_BYTECODE: &[u8] = &[
    0x97, 0x1b, 0x01, 0x28, 0x07, 0x06, 0x98, 0x08, 0x00, 0x00, 0x00, 0xd1, 0x3a, 0x10, 0x15, 0x92,
    0xec, 0x50, 0xcb, 0x99, 0x20, 0xb9, 0x25, 0xf0, 0x29, 0x19, 0x15, 0x53, 0x03, 0x12, 0xae, 0x51,
    0x10, 0x35, 0x59, 0x2b, 0x60, 0x04, 0x15, 0x6d, 0x40, 0x66, 0xab, 0x02, 0x34, 0x49, 0x04, 0x36,
    0x02, 0x52, 0x3e, 0x97, 0x00,
];
const RAR3_E8E9_FILTER_BYTECODE: &[u8] = &[
    0x84, 0x1b, 0x01, 0x28, 0x11, 0x10, 0x69, 0x80, 0x80, 0x00, 0x00, 0x0d, 0x13, 0xa1, 0x01, 0xc6,
    0x89, 0xd2, 0x80, 0xac, 0x97, 0x62, 0x85, 0x5c, 0xc9, 0x05, 0xc9, 0x2f, 0x81, 0x48, 0xc8, 0xaa,
    0x98, 0x18, 0x95, 0x72, 0x88, 0x81, 0xaa, 0xc9, 0x5b, 0x00, 0x20, 0xab, 0x6a, 0x03, 0x35, 0x58,
    0x11, 0xa2, 0x48, 0x21, 0xb0, 0x12, 0x91, 0xf4, 0xb8,
];
const RAR3_DELTA_FILTER_BYTECODE: &[u8] = &[
    0x2f, 0x01, 0x9a, 0x41, 0x80, 0xec, 0x27, 0x48, 0x2f, 0x09, 0x76, 0x6d, 0xd3, 0xea, 0x41, 0x5b,
    0x59, 0x44, 0xe8, 0x17, 0x5c, 0xe1, 0x6c, 0x91, 0x4c, 0x4e, 0x3f, 0x77, 0x00,
];
const RAR3_ITANIUM_FILTER_BYTECODE: &[u8] = &[
    0x46, 0x9e, 0x08, 0x08, 0x0c, 0x0c, 0x00, 0x00, 0x0e, 0x0e, 0x08, 0x08, 0x00, 0x00, 0x08, 0x08,
    0x00, 0x00, 0x6c, 0x11, 0x5a, 0x04, 0xac, 0x0c, 0xc4, 0xcc, 0x5c, 0x08, 0x18, 0x46, 0x24, 0x08,
    0xf9, 0xa0, 0x44, 0x25, 0x12, 0x12, 0x45, 0x85, 0x99, 0x0c, 0x14, 0x00, 0x26, 0x25, 0x58, 0x99,
    0x90, 0x03, 0x38, 0x1a, 0x08, 0xdc, 0x02, 0x30, 0x0c, 0x4e, 0xd1, 0x1d, 0x89, 0xa1, 0xe2, 0xd0,
    0x55, 0x11, 0x33, 0x60, 0x8c, 0x5a, 0x23, 0x06, 0xde, 0x06, 0x18, 0x00, 0x7f, 0xff, 0xfc, 0x4d,
    0xcc, 0x19, 0x17, 0xb3, 0x06, 0xc4, 0x44, 0xb2, 0x32, 0x5a, 0x44, 0xc4, 0xa6, 0x01, 0xf4, 0x24,
    0x88, 0x83, 0x38, 0xcc, 0xc4, 0x11, 0x09, 0x87, 0xa6, 0xe0, 0x46, 0x02, 0xb2, 0x24, 0x03, 0xe2,
    0xa0, 0x32, 0x54, 0x83, 0x52, 0xc5, 0xb1, 0x70,
];
const RAR3_RGB_FILTER_BYTECODE: &[u8] = &[
    0xc5, 0x01, 0x9a, 0x41, 0x95, 0xc9, 0xa6, 0x4d, 0xba, 0x4b, 0x14, 0x0a, 0xf4, 0x9b, 0x80, 0x4c,
    0x00, 0x15, 0xa6, 0xa8, 0x07, 0x26, 0x2a, 0xc9, 0xc4, 0x8b, 0x86, 0x62, 0x32, 0x0f, 0x86, 0x64,
    0x24, 0x06, 0x66, 0x71, 0x19, 0x98, 0xcc, 0x43, 0x33, 0x31, 0x99, 0x00, 0x66, 0x88, 0x33, 0x30,
    0xcc, 0xd1, 0x0e, 0x98, 0x0b, 0x33, 0x34, 0x40, 0x0c, 0xd1, 0x46, 0x66, 0x19, 0x9a, 0x28, 0xcc,
    0x49, 0x80, 0xb3, 0x33, 0x45, 0x00, 0xcd, 0x18, 0x66, 0x61, 0x99, 0xa3, 0x0c, 0xc8, 0x98, 0x0b,
    0x33, 0x34, 0x60, 0x4c, 0xd1, 0x06, 0x68, 0xa5, 0x20, 0x62, 0x66, 0x88, 0x33, 0x46, 0x28, 0x05,
    0x0f, 0x32, 0x0c, 0x4c, 0xd1, 0x46, 0x68, 0xc5, 0x00, 0x41, 0xe4, 0x8f, 0xc8, 0x85, 0x5e, 0x02,
    0x7c, 0xc9, 0x26, 0x81, 0x83, 0xb0, 0x9d, 0xc2, 0xde, 0x9c, 0x78, 0xac, 0xd6, 0x68, 0xb4, 0x0e,
    0x71, 0xdb, 0xb2, 0x49, 0x38, 0x6e, 0x02, 0x2a, 0x2c, 0x41, 0x2b, 0x10, 0x98, 0x82, 0x49, 0x03,
    0x14, 0xf4, 0xe1, 0x97, 0x00,
];
const RAR3_AUDIO_FILTER_BYTECODE: &[u8] = &[
    0x47, 0x01, 0x9a, 0x41, 0x95, 0xe5, 0x72, 0x0d, 0xc2, 0x64, 0x82, 0x74, 0x93, 0x24, 0xb1, 0x40,
    0x06, 0xd8, 0x38, 0x44, 0x00, 0xa8, 0x01, 0x34, 0x11, 0xdc, 0xa1, 0xba, 0x01, 0x99, 0x0c, 0xc4,
    0x03, 0x31, 0x19, 0xa4, 0x06, 0x66, 0x22, 0x60, 0x4d, 0x9a, 0x40, 0x0d, 0x66, 0x8e, 0x60, 0xd0,
    0x30, 0x40, 0x18, 0x26, 0xc1, 0xc8, 0xf6, 0xe6, 0x26, 0x13, 0x78, 0x92, 0x08, 0xe8, 0x50, 0xbc,
    0x5a, 0x07, 0xc6, 0xe9, 0xf5, 0x20, 0xa9, 0xa0, 0xed, 0x37, 0x33, 0x47, 0x39, 0x66, 0x90, 0x70,
    0x19, 0xa3, 0x9b, 0xcf, 0x25, 0x83, 0x80, 0xc1, 0xbd, 0x30, 0x16, 0x6e, 0x23, 0x34, 0x93, 0x81,
    0x16, 0x09, 0xb0, 0x50, 0x18, 0x3b, 0x4d, 0xc8, 0x4c, 0x05, 0x9b, 0x88, 0xc5, 0x28, 0xe0, 0x76,
    0x93, 0x90, 0x98, 0x0b, 0x37, 0x11, 0x8a, 0x59, 0xc4, 0x80, 0x42, 0x48, 0x43, 0xa9, 0x47, 0xee,
    0x43, 0x34, 0x60, 0x47, 0xd4, 0x4a, 0x0d, 0xbb, 0xd3, 0x59, 0xa4, 0x86, 0xee, 0x05, 0x09, 0x40,
    0x26, 0xc9, 0x34, 0x24, 0x76, 0xa0, 0x30, 0x6a, 0x20, 0xea, 0x02, 0x20, 0x04, 0xa0, 0x41, 0x50,
    0x9e, 0x50, 0x3f, 0xe6, 0xe1, 0x28, 0x94, 0x46, 0x01, 0xbd, 0x8b, 0x40, 0xf0, 0x68, 0x11, 0x36,
    0xc9, 0xa1, 0x92, 0x38, 0x11, 0x41, 0x9c, 0xa8, 0x95, 0x10, 0xee, 0x50, 0x66, 0x2b, 0x00, 0x20,
    0x95, 0x11, 0x04, 0x02, 0x62, 0xac, 0x66, 0x8c, 0x6a, 0xca, 0x26, 0x40, 0xb2, 0x67, 0x1b, 0x4b,
    0x26, 0xcc, 0x64, 0x8a, 0x62, 0x71, 0xa2, 0xb8,
];

/// One VM filter pass the LZ layer must announce: transform `block_size`
/// bytes starting `block_start` bytes into the (transformed) member by
/// replaying `code` with `init_regs`.
pub(super) struct OwnedVmFilterRecord {
    block_start: usize,
    block_size: usize,
    init_regs: Vec<(usize, u32)>,
    code: &'static [u8],
}

/// The RAR3 standard filters this encoder can emit. Audio/RGB/Itanium are
/// read (their transforms are in `rar29.rs`) but not yet written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Itanium/Rgb constructed by tests; production auto-selects E8/E8E9/Delta/Audio
pub(crate) enum Rar29FilterKind {
    E8,
    E8E9,
    Delta {
        channels: usize,
    },
    /// Itanium branch-conversion filter (no init registers).
    Itanium,
    /// 24-bit RGB: `width` = scanline width in bytes (multiple of 3), the
    /// optional `pos_r` channel order (0 = RGB, 1 = GBR, 2 = BRG).
    Rgb {
        width: usize,
        pos_r: usize,
    },
    /// 8-bit audio with `channels` interleaved streams.
    Audio {
        channels: usize,
    },
}

/// One filter candidate for a member: the kind to apply and the ranges it
/// would transform.
///
/// The solid search builds this list once per member, then every candidate
/// coder (and both search arms) takes it by the same name, so a reader does not
/// have to tell `(kind, ranges)` tuples apart from other tuple pairs.
pub(crate) type Rar29FilterCandidate = (Rar29FilterKind, Vec<std::ops::Range<usize>>);

/// Transform `data[range]` in place the way the RAR3 standard filter does
/// (same primitives the RAR5 writer uses; verified identical to rars).
/// Returns the record that lets a decoder undo it.
pub(super) fn apply_rar29_filter(
    data: &mut [u8],
    kind: Rar29FilterKind,
    range: std::ops::Range<usize>,
) -> RarResult<OwnedVmFilterRecord> {
    let mut block = data[range.clone()].to_vec();
    let (init_regs, code) = match kind {
        Rar29FilterKind::E8 => {
            crate::codec::common::filters::e8_encode(&mut block, range.start as u64, true);
            (Vec::new(), RAR3_E8_FILTER_BYTECODE)
        }
        Rar29FilterKind::E8E9 => {
            crate::codec::common::filters::e8_encode(&mut block, range.start as u64, false);
            (Vec::new(), RAR3_E8E9_FILTER_BYTECODE)
        }
        Rar29FilterKind::Delta { channels } => {
            block = crate::codec::common::filters::delta_encode(
                &block,
                channels.min(u8::MAX as usize) as u8,
            );
            (vec![(0, channels as u32)], RAR3_DELTA_FILTER_BYTECODE)
        }
        Rar29FilterKind::Itanium => {
            itanium_encode(&mut block, range.start as u32);
            (Vec::new(), RAR3_ITANIUM_FILTER_BYTECODE)
        }
        Rar29FilterKind::Rgb { width, pos_r } => {
            block = rgb_encode(&block, width, pos_r)?;
            let init_regs = if pos_r == 0 {
                vec![(0, width as u32 + 3)]
            } else {
                vec![(0, width as u32 + 3), (1, pos_r as u32)]
            };
            (init_regs, RAR3_RGB_FILTER_BYTECODE)
        }
        Rar29FilterKind::Audio { channels } => {
            block = audio_encode(&block, channels)?;
            (vec![(0, channels as u32)], RAR3_AUDIO_FILTER_BYTECODE)
        }
    };
    data[range.clone()].copy_from_slice(&block);
    Ok(OwnedVmFilterRecord {
        block_start: range.start,
        block_size: range.end - range.start,
        init_regs,
        code,
    })
}

/// Split one filter range into VM-sized chunks (each standard program can
/// only cover `MAX_VM_FILTER_BLOCK_SIZE` bytes per execution; delta chunks
/// also keep whole channel groups). A trailing remainder too small for the
/// filter's unit is left unfiltered.
pub(crate) fn split_rar29_filter_range(
    kind: Rar29FilterKind,
    range: std::ops::Range<usize>,
) -> Vec<std::ops::Range<usize>> {
    const MAX_VM_FILTER_BLOCK_SIZE: usize = 128 * 1024;
    // WinRAR emits x86 filter records 64 KiB at a time rather than at the
    // largest block the VM accepts, and a finer split is what gives the
    // per-record E8/E8E9 choice something to work with: a 128 KiB record can
    // only be all-E8 or all-E8E9.
    const X86_VM_FILTER_BLOCK_SIZE: usize = 64 * 1024;
    let (unit, chunk_size) = match kind {
        Rar29FilterKind::E8 | Rar29FilterKind::E8E9 | Rar29FilterKind::Itanium => {
            (4, X86_VM_FILTER_BLOCK_SIZE)
        }
        Rar29FilterKind::Delta { channels } => {
            let channels = channels.max(1);
            let chunk = MAX_VM_FILTER_BLOCK_SIZE - (MAX_VM_FILTER_BLOCK_SIZE % channels);
            (channels, chunk)
        }
        Rar29FilterKind::Audio { channels } => {
            let channels = channels.max(1);
            let chunk = 120_000 - (120_000 % channels);
            (channels, chunk)
        }
        Rar29FilterKind::Rgb { width, .. } => {
            let width = width.max(3);
            let chunk = MAX_VM_FILTER_BLOCK_SIZE - (MAX_VM_FILTER_BLOCK_SIZE % width);
            (width, chunk)
        }
    };
    let mut out = Vec::new();
    let mut start = range.start;
    while start < range.end {
        let end = (start + chunk_size).min(range.end);
        if end - start < unit {
            break;
        }
        out.push(start..end);
        start = end;
    }
    out
}

// ── RAR3 standard-filter transforms (encode side) ──────────────────────────
// Mirrors of rars' rar29.rs rgb_encode/audio_encode/itanium_encode; the read
// side (rar29.rs) carries the inverse transforms.

fn rgb_predict(prev: u8, upper: u8, upper_left: u8) -> u8 {
    let predicted = i32::from(prev) + i32::from(upper) - i32::from(upper_left);
    let pa = (predicted - i32::from(prev)).abs();
    let pb = (predicted - i32::from(upper)).abs();
    let pc = (predicted - i32::from(upper_left)).abs();
    if pa <= pb && pa <= pc {
        prev
    } else if pb <= pc {
        upper
    } else {
        upper_left
    }
}

fn rgb_encode(data: &[u8], width: usize, pos_r: usize) -> Result<Vec<u8>, RarError> {
    if data.len() < 3 || width == 0 || !width.is_multiple_of(3) || width > data.len() || pos_r > 2 {
        return Err(enc_err("RAR 2.9 RGB filter parameters are invalid"));
    }
    let mut work = data.to_vec();
    for i in (pos_r..work.len().saturating_sub(2)).step_by(3) {
        let green = work[i + 1];
        work[i] = work[i].wrapping_sub(green);
        work[i + 2] = work[i + 2].wrapping_sub(green);
    }

    let mut out = Vec::with_capacity(data.len());
    for channel in 0..3 {
        let mut prev = 0u8;
        let mut i = channel;
        while i < work.len() {
            let predicted = if i >= width + 3 {
                rgb_predict(prev, work[i - width], work[i - width - 3])
            } else {
                prev
            };
            let byte = work[i];
            out.push(predicted.wrapping_sub(byte));
            prev = byte;
            i += 3;
        }
    }
    Ok(out)
}

fn audio_encode(data: &[u8], channels: usize) -> Result<Vec<u8>, RarError> {
    if channels == 0 || channels > 32 {
        return Err(enc_err("RAR 2.9 AUDIO filter channel count is invalid"));
    }
    let mut out = Vec::with_capacity(data.len());
    for channel in 0..channels {
        let mut prev_byte = 0u32;
        let mut prev_delta = 0i32;
        let mut d1 = 0i32;
        let mut d2 = 0i32;
        let mut k1 = 0i32;
        let mut k2 = 0i32;
        let mut k3 = 0i32;
        let mut dif = [0u32; 7];
        let mut byte_count = 0usize;
        let mut i = channel;
        while i < data.len() {
            let d3 = d2;
            d2 = prev_delta - d1;
            d1 = prev_delta;
            let predicted = ((8 * prev_byte as i32 + k1 * d1 + k2 * d2 + k3 * d3) >> 3) & 0xff;
            let decoded = data[i];
            let encoded = (predicted as u8).wrapping_sub(decoded);
            out.push(encoded);
            prev_delta = decoded.wrapping_sub(prev_byte as u8) as i8 as i32;
            prev_byte = decoded as u32;
            let d = (encoded as i8 as i32) << 3;
            dif[0] += d.unsigned_abs();
            dif[1] += (d - d1).unsigned_abs();
            dif[2] += (d + d1).unsigned_abs();
            dif[3] += (d - d2).unsigned_abs();
            dif[4] += (d + d2).unsigned_abs();
            dif[5] += (d - d3).unsigned_abs();
            dif[6] += (d + d3).unsigned_abs();
            if byte_count & 0x1f == 0 {
                let mut min = dif[0];
                let mut min_index = 0usize;
                dif[0] = 0;
                for (index, value) in dif.iter_mut().enumerate().skip(1) {
                    if *value < min {
                        min = *value;
                        min_index = index;
                    }
                    *value = 0;
                }
                match min_index {
                    1 if k1 >= -16 => k1 -= 1,
                    2 if k1 < 16 => k1 += 1,
                    3 if k2 >= -16 => k2 -= 1,
                    4 if k2 < 16 => k2 += 1,
                    5 if k3 >= -16 => k3 -= 1,
                    6 if k3 < 16 => k3 += 1,
                    _ => {}
                }
            }
            byte_count += 1;
            i += channels;
        }
    }
    Ok(out)
}

fn itanium_encode(data: &mut [u8], file_offset: u32) {
    if data.len() <= 21 {
        return;
    }
    let base_offset = file_offset >> 4;
    let block_count = (data.len() - 21).div_ceil(16);
    for block in 0..block_count {
        let pos = block * 16;
        let file_offset = base_offset.wrapping_add(block as u32);
        let mut mask = (0x334b_0000u32 >> (data[pos] & 0x1e)) & 3;
        if mask != 0 {
            mask += 1;
            while mask <= 4 {
                let p = pos + (mask as usize * 5 - 8);
                if ((data[p + 3] >> mask) & 15) == 5 {
                    let raw = u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
                    let mut value = raw >> mask;
                    value = value.wrapping_add(file_offset) & 0x000f_ffff;
                    let raw = (raw & !(0x000f_ffff << mask)) | (value << mask);
                    data[p..p + 4].copy_from_slice(&raw.to_le_bytes());
                }
                mask += 1;
            }
        }
    }
}

/// Write an encoded u32 (2-bit width selector + value), mirroring
/// `rar29.rs::read_encoded_u32` for the widths this encoder emits (16..255
/// never uses the decoder's negative-range branch, and nothing here emits
/// 256..=65535 except via the 16-bit selector).
fn write_encoded_u32(bits: &mut crate::codec::common::bitstream::BitWriter, value: u32) {
    if value < 16 {
        bits.write_bits(0, 2);
        bits.write_bits(value, 4);
    } else if value < 256 {
        bits.write_bits(1, 2);
        bits.write_bits(value, 8);
    } else if value <= 0xffff {
        bits.write_bits(2, 2);
        bits.write_bits(value, 16);
    } else {
        bits.write_bits(3, 2);
        bits.write_bits(value >> 16, 16);
        bits.write_bits(value & 0xffff, 16);
    }
}

/// Encode one VM filter record (rars `encode_vm_filter_record_inner`):
/// `first_byte` flags + body, with the record length packed into the low
/// bits of `first_byte` and optional extension bytes.
fn encode_vm_filter_record_inner(
    record: &OwnedVmFilterRecord,
    program_selector: u32,
    include_code: bool,
) -> RarResult<Vec<u8>> {
    if record.block_size == 0 {
        return Err(enc_err("RAR 2.9 VM filter block is empty"));
    }
    if include_code && record.code.is_empty() {
        return Err(enc_err("RAR 2.9 VM filter bytecode is empty"));
    }

    let mut body = crate::codec::common::bitstream::BitWriter::new();
    write_encoded_u32(&mut body, program_selector);
    write_encoded_u32(
        &mut body,
        u32::try_from(record.block_start)
            .map_err(|_| enc_err("RAR 2.9 VM block start overflows"))?,
    );
    write_encoded_u32(
        &mut body,
        u32::try_from(record.block_size).map_err(|_| enc_err("RAR 2.9 VM block size overflows"))?,
    );
    if !record.init_regs.is_empty() {
        let mut mask = 0u32;
        for &(index, _) in &record.init_regs {
            if index >= 7 {
                return Err(enc_err("RAR 2.9 VM init register index is invalid"));
            }
            mask |= 1 << index;
        }
        body.write_bits(mask, 7);
        for index in 0..7 {
            if let Some((_, value)) = record.init_regs.iter().find(|(reg, _)| *reg == index) {
                write_encoded_u32(&mut body, *value);
            }
        }
    }
    if include_code {
        write_encoded_u32(
            &mut body,
            u32::try_from(record.code.len())
                .map_err(|_| enc_err("RAR 2.9 VM code size overflows"))?,
        );
        for &byte in record.code {
            body.write_bits(u32::from(byte), 8);
        }
    }
    let body = body.into_bytes();

    let mut out = Vec::new();
    let mut first: u8 = 0x80 | 0x20;
    if !record.init_regs.is_empty() {
        first |= 0x10;
    }
    match body.len() {
        1..=6 => first |= (body.len() as u8) - 1,
        7..=262 => {
            first |= 6;
            out.push((body.len() - 7) as u8);
        }
        263..=65535 => {
            first |= 7;
            out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        }
        _ => return Err(enc_err("RAR 2.9 VM filter record is too large")),
    }
    out.insert(0, first);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Encode the filter records whose range starts in `[base, base + window)`,
/// keeping the shared program table across blocks (a program is spelled out
/// once; later blocks reference it by selector).
fn encoded_filter_records_at(
    filters: &[&OwnedVmFilterRecord],
    base: usize,
    window: usize,
    programs: &mut Vec<&'static [u8]>,
) -> RarResult<Vec<Vec<u8>>> {
    let mut records = Vec::with_capacity(filters.len());
    for filter in filters {
        let existing = (filter.code != RAR3_DELTA_FILTER_BYTECODE)
            .then(|| programs.iter().position(|&code| code == filter.code))
            .flatten();
        let (program_selector, include_code) = match existing {
            Some(index) => (u32::try_from(index + 1).map_err(enc_int)?, false),
            None => {
                let selector = if programs.is_empty() {
                    0
                } else {
                    u32::try_from(programs.len() + 1).map_err(enc_int)?
                };
                programs.push(filter.code);
                (selector, true)
            }
        };
        let block_start = filter
            .block_start
            .checked_sub(base)
            .ok_or_else(|| enc_err("RAR 2.9 VM filter starts before its block"))?;
        if block_start >= window {
            return Err(enc_err(
                "RAR 2.9 VM filter starts further past its block than the window can express",
            ));
        }
        // The wire record carries the range RELATIVE to its own block; the
        // decoder adds its current output position back on.
        let mut adjusted = OwnedVmFilterRecord {
            block_start,
            block_size: filter.block_size,
            init_regs: filter.init_regs.clone(),
            code: filter.code,
        };
        records.push(encode_vm_filter_record_inner(
            &adjusted,
            program_selector,
            include_code,
        )?);
        adjusted.init_regs.clear();
    }
    Ok(records)
}

fn enc_int(_: std::num::TryFromIntError) -> RarError {
    enc_err("RAR 2.9 VM program index overflows")
}

/// Code a filtered member: transform `input` under `filters`, then LZ-code
/// the transformed bytes block by block, announcing each filter record at
/// the head of the block its range starts in. The caller hands back the
/// transformed bytes too, since those are what a solid chain's window holds.
/// Encode the filtered blocks of one RAR 2.9 member.
///
/// The serial arm is the byte authority: one `analyze_block` and one
/// `serialize_block` per plan entry, in plan order. The pool arm analyzes a
/// wave of blocks across workers and then serializes them in that same order,
/// so both arms emit identical bytes and only the analysis is spread.
#[allow(clippy::too_many_arguments)]
fn encode_blocks(
    data: &[u8],
    history_tail: &[u8],
    plan: &[(usize, usize, Vec<Vec<u8>>)],
    inner: EncodeOptions,
    options: EncodeOptions,
    levels: &mut [u8; TABLE_COUNT],
) -> RarResult<Vec<u8>> {
    #[cfg(feature = "parallel")]
    {
        let mut out = Vec::new();
        let block_count = plan.len();
        let pool = crate::parallel::compression_pool_scoped(options.threads);
        let wave = pool.current_num_threads().clamp(1, 64);
        if crate::tuning::present("RAR_RS_MTTIME") {
            eprintln!("MTTIME rar29 filtered blocks={block_count} wave={wave}");
        }
        let mut first = 0usize;
        while first < block_count {
            let last = (first + wave).min(block_count);
            let results =
                std::sync::Mutex::new((0..last - first).map(|_| None).collect::<Vec<_>>());
            {
                let results_ref = &results;
                let plan_ref = &plan;
                pool.scope(|scope| {
                    for (slot, k) in (first..last).enumerate() {
                        let (start, end, records) = &plan_ref[k];
                        let chunk = &data[*start..*end];
                        let block_window =
                            block_history(history_tail, data, *start, options.max_match_distance);
                        let filter_count = records.len();
                        scope.spawn(move |_| {
                            let analysis =
                                analyze_block(chunk, &block_window, filter_count, inner, None);
                            *results_ref
                                .lock()
                                .unwrap()
                                .get_mut(slot)
                                .expect("wave slot") = Some(analysis);
                        });
                    }
                });
            }
            let wave_results = std::mem::take(&mut *results.lock().unwrap());
            for (offset, result) in wave_results.into_iter().enumerate() {
                let analysis = result.expect("worker slot filled")?;
                let (_, _, records) = &plan[first + offset];
                out.extend_from_slice(&serialize_block(
                    &analysis,
                    records,
                    first + offset + 1 < block_count,
                    levels,
                )?);
            }
            first = last;
        }
        Ok(out)
    }
    #[cfg(not(feature = "parallel"))]
    {
        let mut out = Vec::new();
        for (index, (start, end, records)) in plan.iter().enumerate() {
            let window = block_history(history_tail, data, *start, options.max_match_distance);
            let analysis = analyze_block(&data[*start..*end], &window, records.len(), inner, None)?;
            out.extend_from_slice(&serialize_block(
                &analysis,
                records,
                index + 1 < plan.len(),
                levels,
            )?);
        }
        Ok(out)
    }
}

pub(super) fn encode_filtered_member_blocks(
    data: &[u8],
    history: &[u8],
    filters: &[OwnedVmFilterRecord],
    options: EncodeOptions,
    levels: &mut [u8; TABLE_COUNT],
) -> RarResult<(Vec<u8>, Vec<u8>)> {
    let block_size = options
        .block_size
        .filter(|&size| size != 0)
        .unwrap_or(data.len().max(1))
        .min(options.max_match_distance.max(1))
        .max(1);
    let window = options.max_match_distance.max(1);
    let mut inner = options;
    inner.block_size = None;
    let mut programs: Vec<&'static [u8]> = Vec::new();
    // Pass 1 (serial, cheap): the per-block filter records, in order.
    // `programs` accumulates as blocks are seen, so this cannot be reordered;
    // it only encodes a program the first time it appears.
    let mut plan: Vec<(usize, usize, Vec<Vec<u8>>)> = Vec::new();
    let mut base = 0usize;
    while base < data.len().max(1) {
        let end = (base + block_size).min(data.len());
        let in_block: Vec<&OwnedVmFilterRecord> = filters
            .iter()
            .filter(|record| record.block_start >= base && record.block_start < end.max(base + 1))
            .collect();
        let records = encoded_filter_records_at(&in_block, base, window, &mut programs)?;
        plan.push((base, end, records));
        base = end;
    }
    // Pass 2: analyse the blocks in waves, each with its own finder — the same
    // shape as `encode_member_blocks_mt`, so the analysis is exactly the serial
    // block loop's. Serialisation stays in order because the code-length tables
    // chain block to block.
    let history_tail = &history[history.len().saturating_sub(MAX_HISTORY)..];
    let out = encode_blocks(data, history_tail, &plan, inner, options, levels)?;
    Ok((out, data.to_vec()))
}
