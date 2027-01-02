use super::*;

use super::super::{
    BLOCK_CHECKSUM_SEED, FILTER_ARM, FILTER_DELTA, FILTER_E8, FILTER_E8E9, FilterSpec,
    MAX_FILTER_BLOCK_LENGTH, encode_with_auto_delta_filter, encode_with_auto_x86_filter,
    encode_with_filters, pick_delta_channel,
};
use super::analysis::trace_stream;
use super::api::{checked_dict_size, decode_standalone_to_writer};
use crate::error::RarError;
use crate::version::ArchiveVersion;

/// The RAR5 format ceiling is 4 GiB (log 15); RAR7 sizes come from
/// the byte count. Larger values are rejected.
#[test]
fn checked_dict_size_accepts_range_and_rejects_larger() {
    assert_eq!(checked_dict_size(0, None).unwrap(), 128 * 1024);
    assert_eq!(checked_dict_size(13, None).unwrap(), 1024 * 1024 * 1024);
    let err = checked_dict_size(16, None).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("maximum 15"), "{msg}");
    // Sizes that exceed the host address space are rejected; only 64-bit
    // targets can represent the full RAR5 4 GiB and RAR7 8 GiB ceilings.
    let rar5_max = 4u64 * 1024 * 1024 * 1024;
    let rar7_rounded = 8u64 * 1024 * 1024 * 1024;
    if cfg!(target_pointer_width = "64") {
        assert_eq!(checked_dict_size(15, None).unwrap() as u64, rar5_max);
        // RAR7: byte count, non-power-of-two rounds the window up.
        assert_eq!(
            checked_dict_size(0, Some(6 * 1024 * 1024 * 1024)).unwrap() as u64,
            rar7_rounded
        );
    } else {
        assert!(checked_dict_size(15, None).is_err());
        assert!(checked_dict_size(0, Some(6 * 1024 * 1024 * 1024)).is_err());
    }
}

/// RAR7 dictionary sizes above the format's 126 GiB ceiling must be rejected
/// before any window allocation, and a failed allocation must surface as an
/// error rather than aborting.
#[test]
fn checked_dict_size_rejects_above_rar7_maximum() {
    let max = crate::options::MAX_RAR7_DICTIONARY_BYTES;
    let err = checked_dict_size(0, Some(max + 1)).unwrap_err();
    assert!(matches!(err, RarError::LimitExceeded { .. }), "got {err}");
    if cfg!(target_pointer_width = "64") {
        // The ceiling itself is accepted and rounded up to a power of two.
        assert_eq!(
            checked_dict_size(0, Some(max)).unwrap() as u64,
            128u64 * 1024 * 1024 * 1024
        );
    }
}

/// Public constructors must reject zero/non-power-of-two sizes explicitly
/// instead of producing a window whose `unsafe` put_byte writes out of bounds.
#[test]
fn decoder_state_rejects_invalid_window_size() {
    assert!(DecoderState::try_new(0).is_err());
    assert!(DecoderState::try_new(3).is_err());
    assert!(DecoderState::try_new(128 * 1024).is_ok());
    assert!(std::panic::catch_unwind(|| DecoderState::new(0)).is_err());
    assert!(std::panic::catch_unwind(|| DecoderState::new(3)).is_err());

    let mut state = DecoderState::new(128 * 1024);
    assert!(state.try_grow_window(0).is_err());
    assert!(state.try_grow_window(3).is_err());
    assert!(std::panic::catch_unwind(move || state.grow_window(0)).is_err());
}

/// Fuzz regression: block flags with the reserved bit 5 set previously
/// produced a byte_count of 8, overflowing the u32 block-size shift in
/// debug builds. The block size field is 2 bits (1-4 bytes); reserved
/// bits are ignored.
#[test]
fn block_flags_with_reserved_bit_do_not_overflow() {
    let stream = [0xe4u8, 0x00, 0xe0, 0x00, 0xe0, 0x00, 0x00];
    let result = std::panic::catch_unwind(|| {
        let _ = decode_standalone(&stream, 78090, 0, None, ArchiveVersion::V50);
    });
    assert!(
        result.is_ok(),
        "decode must not panic on reserved flag bits"
    );
}

