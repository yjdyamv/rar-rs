use super::block::encode_member_blocks;
use super::block::{RAR29_PARALLEL_MEMBER_THRESHOLD, encode_member_blocks_mt};
use super::*;

/// Mixed corpus: prose (matches + frequent table deltas), pseudo-random
/// junk (literals + fresh tables), long same-byte runs (long zero runs in
/// the level tables) and repeating records that match across block and
/// window boundaries.
fn mixed_corpus(target: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(target);
    let mut seed = 0x12345678u32;
    let mut n = 0u32;
    while data.len() < target {
        match n % 4 {
            0 => data.extend_from_slice(
                format!(
                    "the quick brown fox jumps over the lazy dog and the pack-my-box with \
                         five dozen liquor jugs gets sphinxed by the black quartz judge {n:06}\n"
                )
                .as_bytes(),
            ),
            1 => {
                let mut chunk = [0u8; 512];
                for slot in &mut chunk {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    *slot = (seed >> 24) as u8;
                }
                data.extend_from_slice(&chunk);
            }
            2 => {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                data.extend_from_slice(&[(seed & 0xff) as u8; 4096]);
            }
            _ => data.extend_from_slice(
                format!(
                    "record {n:08}: deterministic body with repeated tail words that match \
                         across a couple of windows {seed:08x}\n"
                )
                .as_bytes(),
            ),
        }
        n += 1;
    }
    data.truncate(target);
    data
}

#[test]
fn mt_matches_sequential_bytes() {
    // The multithreaded path must emit byte-identical blocks and leave
    // the carried levels identical, for every level and with and without
    // a carried cross-member window (the case that straddles the
    // history/input buffer boundary in `block_history`).
    let corpus = mixed_corpus(768 * 1024 + 37); // odd tail past a block boundary
    let prior = mixed_corpus(2 * 1024 * 1024 + 64 * 1024);
    for level in [3u8, 5u8] {
        let options = options_for_level(level);
        for history in [&[][..], &prior[..]] {
            let mut levels_seq = [0u8; TABLE_COUNT];
            let mut levels_mt = [0u8; TABLE_COUNT];
            let seq = encode_member_blocks(
                &corpus,
                history,
                options,
                RAR29_LZ_BLOCK_SIZE,
                &mut levels_seq,
                None,
            )
            .unwrap();
            let mt = encode_member_blocks_mt(
                &corpus,
                history,
                options,
                RAR29_LZ_BLOCK_SIZE,
                &mut levels_mt,
                None,
            )
            .unwrap();
            assert_eq!(
                seq,
                mt,
                "level {level}/history {len}: serial and parallel bytes differ",
                len = history.len()
            );
            assert_eq!(
                levels_seq,
                levels_mt,
                "level {level}/history {len}: carried levels diverged",
                len = history.len()
            );
        }
    }
}

#[test]
fn block_history_matches_sequential_window() {
    // `block_history` must reproduce, for every block start, exactly the
    // prefix a sequential run accumulates in its sliding local window —
    // the cross-buffer Cow path included.
    let prior = mixed_corpus(5 * 1024 * 1024);
    let input = mixed_corpus(1024 * 1024 + 13);
    let history_tail = &prior[prior.len().saturating_sub(MAX_HISTORY)..];
    let max_dist = MAX_ENCODER_MATCH_OFFSET;
    let mut local: Vec<u8> = history_tail.to_vec();
    let mut start = 0usize;
    while start < input.len() {
        let got = block_history(history_tail, &input, start, max_dist);
        let expect_len = local.len().min(max_dist);
        let expected = &local[local.len() - expect_len..];
        assert_eq!(&got[..], expected, "start={start}");
        let end = (start + RAR29_LZ_BLOCK_SIZE).min(input.len());
        local.extend_from_slice(&input[start..end]);
        if local.len() > MAX_HISTORY {
            local.drain(..local.len() - MAX_HISTORY);
        }
        start = end;
    }
}

#[test]
fn mt_dispatch_large_member_roundtrips() {
    // Above the 64 MiB threshold the production path
    // (`Unpack29Encoder::encode_member`) must route through the parallel
    // encoder; the resulting member must decode back to the original
    // bytes and equal what the parallel encoder yields when driven
    // directly. Content is highly repetitive so the member stays cheap
    // even on a 2-core CI runner.
    let target = RAR29_PARALLEL_MEMBER_THRESHOLD + RAR29_LZ_BLOCK_SIZE / 2;
    let mut input = Vec::with_capacity(target);
    while input.len() < target {
        input.extend_from_slice(
            b"repeat repeat repeat repeat repeat repeat repeat repeat 0123456789abcdef\n",
        );
    }
    input.truncate(target);

    let mut encoder = Unpack29Encoder::with_options(options_for_level(1));
    let packed = encoder.encode_member(&input).unwrap();

    let mut levels_mt = [0u8; TABLE_COUNT];
    let direct = encode_member_blocks_mt(
        &input,
        &[],
        options_for_level(1),
        RAR29_LZ_BLOCK_SIZE,
        &mut levels_mt,
        None,
    )
    .unwrap();
    assert_eq!(
        packed, direct,
        "large member did not take the parallel encode path (or drifted)"
    );

    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    let out = decoder
        .decode_member(&packed, input.len() as u64)
        .unwrap_or_else(|e| panic!("large MT member decode: {e:?}"));
    assert_eq!(out, input, "large MT member content mismatch");
}
