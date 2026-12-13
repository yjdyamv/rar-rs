//! BLAKE2sp hash (BLAKE2s parallel tree hash used by RAR 5.0 archives).
//!
//! Ported from the `rars` crate (<https://github.com/bitplane/rars>,
//! `crates/rars/src/rar50/blake2sp.rs`), licensed Apache-2.0.
//! See NOTICE for attribution.
//!
//! Each 512-byte group hashes eight independent leaves, so the state words of
//! several leaves fit in one SIMD register. `x86_64` compresses all eight at
//! once with AVX2 (runtime-detected); `aarch64` does four at a time with the
//! baseline NEON. Everything else, and every non-group block, stays scalar.

const BLOCK_BYTES: usize = 64;
const OUT_BYTES: usize = 32;
const PARALLELISM: usize = 8;
const BUFFER_BYTES: usize = BLOCK_BYTES * PARALLELISM;

const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

#[derive(Clone)]
struct Blake2s {
    h: [u32; 8],
    t: u64,
    buf: [u8; BLOCK_BYTES],
    buflen: usize,
    last_node: bool,
}

impl Blake2s {
    fn new(node_offset: u64, node_depth: u8, last_node: bool) -> Self {
        let mut param = [0u8; 32];
        param[0] = OUT_BYTES as u8;
        param[2] = PARALLELISM as u8;
        param[3] = 2;
        param[8..14].copy_from_slice(&node_offset.to_le_bytes()[..6]);
        param[14] = node_depth;
        param[15] = OUT_BYTES as u8;

        let mut h = IV;
        for (word, chunk) in h.iter_mut().zip(param.as_chunks::<4>().0) {
            *word ^= u32::from_le_bytes(*chunk);
        }

        Self {
            h,
            t: 0,
            buf: [0; BLOCK_BYTES],
            buflen: 0,
            last_node,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        if input.is_empty() {
            return;
        }
        if self.buflen > 0 {
            let fill = BLOCK_BYTES - self.buflen;
            if input.len() > fill {
                self.buf[self.buflen..].copy_from_slice(&input[..fill]);
                self.t = self.t.wrapping_add(BLOCK_BYTES as u64);
                let block = self.buf;
                self.compress(&block, false);
                self.buflen = 0;
                input = &input[fill..];
            } else {
                self.buf[self.buflen..self.buflen + input.len()].copy_from_slice(input);
                self.buflen += input.len();
                return;
            }
        }
        while input.len() > BLOCK_BYTES {
            self.t = self.t.wrapping_add(BLOCK_BYTES as u64);
            self.compress(
                input[..BLOCK_BYTES].try_into().expect("block length"),
                false,
            );
            input = &input[BLOCK_BYTES..];
        }
        self.buf[..input.len()].copy_from_slice(input);
        self.buflen = input.len();
    }

    fn finalize(mut self) -> [u8; OUT_BYTES] {
        self.t = self.t.wrapping_add(self.buflen as u64);
        self.buf[self.buflen..].fill(0);
        let block = self.buf;
        self.compress(&block, true);

        let mut out = [0u8; OUT_BYTES];
        for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.h) {
            *chunk = word.to_le_bytes();
        }
        out
    }

    fn compress(&mut self, block: &[u8; BLOCK_BYTES], last_block: bool) {
        let mut m = [0u32; 16];
        for (word, chunk) in m.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*chunk);
        }

        let mut v = [0u32; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= self.t as u32;
        v[13] ^= (self.t >> 32) as u32;
        if last_block {
            v[14] = !v[14];
        }
        if last_block && self.last_node {
            v[15] = !v[15];
        }

        for s in SIGMA {
            g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }

        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
    }
}

/// Streaming BLAKE2sp hasher.
pub(crate) struct Hasher {
    leaves: [Blake2s; PARALLELISM],
    buffer: [u8; BUFFER_BYTES],
    buffer_len: usize,
}

impl Hasher {
    pub(crate) fn new() -> Self {
        Self {
            leaves: [
                Blake2s::new(0, 0, false),
                Blake2s::new(1, 0, false),
                Blake2s::new(2, 0, false),
                Blake2s::new(3, 0, false),
                Blake2s::new(4, 0, false),
                Blake2s::new(5, 0, false),
                Blake2s::new(6, 0, false),
                Blake2s::new(7, 0, true),
            ],
            buffer: [0; BUFFER_BYTES],
            buffer_len: 0,
        }
    }

    pub(crate) fn update(&mut self, mut input: &[u8]) {
        if input.is_empty() {
            return;
        }

        if self.buffer_len > 0 {
            let fill = BUFFER_BYTES - self.buffer_len;
            if input.len() >= fill {
                self.buffer[self.buffer_len..].copy_from_slice(&input[..fill]);
                let group = self.buffer;
                self.update_group(&group);
                self.buffer_len = 0;
                input = &input[fill..];
            } else {
                self.buffer[self.buffer_len..self.buffer_len + input.len()].copy_from_slice(input);
                self.buffer_len += input.len();
                return;
            }
        }

        let (chunks, tail) = input.as_chunks::<BUFFER_BYTES>();
        for group in chunks {
            self.update_group(group);
        }
        self.buffer[..tail.len()].copy_from_slice(tail);
        self.buffer_len = tail.len();
    }

