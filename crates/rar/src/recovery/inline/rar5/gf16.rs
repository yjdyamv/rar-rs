//! GF(2^16) field, Cauchy encoder matrix and the parity encoder.
//!
//! Ported from the `rars` project (Apache-2.0, upstream `c08a17b`);
//! the linear-system solver here is shared with the repair side.

use super::shared_gf16;
use super::{Error, FIELD_MASK, FIELD_SIZE, PRIMITIVE_POLYNOMIAL, Result, ZERO_LOG_SENTINEL};
pub(super) fn invert_linear_system_matrix(gf: &Gf16, matrix: &[Vec<u16>]) -> Result<Vec<Vec<u16>>> {
    let n = matrix.len();
    if matrix.len() != n || matrix.iter().any(|row| row.len() != n) {
        return Err(Error::BadRecoveryChunk);
    }
    let mut matrix = matrix.to_vec();
    let mut inverse = vec![vec![0u16; n]; n];
    for (row, inverse_row) in inverse.iter_mut().enumerate() {
        inverse_row[row] = 1;
    }

    for col in 0..n {
        let pivot = (col..n)
            .find(|&row| matrix[row][col] != 0)
            .ok_or(Error::SingularElement)?;
        matrix.swap(col, pivot);
        inverse.swap(col, pivot);
        let inv = gf.inv(matrix[col][col])?;
        for value in &mut matrix[col] {
            *value = gf.mul(*value, inv);
        }
        for value in &mut inverse[col] {
            *value = gf.mul(*value, inv);
        }

        let pivot_matrix_row = matrix[col].clone();
        let pivot_inverse_row = inverse[col].clone();
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = matrix[row][col];
            if factor == 0 {
                continue;
            }
            for (value, pivot) in matrix[row]
                .iter_mut()
                .zip(pivot_matrix_row.iter().copied())
                .skip(col)
            {
                *value ^= gf.mul(factor, pivot);
            }
            for (value, pivot) in inverse[row]
                .iter_mut()
                .zip(pivot_inverse_row.iter().copied())
            {
                *value ^= gf.mul(factor, pivot);
            }
        }
    }
    Ok(inverse)
}

pub(super) fn apply_inverse_matrix(
    gf: &Gf16,
    inverse: &[Vec<u16>],
    rhs: &[u16],
) -> Result<Vec<u16>> {
    if inverse.len() != rhs.len() || inverse.iter().any(|row| row.len() != rhs.len()) {
        return Err(Error::BadRecoveryChunk);
    }
    Ok(inverse
        .iter()
        .map(|row| {
            row.iter()
                .zip(rhs)
                .fold(0u16, |sum, (&coefficient, &value)| {
                    sum ^ gf.mul(coefficient, value)
                })
        })
        .collect())
}

pub(super) fn read_u32(input: &[u8], offset: usize) -> Result<u32> {
    input
        .get(offset..offset + 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(Error::BadRecoveryChunk)
}

pub(super) fn read_u64(input: &[u8], offset: usize) -> Result<u64> {
    input
        .get(offset..offset + 8)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or(Error::BadRecoveryChunk)
}

#[derive(Debug, Clone)]

pub struct Gf16 {
    exp: Box<[u16]>,
    log: Box<[u32]>,
}

impl Gf16 {
    pub fn new() -> Self {
        let mut exp = vec![0u16; FIELD_SIZE * 4 + 1];
        let mut log = vec![0u32; FIELD_SIZE + 1];
        let mut value = 1u32;
        for power in 0..FIELD_SIZE {
            log[value as usize] = power as u32;
            exp[power] = value as u16;
            exp[power + FIELD_SIZE] = value as u16;
            value <<= 1;
            if value > FIELD_MASK {
                value ^= PRIMITIVE_POLYNOMIAL;
            }
        }
        log[0] = ZERO_LOG_SENTINEL;
        Self {
            exp: exp.into_boxed_slice(),
            log: log.into_boxed_slice(),
        }
    }

    pub fn mul(&self, left: u16, right: u16) -> u16 {
        if left == 0 || right == 0 {
            return 0;
        }
        let index = self.log[left as usize] + self.log[right as usize];
        self.exp[index as usize]
    }

    pub fn inv(&self, value: u16) -> Result<u16> {
        if value == 0 {
            return Err(Error::SingularElement);
        }
        let index = FIELD_SIZE as u32 - self.log[value as usize];
        Ok(self.exp[index as usize])
    }
    /// Only `crates/rar/src/archive/tests.rs` divides (it re-inverts the Cauchy
    /// matrix to check the encoder's cached inverses); the encoder multiplies.
    #[allow(dead_code)]
    pub fn div(&self, numerator: u16, denominator: u16) -> Result<u16> {
        Ok(self.mul(numerator, self.inv(denominator)?))
    }
}

impl Default for Gf16 {
    fn default() -> Self {
        Self::new()
    }
}

/// The largest encoder matrix (in cells) the recovery paths materialize.
/// WinRAR's own writer caps data shards at 200, so legitimate plans stay
/// far below this; the cap keeps a crafted `{RB}` chunk header from forcing
/// a multi-GiB allocation.
const MAX_ENCODER_MATRIX_CELLS: usize = 1 << 20;

pub fn make_encoder_matrix(data_shards: usize, recovery_shards: usize) -> Result<Vec<Vec<u16>>> {
    if data_shards == 0 || recovery_shards == 0 || data_shards + recovery_shards > FIELD_SIZE {
        return Err(Error::TooManyShards);
    }
    if data_shards.saturating_mul(recovery_shards) > MAX_ENCODER_MATRIX_CELLS {
        return Err(Error::TooManyShards);
    }
    let gf = shared_gf16();
    let mut matrix = vec![vec![0u16; data_shards]; recovery_shards];
    for (i, row) in matrix.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            let denominator = ((i + data_shards) ^ j) as u16;
            *cell = gf.inv(denominator)?;
        }
    }
    Ok(matrix)
}

