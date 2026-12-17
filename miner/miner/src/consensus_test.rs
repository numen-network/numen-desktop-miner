//! Offline comparison against the pinned node PoScan implementation.
use anyhow::{ensure, Context, Result};
use codec::Encode;
use primitive_types::{H256, U256};

pub fn vector(i: u32) -> ([u8;32], [u64;4]) {
    use sha2::{Digest, Sha256};
    let pre: [u8;32] = Sha256::digest(i.to_le_bytes()).into();
    let bytes = Sha256::digest(pre);
    let nonce = core::array::from_fn(|k| u64::from_le_bytes(bytes[k*8..k*8+8].try_into().unwrap()));
    (pre, nonce)
}

pub fn check(pre: [u8;32], nonce: [u64;4], work: [u8;32]) -> Result<bool> {
    let pre = H256(pre);
    let nonce = U256(nonce);
    let expected = poscan::Compute { pre_hash: pre, nonce }.work().context("reference scan failed")?;
    let seal = poscan::Seal { nonce, work: H256(work) }.encode();
    let valid = poscan::verify_seal(pre, &seal, U256::one()).context("seal decoding failed")?;
    ensure!(valid == (expected.0 == work), "reference verification disagreement");
    let good = poscan::Seal { nonce, work: expected }.encode();
    ensure!(poscan::verify_seal(pre, &good, U256::one())?, "reference seal rejected");
    for difficulty in [2u64, 17, 371641897, 1000000000] {
        let d = U256::from(difficulty);
        let target = (U256::MAX / d).to_big_endian();
        let meets = numen_kernel::meets(&expected.0, &target);
        ensure!(poscan::verify_seal(pre, &good, d)? == meets, "difficulty parity failed");
    }
    let mut bad = good.clone();
    bad[32] ^= 1;
    ensure!(!poscan::verify_seal(pre, &bad, U256::one())?, "tampered work accepted");
    let mut trailing = good.clone(); trailing.push(0);
    ensure!(poscan::verify_seal(pre, &trailing, U256::one()).is_err(), "trailing bytes accepted");
    if expected.0 != work { eprintln!("MISMATCH nonce={nonce:x} expected={expected:?} actual={}", hex::encode(work)); }
    Ok(valid)
}

pub fn cpu(count: u32) -> Result<()> {
    let mut scanner = numen_kernel::host::Scanner::new();
    let mut matched = 0;
    for i in 0..count {
        let (pre, nonce) = vector(i);
        let work = scanner.work(&pre, &nonce).context("CPU returned no work")?;
        if check(pre, nonce, work)? { matched += 1; }
    }
    println!("CPU exact node matches: {matched}/{count}");
    ensure!(matched == count, "CPU consensus parity failed");
    Ok(())
}