    pub(crate) fn finalize(mut self) -> [u8; OUT_BYTES] {
        if self.buffer_len > 0 {
            let tail = &self.buffer[..self.buffer_len];
            for (leaf_index, leaf) in self.leaves.iter_mut().enumerate() {
                let start = leaf_index * BLOCK_BYTES;
                if tail.len() > start {
                    let end = (start + BLOCK_BYTES).min(tail.len());
                    leaf.update(&tail[start..end]);
                }
            }
        }

        let mut root = Blake2s::new(0, 1, true);
        for leaf in self.leaves {
            root.update(&leaf.finalize());
        }
        root.finalize()
    }

    fn update_group(&mut self, group: &[u8]) {
        #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64"))]
        {
            if accelerated::available() {
                self.update_group_vector(group);
                return;
            }
        }
        for (leaf, block) in self
            .leaves
            .iter_mut()
            .zip(group.as_chunks::<BLOCK_BYTES>().0)
        {
            leaf.update(block);
        }
    }

    /// Vector path for one 512-byte group.
    ///
    /// Leaves compress lazily: a 64-byte update only fills `buf`, and the
    /// compression happens when the next block arrives. Mirror that so `t`,
    /// `buf` and `buflen` stay identical to the scalar path; the kernel then
    /// runs over the previously buffered group.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64"))]
    fn update_group_vector(&mut self, group: &[u8]) {
        if self.leaves[0].buflen == BLOCK_BYTES {
            let mut previous = [0u8; BUFFER_BYTES];
            for (i, leaf) in self.leaves.iter().enumerate() {
                previous[i * BLOCK_BYTES..][..BLOCK_BYTES].copy_from_slice(&leaf.buf);
            }
            let t = self.leaves[0].t.wrapping_add(BLOCK_BYTES as u64);
            // SAFETY: `available` was checked, `previous` holds one full block
            // per leaf, and all leaves share the same `t`.
            unsafe { accelerated::compress_group(&mut self.leaves, &previous, t) };
            for leaf in &mut self.leaves {
                leaf.t = t;
            }
        }
        for (i, leaf) in self.leaves.iter_mut().enumerate() {
            leaf.buf
                .copy_from_slice(&group[i * BLOCK_BYTES..(i + 1) * BLOCK_BYTES]);
            leaf.buflen = BLOCK_BYTES;
        }
    }
}

