use crate::pipeline::N_FEATURES;
use sha2::{Digest, Sha256};

/// Domain separation prefix. A parameter change bumps this.
pub const PROTOCOL: &[u8] = b"poscan-v1";

/// Tightens the identity bucket widths to roughly 1e-6 per dimension, filling
/// the work value with full entropy.
pub const EPS_SCALE: f64 = 1e-5;

/// Per dimension bucket widths, before `EPS_SCALE`.
pub const QUANT_STEP: [f64; N_FEATURES] = [
    0.03, 0.03, 0.08,
    0.10, 0.10, 0.10, 0.10, 0.10, 0.10,
    0.10, 0.10, 0.10, 0.10, 0.10, 0.10,
    0.12, 0.12, 0.12, 0.12, 0.12, 0.12, 0.12, 0.12,
];

/// A 256 bit nonce as little endian limbs, matching the wire encoding.
pub type Nonce = [u64; 4];

/// Little endian bytes, the form the seed preimage takes.
#[inline(always)]
pub fn nonce_bytes(n: &Nonce) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, limb) in n.iter().enumerate() {
        out[8 * i..8 * i + 8].copy_from_slice(&limb.to_le_bytes());
    }
    out
}

/// Add a small offset, wrapping at 2^256. Each lane derives its own nonce this
/// way from one broadcast base.
#[inline(always)]
pub fn nonce_add(n: &Nonce, delta: u64) -> Nonce {
    let mut out = *n;
    let mut carry = delta;
    for limb in out.iter_mut() {
        let (v, o) = limb.overflowing_add(carry);
        *limb = v;
        carry = o as u64;
        if carry == 0 {
            break;
        }
    }
    out
}

/// Derive the generator seed from the full digest, never a truncation. A capped
/// seed domain is an enumerable one.
pub fn derive_seed(pre_hash: &[u8; 32], nonce: &Nonce) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(PROTOCOL);
    hasher.update([0u8]);
    hasher.update(pre_hash);
    hasher.update(nonce_bytes(nonce));
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&hasher.finalize());
    seed
}

/// Fine quantize the raw features into the integer bucket vector.
#[inline(always)]
pub fn quantize(features: &[f64; N_FEATURES]) -> [i64; N_FEATURES] {
    let mut buckets = [0i64; N_FEATURES];
    for i in 0..N_FEATURES {
        buckets[i] = crate::intrinsics::round(features[i] / (QUANT_STEP[i] * EPS_SCALE)) as i64;
    }
    buckets
}

/// Hash the bucket vector into the work value. The pre hash goes in directly as
/// well as through the seed, so a scanned seed table never outlives one block.
pub fn hash_buckets(buckets: &[i64; N_FEATURES], pre_hash: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(PROTOCOL);
    hasher.update([0u8]);
    hasher.update(pre_hash);
    for &bucket in buckets {
        hasher.update(bucket.to_le_bytes());
    }
    let mut work = [0u8; 32];
    work.copy_from_slice(&hasher.finalize());
    work
}

/// Does this work value clear the target?
///
/// The chain asks whether `work * difficulty` overflows 256 bits. That is the
/// same question as `work <= U256::MAX / difficulty`, and the host precomputes
/// that quotient once per task, which turns the per nonce test into a big
/// endian byte comparison.
#[inline(always)]
pub fn meets(work: &[u8; 32], threshold: &[u8; 32]) -> bool {
    for i in 0..32 {
        if work[i] != threshold[i] {
            return work[i] < threshold[i];
        }
    }
    true
}

/// One bounded neighbor: the dimension nearest a rounding boundary.
/// Only try within 0.10 bucket widths. No consensus changes.
pub fn nearest_neighbor(features: &[f64; N_FEATURES], buckets: &[i64; N_FEATURES]) -> Option<[i64; N_FEATURES]> {
    let mut best = 0.10;
    let mut choice = None;
    for i in 0..N_FEATURES {
        let residual = features[i] / (QUANT_STEP[i] * EPS_SCALE) - buckets[i] as f64;
        let distance = (0.5 - residual.abs()).abs();
        if distance < best {
            best = distance;
            choice = Some((i, if residual < 0.0 { -1 } else { 1 }));
        }
    }
    let (i, delta) = choice?;
    let mut out = *buckets;
    out[i] = out[i].checked_add(delta)?;
    Some(out)
}

#[cfg(test)]
mod neighbor_tests {
    use super::*;
    #[test]
    fn nearest_boundary_only() {
        let mut f = [0.0; N_FEATURES];
        assert!(nearest_neighbor(&f, &quantize(&f)).is_none());
        f[3] = 10.49 * QUANT_STEP[3] * EPS_SCALE;
        f[5] = 20.45 * QUANT_STEP[5] * EPS_SCALE;
        let b = quantize(&f);
        let n = nearest_neighbor(&f, &b).unwrap();
        assert_eq!(n[3], b[3] + 1);
        assert_eq!(n[5], b[5]);
        f[3] = -10.49 * QUANT_STEP[3] * EPS_SCALE;
        let b = quantize(&f);
        assert_eq!(nearest_neighbor(&f, &b).unwrap()[3], b[3] - 1);
    }
}

