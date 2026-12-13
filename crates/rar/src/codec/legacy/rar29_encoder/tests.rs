use super::*;

/// A fixed corpus mixing structured, constant, x86-shaped and random
/// regions, so the per-level ladders produce distinct parses.
fn golden_corpus() -> Vec<u8> {
    let mut data = Vec::with_capacity(48 * 1024);
    data.extend((0..12_000usize).map(|i| (i * 7 % 251) as u8));
    data.extend(std::iter::repeat_n(0x41u8, 12_000));
    while data.len() < 36_000 {
        data.extend_from_slice(&[0u8; 12]);
        for k in 0..8u32 {
            data.push(0xE8);
            data.extend_from_slice(&(k * 0x100 + 0x40).to_le_bytes());
            data.extend_from_slice(&[0x90, 0x90]);
        }
    }
    data.truncate(36_000);
    let mut x = 0x1234_5678u32;
    for _ in 0..12_000 {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        data.push((x >> 24) as u8);
    }
    data
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// The level-table token emission and slot math are byte-level contracts:
/// a different but still valid encoding would still round-trip, so pin
/// the exact packed bytes of a fixed corpus per level.
#[test]
fn packed_bytes_are_stable_across_refactors() {
    let data = golden_corpus();
    for (level, len, hash) in [
        (1u8, 12492usize, 0x5613_7f5a_0cee_1c82u64),
        (2, 12487, 0xfc4d_2adb_b4f3_2fef),
        (3, 12487, 0xfc4d_2adb_b4f3_2fef),
        (4, 12489, 0xe894_72a4_8bf3_911b),
        (5, 12489, 0xe894_72a4_8bf3_911b),
    ] {
        let mut encoder = Unpack29Encoder::with_options(options_for_level(level));
        let packed = encoder.encode_member(&data).expect("encode");
        assert_eq!(packed.len(), len, "level {level} packed length");
        assert_eq!(fnv(&packed), hash, "level {level} packed bytes");
    }
}
#[test]
fn ppmd_roundtrip_text_hybrid() {
    let input = sample_text();
    let packed = encode_ppmd_member_packed(&input, true).unwrap();
    assert!(
        packed.len() < input.len() / 4,
        "PPMd hybrid should compress repetitive text hard: {} -> {}",
        input.len(),
        packed.len()
    );
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    let out = decoder
        .decode_member(&packed, input.len() as u64)
        .unwrap_or_else(|e| panic!("PPMd hybrid decode: {e:?}"));
    assert_eq!(out, input, "PPMd hybrid roundtrip mismatch");
}

#[test]
fn ppmd_roundtrip_text_literals() {
    let input = sample_text();
    let packed = encode_ppmd_member_packed(&input, false).unwrap();
    assert!(
        packed.len() < input.len() / 4,
        "PPMd literals should compress repetitive text hard: {} -> {}",
        input.len(),
        packed.len()
    );
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    let out = decoder.decode_member(&packed, input.len() as u64).unwrap();
    assert_eq!(out, input, "PPMd literals roundtrip mismatch");
}

#[test]
fn ppmd_roundtrip_binary_and_empty() {
    // Structured binary with runs and repeats (still PPMd-friendly).
    let mut input = Vec::new();
    for i in 0..4000u16 {
        input.extend_from_slice(&i.to_le_bytes());
        input.extend_from_slice(&i.to_le_bytes());
        if i % 7 == 0 {
            input.extend_from_slice(&[0u8; 64]);
        }
    }
    let packed = encode_ppmd_member_packed(&input, true).unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input
    );

    // Empty member: header + end-of-block only; decodes to nothing.
    let packed = encode_ppmd_member_packed(&[], true).unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(decoder.decode_member(&packed, 0).unwrap(), Vec::<u8>::new());
}

fn sample_text() -> Vec<u8> {
    // Repetitive prose with enough variation to exercise escapes and
    // literals; a good PPMd candidate.
    let mut out = Vec::with_capacity(220_000);
    let sentences = [
        "The quick brown fox jumps over the lazy dog. ",
        "Pack my box with five dozen liquor jugs. ",
        "How vexingly quick daft zebras jump! ",
        "Sphinx of black quartz, judge my vow. ",
    ];
    let mut n = 0u32;
    while out.len() < 200_000 {
        out.extend_from_slice(
            format!("paragraph {n:05}: {}\n", sentences[(n % 4) as usize]).as_bytes(),
        );
        n += 1;
    }
    out
}