/// AVX2 eight-lane kernel for one 512-byte group.
///
/// BLAKE2sp is a tree hash: the group's eight 64-byte blocks belong to eight
/// independent leaves, and every leaf runs the same compress over different
/// data. One YMM register holds one state word for all eight leaves, so a
/// single pass replaces eight scalar `Blake2s::compress` calls. Only the
/// per-group bookkeeping and the root stay scalar.
#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::{BLOCK_BYTES, BUFFER_BYTES, Blake2s, IV, PARALLELISM, SIGMA};
    use std::arch::x86_64::*;

    pub(super) fn available() -> bool {
        std::arch::is_x86_feature_detected!("avx2")
    }

    /// Rotate every 32-bit lane right by 16, as a byte shuffle inside each
    /// 128-bit half (`vpshufb` works per lane, so the mask repeats).
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ror16(x: __m256i) -> __m256i {
        let mask = _mm256_setr_epi8(
            2, 3, 0, 1, 6, 7, 4, 5, 10, 11, 8, 9, 14, 15, 12, 13, 2, 3, 0, 1, 6, 7, 4, 5, 10, 11,
            8, 9, 14, 15, 12, 13,
        );
        _mm256_shuffle_epi8(x, mask)
    }

    /// Rotate every 32-bit lane right by 8, same shape as [`ror16`].
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ror8(x: __m256i) -> __m256i {
        let mask = _mm256_setr_epi8(
            1, 2, 3, 0, 5, 6, 7, 4, 9, 10, 11, 8, 13, 14, 15, 12, 1, 2, 3, 0, 5, 6, 7, 4, 9, 10,
            11, 8, 13, 14, 15, 12,
        );
        _mm256_shuffle_epi8(x, mask)
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ror12(x: __m256i) -> __m256i {
        _mm256_or_si256(_mm256_srli_epi32(x, 12), _mm256_slli_epi32(x, 20))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ror7(x: __m256i) -> __m256i {
        _mm256_or_si256(_mm256_srli_epi32(x, 7), _mm256_slli_epi32(x, 25))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn g(
        v: &mut [__m256i; 16],
        a: usize,
        b: usize,
        c: usize,
        d: usize,
        x: __m256i,
        y: __m256i,
    ) {
        unsafe {
            v[a] = _mm256_add_epi32(_mm256_add_epi32(v[a], v[b]), x);
            v[d] = ror16(_mm256_xor_si256(v[d], v[a]));
            v[c] = _mm256_add_epi32(v[c], v[d]);
            v[b] = ror12(_mm256_xor_si256(v[b], v[c]));
            v[a] = _mm256_add_epi32(_mm256_add_epi32(v[a], v[b]), y);
            v[d] = ror8(_mm256_xor_si256(v[d], v[a]));
            v[c] = _mm256_add_epi32(v[c], v[d]);
            v[b] = ror7(_mm256_xor_si256(v[b], v[c]));
        }
    }

    /// Transpose eight rows of eight `u32` words into eight columns.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn transpose(rows: [__m256i; 8]) -> [__m256i; 8] {
        let t0 = _mm256_unpacklo_epi32(rows[0], rows[1]);
        let t1 = _mm256_unpackhi_epi32(rows[0], rows[1]);
        let t2 = _mm256_unpacklo_epi32(rows[2], rows[3]);
        let t3 = _mm256_unpackhi_epi32(rows[2], rows[3]);
        let t4 = _mm256_unpacklo_epi32(rows[4], rows[5]);
        let t5 = _mm256_unpackhi_epi32(rows[4], rows[5]);
        let t6 = _mm256_unpacklo_epi32(rows[6], rows[7]);
        let t7 = _mm256_unpackhi_epi32(rows[6], rows[7]);
        let s0 = _mm256_unpacklo_epi64(t0, t2);
        let s1 = _mm256_unpackhi_epi64(t0, t2);
        let s2 = _mm256_unpacklo_epi64(t1, t3);
        let s3 = _mm256_unpackhi_epi64(t1, t3);
        let s4 = _mm256_unpacklo_epi64(t4, t6);
        let s5 = _mm256_unpackhi_epi64(t4, t6);
        let s6 = _mm256_unpacklo_epi64(t5, t7);
        let s7 = _mm256_unpackhi_epi64(t5, t7);
        [
            _mm256_permute2x128_si256(s0, s4, 0x20),
            _mm256_permute2x128_si256(s1, s5, 0x20),
            _mm256_permute2x128_si256(s2, s6, 0x20),
            _mm256_permute2x128_si256(s3, s7, 0x20),
            _mm256_permute2x128_si256(s0, s4, 0x31),
            _mm256_permute2x128_si256(s1, s5, 0x31),
            _mm256_permute2x128_si256(s2, s6, 0x31),
            _mm256_permute2x128_si256(s3, s7, 0x31),
        ]
    }

    /// Compress one 512-byte group into eight leaves at once.
    ///
    /// # Safety
    /// The caller must have checked [`available`], and every leaf must be at
    /// the same offset (`t`) with a full block still to come.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn compress_group(
        leaves: &mut [Blake2s; PARALLELISM],
        group: &[u8; BUFFER_BYTES],
        t: u64,
    ) {
        let base = group.as_ptr();

        let rows_lo: [__m256i; 8] = std::array::from_fn(|i| unsafe {
            _mm256_loadu_si256(base.add(i * BLOCK_BYTES).cast())
        });
        let rows_hi: [__m256i; 8] = std::array::from_fn(|i| unsafe {
            _mm256_loadu_si256(base.add(i * BLOCK_BYTES + 32).cast())
        });
        let m_lo = unsafe { transpose(rows_lo) };
        let m_hi = unsafe { transpose(rows_hi) };

        let mut v = [_mm256_setzero_si256(); 16];
        for (j, word) in v[..8].iter_mut().enumerate() {
            *word = {
                _mm256_setr_epi32(
                    leaves[0].h[j] as i32,
                    leaves[1].h[j] as i32,
                    leaves[2].h[j] as i32,
                    leaves[3].h[j] as i32,
                    leaves[4].h[j] as i32,
                    leaves[5].h[j] as i32,
                    leaves[6].h[j] as i32,
                    leaves[7].h[j] as i32,
                )
            };
        }
        for (i, word) in v[8..].iter_mut().enumerate() {
            *word = _mm256_set1_epi32(IV[i] as i32);
        }
        v[12] = _mm256_xor_si256(v[12], _mm256_set1_epi32(t as u32 as i32));
        v[13] = _mm256_xor_si256(v[13], _mm256_set1_epi32((t >> 32) as u32 as i32));

        let word = |index: usize| {
            if index < 8 {
                m_lo[index]
            } else {
                m_hi[index - 8]
            }
        };
        for s in SIGMA {
            unsafe {
                g(&mut v, 0, 4, 8, 12, word(s[0]), word(s[1]));
                g(&mut v, 1, 5, 9, 13, word(s[2]), word(s[3]));
                g(&mut v, 2, 6, 10, 14, word(s[4]), word(s[5]));
                g(&mut v, 3, 7, 11, 15, word(s[6]), word(s[7]));
                g(&mut v, 0, 5, 10, 15, word(s[8]), word(s[9]));
                g(&mut v, 1, 6, 11, 12, word(s[10]), word(s[11]));
                g(&mut v, 2, 7, 8, 13, word(s[12]), word(s[13]));
                g(&mut v, 3, 4, 9, 14, word(s[14]), word(s[15]));
            }
        }

        for j in 0..8 {
            let delta = _mm256_xor_si256(v[j], v[j + 8]);
            let mut lanes = [0u32; 8];
            unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), delta) };
            for (leaf, lane) in leaves.iter_mut().zip(lanes) {
                leaf.h[j] ^= lane;
            }
        }
    }
}