/// Fuzz regression: a valid archive with a 3-byte block size field
/// (byte_count 3) still decodes.
#[test]
fn three_byte_block_size_field_decodes() {
    let data = b"rar5 three-byte block size regression test data ".repeat(64);
    let packed = crate::codec::lzss_huff::encode::encode_raw(&data, 3, 3, ArchiveVersion::V50);
    let back = decode_standalone(&packed, data.len() as u64, 3, None, ArchiveVersion::V50).unwrap();
    assert_eq!(back, data);
}

/// A stream that stops before producing the declared unpacked size must be
/// rejected instead of returning a short buffer.
#[test]
fn underproduced_stream_is_rejected() {
    let data = b"underproduction regression data ".repeat(256);
    let packed = crate::codec::lzss_huff::encode::encode_raw(&data, 3, 3, ArchiveVersion::V50);
    let err = decode_standalone(&packed, data.len() as u64 + 1, 3, None, ArchiveVersion::V50)
        .unwrap_err();
    assert!(matches!(err, RarError::Format(_)), "got {err}");
}

/// Feed the same corpus through the physical-block reader. An exact-read
/// request must never cross the end of the member, even with padding absent.
fn framed(
    data: &[u8],
    size: usize,
    output: &mut dyn std::io::Write,
) -> crate::error::RarResult<u64> {
    use std::io::Read;
    let mut src = data;
    decode_blocks(
        &mut |buf| Ok(src.read_exact(buf)?),
        size as u64,
        &mut DecoderState::try_new(128 * 1024)?,
        ArchiveVersion::V50,
        output,
    )
}

#[test]
fn streamed_blocks_reject_truncation_bad_lengths_and_unfinished_output() {
    let data = b"rar5 streamed block".repeat(16000);
    let packed = crate::codec::lzss_huff::encode::encode_raw(&data, 1, 0, ArchiveVersion::V50);
    for n in [0, 1, 2, packed.len() - 1] {
        assert!(framed(&packed[..n], data.len(), &mut Vec::new()).is_err());
    }
    assert!(framed(&packed, data.len() + 1, &mut Vec::new()).is_err());
    for prefix in [&[0x18, 0][..], &[0x10, 0, 255, 255, 255]] {
        assert!(matches!(
            framed(prefix, 1, &mut Vec::new()),
            Err(RarError::Format(_))
        ));
    }
}

/// Regression: decode applied split filter records at the wrong staging
/// offset once part of the staging buffer had already been written out.
/// Members whose filter region exceeds MAX_FILTER_BLOCK_LENGTH are split
/// into multiple records, so the engine must reproduce the original bytes
/// across staging-boundary drains for every filter type.
#[test]
fn split_filter_records_decode_across_staging_boundaries() {
    fn pattern(filter_type: u8, size: usize) -> Vec<u8> {
        match filter_type {
            FILTER_E8 | FILTER_E8E9 => {
                let mut data = vec![0x90u8; size];
                let mut pos = 0usize;
                while pos + 5 <= size {
                    data[pos] = if filter_type == FILTER_E8 || pos.is_multiple_of(170) {
                        0xE8
                    } else {
                        0xE9
                    };
                    let addr = ((pos as u32).wrapping_mul(7)) & 0x00FF_FFFF;
                    data[pos + 1..pos + 5].copy_from_slice(&addr.to_le_bytes());
                    pos += 85;
                }
                data
            }
            FILTER_ARM => {
                let mut data = vec![0x00u8; size];
                let mut pos = 0usize;
                while pos + 4 <= size {
                    data[pos + 3] = 0xEB;
                    let off = ((pos as u32).wrapping_mul(3)) & 0x00FF_FFFF;
                    data[pos..pos + 3].copy_from_slice(&off.to_le_bytes()[..3]);
                    pos += 64;
                }
                data
            }
            _ => (0..size).map(|i| (i % 251) as u8).collect(),
        }
    }

    let cases: [(u8, u8); 5] = [
        (FILTER_E8, 0),
        (FILTER_E8E9, 0),
        (FILTER_ARM, 0),
        (FILTER_DELTA, 1),
        (FILTER_DELTA, 4),
    ];
    for &(filter_type, channels) in &cases {
        for &size in &[MAX_FILTER_BLOCK_LENGTH as usize + 1, 300_000usize] {
            let data = pattern(filter_type, size);
            let spec = FilterSpec::new(filter_type, channels, 0, size as u32);
            let packed = encode_with_filters(&data, 3, 0, &[spec], ArchiveVersion::V50).unwrap();
            let mut streamed = Vec::new();
            let written = decode_standalone_to_writer(
                &packed,
                size as u64,
                0,
                None,
                ArchiveVersion::V50,
                &mut streamed,
            )
            .unwrap();
            assert_eq!(written, size as u64);
            assert_eq!(
                streamed, data,
                "decoded != original for filter {filter_type:#x}, channels {channels}, size {size}"
            );
            streamed.clear();
            assert_eq!(framed(&packed, size, &mut streamed).unwrap(), size as u64);
            assert_eq!(
                streamed, data,
                "filter {filter_type:#x} across codec blocks"
            );
        }
    }
}