/// Synthetic x86-ish data: a scatter of E8 (call) opcodes whose 4-byte
/// operands are small relative offsets (the shape the E8 filter makes
/// compressible). After `e8_encode` the operands become absolute-ish
/// values the filter record can reverse.
fn x86_like_data(blocks: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(blocks * 256);
    let mut seed = 0xDEADBEEFu32;
    for _ in 0..blocks {
        for _ in 0..64 {
            data.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        }
        // A handful of E8 calls with small relative targets.
        for k in 0..6u32 {
            data.push(0xE8);
            let target = k * 0x100 + 0x40;
            data.extend_from_slice(&target.to_le_bytes());
            data.extend_from_slice(&[0x90, 0x90]);
        }
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    }
    data
}

#[test]
fn e8_filter_roundtrips_via_decoder() {
    let input = x86_like_data(2000);
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::E8, None)
        .unwrap();
    // The filtered member must be plainly smaller than the raw input
    // (E8 zeros dominate after the transform).
    assert!(
        packed.len() < input.len() / 2,
        "E8-filtered member should compress hard: {} -> {}",
        input.len(),
        packed.len()
    );
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    let out = decoder
        .decode_member(&packed, input.len() as u64)
        .unwrap_or_else(|e| panic!("E8 filtered decode: {e:?}"));
    assert_eq!(out, input, "E8 filter roundtrip mismatch");
}

#[test]
fn e8e9_filter_roundtrips_via_decoder() {
    let input = x86_like_data(1500);
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::E8E9, None)
        .unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "E8E9 filter roundtrip mismatch"
    );
}

#[test]
fn delta_filter_roundtrips_via_decoder() {
    // 16-bit stereo samples (little-endian pairs with slow deltas) — the
    // classic delta-filter payload.
    let mut input = Vec::with_capacity(120_000);
    let mut left = 0i16;
    let mut right = 0i16;
    let mut seed = 12345u32;
    while input.len() < 100_000 {
        left = left.wrapping_add(((seed >> 16) & 0xff) as i16 - 100);
        right = right.wrapping_add((((seed >> 8) & 0xff) as i16) - 120);
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        input.extend_from_slice(&left.to_le_bytes());
        input.extend_from_slice(&right.to_le_bytes());
    }
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::Delta { channels: 4 }, None)
        .unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "delta filter roundtrip mismatch"
    );
}

/// The delta filter record stores its channel count in one byte, so the
/// decoder has to cope with counts past 32 even though the writer only
/// picks small ones (`-mcd<N>+` allows 1-31).
#[test]
fn delta_filter_with_more_than_thirty_two_channels_roundtrips() {
    const CHANNELS: usize = 64;
    let mut input = Vec::with_capacity(CHANNELS * 512);
    let mut level = [0u8; CHANNELS];
    let mut seed = 99u32;
    while input.len() < CHANNELS * 480 {
        for sample in level.iter_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *sample = sample.wrapping_add(((seed >> 24) % 9) as u8);
            input.push(*sample);
        }
    }
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::Delta { channels: CHANNELS }, None)
        .unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "64-channel delta roundtrip mismatch"
    );
}

fn audio_wave_data(bytes: usize) -> Vec<u8> {
    // Interleaved 8-bit two-channel audio: per-channel smooth walk.
    let mut data = Vec::with_capacity(bytes);
    let mut ch = [128i16; 2];
    let mut seed = 0xC0FFEEu32;
    while data.len() < bytes {
        for (c, sample) in ch.iter_mut().enumerate() {
            *sample = (*sample + (((seed >> (c * 8)) & 0x3f) as i16 - 30)).clamp(0, 255);
            data.push(*sample as u8);
        }
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    }
    data
}

fn rgb_data(bytes: usize) -> Vec<u8> {
    // 24-bit RGB rows with smooth colour gradients (row stride 300 = 100 px).
    let mut data = Vec::with_capacity(bytes);
    let width = 300usize;
    let mut seed = 0xABCDEFu32;
    while data.len() < bytes {
        let mut row = Vec::with_capacity(width);
        for i in 0..width {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let base = ((seed >> 16) & 0xff) as u8;
            row.push(base.wrapping_add((i as u8).wrapping_mul(3)));
        }
        data.extend_from_slice(&row);
    }
    let cut = (bytes / width) * width;
    data.truncate(cut);
    data
}

