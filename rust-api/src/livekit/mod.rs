//! LiveKit's existing Twirp JSON protocol, without an SDK.
//! The caller must authorize each operation and check room ownership. Control
//! traffic uses an explicit loopback service or operator-managed TLS gateway.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
pub mod ownership;
mod tokens;
pub use tokens::{Role, Tokens};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
    /// A mutation may have succeeded. Reconcile before attempting it again.
    OutcomeUnknown,
    Rejected(u16),
}
pub struct Client {
    http: LocalClient,
    tokens: Tokens,
}
impl Client {
    pub fn new(
        address: SocketAddr,
        key: &str,
        secret: &[u8],
        timeout: Duration,
    ) -> Result<Self, Error> {
        if address.port() == 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            http: LocalClient::new(address, timeout).map_err(|_| Error::Invalid)?,
            tokens: Tokens::new(key, secret)?,
        })
    }
    fn call(
        &self,
        service: &str,
        method: &str,
        body: Object,
        grant: &str,
        room: Option<&str>,
        mutation: bool,
    ) -> Result<Object, Error> {
        let now = crate::identity::local_tokens::now().map_err(|_| Error::Unavailable)?;
        let token = self.tokens.service(grant, room, now)?;
        let failure = if mutation {
            Error::OutcomeUnknown
        } else {
            Error::Unavailable
        };
        let response = self
            .http
            .clone()
            .with_bearer(&token)
            .map_err(|_| Error::Invalid)?
            .post_json(
                &format!("/twirp/livekit.{service}/{method}"),
                json::encode(&Value::Object(body)).as_bytes(),
            )
            .map_err(|_| failure)?;
        if response.status != 200 {
            // Only explicit client rejection is certain. Proxy/server failures,
            // redirects, and malformed success receipts must be reconciled.
            return Err(if (400..500).contains(&response.status) {
                Error::Rejected(response.status)
            } else {
                failure
            });
        }
        match std::str::from_utf8(&response.body)
            .ok()
            .and_then(|s| json::parse(s).ok())
        {
            Some(Value::Object(o)) => Ok(o),
            _ => Err(failure),
        }
    }
    pub fn create_room(&self, room: &str, metadata: &str) -> Result<Object, Error> {
        name(room)?;
        meta(metadata)?;
        let body = Object::from([
            ("name".into(), Value::String(room.into())),
            ("metadata".into(), Value::String(metadata.into())),
            ("empty_timeout".into(), Value::from(300u64)),
            ("departure_timeout".into(), Value::from(60u64)),
            ("max_participants".into(), Value::from(50u64)),
        ]);
        let result = self.call("RoomService", "CreateRoom", body, "roomCreate", None, true)?;
        if string(&result, "name") != Some(room) || string(&result, "sid").is_none_or(str::is_empty)
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(result)
    }
    pub fn room(&self, room: &str) -> Result<Option<Object>, Error> {
        name(room)?;
        let result = self.call(
            "RoomService",
            "ListRooms",
            Object::from([(
                "names".into(),
                Value::Array(vec![Value::String(room.into())]),
            )]),
            "roomList",
            None,
            false,
        )?;
        let mut rooms = objects(&result, "rooms")?;
        if rooms.is_empty() {
            return Ok(None);
        }
        if rooms.len() != 1 || string(&rooms[0], "name") != Some(room) {
            return Err(Error::Unavailable);
        }
        Ok(Some(rooms.remove(0)))
    }
    pub fn delete_room(&self, room: &str) -> Result<(), Error> {
        name(room)?;
        self.call(
            "RoomService",
            "DeleteRoom",
            room_body(room),
            "roomCreate",
            None,
            true,
        )
        .map(|_| ())
    }
    pub fn dispatch(&self, room: &str, agent: &str, metadata: &str) -> Result<Object, Error> {
        name(room)?;
        name(agent)?;
        meta(metadata)?;
        let mut body = room_body(room);
        body.insert("agent_name".into(), Value::String(agent.into()));
        body.insert("metadata".into(), Value::String(metadata.into()));
        let result = self.call(
            "AgentDispatchService",
            "CreateDispatch",
            body,
            "roomAdmin",
            Some(room),
            true,
        )?;
        if string(&result, "room") != Some(room)
            || string(&result, "id").is_none_or(str::is_empty)
            || string(&result, "agentName").or_else(|| string(&result, "agent_name")) != Some(agent)
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(result)
    }
    pub fn participants(&self, room: &str) -> Result<Vec<Object>, Error> {
        name(room)?;
        let result = self.call(
            "RoomService",
            "ListParticipants",
            room_body(room),
            "roomAdmin",
            Some(room),
            false,
        )?;
        objects(&result, "participants")
    }
}
fn objects(o: &Object, key: &str) -> Result<Vec<Object>, Error> {
    match o.get(key) {
        None => Ok(vec![]), // Protobuf JSON omits empty repeated fields.
        Some(Value::Array(items)) if items.len() <= 10_000 => items
            .iter()
            .map(|v| match v {
                Value::Object(o) => Ok(o.clone()),
                _ => Err(Error::Unavailable),
            })
            .collect(),
        _ => Err(Error::Unavailable),
    }
}
fn string<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn room_body(room: &str) -> Object {
    Object::from([("room".into(), Value::String(room.into()))])
}
fn name(value: &str) -> Result<(), Error> {
    if value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}
fn meta(value: &str) -> Result<(), Error> {
    if value.len() > 16_384 {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;

pub mod media;