/// The size-based channel selection must pick the frame size (bytes ×
/// channels) for interleaved little-endian samples: each byte position of
/// the frame packs best as its own delta lane, so 16-bit stereo picks 4,
/// 32-bit stereo 8, 24-bit 3-channel 9, 32-bit 4-channel 16.
#[test]
fn delta_selection_prefers_frame_size() {
    fn correlated_samples(bytes: usize, channels: usize, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes * channels * n);
        let mut val = vec![0i64; channels];
        let mut state = 0x1234_5678u64;
        for _ in 0..n {
            for v in &mut val {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                let r = (state >> 33) as u32;
                *v += (r % 8) as i64 - 4;
                let value = *v;
                for b in 0..bytes {
                    out.push((value >> (8 * b)) as u8);
                }
            }
        }
        out
    }
    for (bytes, channels, expect) in [
        (1usize, 1usize, 1u8),
        (2, 1, 2),
        (2, 2, 4),
        (3, 1, 3),
        (3, 3, 9),
        (1, 2, 2),
        (2, 4, 8),
        (4, 2, 8),
        (4, 4, 16),
    ] {
        let data = correlated_samples(bytes, channels, 100_000);
        let got = pick_delta_channel(&data, 3, 0, ArchiveVersion::V50).unwrap();
        assert_eq!(
            got,
            Some(expect),
            "bytes={bytes} channels={channels}: expected frame size {expect}, got {got:?}"
        );
    }
}

/// The automatic delta (multimedia) filter must round-trip correlated
/// multi-channel data and pack it smaller than STORE, while refusing
/// random/text data.
#[test]
fn auto_delta_filter_roundtrips_and_packs_smaller() {
    // Correlated N-bit interleaved samples (small per-sample deltas),
    // matching the kind of 8/16/24/32-bit multi-channel data WinRAR
    // deltas: `bytes` little-endian bytes per sample × `channels` lanes.
    fn correlated(bytes: usize, channels: usize, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes * channels * n);
        let mut val = vec![0i64; channels];
        let mut state = 0xABCDEF01u64;
        for _ in 0..n {
            for v in &mut val {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                *v += ((state >> 33) as u32 % 8) as i64 - 4;
                for b in 0..bytes {
                    out.push((*v >> (8 * b)) as u8);
                }
            }
        }
        out
    }

    for (bytes, channels) in [
        (1usize, 1usize),
        (2, 1),
        (2, 2),
        (3, 1),
        (3, 3),
        (4, 2),
        (4, 4),
    ] {
        let data = correlated(bytes, channels, 200_000);
        let packed = encode_with_auto_delta_filter(&data, 3, 0, ArchiveVersion::V50, 1, None)
            .unwrap()
            .expect("delta scan must find a beneficial channel count");
        assert!(
            packed.len() < data.len(),
            "bytes={bytes} channels={channels}: delta-filtered encoding should compress: {} vs {}",
            packed.len(),
            data.len()
        );
        let back =
            decode_standalone(&packed, data.len() as u64, 0, None, ArchiveVersion::V50).unwrap();
        assert_eq!(back, data, "bytes={bytes} channels={channels}");
    }

    // Text must NOT be delta-filtered: delta cannot beat plain LZSS on it.
    let text = b"the quick brown fox jumps over the lazy dog. ".repeat(6_000);
    assert!(
        encode_with_auto_delta_filter(&text, 3, 0, ArchiveVersion::V50, 1, None)
            .unwrap()
            .is_none(),
        "text must fall back to plain LZSS"
    );

    // Random data must NOT be delta-filtered.
    let mut state = 0x9E37_9B97_7F4A_7C15u64;
    let mut random = vec![0u8; 200_000];
    for b in random.iter_mut() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *b = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8;
    }
    assert!(
        encode_with_auto_delta_filter(&random, 3, 0, ArchiveVersion::V50, 1, None)
            .unwrap()
            .is_none()
    );
}

