//! Stripe webhook v1 HMAC authentication over the exact request bytes.
//! Signature freshness is not event ordering or durable event deduplication.
use crate::hash::hmac;
pub const TOLERANCE_SECONDS: u64 = 300;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Limit,
    Malformed,
    Signature,
    Timestamp,
}
pub struct Verifier {
    secrets: Vec<Vec<u8>>,
}
impl Verifier {
    /// Supply only trusted active endpoint secrets, including a retiring secret
    /// during rotation. Header debug metadata can never choose a signing secret.
    pub fn new(secrets: Vec<String>) -> Result<Self, Error> {
        if secrets.is_empty()
            || secrets.len() > 8
            || secrets
                .iter()
                .any(|s| s.len() < 16 || s.len() > 4096 || s.chars().any(char::is_control))
        {
            return Err(Error::Configuration);
        }
        Ok(Self {
            secrets: secrets.into_iter().map(String::into_bytes).collect(),
        })
    }
    /// Returns the authenticated signing timestamp, not the event creation time.
    /// No decoding, whitespace normalization or JSON parsing precedes the HMAC.
    pub fn verify(&self, header: &str, payload: &[u8], now: u64) -> Result<u64, Error> {
        if header.len() > 8192 || payload.len() > 1024 * 1024 {
            return Err(Error::Limit);
        }
        if header.chars().any(char::is_control) {
            return Err(Error::Malformed);
        }
        let mut timestamp = None;
        let mut signatures = vec![];
        for part in header.split(',') {
            let Some((name, value)) = part.trim().split_once('=') else {
                return Err(Error::Malformed);
            };
            match name {
                "t" => {
                    if timestamp.is_some()
                        || value.is_empty()
                        || value.len() > 20
                        || !value.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Err(Error::Malformed);
                    }
                    timestamp = Some(value);
                }
                "v1" => {
                    if let Some(signature) = decode(value) {
                        signatures.push(signature);
                    }
                    if signatures.len() > 16 {
                        return Err(Error::Limit);
                    }
                }
                _ => (),
            }
        }
        let timestamp = timestamp.ok_or(Error::Malformed)?;
        let seconds = timestamp.parse::<u64>().map_err(|_| Error::Malformed)?;
        if signatures.is_empty() {
            return Err(Error::Signature);
        }
        let mut signed = Vec::with_capacity(timestamp.len() + 1 + payload.len());
        signed.extend_from_slice(timestamp.as_bytes());
        signed.push(b'.');
        signed.extend_from_slice(payload);
        let mut matched = 0_u8;
        for secret in &self.secrets {
            let expected = hmac(secret, &signed);
            for signature in &signatures {
                let mut difference = 0_u8;
                for i in 0..32 {
                    difference |= std::hint::black_box(expected[i] ^ signature[i]);
                }
                matched |= u8::from(std::hint::black_box(difference) == 0);
            }
        }
        if matched == 0 {
            return Err(Error::Signature);
        }
        if now.abs_diff(seconds) > TOLERANCE_SECONDS {
            return Err(Error::Timestamp);
        }
        Ok(seconds)
    }
}
fn decode(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut result = [0; 32];
    for (slot, pair) in result.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
        *slot = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    const SECRET: &str = "whsec_native_test_secret";
    // Expected HMAC generated independently with Python's hashlib/hmac.
    const BODY: &[u8] = b"{\"id\":\"evt_fixture\",\"type\":\"customer.subscription.updated\"}";
    const SIGNATURE: &str = "c9c01f5e3849555a8eacd4081a45b1416da9ead0540b28fd39230879dd7833ea";
    fn verifier() -> Verifier {
        Verifier::new(vec![SECRET.into()]).unwrap()
    }
    #[test]
    fn authenticates_exact_bytes_and_rotation_headers() {
        let header = format!(
            "secret=not-a-key,t=1700000000,v0={},v1=bad,destination=we_test,v1={SIGNATURE},payload=unsigned",
            "0".repeat(64)
        );
        assert_eq!(verifier().verify(&header, BODY, 1700000000), Ok(1700000000));
        assert_eq!(
            Verifier::new(vec!["whsec_retiring_secret".into(), SECRET.into()])
                .unwrap()
                .verify(&header, BODY, 1700000001),
            Ok(1700000000)
        );
        let mut changed = BODY.to_vec();
        changed.push(b' ');
        assert_eq!(
            verifier().verify(&header, &changed, 1700000000),
            Err(Error::Signature)
        );
        assert_eq!(
            Verifier::new(vec!["whsec_different_secret".into()])
                .unwrap()
                .verify(&header, BODY, 1700000000),
            Err(Error::Signature)
        );
    }
    #[test]
    fn bounds_freshness_in_both_directions() {
        let header = format!("t=1700000000,v1={SIGNATURE}");
        for now in [1699999700, 1700000300] {
            assert!(verifier().verify(&header, BODY, now).is_ok());
        }
        for now in [1699999699, 1700000301, u64::MAX] {
            assert_eq!(verifier().verify(&header, BODY, now), Err(Error::Timestamp));
        }
    }
    #[test]
    fn rejects_ambiguous_headers_and_downgrades() {
        for header in [
            format!("t=1700000000,t=1700000000,v1={SIGNATURE}"),
            format!("t=-1,v1={SIGNATURE}"),
            format!("t=18446744073709551616,v1={SIGNATURE}"),
            format!("v1={SIGNATURE}"),
            format!("t=1700000000\r\n,v1={SIGNATURE}"),
        ] {
            assert_eq!(
                verifier().verify(&header, BODY, 1700000000),
                Err(Error::Malformed)
            );
        }
        assert_eq!(
            verifier().verify(&format!("t=1700000000,v0={SIGNATURE}"), BODY, 1700000000),
            Err(Error::Signature)
        );
        assert_eq!(
            verifier().verify(
                &format!("t=1700000000,secret={SIGNATURE}"),
                BODY,
                1700000000
            ),
            Err(Error::Signature)
        );
        assert_eq!(
            verifier().verify(&"x".repeat(8193), BODY, 1700000000),
            Err(Error::Limit)
        );
        assert!(Verifier::new(vec![]).is_err());
        assert!(Verifier::new(vec!["short".into()]).is_err());
    }
}
