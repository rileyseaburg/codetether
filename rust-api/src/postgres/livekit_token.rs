//! Legacy token response contract, with authenticated room ownership.
use super::{
    execution_rest::{failure, no_store},
    loop_http::Services,
    voice_http::{self, Failed},
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    livekit::{Role, ownership::Owner},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/livekit/token";
struct Input {
    room: String,
    identity: String,
    role: Role,
    metadata: Option<String>,
    ttl: u64,
}
fn parse(request: &Request) -> Result<Input, Failed> {
    let invalid = || Failed(422, "invalid_livekit_token_request");
    if request.target != PATH || request.body.len() > 32768 {
        return Err(invalid());
    }
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| invalid())?)
            .map_err(|_| invalid())?
    else {
        return Err(invalid());
    };
    let required = |key| match body.get(key) {
        Some(Value::String(s))
            if !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control) =>
        {
            Ok(s.clone())
        }
        _ => Err(invalid()),
    };
    let role = match body.get("role") {
        None => Role::Participant,
        Some(Value::String(s)) if s.len() <= 128 => Role::from_name(s),
        _ => return Err(invalid()),
    };
    let ttl = match body.get("ttl_minutes") {
        None => 60,
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| invalid())?,
        _ => return Err(invalid()),
    };
    if !(1..=1440).contains(&ttl) {
        return Err(invalid());
    }
    let metadata = match body.get("metadata") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() <= 16384 => Some(s.clone()),
        _ => return Err(invalid()),
    };
    Ok(Input {
        room: required("room_name")?,
        identity: required("identity")?,
        role,
        metadata,
        ttl,
    })
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: Option<&voice_http::Config>,
) -> Response {
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let result = (|| -> Result<Response, Failed> {
        let scope = voice_http::authorize(identity, &services, "voice:write")?;
        let input = parse(request)?;
        if input.identity != scope.user {
            return Err(Failed(403, "livekit_identity_mismatch"));
        }
        let check = || -> Result<(), Failed> {
            voice_http::recheck(identity, &services, "voice:write", &scope)?;
            // A room-admin token can disconnect participants and change room
            // state. Require the same authority as destructive voice control.
            if input.role == Role::Admin {
                voice_http::recheck(identity, &services, "voice:delete", &scope)?;
            }
            Ok(())
        };
        check()?;
        let config = config.ok_or(Failed(503, "voice_not_configured"))?;
        let room = config
            .client
            .room(&input.room)?
            .ok_or(Failed(404, "voice_session_not_found"))?;
        if Owner::new(&scope.user, scope.tenant.as_deref())?
            .room_metadata(&room)
            .is_none()
        {
            return Err(Failed(404, "voice_session_not_found"));
        }
        check()?;
        let now = crate::identity::local_tokens::now()
            .map_err(|_| Failed(503, "voice_clock_unavailable"))?;
        let token = config.tokens.join(
            &scope.user,
            &input.room,
            input.role,
            input.metadata.as_deref(),
            input.ttl,
            now,
        )?;
        let expires = Timestamp::from_epoch_seconds((now + input.ttl * 60) as f64)
            .map_err(|_| Failed(503, "voice_clock_unavailable"))?
            .isoformat();
        // The previous default join URL was the HTTP(S) LiveKit origin. A custom
        // frontend URL with query credentials is deliberately not synthesized.
        let join_url = config
            .public_url
            .replacen("wss://", "https://", 1)
            .replacen("ws://", "http://", 1);
        check()?;
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("access_token".into(), Value::String(token)),
                ("join_url".into(), Value::String(join_url)),
                ("expires_at".into(), Value::String(expires)),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Failed(status, code)) => failure(status, code),
    }
}
