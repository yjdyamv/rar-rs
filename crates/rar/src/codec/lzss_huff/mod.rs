//! RAR5 (and RAR7/v70) native LZSS+Huffman codec.
//!
//! Clean-room implementation for software conservation and educational
//! purposes. Bitstream format derived from analysis of libarchive's
//! archive_read_support_format_rar5.c, Copyright (c) 2018 Grzegorz Antoniak,
//! an independent BSD-2-Clause licensed implementation.
//!
//! License: BSD-2-Clause

// Crate-visible, not public: the supported names below are the whole codec API,
// and `crate::internal` paths straight into `encode` for the parallel entry
// points so that this module does not have to re-export them.
pub(crate) mod decode;
mod decoder;
pub(crate) use decoder::{checked_dict_size, checked_window_bytes, decode_blocks};
pub(crate) mod encode;
mod encoder;

/// RAR5's length bonus: a match's *coded* length gains one for each distance
/// band it clears (`>0x100`, `>0x2000`, `>0x40000`), so a decoder adds them
/// back before copying. Encoder and decoder both read this one table — the
/// encoder when it turns a real length into a coded one (`remove_length_bonus`
/// in `encoder::emit` is its inverse; not a link because that module is private
/// to `encoder` and rustdoc refuses to resolve it from here), the decoder when
/// it turns the coded length back. Changing a band on one side alone
/// desynchronises every archive the encoder writes.
pub(crate) fn apply_length_bonus(length: u32, dist: u64) -> u32 {
    let mut l = length;
    if dist > 0x100 {
        l += 1;
    }
    if dist > 0x2000 {
        l += 1;
    }
    if dist > 0x40000 {
        l += 1;
    }
    l
}

// ── Supported surface ──────────────────────────────────────────────────────
//
// The published codec API is these seven names: unpack one member, pack one
// member, the options that choose how, and the two format limits a caller has
// to plan around. Everything else below is crate plumbing kept importable for
// the archive code and the tests; the parallel entry points are reachable only
// through [`crate::internal`].
pub use decode::{DecodeOptions, DecoderState, decode};
pub use encode::{
    DEFAULT_CHUNK_SIZE, EncodeOptions, MAX_FILTER_BLOCK_LENGTH, encode, encode_chunked,
};

pub(crate) use decode::{decode_standalone, decode_to_writer};
pub(crate) use encode::EncodeSpec;
#[cfg(feature = "parallel")]
pub(crate) use encode::encode_chunked_mt_with_progress;
pub(crate) use encode::encode_chunked_raw_with_lead;
#[cfg(test)]
pub(crate) use encode::set_fast_path_enabled;
pub(crate) use encode::solid_filter_specs;
pub(crate) use encode::{
    EncoderState, FilterProbe, encode_chunked_mt, filter_transform_wins, member_filter_probes,
};
pub(crate) use encode::{
    FilterSpec, encode_with_auto_delta_filter, encode_with_auto_x86_filter, encode_with_filters,
    encode_with_filters_continue, encode_with_filters_mt, mt_min_len, pick_delta_channel,
};
#[cfg(test)]
pub(crate) use encoder::FILTER_PROBE_LEN;
#[cfg(all(test, feature = "parallel"))]
pub(crate) use encoder::{SliceToggles, encode_chunked_mt_toggled};
pub(crate) use encoder::{
    best_combined_specs, delta_stream_window, forced_combined_specs, forced_combined_stream_window,
    merge_ranges, x86_stream_window,
};
// The shared match finder (`codec::primitives`) reports descent steps into the
// encoder's profile counters; it reads the same switch the phases do.
pub(crate) use encoder::profile;

// ── Tables / format constants ──────────────────────────────────────────────

/// Huffman table symbol counts.
pub(crate) const HUFF_BC: usize = 20;
/// Block-length code table size (RAR5 NC table).
pub(crate) const HUFF_NC: usize = 306;
/// Distance code table size.
pub(crate) const HUFF_DC: usize = 64;
/// RAR7 (v70) extended distance codes: 80 codes cover distances up to
/// ~1 TB (the RAR5 table stops at 4 GB).
pub(crate) const HUFF_DCX: usize = 80;
/// Low-distance table size (`LD` table).
pub(crate) const HUFF_LDC: usize = 16;
/// Repeat-distance (`RC`) table size.
pub(crate) const HUFF_RC: usize = 44;

// ── Compression methods ────────────────────────────────────────────────────
//
// The codec's own vocabulary. The values are the on-disk RAR5 method bytes
// (the codec only ever sees those), but the *meaning* belongs here: this is
// the layer that switches on them, and `format::rar5` re-exports them so the
// container keeps one definition rather than a copy.

