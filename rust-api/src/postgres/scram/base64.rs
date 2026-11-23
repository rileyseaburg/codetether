use super::super::Error;
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(super) use crate::base64::encode;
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