/// At most three alternatives: the two nearest eligible single flips and their pair.
/// Bounded work, no allocation, deterministic tie order.
pub fn recovery_neighbors(features: &[f64; N_FEATURES], buckets: &[i64; N_FEATURES]) -> [Option<[i64; N_FEATURES]>; 3] {
    let mut best = [0.10f64; 2];
    let mut choices: [Option<(usize, i64)>; 2] = [None, None];
    for i in 0..N_FEATURES {
        let r = features[i] / (QUANT_STEP[i] * EPS_SCALE) - buckets[i] as f64;
        let d = (0.5 - r.abs()).abs();
        let c = Some((i, if r < 0.0 { -1 } else { 1 }));
        if d < best[0] { best[1] = best[0]; choices[1] = choices[0]; best[0] = d; choices[0] = c; }
        else if d < best[1] { best[1] = d; choices[1] = c; }
    }
    let mut out = [None; 3];
    for k in 0..2 {
        if let Some((i, delta)) = choices[k] {
            if let Some(v) = buckets[i].checked_add(delta) { let mut b = *buckets; b[i] = v; out[k] = Some(b); }
        }
    }
    if let (Some(mut a), Some(b), Some((j, _))) = (out[0], out[1], choices[1]) { a[j] = b[j]; out[2] = Some(a); }
    out
}
#[cfg(test)]
#[test]
fn recovery_pair() {
    let mut f = [0.0; N_FEATURES];
    f[3] = 10.49 * QUANT_STEP[3] * EPS_SCALE;
    f[5] = -20.48 * QUANT_STEP[5] * EPS_SCALE;
    let b = quantize(&f);
    let n = recovery_neighbors(&f, &b);
    assert_eq!(n[0].unwrap()[3], b[3]+1);
    assert_eq!(n[1].unwrap()[5], b[5]-1);
    assert_eq!(n[2].unwrap()[3], b[3]+1);
    assert_eq!(n[2].unwrap()[5], b[5]-1);
    assert!(recovery_neighbors(&[0.0; N_FEATURES], &[0; N_FEATURES]).iter().all(Option::is_none));
}

/// Rank up to three boundary dimensions; visit single, pair and triple flips.
/// Stream alternatives instead of retaining seven full bucket vectors.
#[inline(always)]
pub fn recover_work(features: &[f64; N_FEATURES], buckets: &[i64; N_FEATURES], pre_hash: &[u8; 32], threshold: &[u8; 32]) -> Option<[u8; 32]> {
    let mut distances = [0.10f64; 3];
    let mut indices = [0usize; 3];
    let mut deltas = [0i64; 3];
    let mut eligible = 0usize;
    for i in 0..N_FEATURES {
        let r = features[i] / (QUANT_STEP[i] * EPS_SCALE) - buckets[i] as f64;
        let d = (0.5 - r.abs()).abs();
        let delta = if r < 0.0 { -1 } else { 1 };
        if !r.is_finite() || r.abs() > 0.500000001 || buckets[i].checked_add(delta).is_none() { continue; }
        for j in 0..3 {
            if d < distances[j] {
                for k in (j+1..3).rev() { distances[k] = distances[k-1]; indices[k] = indices[k-1]; deltas[k] = deltas[k-1]; }
                distances[j] = d; indices[j] = i; deltas[j] = delta;
                eligible = (eligible+1).min(3); break;
            }
        }
    }
    for mask in [1usize, 2, 4, 3, 5, 6, 7] {
        if mask >= (1usize << eligible) { continue; }
        let mut b = *buckets;
        for j in 0..eligible { if mask & (1 << j) != 0 { b[indices[j]] += deltas[j]; } }
        let w = hash_buckets(&b, pre_hash);
        if meets(&w, threshold) { return Some(w); }
    }
    None
}

#[cfg(test)]
#[test]
fn recovery_stream_boundary_and_target() {
    let mut f = [0.0; N_FEATURES];
    let pre = [7u8; 32];
    assert!(recover_work(&f, &quantize(&f), &pre, &[255; 32]).is_none());
    f[3] = 10.49 * QUANT_STEP[3] * EPS_SCALE;
    let b = quantize(&f);
    let mut expected = b; expected[3] += 1;
    assert_eq!(recover_work(&f, &b, &pre, &[255; 32]), Some(hash_buckets(&expected, &pre)));
    assert!(recover_work(&f, &b, &pre, &[0; 32]).is_none());
}