/// NEON four-lane kernel: the aarch64 counterpart of [`avx2`].
///
/// A NEON register holds four 32-bit lanes, so one call covers four leaves and
/// `update_group` issues two calls per 512-byte group. NEON is part of the
/// aarch64 baseline, so no runtime detection is needed.
#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{BLOCK_BYTES, Blake2s, IV, SIGMA};
    use std::arch::aarch64::*;

    pub(super) fn available() -> bool {
        true
    }

    #[inline]
    unsafe fn ror16(x: uint32x4_t) -> uint32x4_t {
        unsafe { vreinterpretq_u32_u16(vrev32q_u16(vreinterpretq_u16_u32(x))) }
    }

    #[inline]
    unsafe fn ror8(x: uint32x4_t) -> uint32x4_t {
        unsafe { vorrq_u32(vshrq_n_u32(x, 8), vshlq_n_u32(x, 24)) }
    }

    #[inline]
    unsafe fn ror12(x: uint32x4_t) -> uint32x4_t {
        unsafe { vorrq_u32(vshrq_n_u32(x, 12), vshlq_n_u32(x, 20)) }
    }

    #[inline]
    unsafe fn ror7(x: uint32x4_t) -> uint32x4_t {
        unsafe { vorrq_u32(vshrq_n_u32(x, 7), vshlq_n_u32(x, 25)) }
    }

    #[inline]
    unsafe fn g(
        v: &mut [uint32x4_t; 16],
        a: usize,
        b: usize,
        c: usize,
        d: usize,
        x: uint32x4_t,
        y: uint32x4_t,
    ) {
        unsafe {
            v[a] = vaddq_u32(vaddq_u32(v[a], v[b]), x);
            v[d] = ror16(veorq_u32(v[d], v[a]));
            v[c] = vaddq_u32(v[c], v[d]);
            v[b] = ror12(veorq_u32(v[b], v[c]));
            v[a] = vaddq_u32(vaddq_u32(v[a], v[b]), y);
            v[d] = ror8(veorq_u32(v[d], v[a]));
            v[c] = vaddq_u32(v[c], v[d]);
            v[b] = ror7(veorq_u32(v[b], v[c]));
        }
    }

    /// Transpose four rows of four `u32` words into four columns.
    #[inline]
    unsafe fn transpose4(
        r0: uint32x4_t,
        r1: uint32x4_t,
        r2: uint32x4_t,
        r3: uint32x4_t,
    ) -> [uint32x4_t; 4] {
        unsafe {
            let t0 = vtrn1q_u32(r0, r1);
            let t1 = vtrn2q_u32(r0, r1);
            let t2 = vtrn1q_u32(r2, r3);
            let t3 = vtrn2q_u32(r2, r3);
            let pair = |lo: uint32x4_t, hi: uint32x4_t| {
                (
                    vreinterpretq_u32_u64(vtrn1q_u64(
                        vreinterpretq_u64_u32(lo),
                        vreinterpretq_u64_u32(hi),
                    )),
                    vreinterpretq_u32_u64(vtrn2q_u64(
                        vreinterpretq_u64_u32(lo),
                        vreinterpretq_u64_u32(hi),
                    )),
                )
            };
            let (c0, c2) = pair(t0, t2);
            let (c1, c3) = pair(t1, t3);
            [c0, c1, c2, c3]
        }
    }

    /// Compress one 64-byte block from each of four leaves.
    ///
    /// # Safety
    /// `leaves` must have exactly four entries, `group` exactly four blocks,
    /// and all leaves must be at offset `t` with a full block still to come.
    pub(super) unsafe fn compress4(leaves: &mut [Blake2s], group: &[u8], t: u64) {
        debug_assert_eq!(leaves.len(), 4);
        debug_assert_eq!(group.len(), 4 * BLOCK_BYTES);
        unsafe {
            let base = group.as_ptr();
            let mut m = [vdupq_n_u32(0); 16];
            for k in 0..4 {
                let words = k * 4;
                let offset = words * 4;
                let rows = [
                    vld1q_u32(base.add(offset).cast()),
                    vld1q_u32(base.add(BLOCK_BYTES + offset).cast()),
                    vld1q_u32(base.add(2 * BLOCK_BYTES + offset).cast()),
                    vld1q_u32(base.add(3 * BLOCK_BYTES + offset).cast()),
                ];
                m[words..words + 4]
                    .copy_from_slice(&transpose4(rows[0], rows[1], rows[2], rows[3]));
            }

            let mut v = [vdupq_n_u32(0); 16];
            for (j, word) in v[..8].iter_mut().enumerate() {
                *word = vld1q_u32(
                    [
                        leaves[0].h[j],
                        leaves[1].h[j],
                        leaves[2].h[j],
                        leaves[3].h[j],
                    ]
                    .as_ptr(),
                );
            }
            for (i, word) in v[8..].iter_mut().enumerate() {
                *word = vdupq_n_u32(IV[i]);
            }
            v[12] = veorq_u32(v[12], vdupq_n_u32(t as u32));
            v[13] = veorq_u32(v[13], vdupq_n_u32((t >> 32) as u32));

            for s in SIGMA {
                g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
                g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
                g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
                g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
                g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
                g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
                g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
                g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
            }

            for j in 0..8 {
                let delta = veorq_u32(v[j], v[j + 8]);
                let mut lanes = [0u32; 4];
                vst1q_u32(lanes.as_mut_ptr(), delta);
                for (leaf, lane) in leaves.iter_mut().zip(lanes) {
                    leaf.h[j] ^= lane;
                }
            }
        }
    }
    #[cfg(test)]
    mod synthetic {
        use super::*;
        use std::arch::aarch64::*;

        #[test]
        fn transpose4_columns() {
            let vals = [
                [0u32, 1, 2, 3],
                [4, 5, 6, 7],
                [8, 9, 10, 11],
                [12, 13, 14, 15],
            ];
            let rows = vals.map(|row| unsafe { vld1q_u32(row.as_ptr()) });
            let cols = unsafe { transpose4(rows[0], rows[1], rows[2], rows[3]) };
            for (j, col) in cols.iter().enumerate() {
                let mut out = [0u32; 4];
                unsafe { vst1q_u32(out.as_mut_ptr(), *col) };
                assert_eq!(
                    out,
                    [j as u32, j as u32 + 4, j as u32 + 8, j as u32 + 12],
                    "column {j}"
                );
            }
        }

        #[test]
        fn transpose_of_real_group_words() {
            let mut group = [0u8; 4 * super::BLOCK_BYTES];
            for (i, byte) in group.iter_mut().enumerate() {
                *byte = (i * 13 + 5) as u8;
            }
            let word = |block: usize, index: usize| {
                let start = block * super::BLOCK_BYTES + index * 4;
                u32::from_le_bytes(group[start..start + 4].try_into().unwrap())
            };
            for k in 0..4 {
                let offset = k * 16;
                let rows = [
                    unsafe { vld1q_u32(group[offset..].as_ptr().cast()) },
                    unsafe { vld1q_u32(group[super::BLOCK_BYTES + offset..].as_ptr().cast()) },
                    unsafe { vld1q_u32(group[2 * super::BLOCK_BYTES + offset..].as_ptr().cast()) },
                    unsafe { vld1q_u32(group[3 * super::BLOCK_BYTES + offset..].as_ptr().cast()) },
                ];
                let cols = unsafe { transpose4(rows[0], rows[1], rows[2], rows[3]) };
                for (j, col) in cols.iter().enumerate() {
                    let mut out = [0u32; 4];
                    unsafe { vst1q_u32(out.as_mut_ptr(), *col) };
                    let index = k * 4 + j;
                    let expected = [
                        word(0, index),
                        word(1, index),
                        word(2, index),
                        word(3, index),
                    ];
                    assert_eq!(out, expected, "k={k} j={j} index={index}");
                }
            }
        }

        #[test]
        fn rotations() {
            let mut out = [0u32; 4];
            let x = unsafe { vdupq_n_u32(0x1122_3344) };
            unsafe {
                vst1q_u32(out.as_mut_ptr(), ror16(x));
            }
            assert_eq!(out, [0x3344_1122; 4], "ror16");
            unsafe {
                vst1q_u32(out.as_mut_ptr(), ror8(x));
            }
            assert_eq!(out, [0x4411_2233; 4], "ror8");
            unsafe {
                vst1q_u32(out.as_mut_ptr(), ror12(x));
            }
            assert_eq!(
                out,
                [0x2233_4411 << 0 | 0x0; 4].map(|_| 0x1122_3344u32.rotate_right(12)),
                "ror12"
            );
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod avx2_tests {
    use super::avx2;
    use super::{BLOCK_BYTES, BUFFER_BYTES, Blake2s};

    #[test]
    fn kernel_matches_scalar_compress() {
        let mut group = [0u8; BUFFER_BYTES];
        for (i, byte) in group.iter_mut().enumerate() {
            *byte = (i * 11 + 1) as u8;
        }
        let mut scalar: [Blake2s; 8] = std::array::from_fn(|i| Blake2s::new(i as u64, 0, i == 7));
        for (i, leaf) in scalar.iter_mut().enumerate() {
            leaf.t = BLOCK_BYTES as u64;
            leaf.compress(
                group[i * BLOCK_BYTES..][..BLOCK_BYTES].try_into().unwrap(),
                false,
            );
        }
        let mut vector: [Blake2s; 8] = std::array::from_fn(|i| Blake2s::new(i as u64, 0, i == 7));
        for leaf in &mut vector {
            leaf.t = BLOCK_BYTES as u64;
        }
        if !avx2::available() {
            return;
        }
        unsafe { avx2::compress_group(&mut vector, &group, BLOCK_BYTES as u64) };
        for i in 0..8 {
            assert_eq!(vector[i].h, scalar[i].h, "leaf {i}");
        }
    }
}

/// SSE2 four-lane kernel: the fallback for x86 without AVX2, and the x86
/// (32-bit) kernel.
///
/// Like the NEON kernel it covers four leaves per call, so `update_group` issues two
/// calls per 512-byte group. SSE2 is baseline on x86_64 but not guaranteed on
/// 32-bit x86, so callers must check `available()` first.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod sse2 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    use super::{BLOCK_BYTES, Blake2s, IV, SIGMA};

    pub(super) fn available() -> bool {
        std::arch::is_x86_feature_detected!("sse2")
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn ror16(x: __m128i) -> __m128i {
        _mm_or_si128(_mm_srli_epi32(x, 16), _mm_slli_epi32(x, 16))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn ror8(x: __m128i) -> __m128i {
        _mm_or_si128(_mm_srli_epi32(x, 8), _mm_slli_epi32(x, 24))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn ror12(x: __m128i) -> __m128i {
        _mm_or_si128(_mm_srli_epi32(x, 12), _mm_slli_epi32(x, 20))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn ror7(x: __m128i) -> __m128i {
        _mm_or_si128(_mm_srli_epi32(x, 7), _mm_slli_epi32(x, 25))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn g(
        v: &mut [__m128i; 16],
        a: usize,
        b: usize,
        c: usize,
        d: usize,
        x: __m128i,
        y: __m128i,
    ) {
        unsafe {
            v[a] = _mm_add_epi32(_mm_add_epi32(v[a], v[b]), x);
            v[d] = ror16(_mm_xor_si128(v[d], v[a]));
            v[c] = _mm_add_epi32(v[c], v[d]);
            v[b] = ror12(_mm_xor_si128(v[b], v[c]));
            v[a] = _mm_add_epi32(_mm_add_epi32(v[a], v[b]), y);
            v[d] = ror8(_mm_xor_si128(v[d], v[a]));
            v[c] = _mm_add_epi32(v[c], v[d]);
            v[b] = ror7(_mm_xor_si128(v[b], v[c]));
        }
    }

    /// Transpose four rows of four `u32` words into four columns.
    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn transpose4(r0: __m128i, r1: __m128i, r2: __m128i, r3: __m128i) -> [__m128i; 4] {
        let t0 = _mm_unpacklo_epi32(r0, r1);
        let t1 = _mm_unpackhi_epi32(r0, r1);
        let t2 = _mm_unpacklo_epi32(r2, r3);
        let t3 = _mm_unpackhi_epi32(r2, r3);
        [
            _mm_unpacklo_epi64(t0, t2),
            _mm_unpackhi_epi64(t0, t2),
            _mm_unpacklo_epi64(t1, t3),
            _mm_unpackhi_epi64(t1, t3),
        ]
    }

    /// Compress one 64-byte block from each of four leaves.
    ///
    /// # Safety
    /// [`available`] must have returned true, `leaves` must have exactly four
    /// entries, `group` exactly four blocks, and all leaves must be at offset
    /// `t` with a full block still to come.
    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn compress4(leaves: &mut [Blake2s], group: &[u8], t: u64) {
        debug_assert_eq!(leaves.len(), 4);
        debug_assert_eq!(group.len(), 4 * BLOCK_BYTES);
        unsafe {
            let base = group.as_ptr();
            let mut m = [_mm_setzero_si128(); 16];
            for k in 0..4 {
                let words = k * 4;
                let offset = words * 4;
                let rows = [
                    _mm_loadu_si128(base.add(offset).cast()),
                    _mm_loadu_si128(base.add(BLOCK_BYTES + offset).cast()),
                    _mm_loadu_si128(base.add(2 * BLOCK_BYTES + offset).cast()),
                    _mm_loadu_si128(base.add(3 * BLOCK_BYTES + offset).cast()),
                ];
                m[words..words + 4]
                    .copy_from_slice(&transpose4(rows[0], rows[1], rows[2], rows[3]));
            }

            let mut v = [_mm_setzero_si128(); 16];
            for (j, word) in v[..8].iter_mut().enumerate() {
                *word = _mm_setr_epi32(
                    leaves[0].h[j] as i32,
                    leaves[1].h[j] as i32,
                    leaves[2].h[j] as i32,
                    leaves[3].h[j] as i32,
                );
            }
            for (i, word) in v[8..].iter_mut().enumerate() {
                *word = _mm_set1_epi32(IV[i] as i32);
            }
            v[12] = _mm_xor_si128(v[12], _mm_set1_epi32(t as u32 as i32));
            v[13] = _mm_xor_si128(v[13], _mm_set1_epi32((t >> 32) as u32 as i32));

            for s in SIGMA {
                g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
                g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
                g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
                g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
                g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
                g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
                g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
                g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
            }

            for j in 0..8 {
                let delta = _mm_xor_si128(v[j], v[j + 8]);
                let mut lanes = [0u32; 4];
                _mm_storeu_si128(lanes.as_mut_ptr().cast(), delta);
                for (leaf, lane) in leaves.iter_mut().zip(lanes) {
                    leaf.h[j] ^= lane;
                }
            }
        }
    }
}

/// Runtime dispatch between the architecture kernels and the scalar path.
#[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64"))]
mod accelerated {
    #[cfg(target_arch = "x86_64")]
    use super::avx2;
    #[cfg(target_arch = "aarch64")]
    use super::neon;
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    use super::sse2;
    use super::{BUFFER_BYTES, Blake2s, PARALLELISM};

    pub(super) fn available() -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            avx2::available() || sse2::available()
        }
        #[cfg(target_arch = "x86")]
        {
            sse2::available()
        }
        #[cfg(target_arch = "aarch64")]
        {
            neon::available()
        }
    }

    /// # Safety
    /// [`available`] returned true, `group` holds one full buffer and every
    /// leaf is at offset `t` with a full block still to come.
    pub(super) unsafe fn compress_group(
        leaves: &mut [Blake2s; PARALLELISM],
        group: &[u8; BUFFER_BYTES],
        t: u64,
    ) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            if avx2::available() {
                avx2::compress_group(leaves, group, t);
            } else {
                four_lane_with(sse2::compress4, leaves, group, t);
            }
        }
        #[cfg(target_arch = "x86")]
        unsafe {
            four_lane_with(sse2::compress4, leaves, group, t);
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            four_lane_with(neon::compress4, leaves, group, t);
        }
    }

    /// Run a four-lane kernel over both halves of one 512-byte group.
    ///
    /// # Safety
    /// The kernel's `available` check passed and `group` is one full buffer.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64"))]
    unsafe fn four_lane_with(
        kernel: unsafe fn(&mut [super::Blake2s], &[u8], u64),
        leaves: &mut [super::Blake2s; PARALLELISM],
        group: &[u8; BUFFER_BYTES],
        t: u64,
    ) {
        let half = 4 * super::BLOCK_BYTES;
        let (lo, hi) = leaves.split_at_mut(4);
        unsafe {
            kernel(lo, &group[..half], t);
            kernel(hi, &group[half..], t);
        }
    }
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "x86")))]
mod sse2_tests {
    use super::sse2;
    use super::{BLOCK_BYTES, Blake2s};

