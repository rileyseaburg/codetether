use super::{Error, meta, name, room_body};
use crate::json::{self, Object, Value};
/// Separate credentials and grants from CodeTether's own access-token issuer.
/// Deliberately has no Debug implementation exposing the signing secret.
pub struct Tokens {
    key: String,
    secret: Vec<u8>,
}
impl Tokens {
    pub fn new(key: &str, secret: &[u8]) -> Result<Self, Error> {
        name(key)?;
        if secret.is_empty() || secret.len() > 4096 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            key: key.into(),
            secret: secret.into(),
        })
    }
    pub(super) fn service(
        &self,
        grant: &str,
        room: Option<&str>,
        now: u64,
    ) -> Result<String, Error> {
        let mut video = Object::new();
        video.insert(grant.into(), Value::Bool(true));
        if let Some(room) = room {
            name(room)?;
            video.insert("room".into(), Value::String(room.into()));
        }
        self.sign(video, Object::new(), now, 60)
    }
    /// One-hour participant token with the legacy voice participant permissions.
    /// Identity and metadata must come from the authenticated ownership layer.
    pub fn participant(
        &self,
        identity: &str,
        room: &str,
        metadata: &str,
        now: u64,
    ) -> Result<String, Error> {
        name(identity)?;
        name(room)?;
        meta(metadata)?;
        let mut video = room_body(room);
        for (key, value) in [
            ("roomJoin", true),
            ("roomAdmin", false),
            ("canPublish", true),
            ("canSubscribe", true),
            ("canPublishData", false),
            ("canUpdateOwnMetadata", false),
            ("hidden", false),
            ("recorder", false),
        ] {
            video.insert(key.into(), Value::Bool(value));
        }
        self.sign(
            video,
            Object::from([
                ("sub".into(), Value::String(identity.into())),
                ("name".into(), Value::String(identity.into())),
                ("metadata".into(), Value::String(metadata.into())),
            ]),
            now,
            3600,
        )
    }
    fn sign(&self, video: Object, mut claims: Object, now: u64, ttl: u64) -> Result<String, Error> {
        let expires = now.checked_add(ttl).ok_or(Error::Invalid)?;
        // Restrict NumericDate to integers exactly representable by JS consumers.
        if expires > 9_007_199_254_740_991 {
            return Err(Error::Invalid);
        }
        claims.insert("iss".into(), Value::String(self.key.clone()));
        claims.insert("nbf".into(), Value::from(now));
        claims.insert("exp".into(), Value::from(expires));
        claims.insert("video".into(), Value::Object(video));
        let input = format!(
            "{}.{}",
            encode(br#"{"alg":"HS256","typ":"JWT"}"#),
            encode(json::encode(&Value::Object(claims)).as_bytes())
        );
        Ok(format!(
            "{input}.{}",
            encode(&crate::hash::hmac(&self.secret, input.as_bytes()))
        ))
    }
}
fn encode(bytes: &[u8]) -> String {
    crate::base64::encode(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}