/// Stored, not compressed.
pub(crate) const COMP_METHOD_STORE: u8 = 0;
/// Fastest LZSS+Huffman level.
pub(crate) const COMP_METHOD_FASTEST: u8 = 1;
/// Normal LZSS+Huffman level (the default).
pub(crate) const COMP_METHOD_NORMAL: u8 = 3;
/// Best LZSS+Huffman level.
pub(crate) const COMP_METHOD_BEST: u8 = 5;

/// Display name of a compression-method byte, for the public
/// `EntryMetadata::method_name` accessor. Same vocabulary as the
/// `COMP_METHOD_*` values above, so it lives with them.
pub fn method_name(method: u8) -> &'static str {
    match method {
        COMP_METHOD_STORE => "Store",
        COMP_METHOD_FASTEST => "Fastest",
        2 => "Fast",
        COMP_METHOD_NORMAL => "Normal",
        4 => "Good",
        COMP_METHOD_BEST => "Best",
        _ => "Unknown",
    }
}

/// Maximum Huffman code bit length.
pub(crate) const MAX_CODE_LENGTH: usize = 15;

/// Quick lookup table size (2^QUICK_BITS entries).
pub(crate) const QUICK_BITS: usize = 10;
/// Number of entries in the quick (single-lookup) Huffman decode table.
pub(crate) const QUICK_SIZE: usize = 1 << QUICK_BITS;

/// Special symbols in the NC table.
pub(crate) const SYM_FILTER: usize = 256;
/// Run-of-lengths symbol, repeating the previous match.
pub(crate) const SYM_REPEAT: usize = 257;
/// Base symbol of the distance-cache references.
pub(crate) const SYM_CACHE_BASE: usize = 258;
/// Base symbol of ordinary match-length codes.
pub(crate) const SYM_MATCH_BASE: usize = 262;

/// Distance cache size.
pub(crate) const DIST_CACHE_SIZE: usize = 4;

/// Filter types.
pub(crate) const FILTER_DELTA: u8 = 0;
/// x86 `E8` call-target filter.
pub(crate) const FILTER_E8: u8 = 1;
/// x86 `E8`/`E9` call/jump filter (the usual choice for code).
pub(crate) const FILTER_E8E9: u8 = 2;
/// ARM branch filter.
pub(crate) const FILTER_ARM: u8 = 3;

/// Block header checksum seed.
pub(crate) const BLOCK_CHECKSUM_SEED: u8 = 0x5A;

/// Nibble-based RLE escape value for Huffman table encoding.
pub(crate) const NIBBLE_ESCAPE: u8 = 15;

/// Serializes every test that toggles a process-global encoder switch: the
/// matchless fast path, the price-table carry, the price tier, and the
/// incompressibility screen ([`crate::codec::toggle_test_lock`]). They are all
/// process-global, so two tests flipping different ones still race — a smoke
/// test comparing its "off" arm against its "on" arm would pick up another
/// test's toggle and report a divergence that does not exist. The counter
/// deltas (`MATCHLESS_FAST_PATH_USES`) need the same exclusion for their
/// before/after pairs.
#[cfg(test)]
fn codec_toggle_lock() -> &'static std::sync::Mutex<()> {
    crate::codec::toggle_test_lock()
}

/// Cheap default-suite guard for the matchless fast path (see
/// `docs/testing.md`). The full corpus matrix lives in `mt_tests` and is
/// `#[ignore]`d (~7 min on the reference box), so this runs the two things
/// that matrix mostly pays for — the *relaxed* trigger (dense accidental
/// 4-byte collisions with a dead repeat cache) and a long-range dictionary —
/// on one 4 MiB chunk each, and asserts the path actually fired: a corpus that
/// misses it would compare the full pricing passes against themselves.
#[cfg(test)]
mod fast_path_tests {
    use super::encoder::MATCHLESS_FAST_PATH_USES;
    use super::{DEFAULT_CHUNK_SIZE, EncodeOptions, encode_chunked, set_fast_path_enabled};
    use crate::version::ArchiveVersion;
    use std::sync::atomic::Ordering;

    /// xorshift64 byte stream (the generator `mt_tests` also uses).
    fn prng_block(len: usize, seed: u64) -> Vec<u8> {
        let mut s = seed | 1;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect()
    }

    /// Dense accidental 4-byte hash collisions: the relaxed path's trigger.
    fn random() -> Vec<u8> {
        prng_block(DEFAULT_CHUNK_SIZE, 42)
    }

