use super::super::Error;
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(super) fn encode(bytes: &[u8]) -> String {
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
pub(super) fn decode(s: &str) -> Result<Vec<u8>, Error> {
    if s.is_empty() || s.len() > 2048 || !s.len().is_multiple_of(4) {
        return Err(Error::Protocol);
    }
    let mut result = Vec::new();
    for chunk in s.as_bytes().as_chunks::<4>().0 {
        let mut n = 0u32;
        for byte in chunk {
            n = (n << 6)
                | if *byte == b'=' {
                    0
                } else {
                    ALPHABET
                        .iter()
                        .position(|b| b == byte)
                        .ok_or(Error::Protocol)? as u32
                };
        }
        result.push((n >> 16) as u8);
        if chunk[2] != b'=' {
            result.push((n >> 8) as u8);
        }
        if chunk[3] != b'=' {
            result.push(n as u8);
        }
    }
    // Reject padding in the middle, nonzero padding bits, and noncanonical forms.
    if encode(&result) != s {
        return Err(Error::Protocol);
    }
    Ok(result)
}