    #[test]
    fn kernel_matches_scalar_compress() {
        let mut group = [0u8; 4 * BLOCK_BYTES];
        for (i, byte) in group.iter_mut().enumerate() {
            *byte = (i * 17 + 9) as u8;
        }
        let mut scalar: [Blake2s; 4] = std::array::from_fn(|i| Blake2s::new(i as u64, 0, false));
        for (i, leaf) in scalar.iter_mut().enumerate() {
            leaf.t = BLOCK_BYTES as u64;
            leaf.compress(
                group[i * BLOCK_BYTES..][..BLOCK_BYTES].try_into().unwrap(),
                false,
            );
        }
        if !sse2::available() {
            return;
        }
        let mut vector: [Blake2s; 4] = std::array::from_fn(|i| Blake2s::new(i as u64, 0, false));
        for leaf in &mut vector {
            leaf.t = BLOCK_BYTES as u64;
        }
        unsafe { sse2::compress4(&mut vector, &group, BLOCK_BYTES as u64) };
        for i in 0..4 {
            assert_eq!(vector[i].h, scalar[i].h, "leaf {i}");
        }
    }
}

pub(crate) fn hash(input: &[u8]) -> [u8; OUT_BYTES] {
    #[cfg(feature = "parallel")]
    if let Some(digest) = hash_parallel(input) {
        return digest;
    }
    let mut hasher = Hasher::new();
    hasher.update(input);
    hasher.finalize()
}