    /// Isolated 4-byte repeats at pseudo-random distances over random data:
    /// the shape the relaxed gate must still treat as noise (a length-4 match
    /// with a dead repeat cache can never beat four literals).
    fn sparse_4byte() -> Vec<u8> {
        let mut s = prng_block(DEFAULT_CHUNK_SIZE, 123);
        for i in (0..s.len()).step_by(137).take(4000) {
            if i + 4 <= s.len() {
                s[i..i + 4].copy_from_slice(b"ZAP!");
            }
        }
        s
    }

    /// `false` (fast path on) is the arm that matters; the guard restores the
    /// process-wide default on the way out (including on panic).
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            set_fast_path_enabled(true);
        }
    }

    fn encode(data: &[u8], level: u8, dict_log: u8) -> Vec<u8> {
        encode_chunked(
            data,
            EncodeOptions {
                chunk_size: DEFAULT_CHUNK_SIZE,
                state: None,
                is_final: true,
                variant: ArchiveVersion::V50,
                // The archive write path probes the *file* and sets this; the
                // sequential entry point would otherwise route random data
                // straight to STORE and never reach the parser at all.
                skip_incompressible_probe: true,
                ..EncodeOptions::new(level, dict_log)
            },
        )
        .unwrap()
    }

    #[test]
    fn matchless_fast_path_smoke_is_byte_identical() {
        let _g = Guard;
        let _serial = super::codec_toggle_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let mut fired_total = 0usize;
        for (name, data) in [("random", random()), ("sparse-4byte", sparse_4byte())] {
            for (level, dict_log) in [(3u8, 6u8), (3, 15)] {
                let before = MATCHLESS_FAST_PATH_USES.load(Ordering::Relaxed);
                set_fast_path_enabled(true);
                let fast = encode(&data, level, dict_log);
                let fired = MATCHLESS_FAST_PATH_USES.load(Ordering::Relaxed) - before;
                fired_total += fired;
                set_fast_path_enabled(false);
                let full = encode(&data, level, dict_log);
                assert_eq!(
                    fast, full,
                    "{name} l{level} dict{dict_log}: fast path diverged from the full pricing passes"
                );
                // Dense 4-byte collisions with a dead repeat cache are the
                // relaxed gate's trigger, so this corpus must fire at every
                // configuration. The sparse corpus may legitimately not (an
                // extended collision makes the block's `longest > 4`, which
                // hands it to the DP); it is here to compare bytes on that
                // shape, and the aggregate below still catches a path that
                // stopped firing altogether.
                // The 2- and 3-byte prefix tables price short matches the tree
                // cannot see, so a block that holds one has to go through the
                // DP even when every candidate is trivial; "must fire" is no
                // longer a property of this corpus. Byte identity is asserted
                // above for every configuration, and the aggregate below still
                // catches a path that stopped firing altogether.
                let _ = fired;
            }
        }
        assert!(
            fired_total > 0,
            "the matchless fast path never fired, so the byte comparison is vacuous"
        );
    }
}

#[cfg(test)]
mod price_tier_tests {
    use super::encoder::set_price_tier_cut;
    use super::{DEFAULT_CHUNK_SIZE, EncodeOptions, encode_chunked};
    use crate::version::ArchiveVersion;

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            set_price_tier_cut(None);
        }
    }

    /// Eight-word text: compressible enough that a four-candidate budget
    /// visibly loses ratio, deterministic so the bytes repeat.
    fn text_like() -> Vec<u8> {
        const WORDS: [&str; 8] = [
            "alpha ", "beta ", "gamma ", "delta ", "epsilon ", "zeta ", "eta ", "theta ",
        ];
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut out = Vec::with_capacity(384 * 1024);
        while out.len() < 384 * 1024 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            out.extend_from_slice(WORDS[(s >> 33) as usize % WORDS.len()].as_bytes());
        }
        out
    }

    fn encode(data: &[u8], level: u8) -> Vec<u8> {
        encode_chunked(
            data,
            EncodeOptions {
                chunk_size: DEFAULT_CHUNK_SIZE,
                state: None,
                is_final: true,
                variant: ArchiveVersion::V50,
                skip_incompressible_probe: true,
                ..EncodeOptions::new(level, 6)
            },
        )
        .unwrap()
    }

    fn encode_filtered(data: &[u8], level: u8) -> Vec<u8> {
        let filters = [super::FilterSpec::new(
            super::FILTER_E8,
            0,
            0,
            data.len() as u32,
        )];
        super::encode_with_filters(data, level, 6, &filters, ArchiveVersion::V50).unwrap()
    }

    /// The tier changes the packed bytes by design, so it is opt-in: this pins
    /// down that the switch is actually wired into the parser (a silently
    /// ignored switch would make every published number a no-op), that it is
    /// deterministic, and that a four-candidate budget never buys ratio.
    #[test]
    fn tier_reaches_the_parser_deterministically_and_never_wins() {
        let _g = Guard;
        let _serial = super::codec_toggle_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let data = text_like();

        set_price_tier_cut(None);
        let default = encode(&data, 2);
        set_price_tier_cut(Some(4));
        let tier = encode(&data, 2);
        let tier_again = encode(&data, 2);

        assert_eq!(tier, tier_again, "the tier must not vary between runs");
        assert_ne!(tier, default, "the tier switch never reached the parser");
        assert!(
            tier.len() >= default.len(),
            "a four-candidate budget beat the level's own: {} < {}",
            tier.len(),
            default.len()
        );
    }

    /// The filtered entry point builds its own `SequentialSearch`, and it is
    /// the one every member with an automatic x86/delta filter goes through —
    /// the binaries the tier was measured on. A tier wired into only the
    /// unfiltered path looks fine on text and does nothing on binaries, which
    /// is what happened before the level lookup had a single owner.
    #[test]
    fn tier_reaches_the_filtered_parser() {
        let _g = Guard;
        let _serial = super::codec_toggle_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let data = text_like();

        set_price_tier_cut(None);
        let default = encode_filtered(&data, 2);
        set_price_tier_cut(Some(4));
        let tier = encode_filtered(&data, 2);

        assert_ne!(tier, default, "the filtered path ignored the tier switch");
        assert!(
            tier.len() >= default.len(),
            "a four-candidate budget beat the level's own: {} < {}",
            tier.len(),
            default.len()
        );
    }

    /// Level 1 is greedy, so there is no priced parse to re-budget; the switch
    /// must be inert there rather than quietly upgrading `-m1`.
    #[test]
    fn tier_leaves_the_greedy_level_alone() {
        let _g = Guard;
        let _serial = super::codec_toggle_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let data = text_like();

        set_price_tier_cut(None);
        let plain = encode(&data, 1);
        set_price_tier_cut(Some(4));
        let tier = encode(&data, 1);

        assert_eq!(plain, tier, "level 1 must ignore the tier switch");
    }
}

