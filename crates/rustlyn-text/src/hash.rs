//! Telling two byte strings apart by a number.

/// A 64-bit hash of a byte string.
///
/// This decides whether work is repeated, and whether what was kept of it is
/// still whole, so it wants to be fast over megabytes and to not collide by
/// accident. It is not
/// a cryptographic hash and nothing here defends against a file crafted to
/// collide with another.
///
/// The shape is the usual multiply-and-fold: eat eight bytes at a time into a
/// 128-bit product, fold the halves together, and finish the tail. Sixty-four
/// bits gives a one-in-2^32 collision chance at four billion distinct files,
/// which is several orders of magnitude past any project this will open.
#[must_use]
pub fn hash(bytes: &[u8]) -> u64 {
    const SEED: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xFF51_AFD7_ED55_8CCD;
    const K2: u64 = 0xC4CE_B9FE_1A85_EC53;

    #[inline]
    fn mix(a: u64, b: u64) -> u64 {
        let product = u128::from(a) * u128::from(b);
        (product as u64) ^ ((product >> 64) as u64)
    }

    let mut acc = SEED ^ (bytes.len() as u64).wrapping_mul(K1);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().expect("chunks_exact(8) yields 8 bytes"));
        acc = mix(acc ^ word, K2);
    }

    // The tail is padded rather than looped over byte by byte: the length is
    // already in the accumulator, so padding cannot make two different tails
    // hash alike.
    let tail = chunks.remainder();
    if !tail.is_empty() {
        let mut word = [0u8; 8];
        word[..tail.len()].copy_from_slice(tail);
        acc = mix(acc ^ u64::from_le_bytes(word), K1);
    }

    acc = mix(acc, K2);
    acc ^ (acc >> 29)
}