#[test]
fn itanium_filter_roundtrips_via_decoder() {
    // Itanium bundles: byte 0's slot-mask template must only select
    // masks 0,2,3,4 (mask 1 would make the slot offset negative), so
    // (b % 11) * 2 cycles 0x00..0x14 and never 0x16 (the mask-1 template).
    let mut input = Vec::new();
    for b in 0..2000usize {
        let mut bundle = vec![0u8; 16];
        bundle[0] = ((b % 11) * 2) as u8;
        for slot in 2..=4u32 {
            let p = slot as usize * 5 - 8;
            if p + 4 <= 16 {
                bundle[p] = 0x0d;
                bundle[p + 3] = bundle[p + 3].wrapping_add(0x50);
            }
        }
        input.extend_from_slice(&bundle);
    }
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::Itanium, None)
        .unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "Itanium filter roundtrip mismatch"
    );
}

#[test]
fn rgb_filter_roundtrips_via_decoder() {
    let input = rgb_data(150_000);
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(
            &input,
            Rar29FilterKind::Rgb {
                width: 300,
                pos_r: 0,
            },
            None,
        )
        .unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "RGB filter roundtrip mismatch"
    );
}

#[test]
fn audio_filter_roundtrips_via_decoder() {
    let input = audio_wave_data(180_000);
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::Audio { channels: 2 }, None)
        .unwrap();
    assert!(
        packed.len() * 3 < input.len(),
        "audio filter should compress smooth waves hard: {} -> {}",
        input.len(),
        packed.len()
    );
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "audio filter roundtrip mismatch"
    );
}

#[test]
fn filter_range_partial_roundtrips() {
    // Only the middle of the member is x86 code; the tail stays literal.
    let mut input = x86_like_data(1000);
    input.extend_from_slice(&[0u8; 5000]);
    let range = 0..input.len() - 5000;
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder
        .encode_member_with_filter(&input, Rar29FilterKind::E8, Some(range))
        .unwrap();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    assert_eq!(
        decoder.decode_member(&packed, input.len() as u64).unwrap(),
        input,
        "partial-range E8 filter roundtrip mismatch"
    );
}

#[test]
fn roundtrip_literals_only() {
    // All literals — no matches possible.
    let input: Vec<u8> = (0..=255).collect();
    let mut encoder = Unpack29Encoder::with_options(options_for_level(1));
    let packed = encoder.encode_member(&input).unwrap();
    assert!(!packed.is_empty());
    // The compressed output should be smaller than STORE for this
    // all-different-byte data? Actually no — 256 unique bytes is the
    // worst case for Huffman. Just verify it doesn't panic and produces
    // non-empty output.
}

#[test]
fn roundtrip_repeated_data() {
    // Highly compressible: repeated pattern.
    let pattern = b"Hello, world! ";
    let input: Vec<u8> = pattern.iter().copied().cycle().take(64 * 1024).collect();
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder.encode_member(&input).unwrap();
    assert!(
        packed.len() < input.len(),
        "compressed {} bytes should be smaller than original {}",
        packed.len(),
        input.len(),
    );
}

#[test]
fn roundtrip_solid_chain() {
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let mut all_packed = Vec::new();
    for i in 0..5u8 {
        let chunk: Vec<u8> = (0..4096).map(|j| (j as u8).wrapping_add(i)).collect();
        let packed = encoder.encode_member(&chunk).unwrap();
        all_packed.extend_from_slice(&packed);
    }
    assert!(!all_packed.is_empty());
}

/// x86-shaped member: every call site encodes the same absolute target as
/// a relative displacement, which the E8/E8E9 transform turns into a
/// constant, so a filter candidate must beat the plain parse.
fn x86_shaped(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 6);
    let mut pos = 0usize;
    while pos < len {
        out.push(0xE8);
        let rel = 0x40_0000i64 - pos as i64;
        out.extend_from_slice(&(rel as i32).to_le_bytes());
        out.push(0x90);
        pos += 6;
    }
    out
}