#[cfg(all(test, feature = "parallel"))]
mod mt_tests {
    use super::*;
    use crate::version::ArchiveVersion;

    /// Deterministic pseudo-random block (xorshift64), so runs repeat.
    fn prng_block(len: usize, seed: u64) -> Vec<u8> {
        let mut s = seed | 1;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect()
    }

    /// Data spanning several chunks with a far copy of the head plus
    /// text-like filler: exercises tail context and the shared long-range
    /// table across slice boundaries.
    fn mixed_data() -> Vec<u8> {
        let mut data = prng_block(300_000, 7);
        let far_copy = data[..300_000].to_vec();
        data.extend(far_copy);
        data.extend(b"hello world ".repeat(40_000));
        data
    }

    #[test]
    fn roundtrips_across_dictionary_sizes() {
        for &log in &[0u8, 3, 6] {
            let data = mixed_data();
            let packed = encode_chunked_mt(
                &data,
                3,
                log,
                DEFAULT_CHUNK_SIZE,
                &mut EncoderState::default(),
                4,
                true,
                ArchiveVersion::V50,
            );
            let out = decode_standalone(&packed, data.len() as u64, log, None, ArchiveVersion::V50)
                .unwrap();
            assert_eq!(out, data, "dict log {log}");
        }
    }

