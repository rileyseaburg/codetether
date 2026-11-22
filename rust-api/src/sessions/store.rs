use super::{Error, Session};
use crate::{
    json,
    redis::{Client, Reply},
    timestamp::Timestamp,
};
pub struct SessionStore {
    client: Client,
}
impl SessionStore {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    fn raw(&self, key: &str) -> Result<Option<String>, Error> {
        match self.client.command(&[b"GET", key.as_bytes()])? {
            Reply::Bulk(None) => Ok(None),
            Reply::Bulk(Some(bytes)) => Ok(Some(
                String::from_utf8(bytes).map_err(|_| Error::InvalidRecord)?,
            )),
            _ => Err(Error::InvalidRecord),
        }
    }
    fn decode(raw: &str, now: &Timestamp) -> Result<Session, Error> {
        Session::from_stored(json::parse(raw).map_err(|_| Error::InvalidRecord)?, now)
    }
    fn key(id: &str) -> Result<String, Error> {
        if id.is_empty() || id.starts_with("token:") {
            return Err(Error::InvalidRecord);
        }
        Ok(format!("kc:session:{id}"))
    }
    pub fn get(&self, id: &str, now: &Timestamp) -> Result<Option<Session>, Error> {
        let Some(raw) = self.raw(&Self::key(id)?)? else {
            return Ok(None);
        };
        let mut session = Self::decode(&raw, now)?;
        if session.id() != id {
            return Err(Error::InvalidRecord);
        }
        if !session.valid_at(now)? {
            return Ok(None);
        }
        session.touch(now);
        Ok(Some(session))
    }
    pub fn by_token(&self, token: &str, now: &Timestamp) -> Result<Option<Session>, Error> {
        if token.is_empty() {
            return Ok(None);
        }
        let Some(id) = self.raw(&format!("kc:session:token:{token}"))? else {
            return Ok(None);
        };
        // Reject legacy stale indexes after token rotation.
        Ok(self.get(&id, now)?.filter(|s| s.access_token() == token))
    }
    pub fn store(&self, session: &Session, now: &Timestamp) -> Result<(), Error> {
        if session.access_token().is_empty() {
            return Err(Error::InvalidRecord);
        }
        self.mutate(session.id(), Some(session), now).map(|_| ())
    }
    /// Revoke locally and return the removed record for provider logout.
    pub fn delete(&self, id: &str, now: &Timestamp) -> Result<Option<Session>, Error> {
        self.mutate(id, None, now)
    }
    fn mutate(
        &self,
        id: &str,
        new: Option<&Session>,
        now: &Timestamp,
    ) -> Result<Option<Session>, Error> {
        let key = Self::key(id)?;
        for _ in 0..8 {
            let raw = self.raw(&key)?;
            let old = raw.as_deref().map(|s| Self::decode(s, now)).transpose()?;
            if old.as_ref().is_some_and(|s| s.id() != id) {
                return Err(Error::InvalidRecord);
            }
            if old.is_none() && new.is_none() {
                return Ok(None);
            }
            let old_token = old.as_ref().map(Session::access_token).unwrap_or("");
            let new_token = new.map(Session::access_token).unwrap_or(old_token);
            let old_key = format!("kc:session:token:{old_token}");
            let new_key = format!("kc:session:token:{new_token}");
            let encoded = new
                .map(|s| json::encode(&s.stored_value()))
                .unwrap_or_default();
            let result = self.client.command(&[
                b"EVAL",
                include_bytes!("commit.lua"),
                b"3",
                key.as_bytes(),
                old_key.as_bytes(),
                new_key.as_bytes(),
                id.as_bytes(),
                if raw.is_some() { b"1" } else { b"0" },
                raw.as_deref().unwrap_or("").as_bytes(),
                encoded.as_bytes(),
                b"86400",
            ])?;
            match result {
                Reply::Integer(1) => return Ok(old),
                Reply::Integer(0) => continue,
                Reply::Integer(-1) => return Err(Error::Conflict),
                _ => return Err(Error::InvalidRecord),
            }
        }
        Err(Error::Conflict)
    }
}