/// Accumulate one recovery row over every data shard.
///
/// This is the single copy of the parity math: both arms of `parity_rows`
/// below call it, and only the driver differs. Any change to the row bytes
/// belongs here.
fn parity_row(row: &[u16], data: &[&[u8]], gf: &Gf16, width: usize) -> Vec<u8> {
    let mut shard = vec![0u8; width];
    for word_offset in (0..width).step_by(2) {
        let mut symbol = 0u16;
        for (data_index, shard_data) in data.iter().enumerate() {
            let data_symbol =
                u16::from_le_bytes([shard_data[word_offset], shard_data[word_offset + 1]]);
            symbol ^= gf.mul(row[data_index], data_symbol);
        }
        shard[word_offset..word_offset + 2].copy_from_slice(&symbol.to_le_bytes());
    }
    shard
}

/// Encode the parity rows for `data`.
///
/// Rows are independent, so the pool arm below spreads the same
/// `parity_row` calls across threads; a build without the `parallel` feature
/// runs them in order. Both arms produce the same bytes and report the same
/// total progress.
fn parity_rows(
    data: &[&[u8]],
    matrix: &[Vec<u16>],
    gf: &Gf16,
    progress: &mut impl FnMut(u64),
) -> Result<Vec<Vec<u8>>> {
    let Some(first) = data.first() else {
        return Err(Error::TooManyShards);
    };
    let width = first.len();
    #[cfg(feature = "parallel")]
    let parity: Vec<Vec<u8>> = {
        use rayon::prelude::*;
        let parity: Vec<Vec<u8>> = matrix
            .par_iter()
            .map(|row| parity_row(row, data, gf, width))
            .collect();
        progress((parity.len() * width) as u64);
        parity
    };
    #[cfg(not(feature = "parallel"))]
    let parity: Vec<Vec<u8>> = {
        let parity: Vec<Vec<u8>> = matrix
            .iter()
            .map(|row| parity_row(row, data, gf, width))
            .collect();
        for done in 1..=matrix.len() {
            progress((done * width) as u64);
        }
        parity
    };
    Ok(parity)
}

pub fn encode_parity_shards(data: &[&[u8]], recovery_shards: usize) -> Result<Vec<Vec<u8>>> {
    encode_parity_shards_with_progress(data, recovery_shards, |_| {})
}

pub(super) fn encode_parity_shards_with_progress(
    data: &[&[u8]],
    recovery_shards: usize,
    mut progress: impl FnMut(u64),
) -> Result<Vec<Vec<u8>>> {
    let Some(first) = data.first() else {
        return Err(Error::TooManyShards);
    };
    if !first.len().is_multiple_of(2) {
        return Err(Error::OddShardSize);
    }
    if data.iter().any(|shard| shard.len() != first.len()) {
        return Err(Error::ShardSizeMismatch);
    }

    let matrix = make_encoder_matrix(data.len(), recovery_shards)?;
    let gf = shared_gf16();
    parity_rows(data, &matrix, gf, &mut progress)
}