/// Synthetic x86 code: E8/E9 opcodes with plausible relative targets,
/// dense enough that the automatic scan finds a region. The auto-filter
/// path must pick it up, pack it, and decode back to the original.
#[test]
fn auto_x86_filter_roundtrips_and_packs_smaller() {
    fn x86ish(size: usize) -> Vec<u8> {
        let mut data = vec![0x90u8; size]; // NOP padding
        let mut pos = 0usize;
        while pos + 5 <= size {
            data[pos] = if pos.is_multiple_of(170) { 0xE8 } else { 0xE9 };
            let addr = ((pos as u32).wrapping_mul(7)) & 0x00FF_FFFF;
            data[pos + 1..pos + 5].copy_from_slice(&addr.to_le_bytes());
            pos += 85;
        }
        data
    }

    let data = x86ish(400_000);
    let packed = encode_with_auto_x86_filter(&data, 3, 0, ArchiveVersion::V50, 1, None)
        .unwrap()
        .expect("x86 scan must find regions");
    assert!(
        packed.len() < data.len(),
        "filtered encoding should compress: {} vs {}",
        packed.len(),
        data.len()
    );
    let back = decode_standalone(&packed, data.len() as u64, 0, None, ArchiveVersion::V50).unwrap();
    assert_eq!(back, data);

    // Non-code data with isolated opcodes must NOT be filtered.
    let mut sparse = vec![0x41u8; 20_000];
    sparse[100] = 0xE8;
    sparse[10_000] = 0xE8;
    assert!(
        encode_with_auto_x86_filter(&sparse, 3, 0, ArchiveVersion::V50, 1, None)
            .unwrap()
            .is_none()
    );
}

