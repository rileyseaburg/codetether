//! RSASSA-PKCS1-v1_5 verification for RS256. Public-key operations only: this
//! arithmetic must not be reused for private exponents or secret RSA inputs.
use super::jwt::{Error, RsaPublicKey};
use std::cmp::Ordering;

pub(super) fn verify(key: &RsaPublicKey, message: &[u8], signature: &[u8]) -> Result<(), Error> {
    let modulus = key.modulus();
    if signature.len() != modulus.len() || message.len() > 65536 {
        return Err(Error::Signature);
    }
    let n = words(modulus);
    let mut base = words(signature);
    if compare(&base, &n) != Ordering::Less {
        return Err(Error::Signature);
    }
    let mut exponent = key
        .exponent()
        .iter()
        .fold(0u64, |n, b| (n << 8) | u64::from(*b));
    let mut result = vec![0; n.len()];
    result[0] = 1;
    while exponent > 0 {
        if exponent & 1 != 0 {
            result = multiply(&result, &base, &n);
        }
        exponent >>= 1;
        if exponent > 0 {
            base = multiply(&base, &base, &n);
        }
    }
    let mut encoded = Vec::with_capacity(n.len() * 4);
    for word in result.iter().rev() {
        encoded.extend_from_slice(&word.to_be_bytes());
    }
    let encoded = &encoded[encoded.len() - modulus.len()..];
    // Exact DER DigestInfo for SHA-256, including the required NULL parameters.
    // Compare the complete encoded message: do not search for a hash suffix or
    // tolerate BER variants, shortened padding, or trailing bytes.
    const PREFIX: &[u8] = &[
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let digest = crate::hash::sha256(message);
    let padding = modulus
        .len()
        .checked_sub(PREFIX.len() + digest.len() + 3)
        .ok_or(Error::Signature)?;
    if padding < 8 {
        return Err(Error::Signature);
    }
    let mut expected = Vec::with_capacity(modulus.len());
    expected.extend_from_slice(&[0, 1]);
    expected.resize(padding + 2, 0xff);
    expected.push(0);
    expected.extend_from_slice(PREFIX);
    expected.extend_from_slice(&digest);
    if encoded != expected {
        return Err(Error::Signature);
    }
    Ok(())
}

// Little-endian limbs with an extra zero limb. For reduced a,b<n, a+b<2n;
// the extra limb contains the carry without overflowing the representation.
fn words(bytes: &[u8]) -> Vec<u32> {
    let mut result = vec![0; bytes.len().div_ceil(4) + 1];
    for (i, b) in bytes.iter().rev().enumerate() {
        result[i / 4] |= u32::from(*b) << ((i % 4) * 8);
    }
    result
}
fn compare(a: &[u32], b: &[u32]) -> Ordering {
    a.iter().rev().cmp(b.iter().rev())
}
fn reduce(a: &mut [u32], n: &[u32]) {
    if compare(a, n) == Ordering::Less {
        return;
    }
    let mut borrow = 0u64;
    for (a, n) in a.iter_mut().zip(n) {
        let sub = u64::from(*n) + borrow;
        let value = u64::from(*a);
        *a = value.wrapping_sub(sub) as u32;
        borrow = u64::from(value < sub);
    }
    debug_assert_eq!(borrow, 0);
}
fn add(a: &mut [u32], b: &[u32], n: &[u32]) {
    let mut carry = 0u64;
    for (a, b) in a.iter_mut().zip(b) {
        let value = u64::from(*a) + u64::from(*b) + carry;
        *a = value as u32;
        carry = value >> 32;
    }
    debug_assert_eq!(carry, 0);
    reduce(a, n);
}
fn double(a: &mut [u32], n: &[u32]) {
    let mut carry = 0u64;
    for a in a.iter_mut() {
        let value = u64::from(*a) * 2 + carry;
        *a = value as u32;
        carry = value >> 32;
    }
    debug_assert_eq!(carry, 0);
    reduce(a, n);
}
fn multiply(a: &[u32], b: &[u32], n: &[u32]) -> Vec<u32> {
    let mut result = vec![0; n.len()];
    let mut current = a.to_vec();
    for word in &b[..b.len() - 1] {
        for bit in 0..32 {
            if (word >> bit) & 1 != 0 {
                add(&mut result, &current, n);
            }
            double(&mut current, n);
        }
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arithmetic_matches_wide_integer_reference_including_carries() {
        for modulus in [3u64, 257, 0xffff_fffb, 0xffff_ffff_ffff_ffc5] {
            let n = words(&modulus.to_be_bytes());
            for a in [0, 1, modulus / 2, modulus - 2, modulus - 1] {
                for b in [0, 1, modulus / 2, modulus - 2, modulus - 1] {
                    let actual = multiply(&words(&a.to_be_bytes()), &words(&b.to_be_bytes()), &n);
                    let expected = ((u128::from(a) * u128::from(b)) % u128::from(modulus)) as u64;
                    assert_eq!(actual, words(&expected.to_be_bytes()));
                }
            }
        }
    }
}