/// Hash `input` on the pool when it is large enough to pay for the split.
///
/// The parallel arm hashes each leaf's blocks independently and folds the leaf
/// digests into the same root the serial [`Hasher`] produces. A build without
/// the `parallel` feature never reaches here: [`hash`] streams instead, so
/// there is no fallback arm to keep in sync.
#[cfg(feature = "parallel")]
fn hash_parallel(input: &[u8]) -> Option<[u8; OUT_BYTES]> {
    Some({
        if crate::parallel::in_batch_worker() {
            // Batch workers already parallelize across members; hash
            // sequentially there to avoid nested pool oversubscription.
            let mut hasher = Hasher::new();
            hasher.update(input);
            hasher.finalize()
        } else {
            use rayon::prelude::*;

            // Each leaf owns every 512-byte group's `leaf_index`-th block and
            // the matching slice of the final partial group, so the result is
            // identical to the streaming Hasher used by `hash`.
            let group_bytes = BLOCK_BYTES * PARALLELISM;
            let full_groups = input.len() / group_bytes;
            let full_end = full_groups * group_bytes;
            let leaf_digests: Vec<[u8; OUT_BYTES]> = (0..PARALLELISM)
                .into_par_iter()
                .map(|leaf_index| {
                    let mut leaf =
                        Blake2s::new(leaf_index as u64, 0, leaf_index == PARALLELISM - 1);
                    let start = leaf_index * BLOCK_BYTES;
                    if full_end > 0 {
                        for group in input[..full_end].chunks_exact(group_bytes) {
                            leaf.update(&group[start..start + BLOCK_BYTES]);
                        }
                    }
                    let tail_start = full_end + start;
                    if tail_start < input.len() {
                        let tail_end = (tail_start + BLOCK_BYTES).min(input.len());
                        leaf.update(&input[tail_start..tail_end]);
                    }
                    leaf.finalize()
                })
                .collect();

            let mut root = Blake2s::new(0, 1, true);
            for digest in leaf_digests {
                root.update(&digest);
            }
            root.finalize()
        }
    })
}