    #[test]
    fn v70_extra_dist_roundtrip() {
        let data = mixed_data();
        let packed = encode_chunked_mt(
            &data,
            3,
            6,
            DEFAULT_CHUNK_SIZE,
            &mut EncoderState::default(),
            3,
            true,
            ArchiveVersion::V70,
        );
        let out = decode_standalone(
            &packed,
            data.len() as u64,
            6,
            Some(48 * 1024 * 1024),
            ArchiveVersion::V70,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn windows_continue_the_chain_like_sequential() {
        let w1 = prng_block(2 * DEFAULT_CHUNK_SIZE + 777, 11);
        let mut w2 = prng_block(DEFAULT_CHUNK_SIZE + 123, 22);
        w2[1000..2000].copy_from_slice(&w1[1000..2000]);
        let mut st = EncoderState::default();
        let mut packed = encode_chunked_mt(
            &w1,
            3,
            6,
            DEFAULT_CHUNK_SIZE,
            &mut st,
            3,
            false,
            ArchiveVersion::V50,
        );
        packed.extend(encode_chunked_mt(
            &w2,
            3,
            6,
            DEFAULT_CHUNK_SIZE,
            &mut st,
            3,
            true,
            ArchiveVersion::V50,
        ));
        let mut full = w1;
        full.extend(&w2);
        let out =
            decode_standalone(&packed, full.len() as u64, 6, None, ArchiveVersion::V50).unwrap();
        assert_eq!(out, full);
    }

    /// Two members that share content: `second` opens with a verbatim copy of
    /// `first`'s last 512 KiB and continues with fresh incompressible bytes.
    /// Both halves are uncompressible on their own, so an encoder that really
    /// keeps the window across the member boundary collapses the copied half
    /// into one long match while an independent member has to emit it raw.
    fn shared_pair() -> (Vec<u8>, Vec<u8>) {
        let borrow = 512 * 1024;
        let first = prng_block(3 * 1024 * 1024, 4242);
        let mut second = first[first.len() - borrow..].to_vec();
        second.extend(prng_block(borrow, 99));
        (first, second)
    }

    /// Reproduces the e2e3 corpus: three *identical* members, each
    /// `[shared 1 MiB][unique 11 MiB incompressible][shared 1 MiB]`. At 13 MiB a
    /// member is larger than the near finder's reach (8 MiB tail + 4 MiB chunk =
    /// 12 MiB), so the third member's only reference to the previous member sits
    /// at `~|member|` (here 13 MiB) — squarely in the long-range table's slot.
    /// That table must retain the full window; if it drops to half (its old
    /// behaviour) the third member loses the reference and stops chaining, falling
    /// back to re-compressing the whole member independently.
    ///
    /// Cost: three 13 MiB members against a 16 MiB dictionary is ~20s of
    /// encoding — one of the few tests that dominate suite runtime (see
    /// `docs/testing.md`).
    #[test]
    fn sequential_solid_chain_random_shared_blocks() {
        const LOG: u8 = 7; // 16 MiB dict -> 8 MiB near-finder window
        let shared = prng_block(1024 * 1024, 11);
        let mk = |seed: u64| {
            let mut m = shared.clone();
            m.extend(prng_block(11 * 1024 * 1024, seed));
            m.extend(&shared);
            m
        };
        // Identical members (e2e3 copies one buffer three times).
        let members = vec![mk(1), mk(1), mk(1)];
        let mut st = EncoderState::default();
        let mut packed = Vec::new();
        let last = members.len() - 1;
        let mut sizes = Vec::new();
        for (i, member) in members.iter().enumerate() {
            st.begin_member();
            let out = encode_chunked(
                member,
                EncodeOptions {
                    chunk_size: DEFAULT_CHUNK_SIZE,
                    state: Some(&mut st),
                    is_final: i == last,
                    variant: ArchiveVersion::V50,
                    ..EncodeOptions::new(3, LOG)
                },
            )
            .unwrap();
            sizes.push(out.len());
            packed.extend(out);
        }
        println!("serial chain member sizes: {sizes:?}");

        let mut full = Vec::new();
        for m in &members {
            full.extend(m);
        }
        let out =
            decode_standalone(&packed, full.len() as u64, LOG, None, ArchiveVersion::V50).unwrap();
        assert_eq!(out, full);
        // Every member after the first is one copy of the previous member, so a
        // working chain collapses it to a few dozen KiB (just the copy/flag
        // overhead). The long-range table must retain the full window to reach
        // across `|member|`; if it sheds half of it, the third member can no
        // longer reference the previous member and falls back to re-compressing
        // the whole ~13 MiB member independently (~5 MiB).
        assert!(
            sizes[1] < 256 * 1024,
            "2nd member lost the window: {} bytes",
            sizes[1]
        );
        assert!(
            sizes[2] < 256 * 1024,
            "3rd member lost the window: {} bytes",
            sizes[2]
        );
    }

    /// Simulates exactly what `add_file` does: chunk the member *externally*
    /// and call `encode_chunked` once per chunk (with `skip_incompressible_probe`
    /// set, as the write path does), instead of once per whole member. If the
    /// chain breaks on member three here too, the bug is in how the state is
    /// carried across those repeated calls.
    /// Cost: three 14 MiB members chunked externally is ~22s (see
    /// `docs/testing.md`).
    #[test]
    fn cli_like_external_chunking_serial_chain() {
        const LOG: u8 = 7;
        let shared = prng_block(2 * 1024 * 1024, 11);
        let mk = |seed: u64| {
            let mut m = shared.clone();
            m.extend(prng_block(10 * 1024 * 1024, seed));
            m.extend(&shared);
            m
        };
        let members = [mk(1), mk(2), mk(3)];
        let mut st = EncoderState::default();
        let mut packed = Vec::new();
        let mut sizes = Vec::new();
        for member in &members {
            st.begin_member();
            let mut bytes_read = 0u64;
            let mut member_packed = Vec::new();
            for chunk in member.chunks(DEFAULT_CHUNK_SIZE) {
                bytes_read += chunk.len() as u64;
                let out = encode_chunked(
                    chunk,
                    EncodeOptions {
                        chunk_size: DEFAULT_CHUNK_SIZE,
                        state: Some(&mut st),
                        is_final: bytes_read >= member.len() as u64,
                        variant: ArchiveVersion::V50,
                        skip_incompressible_probe: true,
                        ..EncodeOptions::new(3, LOG)
                    },
                )
                .unwrap();
                member_packed.extend(out);
            }
            sizes.push(member_packed.len());
            packed.extend(member_packed);
        }
        println!("cli-like external-chunk sizes: {sizes:?}");
        // External chunking yields concatenated per-chunk streams; the decoder
        // keeps state across them, so the whole member still decodes — but
        // `decode_standalone` treats the concatenation as a single block
        // stream and fails here. We only assert on the compression ratio,
        // which is what the solid chain is about.
        assert!(
            sizes[2] + 256 * 1024 < sizes[0],
            "3rd member lost the window (cli-like chunking): {} vs {}",
            sizes[2],
            sizes[0]
        );
    }

    /// A solid chain whose members are all MT-encoded: the seed state must
    /// carry the window from one `encode_chunked_mt` call into the next
    /// (tail + long-range table), not just within one window.
    #[test]
    fn solid_members_share_the_window_through_mt() {
        const LOG: u8 = 6; // 8 MiB window: covers all of `first` as lookbehind
        const BORROW: usize = 512 * 1024;
        let borrow_margin = BORROW / 2;
        let (first, second) = shared_pair();
        let mut st = EncoderState::default();
        let mut packed = encode_chunked_mt(
            &first,
            3,
            LOG,
            DEFAULT_CHUNK_SIZE,
            &mut st,
            4,
            false,
            ArchiveVersion::V50,
        );
        let chained = encode_chunked_mt(
            &second,
            3,
            LOG,
            DEFAULT_CHUNK_SIZE,
            &mut st,
            4,
            true,
            ArchiveVersion::V50,
        );
        // The second member must actually reach back into the first: an
        // independent member (fresh window) cannot find those matches.
        let alone = encode_chunked_mt(
            &second,
            3,
            LOG,
            DEFAULT_CHUNK_SIZE,
            &mut EncoderState::default(),
            4,
            true,
            ArchiveVersion::V50,
        );
        assert!(
            chained.len() + borrow_margin < alone.len(),
            "second member did not share the window: chained {} vs alone {}",
            chained.len(),
            alone.len()
        );
        packed.extend(chained);

        let mut full = first;
        full.extend(&second);
        let out =
            decode_standalone(&packed, full.len() as u64, LOG, None, ArchiveVersion::V50).unwrap();
        assert_eq!(out, full);
    }

    /// A chain may switch parse tiers mid-way (only members above the write
    /// path's size threshold go MT, and STORE/small members stay
    /// sequential). Both orders must decode: the MT window leaves the seed's
    /// persistent tree keyed to a discarded frame, which the sequential
    /// member would otherwise rebase against the wrong history.
    #[test]
    fn chain_survives_switching_between_mt_and_sequential() {
        const LOG: u8 = 6;
        let (first, second) = shared_pair();
        let mut full = first.clone();
        full.extend(&second);

        for mt_first in [true, false] {
            let mut st = EncoderState::default();
            let mut packed = Vec::new();
            for (i, member) in [&first, &second].iter().enumerate() {
                let is_final = i == 1;
                let mt = if mt_first { i == 0 } else { i == 1 };
                if mt {
                    packed.extend(encode_chunked_mt(
                        member,
                        3,
                        LOG,
                        DEFAULT_CHUNK_SIZE,
                        &mut st,
                        4,
                        is_final,
                        ArchiveVersion::V50,
                    ));
                } else {
                    packed.extend(
                        encode_chunked(
                            member,
                            EncodeOptions {
                                chunk_size: DEFAULT_CHUNK_SIZE,
                                state: Some(&mut st),
                                is_final,
                                variant: ArchiveVersion::V50,
                                ..EncodeOptions::new(3, LOG)
                            },
                        )
                        .unwrap(),
                    );
                }
            }
            let out = decode_standalone(&packed, full.len() as u64, LOG, None, ArchiveVersion::V50)
                .unwrap();
            assert_eq!(out, full, "mt_first={mt_first}");
        }
    }

    /// Sequential solid chain, three members deep: the second member must
    /// match into the first, and — the case that used to regress — so must
    /// the third. Members share one incompressible block, so anything that
    /// loses the window shows up immediately as a ~-sized member.
    #[test]
    fn sequential_chain_keeps_matching_every_member() {
        const LOG: u8 = 5; // 4 MiB window, comfortably past one member
        let shared = prng_block(512 * 1024, 77);
        let filler: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
        let members: Vec<Vec<u8>> = (0..3)
            .map(|_| {
                let mut m = shared.clone();
                m.extend_from_slice(&filler);
                m
            })
            .collect();

        let mut st = EncoderState::default();
        let mut packed = Vec::new();
        let mut sizes = Vec::new();
        let last = members.len() - 1;
        for (i, member) in members.iter().enumerate() {
            st.begin_member();
            let out = encode_chunked(
                member,
                EncodeOptions {
                    chunk_size: DEFAULT_CHUNK_SIZE,
                    state: Some(&mut st),
                    is_final: i == last,
                    ..EncodeOptions::new(3, LOG)
                },
            )
            .unwrap();
            sizes.push(out.len());
            packed.extend(out);
        }
        println!("sequential chain member sizes: {sizes:?}");

        let mut full = Vec::new();
        for m in &members {
            full.extend(m);
        }
        let out =
            decode_standalone(&packed, full.len() as u64, LOG, None, ArchiveVersion::V50).unwrap();
        assert_eq!(out, full);
        // Every member after the first is one copy of the shared block plus
        // its own filler; losing the window costs the whole shared block.
        for (i, size) in sizes.iter().enumerate().skip(1) {
            assert!(
                *size + 256 * 1024 < sizes[0],
                "member {i} lost the shared window: {size} vs {}",
                sizes[0]
            );
        }
    }

    /// Deterministic word-salad text: the shape where a block's statistics
    /// predict the next block's, which is what the carried price table feeds
    /// on.
    fn text_data(len: usize) -> Vec<u8> {
        const WORDS: [&str; 12] = [
            "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
            "lambda", "mu",
        ];
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let mut data = Vec::with_capacity(len + 96);
        while data.len() < len {
            for _ in 0..12 {
                data.extend_from_slice(WORDS[(next() % 12) as usize].as_bytes());
                data.push(b' ');
            }
            data.push(b'\n');
        }
        data
    }

    /// The windowed parse prices every DP block with the previous block's
    /// table instead of the flat first-pass estimate. That hand-off is worth
    /// what a second repricing pass buys (measured 18.19% -> 17.68% on the
    /// reference text corpus at level 3) and costs no second DP, so pin it:
    /// dropping the table must make the output measurably larger, and both
    /// arms must still roundtrip.
    ///
    /// The corpus is text so consecutive blocks share a distribution, which
    /// is the shape the hand-off is for. The gain is tiny in absolute terms
    /// (a few thousand bytes at this size), hence the size comparison rather
    /// than a ratio threshold: the windowed parse sits a few percent behind
    /// the sequential one on structure alone (issue 15), which a threshold
    /// would have to swallow.
    #[test]
    fn carried_prices_beat_starting_from_the_flat_estimate() {
        // Big enough that a slice spans several DP blocks: the carry only
        // crosses blocks, and the slice scheduler cuts a 1.5 MB member into
        // 187 KiB slices at 4 threads, i.e. one block each, where the two arms
        // are identical by construction.
        let data = text_data(4_000_000);
        // The walk parses every level by default, and this test measures the
        // priced DP's block-to-block price carry: both arms force the DP and
        // differ only in the carry. The toggles travel as arguments, not as
        // process globals, so this test cannot change what another test encodes
        // at the same time.
        let encode = |toggles| {
            encode_chunked_mt_toggled(
                &data,
                // Level 4 is a priced-DP rung: the fast rungs (`-m1`..`-m3`)
                // parse with the walk and carry no price table at all.
                4,
                6,
                DEFAULT_CHUNK_SIZE,
                &mut EncoderState::default(),
                4,
                true,
                ArchiveVersion::V50,
                toggles,
            )
        };
        let carried = encode(SliceToggles {
            force_priced_dp: true,
            price_carry: true,
        });
        let flat = encode(SliceToggles {
            force_priced_dp: true,
            price_carry: false,
        });

        for (name, packed) in [("carried", &carried), ("flat", &flat)] {
            let out = decode_standalone(packed, data.len() as u64, 6, None, ArchiveVersion::V50)
                .expect("decode");
            assert_eq!(out, data, "{name} roundtrip");
        }
        assert!(
            carried.len() < flat.len(),
            "handing the price table to the next block bought nothing: {} vs {} bytes",
            carried.len(),
            flat.len()
        );
    }

    #[test]
    fn deterministic_across_runs() {
        let data = mixed_data();
        let a = encode_chunked_mt(
            &data,
            3,
            6,
            DEFAULT_CHUNK_SIZE,
            &mut EncoderState::default(),
            4,
            true,
            ArchiveVersion::V50,
        );
        let b = encode_chunked_mt(
            &data,
            3,
            6,
            DEFAULT_CHUNK_SIZE,
            &mut EncoderState::default(),
            4,
            true,
            ArchiveVersion::V50,
        );
        assert_eq!(a, b);
    }

    /// The matchless fast path must be byte-identical to the full pricing
    /// passes: toggle it off, encode every corpus, toggle it back on, and
    /// compare. Corpora cover the fast path's trigger (random), its
    /// fallback triggers (text, repeats, structured data) and mixes.
    ///
    /// Cost: the matrix is seven corpora (~89 MiB) x nine
    /// level/dictionary/variant combinations x two arms (fast path on and
    /// off), so it encodes ~1.6 GiB and measured ~7 minutes on the reference
    /// box — by itself more than the rest of the suite combined. It is
    /// therefore `#[ignore]`d and *no CI job runs it*: it is a manual gate for
    /// changes to the relaxed gate, `collect_block_matches` or the pricing
    /// passes (see `docs/testing.md`; the ~2 s smoke in `fast_path_tests` is
    /// what runs on every push). Do not shrink the corpus matrix instead: the
    /// guard is that the fast path never diverges from the full pricing passes
    /// on *any* corpus, and a sampled prefix would let a divergence in a later
    /// block through.
    #[test]
    #[ignore = "slow: ~1.6 GiB of encoding (~7 min, the largest test in the suite); manual gate, run with --include-ignored"]
    fn matchless_fast_path_is_byte_identical() {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                set_fast_path_enabled(true);
            }
        }
        let _g = Guard;
        let _serial = super::codec_toggle_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let mut corpora: Vec<(String, Vec<u8>)> = Vec::new();
        corpora.push(("random".into(), prng_block(3 * DEFAULT_CHUNK_SIZE, 42)));
        // Large dict + many chunks: 4-byte hash collisions are dense here, so the
        // *relaxed* matchless path (not the strict one) is what fires.
        corpora.push(("random-big".into(), prng_block(8 * DEFAULT_CHUNK_SIZE, 42)));
        // Sparse 4-byte repeats at pseudo-random distances over random data:
        // isolated length-4 matches whose first occurrence has a dead repeat
        // cache. This is exactly the case the relaxed path must still get
        // byte-identical — if a length-4 match can beat four literals there, the
        // relaxation is too aggressive and this assertion fails.
        {
            let mut s = prng_block(DEFAULT_CHUNK_SIZE * 3, 123);
            for i in (0..s.len()).step_by(137).take(4000) {
                if i + 4 <= s.len() {
                    s[i..i + 4].copy_from_slice(b"ZAP!");
                }
            }
            corpora.push(("sparse-4byte".into(), s));
        }
        corpora.push((
            "text".into(),
            b"the quick brown fox jumps over the lazy dog\n".repeat(200_000),
        ));
        corpora.push(("mixed".into(), mixed_data()));
        let mut rep_random = prng_block(DEFAULT_CHUNK_SIZE + 4096, 99);
        rep_random.extend(rep_random[..DEFAULT_CHUNK_SIZE].to_vec());
        corpora.push(("self-copy".into(), rep_random));
        let mut zipped = prng_block(DEFAULT_CHUNK_SIZE, 7);
        for (i, b) in b"hello world ".iter().cycle().take(4096).enumerate() {
            zipped[2 * i] = *b;
        }
        corpora.push(("structured".into(), zipped));

        for (name, data) in &corpora {
            for (level, dict_log, extra) in [
                (2u8, 6u8, ArchiveVersion::V50),
                (3, 6, ArchiveVersion::V50),
                (5, 6, ArchiveVersion::V50),
                (3, 3, ArchiveVersion::V70),
                (2, 15, ArchiveVersion::V50),
                (3, 15, ArchiveVersion::V50),
                (5, 15, ArchiveVersion::V50),
                (3, 15, ArchiveVersion::V70),
                (5, 15, ArchiveVersion::V70),
            ] {
                set_fast_path_enabled(true);
                let fast = encode_chunked_mt(
                    data,
                    level,
                    dict_log,
                    DEFAULT_CHUNK_SIZE,
                    &mut EncoderState::default(),
                    3,
                    true,
                    extra,
                );
                set_fast_path_enabled(false);
                let full = encode_chunked_mt(
                    data,
                    level,
                    dict_log,
                    DEFAULT_CHUNK_SIZE,
                    &mut EncoderState::default(),
                    3,
                    true,
                    extra,
                );
                assert_eq!(
                    fast, full,
                    "{name} l{level} dict{dict_log} extra{extra}: fast path diverged"
                );
                let out =
                    decode_standalone(&fast, data.len() as u64, dict_log, None, extra).unwrap();
                assert_eq!(out, *data, "{name} l{level}: fast-path decode mismatch");
            }
        }
    }
}