/// Regression: filter positions and E8 transform offsets are
/// member-relative even when the member sits at a non-zero offset of a
/// solid chain (WinRAR's `WrittenFileSize` is per-file while the filter
/// record positions are stream-absolute). Decoding a filtered member
/// with shared decoder state must reproduce the original bytes.
#[test]
fn filtered_member_at_solid_offset_decodes_member_relative() {
    fn x86ish(size: usize) -> Vec<u8> {
        let mut data = vec![0x90u8; size];
        let mut pos = 0usize;
        while pos + 5 <= size {
            data[pos] = if pos.is_multiple_of(170) { 0xE8 } else { 0xE9 };
            let addr = ((pos as u32).wrapping_mul(7)) & 0x00FF_FFFF;
            data[pos + 1..pos + 5].copy_from_slice(&addr.to_le_bytes());
            pos += 85;
        }
        data
    }

    // A first plain member fills the shared window; the filtered member
    // then decodes at a non-zero stream offset.
    let first = b"solid chain prefix data padding padding padding".repeat(64);
    let member = x86ish(120_000);

    let packed_first =
        crate::codec::lzss_huff::encode::encode_raw(&first, 3, 3, ArchiveVersion::V50);
    let packed_member = encode_with_auto_x86_filter(&member, 3, 0, ArchiveVersion::V50, 1, None)
        .unwrap()
        .expect("x86 scan must find regions");

    let mut state = DecoderState::new(128 * 1024);
    let decoded_first = decode_raw(
        &packed_first,
        first.len() as u64,
        DecodeOptions {
            dict_size_log: 3,
            dict_size_bytes: None,
            variant: ArchiveVersion::V50,
            state: Some(&mut state),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(decoded_first, first);

    let decoded_member = decode_raw(
        &packed_member,
        member.len() as u64,
        DecodeOptions {
            dict_size_log: 0,
            dict_size_bytes: None,
            variant: ArchiveVersion::V50,
            state: Some(&mut state),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        decoded_member, member,
        "filtered member must decode member-relative at a solid offset"
    );
}

/// Regression: a bogus multi-terabyte declared unpacked size must fail with
/// a classified error instead of aborting the process on the window
/// allocation (`unpacked_size.checked_next_power_of_two()` used to size a
/// `vec![0u8; ...]` directly from the header field).
#[test]
fn huge_declared_unpacked_size_is_a_clean_error() {
    let err = decode_standalone(&[0u8; 16], 1 << 40, 0, None, ArchiveVersion::V50).unwrap_err();
    assert!(matches!(err, RarError::Format(_)), "got {err}");
}

/// Regression: a solid-chain member larger than the shared chain window
/// used to panic inside `SlidingWindow::get_output` (requested output
/// exceeds window size); the shared window and symbol state must carry it.
#[test]
fn member_larger_than_shared_window_decodes() {
    let member: Vec<u8> = (0..200_000u32)
        .map(|i| (i.wrapping_mul(31)) as u8)
        .collect();
    let packed = crate::codec::lzss_huff::encode::encode_raw(&member, 3, 0, ArchiveVersion::V50);

    let mut state = DecoderState::new(128 * 1024);
    let decoded = decode_raw(
        &packed,
        member.len() as u64,
        DecodeOptions {
            dict_size_log: 0,
            dict_size_bytes: None,
            variant: ArchiveVersion::V50,
            state: Some(&mut state),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(decoded, member);
}

/// A member whose stream uses a distance beyond the window it declares is
/// malformed: `copy_match` masks the source address, so it used to decode
/// aliased ring bytes instead of failing like unrar/libarchive.
#[test]
fn out_of_window_match_distance_is_rejected() {
    // 200 KiB of high-entropy data repeated once becomes a 200 KiB-distance
    // match, beyond the 128 KiB window `dict_size_log = 0` declares.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut half = Vec::with_capacity(200 * 1024);
    for _ in 0..200 * 1024 {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        half.push((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8);
    }
    let data: Vec<u8> = half.iter().chain(half.iter()).copied().collect();
    let packed = crate::codec::lzss_huff::encode::encode_raw(&data, 3, 10, ArchiveVersion::V50);
    assert!(packed.len() < data.len(), "precondition: compressible");

    let err =
        decode_standalone(&packed, data.len() as u64, 0, None, ArchiveVersion::V50).unwrap_err();
    assert!(
        err.to_string().contains("exceeds the"),
        "expected an out-of-window distance error, got {err}"
    );
}

/// A corrupted block-header checksum must be rejected before any symbol of
/// that block is decoded.
#[test]
fn corrupt_block_checksum_is_rejected() {
    let data = b"block checksum regression data ".repeat(128);
    let mut packed = crate::codec::lzss_huff::encode::encode_raw(&data, 3, 0, ArchiveVersion::V50);
    // Byte 0 is the block flags, byte 1 the header checksum.
    packed[1] ^= 0xFF;
    let err =
        decode_standalone(&packed, data.len() as u64, 0, None, ArchiveVersion::V50).unwrap_err();
    assert!(matches!(err, RarError::Format(_)), "got {err}");
}

/// A block whose declared bit length is zero is malformed and must be
/// rejected by the reader rather than looping.
#[test]
fn zero_length_block_is_rejected() {
    let stream = [0x00u8, BLOCK_CHECKSUM_SEED, 0x00, 0x00];
    let err = decode_standalone(&stream, 1, 0, None, ArchiveVersion::V50).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("zero-length block"), "{msg}");
}

/// The analysis consumer must account for every produced byte and every
/// block of a multi-block member.
#[test]
fn analysis_covers_every_symbol_across_blocks() {
    let data = b"the quick brown fox jumps over the lazy dog. ".repeat(120_000);
    let packed = crate::codec::lzss_huff::encode::encode_raw(&data, 3, 3, ArchiveVersion::V50);
    let analysis = analyze_stream(&packed, data.len() as u64, 3, ArchiveVersion::V50).unwrap();
    assert_eq!(analysis.unpacked, data.len() as u64);
    assert!(
        analysis.blocks.len() > 1,
        "expected an emitted block split, got {}",
        analysis.blocks.len()
    );
    let summed: u64 = analysis.blocks.iter().map(|b| b.out_bytes).sum();
    assert_eq!(summed, data.len() as u64);
    let bucketed: u64 = analysis.len_hist.iter().sum();
    let matches: u64 = analysis
        .blocks
        .iter()
        .map(|b| b.matches + b.cache_matches)
        .sum();
    assert_eq!(bucketed, matches, "every match is length-bucketed once");
}

/// The tracing consumer inherits the reader's strictness: a corrupt block
/// checksum is rejected instead of tracing through it.
#[test]
fn trace_stream_rejects_a_corrupt_block_checksum() {
    let data = b"trace strictness regression data ".repeat(64);
    let mut packed = crate::codec::lzss_huff::encode::encode_raw(&data, 3, 0, ArchiveVersion::V50);
    packed[1] ^= 0xFF;
    let err = trace_stream(&packed, data.len() as u64, ArchiveVersion::V50, 0, 16).unwrap_err();
    assert!(matches!(err, RarError::Format(_)), "got {err}");
}