fn g(v: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, x: u32, y: u32) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(12);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(8);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(7);
}

#[cfg(test)]
mod tests {
    use super::{Hasher, hash};

    #[test]
    fn matches_public_blake2sp_vectors() {
        assert_eq!(
            hex(&hash(b"")),
            "dd0e891776933f43c7d032b08a917e25741f8aa9a12c12e1cac8801500f2ca4f"
        );
        assert_eq!(
            hex(&hash(b"abc")),
            "70f75b58f1fecab821db43c88ad84edde5a52600616cd22517b7bb14d440a7d5"
        );
    }

    #[test]
    fn streaming_hasher_matches_one_shot_hash() {
        let input: Vec<u8> = (0..4097).map(|i| (i % 251) as u8).collect();
        let mut hasher = Hasher::new();
        for chunk in input.chunks(37) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finalize(), hash(&input));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_leaf_hash_matches_streaming_hasher() {
        let mut state = 0x9E3779B97F4A7C15u64;
        let mut data = vec![0u8; 5000];
        for byte in data.iter_mut() {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            *byte = (state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8;
        }
        for len in [
            0usize, 1, 63, 64, 65, 127, 128, 129, 511, 512, 513, 4096, 4097, 4999, 5000,
        ] {
            let mut hasher = Hasher::new();
            hasher.update(&data[..len]);
            assert_eq!(
                hash(&data[..len]),
                hasher.finalize(),
                "parallel leaves diverged at len {len}"
            );
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn neon_kernel_matches_scalar_compress() {
        let mut group = [0u8; super::BUFFER_BYTES];
        for (i, byte) in group.iter_mut().enumerate() {
            *byte = (i * 7 + 3) as u8;
        }
        let mut scalar = [
            super::Blake2s::new(0, 0, false),
            super::Blake2s::new(1, 0, false),
            super::Blake2s::new(2, 0, false),
            super::Blake2s::new(3, 0, false),
        ];
        for (i, leaf) in scalar.iter_mut().enumerate() {
            leaf.t = super::BLOCK_BYTES as u64;
            leaf.compress(
                group[i * super::BLOCK_BYTES..][..super::BLOCK_BYTES]
                    .try_into()
                    .unwrap(),
                false,
            );
        }
        let mut vector = [
            super::Blake2s::new(0, 0, false),
            super::Blake2s::new(1, 0, false),
            super::Blake2s::new(2, 0, false),
            super::Blake2s::new(3, 0, false),
        ];
        unsafe {
            super::neon::compress4(
                &mut vector,
                &group[..4 * super::BLOCK_BYTES],
                super::BLOCK_BYTES as u64,
            )
        };
        for i in 0..4 {
            assert_eq!(vector[i].h, scalar[i].h, "leaf {i}");
        }
    }

    fn hex(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }
}
