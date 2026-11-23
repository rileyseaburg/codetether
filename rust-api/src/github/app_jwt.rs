//! GitHub App JWT construction. Private-key operations belong to an explicitly
//! selected signer; returned signatures are verified against the configured key.
use crate::{
    identity::jwt::{RsaPublicKey, UnverifiedToken},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Expired,
    Signature,
}
pub struct Pending {
    input: String,
    expires: u64,
}
/// Not Debug or serializable: this is an app credential.
pub struct Credential {
    compact: String,
    expires: u64,
}
fn seconds(now: &Timestamp) -> Result<u64, Error> {
    let epoch = Timestamp::from_epoch_seconds(0.0).map_err(|_| Error::Invalid)?;
    u64::try_from(now.elapsed_utc_micros(&epoch) / 1_000_000).map_err(|_| Error::Invalid)
}
fn encode(bytes: &[u8]) -> String {
    crate::base64::encode(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}
impl Pending {
    pub fn new(client_id: &str, now: &Timestamp) -> Result<Self, Error> {
        if client_id.is_empty()
            || client_id.len() > 255
            || !client_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::Invalid);
        };
        let now = seconds(now)?;
        let issued = now.checked_sub(60).ok_or(Error::Invalid)?;
        let expires = now.checked_add(540).ok_or(Error::Invalid)?;
        let claims = json::encode(&Value::Object(Object::from([
            ("iat".into(), issued.into()),
            ("exp".into(), expires.into()),
            ("iss".into(), Value::String(client_id.into())),
        ])));
        Ok(Self {
            input: format!(
                "{}.{}",
                encode(br#"{"alg":"RS256","typ":"JWT"}"#),
                encode(claims.as_bytes())
            ),
            expires,
        })
    }
    /// Exact bytes to sign with RSASSA-PKCS1-v1_5 and SHA-256.
    pub fn signing_input(&self) -> &[u8] {
        self.input.as_bytes()
    }
    pub fn finish(
        self,
        signature: &[u8],
        key: &RsaPublicKey,
        now: &Timestamp,
    ) -> Result<Credential, Error> {
        if seconds(now)?.saturating_add(30) >= self.expires {
            return Err(Error::Expired);
        };
        if signature.len() != key.modulus().len() {
            return Err(Error::Signature);
        };
        let compact = format!("{}.{}", self.input, encode(signature));
        // The restricted JOSE parser permits an absent kid. The public key is
        // operator-configured, never selected from token-controlled material.
        UnverifiedToken::parse_svid(&compact)
            .map_err(|_| Error::Signature)?
            .verify_signature(key)
            .map_err(|_| Error::Signature)?;
        Ok(Credential {
            compact,
            expires: self.expires,
        })
    }
}
impl Credential {
    pub fn bearer(&self, now: &Timestamp) -> Result<&str, Error> {
        if seconds(now)?.saturating_add(30) >= self.expires {
            Err(Error::Expired)
        } else {
            Ok(&self.compact)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claims_follow_github_profile_and_encode_without_padding() {
        let pending = Pending::new(
            "Iv1.example",
            &Timestamp::from_epoch_seconds(1000.0).unwrap(),
        )
        .unwrap();
        let compact = format!("{}.{}", pending.input, encode(&[0; 256]));
        let parsed = UnverifiedToken::parse_svid(&compact).unwrap();
        assert_eq!(parsed.unverified_claims().get("iat"), Some(&940_u64.into()));
        assert_eq!(
            parsed.unverified_claims().get("exp"),
            Some(&1540_u64.into())
        );
        assert_eq!(
            parsed.unverified_claims().get("iss"),
            Some(&Value::String("Iv1.example".into()))
        );
        assert!(!pending.input.contains('='));
        assert_eq!(pending.signing_input(), parsed.signing_input());
        for issuer in ["", "bad\nissuer", "bad/issuer"] {
            assert!(Pending::new(issuer, &Timestamp::from_epoch_seconds(1000.0).unwrap()).is_err());
        }
        assert!(Pending::new("123", &Timestamp::from_epoch_seconds(0.0).unwrap()).is_err());
    }
    #[test]
    fn rejects_a_signature_for_different_claims() {
        let Value::Object(fixture) =
            json::parse(include_str!("../../tests/fixtures/rs256.json")).unwrap()
        else {
            panic!()
        };
        let Value::String(compact) = &fixture["token"] else {
            panic!()
        };
        let token = UnverifiedToken::parse(compact).unwrap();
        let key = token.select_key(&json::encode(&fixture["jwks"])).unwrap();
        let now = Timestamp::from_epoch_seconds(1000.0).unwrap();
        assert!(matches!(
            Pending::new("Iv1.example", &now)
                .unwrap()
                .finish(token.signature(), &key, &now),
            Err(Error::Signature)
        ));
        assert!(matches!(
            Pending::new("Iv1.example", &now)
                .unwrap()
                .finish(&[], &key, &now),
            Err(Error::Signature)
        ));
    }
    #[test]
    fn expired_credentials_are_not_returned() {
        let credential = Credential {
            compact: "synthetic".into(),
            expires: 1540,
        };
        assert!(
            credential
                .bearer(&Timestamp::from_epoch_seconds(1509.0).unwrap())
                .is_ok()
        );
        assert_eq!(
            credential.bearer(&Timestamp::from_epoch_seconds(1510.0).unwrap()),
            Err(Error::Expired)
        );
    }
}
