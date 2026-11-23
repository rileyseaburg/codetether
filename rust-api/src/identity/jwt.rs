//! Strict RS256 compact-JWS parsing and explicit signature verification.
//! Parsing never authenticates claims; signature and claims policy are separate.
use crate::json::{self, Object, Value};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Encoding,
    Header,
    Claims,
    Key,
    Limit,
    Signature,
}

/// Intentionally no Debug/Display: compact tokens and claims can contain secrets.
pub struct UnverifiedToken<'a> {
    signing_input: &'a str,
    signature: Vec<u8>,
    kid: String,
    claims: Object,
}
impl<'a> UnverifiedToken<'a> {
    pub fn parse(token: &'a str) -> Result<Self, Error> {
        Self::parse_profile(token, false)
    }
    /// SPIFFE's JOSE profile permits only alg, kid and typ; kid is optional.
    pub fn parse_svid(token: &'a str) -> Result<Self, Error> {
        Self::parse_profile(token, true)
    }
    fn parse_profile(token: &'a str, svid: bool) -> Result<Self, Error> {
        if token.len() > 65536 {
            return Err(Error::Limit);
        }
        let mut parts = token.split('.');
        let header = parts.next().ok_or(Error::Encoding)?;
        let payload = parts.next().ok_or(Error::Encoding)?;
        let signature = parts.next().ok_or(Error::Encoding)?;
        if parts.next().is_some() || header.is_empty() || payload.is_empty() || signature.is_empty()
        {
            return Err(Error::Encoding);
        }
        let header_value = decode(header, 8192)?;
        let header = object(&header_value).map_err(|_| Error::Header)?;
        if header.get("alg") != Some(&Value::String("RS256".into())) {
            return Err(Error::Header);
        }
        if ["crit", "b64", "jku", "jwk", "x5u", "x5c"]
            .iter()
            .any(|key| header.contains_key(*key))
        {
            return Err(Error::Header);
        }
        if svid && (header.iter().any(|(key, _)| !matches!(key.as_str(), "alg" | "kid" | "typ"))
            || header.get("typ").is_some_and(|value| !matches!(value, Value::String(s) if s=="JWT" || s=="JOSE"))) {
            return Err(Error::Header);
        }
        let kid = match header.get("kid") {
            Some(Value::String(kid)) if !kid.is_empty() => kid.clone(),
            None if svid => String::new(),
            _ => return Err(Error::Header),
        };
        if kid.len() > 256 || kid.chars().any(char::is_control) {
            return Err(Error::Header);
        }
        let claims = object(&decode(payload, 32768)?).map_err(|_| Error::Claims)?;
        let signature_bytes = decode(signature, 1024)?;
        if !(256..=1024).contains(&signature_bytes.len()) {
            return Err(Error::Encoding);
        }
        Ok(Self {
            signing_input: &token[..token.len() - signature.len() - 1],
            signature: signature_bytes,
            kid,
            claims,
        })
    }
    pub fn unverified_claims(&self) -> &Object {
        &self.claims
    }
    pub fn key_id(&self) -> &str {
        &self.kid
    }
    /// Exact original bytes; never re-serialize decoded JSON for verification.
    pub fn signing_input(&self) -> &[u8] {
        self.signing_input.as_bytes()
    }
    pub fn signature(&self) -> &[u8] {
        &self.signature
    }
    /// Verify RS256 against an issuer-trusted key. This checks the signature
    /// only: callers still must validate issuer, audience, expiry, and purpose.
    pub fn verify_signature(&self, key: &RsaPublicKey) -> Result<(), Error> {
        super::rsa::verify(key, self.signing_input(), self.signature())
    }
    /// Select from an issuer-trusted JWKS, never from a token-provided URL/key.
    /// This validates key shape and purpose, not the token's signature.
    pub fn select_key(&self, jwks: &str) -> Result<RsaPublicKey, Error> {
        if jwks.len() > 262144 {
            return Err(Error::Limit);
        }
        let jwks = object(jwks.as_bytes()).map_err(|_| Error::Key)?;
        let Some(Value::Array(keys)) = jwks.get("keys") else {
            return Err(Error::Key);
        };
        if keys.len() > 64 {
            return Err(Error::Limit);
        }
        let mut found = None;
        for key in keys {
            let Value::Object(key) = key else {
                return Err(Error::Key);
            };
            if key.get("kid") == Some(&Value::String(self.kid.clone())) {
                if found.is_some() {
                    return Err(Error::Key);
                }
                found = Some(key);
            }
        }
        let key = RsaPublicKey::parse(found.ok_or(Error::Key)?)?;
        if key.modulus.len() != self.signature.len() {
            return Err(Error::Key);
        }
        Ok(key)
    }
}
/// Validated public parameters for RS256 signature verification.
pub struct RsaPublicKey {
    modulus: Vec<u8>,
    exponent: Vec<u8>,
}
impl RsaPublicKey {
    pub fn modulus(&self) -> &[u8] {
        &self.modulus
    }
    pub fn exponent(&self) -> &[u8] {
        &self.exponent
    }
    pub(crate) fn parse(key: &Object) -> Result<Self, Error> {
        Self::parse_use(key, "sig")
    }
    pub(super) fn parse_svid(key: &Object) -> Result<Self, Error> {
        if key.get("use") != Some(&Value::String("jwt-svid".into())) {
            return Err(Error::Key);
        }
        Self::parse_use(key, "jwt-svid")
    }
    fn parse_use(key: &Object, purpose: &str) -> Result<Self, Error> {
        if key.get("kty") != Some(&Value::String("RSA".into())) {
            return Err(Error::Key);
        }
        for (name, expected) in [("alg", "RS256"), ("use", purpose)] {
            if key
                .get(name)
                .is_some_and(|v| v != &Value::String(expected.into()))
            {
                return Err(Error::Key);
            }
        }
        if ["d", "p", "q", "dp", "dq", "qi", "oth"]
            .iter()
            .any(|name| key.contains_key(*name))
        {
            return Err(Error::Key);
        }
        if let Some(ops) = key.get("key_ops") {
            let Value::Array(ops) = ops else {
                return Err(Error::Key);
            };
            if ops.is_empty() || ops.iter().any(|op| op != &Value::String("verify".into())) {
                return Err(Error::Key);
            }
        }
        let Some(Value::String(n)) = key.get("n") else {
            return Err(Error::Key);
        };
        let Some(Value::String(e)) = key.get("e") else {
            return Err(Error::Key);
        };
        let modulus = decode(n, 1024).map_err(|_| Error::Key)?;
        let exponent = decode(e, 8).map_err(|_| Error::Key)?;
        let Some(first) = modulus.first() else {
            return Err(Error::Key);
        };
        let bits = modulus.len() * 8 - first.leading_zeros() as usize;
        if *first == 0
            || !(2048..=8192).contains(&bits)
            || modulus.last().unwrap() & 1 == 0
            || exponent.first().is_none_or(|b| *b == 0)
        {
            return Err(Error::Key);
        }
        let exp = exponent
            .iter()
            .fold(0_u64, |acc, byte| (acc << 8) | u64::from(*byte));
        if exp < 3 || exp % 2 == 0 {
            return Err(Error::Key);
        }
        Ok(Self { modulus, exponent })
    }
}
fn object(bytes: &[u8]) -> Result<Object, Error> {
    let Value::Object(value) =
        json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Encoding)?)
            .map_err(|_| Error::Encoding)?
    else {
        return Err(Error::Encoding);
    };
    Ok(value)
}
/// Canonical unpadded base64url, including zero unused-bit validation.
pub(crate) fn decode(input: &str, limit: usize) -> Result<Vec<u8>, Error> {
    if input.len() > limit.div_ceil(3) * 4 {
        return Err(Error::Limit);
    }
    if input.len() % 4 == 1 {
        return Err(Error::Encoding);
    }
    let mut output = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0_u32, 0);
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return Err(Error::Encoding),
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((acc >> bits) as u8);
        }
    }
    if bits > 0 && acc & ((1 << bits) - 1) != 0 {
        return Err(Error::Encoding);
    }
    if output.len() > limit {
        return Err(Error::Limit);
    }
    Ok(output)
}
