use super::{Error, Session};
use crate::{
    json,
    redis::{Client, Reply},
    timestamp::Timestamp,
};
pub struct SessionStore {
    client: Client,
}
/// Single-use snapshot captured before contacting the token provider.
/// Contains secrets; deliberately has neither Clone nor Debug.
pub struct RefreshTicket {
    raw: String,
    old: Session,
}
impl RefreshTicket {
    pub fn session(&self) -> &Session {
        &self.old
    }
}
/// Exact stored snapshot used across provider revocation. Contains secrets.
pub struct RevocationTicket {
    raw: String,
    session: Session,
}
impl RevocationTicket {
    pub fn session(&self) -> &Session {
        &self.session
    }
}
impl SessionStore {
    pub fn begin_revocation(
        &self,
        id: &str,
        user: &str,
        tenant: &str,
        now: &Timestamp,
    ) -> Result<Option<RevocationTicket>, Error> {
        if user.is_empty() || tenant.is_empty() {
            return Err(Error::InvalidRecord);
        }
        let Some(raw) = self.raw(&Self::key(id)?)? else {
            return Ok(None);
        };
        let session = Self::decode(&raw, now)?;
        if session.id() != id {
            return Err(Error::InvalidRecord);
        }
        if session.fields.get("user_id") != Some(&crate::json::Value::String(user.into()))
            || session.fields.get("tenant_id") != Some(&crate::json::Value::String(tenant.into()))
        {
            return Ok(None);
        }
        Ok(Some(RevocationTicket { raw, session }))
    }
    pub fn finish_revocation(&self, ticket: RevocationTicket) -> Result<(), Error> {
        match self.commit(
            ticket.session.id(),
            Some(&ticket.raw),
            Some(&ticket.session),
            None,
        )? {
            Reply::Integer(1) => Ok(()),
            Reply::Integer(0 | -1) => Err(Error::Conflict),
            _ => Err(Error::InvalidRecord),
        }
    }
    /// Begin refresh even when the access token has expired. Provider validation
    /// of the refresh token is still required before finish_refresh is called.
    pub fn begin_refresh(
        &self,
        id: &str,
        refresh_token: &str,
        now: &Timestamp,
    ) -> Result<RefreshTicket, Error> {
        let raw = self.raw(&Self::key(id)?)?.ok_or(Error::Conflict)?;
        let old = Self::decode(&raw, now)?;
        if old.id() != id || refresh_token.is_empty() || old.refresh_token() != Some(refresh_token)
        {
            return Err(Error::Conflict);
        }
        Ok(RefreshTicket { raw, old })
    }
    /// Commit only if the exact session read before the provider call still
    /// exists. Never re-read and retry against a logged-out or newer session.
    pub fn finish_refresh(
        &self,
        ticket: RefreshTicket,
        new: &Session,
        now: &Timestamp,
    ) -> Result<(), Error> {
        if new.id() != ticket.old.id() || new.access_token().is_empty() || !new.valid_at(now)? {
            return Err(Error::InvalidRecord);
        }
        for key in ["user_id", "tenant_id", "realm_name"] {
            if new.fields.get(key) != ticket.old.fields.get(key) {
                return Err(Error::InvalidRecord);
            }
        }
        match self.commit(new.id(), Some(&ticket.raw), Some(&ticket.old), Some(new))? {
            Reply::Integer(1) => Ok(()),
            Reply::Integer(0 | -1) => Err(Error::Conflict),
            _ => Err(Error::InvalidRecord),
        }
    }
    /// Bounded enumeration of legacy and native records. Stored records are
    /// metadata, never evidence of current authentication or authorization.
    pub fn for_owner(
        &self,
        user: &str,
        tenant: &str,
        now: &Timestamp,
    ) -> Result<Vec<Session>, Error> {
        if user.is_empty() || tenant.is_empty() {
            return Err(Error::InvalidRecord);
        }
        Ok(self
            .scan(now, |session| {
                Ok(
                    session.fields.get("user_id") == Some(&crate::json::Value::String(user.into()))
                        && session.fields.get("tenant_id")
                            == Some(&crate::json::Value::String(tenant.into()))
                        && session.valid_at(now)?,
                )
            })?
            .into_iter()
            .map(|ticket| ticket.old)
            .collect())
    }
    /// Find the unique durable session holding this refresh secret, including
    /// sessions with expired access tokens. The exact snapshot is retained.
    pub fn begin_refresh_token(
        &self,
        token: &str,
        now: &Timestamp,
    ) -> Result<RefreshTicket, Error> {
        if token.is_empty() || token.len() > 65536 {
            return Err(Error::InvalidRecord);
        }
        let mut found = self.scan(now, |session| Ok(session.refresh_token() == Some(token)))?;
        if found.len() != 1 {
            return Err(Error::Conflict);
        }
        Ok(found.remove(0))
    }
    fn scan(
        &self,
        now: &Timestamp,
        mut matches: impl FnMut(&Session) -> Result<bool, Error>,
    ) -> Result<Vec<RefreshTicket>, Error> {
        use std::{
            collections::BTreeMap,
            time::{Duration, Instant},
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut cursor = String::from("0");
        let mut found = BTreeMap::new();
        let mut count = 0usize;
        for _ in 0..1000 {
            if Instant::now() >= deadline {
                return Err(Error::Redis(crate::redis::Error::Limit));
            }
            let Reply::Array(Some(page)) = self.client.command(&[
                b"SCAN",
                cursor.as_bytes(),
                b"MATCH",
                b"kc:session:*",
                b"COUNT",
                b"100",
            ])?
            else {
                return Err(Error::InvalidRecord);
            };
            let [Reply::Bulk(Some(next)), Reply::Array(Some(keys))] = page.as_slice() else {
                return Err(Error::InvalidRecord);
            };
            cursor = String::from_utf8(next.clone()).map_err(|_| Error::InvalidRecord)?;
            if cursor.parse::<u64>().is_err() {
                return Err(Error::InvalidRecord);
            }
            for key in keys {
                count += 1;
                if count > 10000 || Instant::now() >= deadline {
                    return Err(Error::Redis(crate::redis::Error::Limit));
                }
                let Reply::Bulk(Some(key)) = key else {
                    return Err(Error::InvalidRecord);
                };
                let key = std::str::from_utf8(key).map_err(|_| Error::InvalidRecord)?;
                let id = key
                    .strip_prefix("kc:session:")
                    .ok_or(Error::InvalidRecord)?;
                if id.starts_with("token:") {
                    continue;
                }
                let Some(raw) = self.raw(key)? else { continue };
                let session = Self::decode(&raw, now)?;
                if session.id() != id {
                    return Err(Error::InvalidRecord);
                }
                if matches(&session)? {
                    found.insert(id.to_owned(), RefreshTicket { raw, old: session });
                }
            }
            if cursor == "0" {
                return Ok(found.into_values().collect());
            }
        }
        Err(Error::Redis(crate::redis::Error::Limit))
    }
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
    /// Create a new login without replacing an existing session or token index.
    /// A collision or uncertain Redis response must not be retried as a write.
    pub fn create(&self, session: &Session, now: &Timestamp) -> Result<(), Error> {
        if session.access_token().is_empty() || !session.valid_at(now)? {
            return Err(Error::InvalidRecord);
        }
        match self.commit(session.id(), None, None, Some(session))? {
            Reply::Integer(1) => Ok(()),
            Reply::Integer(0 | -1) => Err(Error::Conflict),
            _ => Err(Error::InvalidRecord),
        }
    }
    /// Store a login result. Refresh callers must use the conditional ticket API.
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
    /// Delete the exact owner/tenant record observed before authorization.
    /// A concurrent refresh or replacement wins; callers must reconcile a
    /// conflict rather than retrying against a potentially different owner.
    /// Returns the removed secrets only for subsequent provider revocation.
    pub fn delete_owned(
        &self,
        id: &str,
        user: &str,
        tenant: &str,
        now: &Timestamp,
        authorize: impl FnOnce() -> bool,
    ) -> Result<Option<Session>, Error> {
        if user.is_empty() || tenant.is_empty() {
            return Err(Error::InvalidRecord);
        }
        let Some(raw) = self.raw(&Self::key(id)?)? else {
            return Ok(None);
        };
        let old = Self::decode(&raw, now)?;
        if old.id() != id {
            return Err(Error::InvalidRecord);
        }
        if old.fields.get("user_id") != Some(&crate::json::Value::String(user.into()))
            || old.fields.get("tenant_id") != Some(&crate::json::Value::String(tenant.into()))
        {
            return Ok(None);
        }
        if !authorize() {
            return Err(Error::Conflict);
        }
        match self.commit(id, Some(&raw), Some(&old), None)? {
            Reply::Integer(1) => Ok(Some(old)),
            Reply::Integer(0 | -1) => Err(Error::Conflict),
            _ => Err(Error::InvalidRecord),
        }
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
            let result = self.commit(id, raw.as_deref(), old.as_ref(), new)?;
            match result {
                Reply::Integer(1) => return Ok(old),
                Reply::Integer(0) => continue,
                Reply::Integer(-1) => return Err(Error::Conflict),
                _ => return Err(Error::InvalidRecord),
            }
        }
        Err(Error::Conflict)
    }
    fn commit(
        &self,
        id: &str,
        raw: Option<&str>,
        old: Option<&Session>,
        new: Option<&Session>,
    ) -> Result<Reply, Error> {
        let key = Self::key(id)?;
        let old_token = old.map(Session::access_token).unwrap_or("");
        let new_token = new.map(Session::access_token).unwrap_or(old_token);
        let old_key = format!("kc:session:token:{old_token}");
        let new_key = format!("kc:session:token:{new_token}");
        let encoded = new
            .map(|s| json::encode(&s.stored_value()))
            .unwrap_or_default();
        self.client
            .command(&[
                b"EVAL",
                include_bytes!("commit.lua"),
                b"3",
                key.as_bytes(),
                old_key.as_bytes(),
                new_key.as_bytes(),
                id.as_bytes(),
                if raw.is_some() { b"1" } else { b"0" },
                raw.unwrap_or("").as_bytes(),
                encoded.as_bytes(),
                b"86400",
            ])
            .map_err(Error::from)
    }
}
