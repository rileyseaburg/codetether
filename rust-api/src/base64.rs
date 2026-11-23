//! Standard padded Base64 for protocol byte fields.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut result = String::new();
    for b in bytes.chunks(3) {
        let n = ((b[0] as u32) << 16)
            | ((b.get(1).copied().unwrap_or(0) as u32) << 8)
            | b.get(2).copied().unwrap_or(0) as u32;
        result.push(ALPHABET[(n >> 18) as usize] as char);
        result.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        result.push(if b.len() > 1 {
            ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        result.push(if b.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    result
}

/// Strict canonical padded Base64 with an explicit decoded-size bound.
pub(crate) fn decode(input: &str, limit: usize) -> Option<Vec<u8>> {
    if input.len() > limit.div_ceil(3) * 4 {
        return None;
    }
    let raw = input
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_");
    let decoded = crate::identity::jwt::decode(&raw, limit).ok()?;
    (encode(&decoded) == input).then_some(decoded)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc4648_vectors() {
        for (raw, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(super::encode(raw.as_bytes()), encoded);
        }
    }
}