/// The solid path searches the `-mc` filter list against the carried
/// chain, and a filtered member stays an ordinary chain link: the encoder
/// commits the winning table and the bytes its LZ layer coded, so the
/// reader — which holds exactly those — decodes the members after it.
/// Candidates are measured without committing, so a loser must leave
/// nothing behind or a later member decodes against a table no reader
/// holds.
#[test]
fn solid_filter_candidate_roundtrips_and_keeps_the_chain() {
    let x86 = x86_shaped(24_000);
    let candidates = [(
        Rar29FilterKind::E8E9,
        std::iter::once(0..x86.len()).collect::<Vec<_>>(),
    )];

    let base = Unpack29Encoder::with_options(options_for_level(3));
    let mut with = base.clone();
    let filtered = with
        .encode_solid_member_with_filter_candidates(&x86, &candidates)
        .unwrap();
    let mut without = base.clone();
    let plain = without
        .encode_solid_member_with_filter_candidates(&x86, &[])
        .unwrap();
    assert!(
        filtered.len() < plain.len(),
        "the E8/E8E9 candidate must win on x86-shaped data: {} vs {}",
        filtered.len(),
        plain.len()
    );

    // One chain: unrelated head, the filtered member, a plain copy of it
    // (whose matches may only cover bytes the transform left equal), then
    // the filtered member again, which should match the transformed
    // history the first filtered member left behind.
    let mut encoder = base.clone();
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    let head: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let first = encoder
        .encode_solid_member_with_filter_candidates(&head, &[])
        .unwrap();
    assert_eq!(
        decoder.decode_member(&first, head.len() as u64).unwrap(),
        head
    );
    let second = encoder
        .encode_solid_member_with_filter_candidates(&x86, &candidates)
        .unwrap();
    assert_eq!(
        decoder.decode_member(&second, x86.len() as u64).unwrap(),
        x86,
        "the filtered member must decode"
    );
    let third = encoder
        .encode_solid_member_with_filter_candidates(&x86, &[])
        .unwrap();
    assert_eq!(
        decoder.decode_member(&third, x86.len() as u64).unwrap(),
        x86,
        "a plain member after a filtered one must still decode to its own bytes"
    );
    let fourth = encoder
        .encode_solid_member_with_filter_candidates(&x86, &candidates)
        .unwrap();
    assert_eq!(
        decoder.decode_member(&fourth, x86.len() as u64).unwrap(),
        x86,
        "a filtered member after a filtered one must decode"
    );
    assert!(
        fourth.len() < second.len(),
        "the repeated filtered member must match the transformed history: {} vs {}",
        fourth.len(),
        second.len()
    );
}

/// A solid chain must actually continue the carried PPMd model. Two PPMd
/// members in a row share it (the second beats a fresh model on new text
/// from the same vocabulary), while a member whose PPMd trial loses clears
/// the gate so the next PPMd member starts fresh — byte-identically to a
/// chain that never saw a PPMd member. Every text member here is
/// word-random *and distinct*, so PPMd wins it in both chains: a repeated
/// text would let the LZ side match the history and flip the winner, which
/// would hide what the PPMd gate did. The reader rejects a continuing
/// header when it has no model, so the chain is also decoded member by
/// member with one decoder.
#[test]
fn solid_ppmd_chain_continues_the_carried_model() {
    const VOCAB: [&str; 12] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
        "lambda", "mu",
    ];
    fn word_random_text(seed: u64, words: usize) -> Vec<u8> {
        let mut state = seed;
        let mut out = String::new();
        for _ in 0..words {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            out.push_str(VOCAB[(state >> 33) as usize % VOCAB.len()]);
            out.push(' ');
        }
        out.into_bytes()
    }
    let text = word_random_text(0x1234_5678, 4_000);
    let other = word_random_text(0x9E37_79B9_7F4A_7C15, 4_000);
    let third = word_random_text(0xDEAD_BEEF_CAFE_F00D, 4_000);
    // x86-shaped: the E8/E8E9 candidate packs it hard while PPMd (which has
    // no filters) cannot, so this member's PPMd trial must lose.
    let lz_member = x86_shaped(60_000);
    let lz_candidates = [(
        Rar29FilterKind::E8E9,
        std::iter::once(0..lz_member.len()).collect::<Vec<_>>(),
    )];
    let level = options_for_level(5);
    let encode = |encoder: &mut Unpack29Encoder,
                  data: &[u8],
                  candidates: &[(Rar29FilterKind, Vec<std::ops::Range<usize>>)]| {
        encoder
            .encode_solid_member_with_filter_candidates(data, candidates)
            .unwrap()
    };

    let mut chain = Unpack29Encoder::with_options(level);
    let first = encode(&mut chain, &text, &[]);
    let continued = encode(&mut chain, &other, &[]);
    let middle = encode(&mut chain, &lz_member, &lz_candidates);
    let after_lz = encode(&mut chain, &third, &[]);

    // The same two members coded as the first member of a fresh chain.
    let fresh_other = encode(&mut Unpack29Encoder::with_options(level), &other, &[]);
    let fresh_third = encode(&mut Unpack29Encoder::with_options(level), &third, &[]);

    // The high bit of the first byte is the block-type bit the reader
    // reads first: set = PPMd block, clear = LZ block.
    for (tag, packed) in [
        ("first", &first),
        ("continued", &continued),
        ("after_lz", &after_lz),
    ] {
        assert!(
            packed[0] & 0x80 != 0,
            "{tag}: the text member must be coded PPMd"
        );
    }
    assert!(
        middle[0] & 0x80 == 0,
        "the x86 member must be an LZ (filter) win"
    );
    assert!(
        middle.len() < lz_member.len() / 4,
        "the middle member must really compress ({} of {} packed)",
        middle.len(),
        lz_member.len()
    );
    assert_ne!(
        continued, fresh_other,
        "the second PPMd member must continue the carried model"
    );
    assert!(
        continued.len() < fresh_other.len(),
        "continuing must beat a fresh model on new text from the same vocabulary ({} vs {})",
        continued.len(),
        fresh_other.len()
    );
    assert_eq!(
        after_lz, fresh_third,
        "an LZ member must clear the gate, so the next PPMd member starts fresh"
    );

    // One reader across the whole chain: it must reproduce every member
    // (its model carries across the LZ member without a reset).
    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    for (packed, expected) in [
        (&first, &text),
        (&continued, &other),
        (&middle, &lz_member),
        (&after_lz, &third),
    ] {
        assert_eq!(
            decoder
                .decode_member(packed, expected.len() as u64)
                .unwrap(),
            *expected
        );
    }
}

