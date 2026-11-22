//! Legacy SHA-1 name mapping only. Not a cryptographic verification primitive.
pub(super) fn digest_prefix(input: &[u8]) -> String {
    let mut state = [
        0x67452301_u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    let mut chunks = input.chunks_exact(64);
    for chunk in &mut chunks {
        compress(&mut state, chunk);
    }
    let remainder = chunks.remainder();
    let mut tail = [0_u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    tail[remainder.len()] = 0x80;
    let end = if remainder.len() < 56 { 64 } else { 128 };
    tail[end - 8..end].copy_from_slice(&(input.len() as u64).wrapping_mul(8).to_be_bytes());
    for chunk in tail[..end].chunks_exact(64) {
        compress(&mut state, chunk);
    }
    format!("{:08x}{:08x}{:04x}", state[0], state[1], state[2] >> 16)
}
fn compress(state: &mut [u32; 5], chunk: &[u8]) {
    let mut w = [0_u32; 80];
    for (i, bytes) in chunk.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes(bytes.try_into().unwrap());
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, word) in w.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | (!b & d), 0x5a827999),
            20..=39 => (b ^ c ^ d, 0x6ed9eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
            _ => (b ^ c ^ d, 0xca62c1d6),
        };
        let next = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(*word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = next;
    }
    for (target, value) in state.iter_mut().zip([a, b, c, d, e]) {
        *target = target.wrapping_add(value);
    }
}
