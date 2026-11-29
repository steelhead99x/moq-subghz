//! Systematic Reed-Solomon erasure code (Cauchy matrix) over GF(256).
//!
//! `k` source symbols, `r` repair symbols, any `k` of the `k + r` rebuild the source (MDS), `k + r <= 256`.
//! Repair `i` is the sum over `j` of `1 / ((k + i) ^ j) * source_j` (Cauchy: every square submatrix is invertible).
//! Why this and not a fountain code (RaptorQ): blocks here are small (a few to a few dozen symbols), where an MDS code
//! has zero reception overhead and decodes by one small Gaussian elimination (at most `r` unknowns, so O(r^3) bytes
//! plus O(r * k * symbol) multiply-adds: a few thousand table lookups per kilobyte, well under a few milliseconds
//! on a 240 MHz ESP32-S3), with no precode, no rank failure and about 100 lines instead of a few thousand.
use crate::gf;
use alloc::vec;
use alloc::vec::Vec;

pub const MAX_SYMBOLS: usize = 256;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum RsError {
    /// `k == 0` or `k + r > 256`.
    Geometry,
    /// Symbols of different lengths.
    Length,
    /// Fewer than `k` symbols present.
    NotEnough,
}

#[inline]
fn coef(k: usize, i: usize, j: usize) -> u8 {
    gf::inv(((k + i) ^ j) as u8)
}

fn check(k: usize, r: usize) -> Result<(), RsError> {
    if k == 0 || k + r > MAX_SYMBOLS {
        Err(RsError::Geometry)
    } else {
        Ok(())
    }
}

/// Repair symbol `i` (0-based) for the `k = src.len()` source symbols.
pub fn repair_symbol(src: &[&[u8]], r: usize, i: usize) -> Result<Vec<u8>, RsError> {
    let k = src.len();
    check(k, r)?;
    if i >= r || src.iter().any(|s| s.len() != src[0].len()) {
        return Err(RsError::Length);
    }
    let mut out = vec![0u8; src[0].len()];
    for (j, s) in src.iter().enumerate() {
        gf::mul_acc(&mut out, s, coef(k, i, j));
    }
    Ok(out)
}

/// All `r` repair symbols.
pub fn encode(src: &[&[u8]], r: usize) -> Result<Vec<Vec<u8>>, RsError> {
    (0..r).map(|i| repair_symbol(src, r, i)).collect()
}

/// Fill the missing source symbols. `syms` has `k + r` entries (source first, then repair); `None` is an erased symbol.
/// On success entries `0..k` are all `Some`. Returns how many source symbols were rebuilt.
pub fn decode(k: usize, r: usize, syms: &mut [Option<Vec<u8>>]) -> Result<usize, RsError> {
    check(k, r)?;
    if syms.len() != k + r {
        return Err(RsError::Geometry);
    }
    let len = match syms.iter().flatten().next() {
        Some(s) => s.len(),
        None => return Err(RsError::NotEnough),
    };
    if syms.iter().flatten().any(|s| s.len() != len) {
        return Err(RsError::Length);
    }
    let missing: Vec<usize> = (0..k).filter(|&j| syms[j].is_none()).collect();
    let n = missing.len();
    if n == 0 {
        return Ok(0);
    }
    let rows: Vec<usize> = (0..r).filter(|&i| syms[k + i].is_some()).take(n).collect();
    if rows.len() < n {
        return Err(RsError::NotEnough);
    }
    // rhs_i = repair_i minus the known sources' contribution; unknowns are the missing sources.
    let mut rhs: Vec<Vec<u8>> = Vec::with_capacity(n);
    for &i in &rows {
        let mut v = syms[k + i].clone().unwrap_or_default();
        for (j, sym) in syms.iter().enumerate().take(k) {
            if let Some(s) = sym {
                gf::mul_acc(&mut v, s, coef(k, i, j));
            }
        }
        rhs.push(v);
    }
    // Solve A x = rhs with A[a][b] = coef(k, rows[a], missing[b]) by Gauss-Jordan, applying the row ops to the symbols.
    let mut a: Vec<Vec<u8>> = rows
        .iter()
        .map(|&i| missing.iter().map(|&j| coef(k, i, j)).collect())
        .collect();
    for col in 0..n {
        let piv = (col..n)
            .find(|&row| a[row][col] != 0)
            .ok_or(RsError::NotEnough)?;
        a.swap(col, piv);
        rhs.swap(col, piv);
        let ip = gf::inv(a[col][col]);
        for x in a[col].iter_mut() {
            *x = gf::mul(*x, ip);
        }
        gf::scale(&mut rhs[col], ip);
        for row in 0..n {
            if row != col && a[row][col] != 0 {
                let f = a[row][col];
                let (arow, prow) = if row < col {
                    let (lo, hi) = a.split_at_mut(col);
                    (&mut lo[row], &hi[0])
                } else {
                    let (lo, hi) = a.split_at_mut(row);
                    (&mut hi[0], &lo[col])
                };
                for (x, p) in arow.iter_mut().zip(prow.iter()) {
                    *x ^= gf::mul(*p, f);
                }
                let (rr, pr) = if row < col {
                    let (lo, hi) = rhs.split_at_mut(col);
                    (&mut lo[row], &hi[0])
                } else {
                    let (lo, hi) = rhs.split_at_mut(row);
                    (&mut hi[0], &lo[col])
                };
                gf::mul_acc(rr, pr, f);
            }
        }
    }
    for (b, &j) in missing.iter().enumerate() {
        syms[j] = Some(core::mem::take(&mut rhs[b]));
    }
    Ok(n)
}