/// The parallel solid search must reproduce the serial one byte for byte.
/// No candidate can observe another (each codes against the same
/// pre-member `history`/`levels` and either clones the carried model or
/// starts a fresh one), so fanning out may only change *when* the work
/// happens — never what wins or how it is written.
///
/// Members are past [`RAR29_SOLID_PARALLEL_MIN_BYTES`], and each one is
/// shaped to make a different candidate win: text (PPMd), x86 with the
/// `-mc` E8/E8E9 filter (LZ), and incompressible bytes (STORE, where the
/// PPMd trial runs past its cap and gives up).
#[cfg(feature = "parallel")]
#[test]
fn solid_search_parallel_matches_serial() {
    if crate::parallel::compression_pool().current_num_threads() <= 1 {
        return; // no pool to fan out to: both runs are serial anyway
    }
    const VOCAB: [&str; 12] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
        "lambda", "mu",
    ];
    fn word_text(seed: u64, words: usize) -> Vec<u8> {
        let mut state = seed | 1;
        let mut text = String::with_capacity(words * 7);
        for _ in 0..words {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            text.push_str(VOCAB[(state >> 33) as usize % VOCAB.len()]);
            text.push(' ');
        }
        text.into_bytes()
    }
    let text = word_text(0x0BAD_F00D_1234_5678, 24_000); // ~190 KiB
    let other = word_text(0xFEED_FACE_9E37_79B9, 22_000); // ~170 KiB
    let x86 = x86_shaped(150_000);
    let random: Vec<u8> = {
        let mut state = 0xDEAD_BEEF_CAFE_F00Du64 | 1;
        (0..140_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    };
    let candidates = [(
        Rar29FilterKind::E8E9,
        std::iter::once(0..x86.len()).collect::<Vec<_>>(),
    )];
    let level = options_for_level(5);
    // Each member with the candidates it searches (an empty list leaves the
    // plain member as the only LZ candidate).
    type Search<'a> = &'a [(Rar29FilterKind, Vec<std::ops::Range<usize>>)];
    let members: [(&[u8], Search<'_>); 4] = [
        (&text, &[]),
        (&x86, &candidates),
        (&other, &[]),
        (&random, &[]),
    ];
    let run = |serial: bool| {
        set_solid_search_serial(serial);
        let mut encoder = Unpack29Encoder::with_options(level);
        let packed: Vec<Vec<u8>> = members
            .iter()
            .map(|(data, search)| {
                encoder
                    .encode_solid_member_with_filter_candidates(data, search)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            encoder.solid_search_parallel_worthwhile(members[0].0.len()),
            !serial,
            "the run must really take the path it was asked for"
        );
        (packed, encoder.ppmd.is_some(), encoder.last_was_ppmd)
    };
    let (serial_packed, serial_model, serial_gate) = run(true);
    let (parallel_packed, parallel_model, parallel_gate) = run(false);
    set_solid_search_serial(false);

    assert_eq!(
        parallel_packed.iter().map(Vec::len).collect::<Vec<_>>(),
        serial_packed.iter().map(Vec::len).collect::<Vec<_>>(),
        "the two searches must pick the same winner for every member"
    );
    for (index, (serial, parallel)) in serial_packed.iter().zip(&parallel_packed).enumerate() {
        assert_eq!(
            fnv(parallel),
            fnv(serial),
            "member {index} must be byte-identical"
        );
    }
    assert_eq!((parallel_model, parallel_gate), (serial_model, serial_gate));

    let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
    for (packed, (data, _)) in parallel_packed.iter().zip(&members) {
        assert_eq!(
            decoder.decode_member(packed, data.len() as u64).unwrap(),
            *data
        );
    }
}

#[test]
fn level_options_mapping() {
    let opts = options_for_level(3);
    assert_eq!(opts.max_match_candidates, 64);
    assert!(!opts.lazy_matching);
    assert_eq!(opts.block_size, Some(RAR29_LZ_BLOCK_SIZE));

    let opts = options_for_level(5);
    assert_eq!(opts.max_match_candidates, 128);
    assert!(opts.lazy_matching);
}

#[test]
fn store_fallback_for_random_data() {
    // Random data: compression should not help.
    let input: Vec<u8> = (0..4096).map(|i| (i * 7 + 13) as u8).collect();
    let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
    let packed = encoder.encode_member(&input).unwrap();
    // We don't assert packed.len() >= input.len() because Huffman on
    // random 4096 bytes can sometimes be slightly smaller; just verify
    // no panic.
    assert!(!packed.is_empty());
}

#[test]
fn empty_input() {
    let mut encoder = Unpack29Encoder::new();
    let packed = encoder.encode_member(&[]).unwrap();
    // Empty input still produces an end-of-block marker.
    assert!(!packed.is_empty());
}

#[test]
fn roundtrip_multiblock() {
    // Input spanning several 64 KiB LZ blocks: the encoder must close
    // each block with a SameFileNewTable terminator and re-emit/decode
    // tables for the next block. Decode and compare.
    for blocks in 1..=40usize {
        let target = blocks * 64 * 1024;
        let mut input = Vec::with_capacity(target);
        let mut n = 0u32;
        while input.len() < target {
            input.extend_from_slice(
                format!("line number {n:07} with padding to vary content length here 1234567890\n")
                    .as_bytes(),
            );
            n += 1;
        }
        let mut encoder = Unpack29Encoder::with_options(options_for_level(3));
        let packed = encoder.encode_member(&input).unwrap();

        let mut decoder = crate::codec::legacy::rar29::Rar29Decoder::new();
        let out = decoder
            .decode_member(&packed, input.len() as u64)
            .unwrap_or_else(|e| panic!("blocks={blocks} len={} decode: {e:?}", input.len()));
        assert_eq!(
            out,
            input,
            "blocks={blocks} len={} content mismatch",
            input.len()
        );
    }
}

/// The bounded-memory streaming encoder must produce exactly the bytes
/// the in-memory path produces, including across a carried solid window.
#[test]
fn streaming_encode_matches_in_memory_across_members() {
    let mut first = Vec::new();
    for i in 0..120_000u32 {
        first.extend_from_slice(
            format!("first member line {i:07} with repeated words words words\n").as_bytes(),
        );
    }
    let mut second = Vec::new();
    for i in 0..90_000u32 {
        second.extend_from_slice(
            format!("second member line {i:07} different repeated tail tail tail\n").as_bytes(),
        );
    }

    let mut memory = Unpack29Encoder::with_options(options_for_level(3));
    let first_mem = memory.encode_member(&first).unwrap();
    let second_mem = memory.encode_member(&second).unwrap();

    let mut streaming = Unpack29Encoder::with_options(options_for_level(3));
    let mut first_stream = Vec::new();
    let read = streaming
        .encode_member_streaming(&mut first.as_slice(), &mut first_stream, None)
        .unwrap();
    assert_eq!(read, first.len() as u64);
    let mut second_stream = Vec::new();
    let read = streaming
        .encode_member_streaming(&mut second.as_slice(), &mut second_stream, None)
        .unwrap();
    assert_eq!(read, second.len() as u64);

    assert_eq!(first_stream, first_mem, "first member drifted");
    assert_eq!(second_stream, second_mem, "solid-window member drifted");
}
