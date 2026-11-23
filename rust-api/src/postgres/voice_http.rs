//! Native voice routes. Room metadata owns the session; request user_id never does.
use super::{
    Session, Transaction,
    execution_claim::{command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    livekit::{
        Client, Tokens,
        ownership::{Owner, agent_state},
    },
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
use std::{net::SocketAddr, time::Duration};
const ROOT: &str = "/v1/voice/sessions";
pub const VOICES: &str = "/v1/voice/voices";
#[derive(Debug)]
pub struct ConfigurationError;
pub struct Config {
    pub(super) client: Client,
    pub(super) tokens: Tokens,
    pub(super) public_url: String,
    agent: String,
}
impl Config {
    pub fn new(
        address: SocketAddr,
        key: &str,
        secret: &[u8],
        public_url: &str,
        agent: &str,
    ) -> std::result::Result<Self, ConfigurationError> {
        let public_url = public_url.trim_end_matches('/');
        let authority = public_url
            .strip_prefix("wss://")
            .or_else(|| public_url.strip_prefix("ws://"))
            .ok_or(ConfigurationError)?;
        if !crate::object_storage::authority(authority)
            || agent.trim().is_empty()
            || agent.len() > 512
            || agent.chars().any(char::is_control)
        {
            return Err(ConfigurationError);
        }
        Ok(Self {
            client: Client::new(address, key, secret, Duration::from_secs(10))
                .map_err(|_| ConfigurationError)?,
            tokens: Tokens::new(key, secret).map_err(|_| ConfigurationError)?,
            public_url: public_url.into(),
            agent: agent.into(),
        })
    }
    pub fn from_env() -> std::result::Result<Self, ConfigurationError> {
        let get = |key| std::env::var(key).map_err(|_| ConfigurationError);
        let address = get("CODETETHER_LIVEKIT_ADDR")?
            .parse()
            .map_err(|_| ConfigurationError)?;
        let public = get("LIVEKIT_PUBLIC_URL").or_else(|_| {
            get("LIVEKIT_URL").map(|url| {
                url.replacen("https://", "wss://", 1)
                    .replacen("http://", "ws://", 1)
            })
        })?;
        let agent = get("LIVEKIT_VOICE_AGENT_NAME")
            .or_else(|_| get("VOICE_AGENT_NAME"))
            .unwrap_or_else(|_| "codetether-voice-agent".into());
        Self::new(
            address,
            &get("LIVEKIT_API_KEY")?,
            get("LIVEKIT_API_SECRET")?.as_bytes(),
            &public,
            &agent,
        )
    }
}
pub fn recognizes(path: &str) -> bool {
    path == VOICES || path == ROOT || path.starts_with("/v1/voice/sessions/")
}
pub fn catalog(request: &Request) -> Response {
    if request.method != "GET" {
        return method("GET");
    }
    no_store(Response::json(200,&json::parse(r#"{"voices":[{"id":"960f89fc","name":"Riley","description":"Local Qwen TTS cloned voice"}]}"#).expect("static catalog")))
}
fn method(allowed: &str) -> Response {
    let mut r = failure(405, "method_not_allowed");
    r.headers.push(("Allow".into(), allowed.into()));
    r
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub(super) user: String,
    pub(super) tenant: Option<String>,
}
#[derive(Debug)]
pub(super) struct Failed(pub(super) u16, pub(super) &'static str);
type Result<T> = std::result::Result<T, Failed>;
impl From<super::execution_claim::Error> for Failed {
    fn from(_: super::execution_claim::Error) -> Self {
        Self(503, "voice_database_unavailable")
    }
}
impl From<crate::livekit::Error> for Failed {
    fn from(_: crate::livekit::Error) -> Self {
        Self(503, "voice_service_unavailable")
    }
}
pub(super) fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    action: &str,
) -> Result<Scope> {
    let user = identity
        .verify()
        .map_err(|_| Failed(403, "voice_forbidden"))?;
    let tenant = match user.get("tenant_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => return Err(Failed(403, "voice_forbidden")),
    };
    let resource = Object::from([
        ("type".into(), Value::String("voice".into())),
        (
            "tenant_id".into(),
            tenant.clone().map(Value::String).unwrap_or(Value::Null),
        ),
    ]);
    let input = build_input(&user, action, &resource, services.roles)
        .map_err(|_| Failed(403, "voice_forbidden"))?;
    let Some(Value::Object(subject)) = input.get("user") else {
        return Err(Failed(403, "voice_forbidden"));
    };
    let Some(Value::String(id)) = subject.get("user_id") else {
        return Err(Failed(403, "voice_forbidden"));
    };
    Owner::new(id, tenant.as_deref()).map_err(|_| Failed(403, "voice_forbidden"))?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Failed(503, "voice_policy_unavailable"))?
    {
        return Err(Failed(403, "voice_forbidden"));
    }
    Ok(Scope {
        user: id.clone(),
        tenant,
    })
}
pub(super) fn recheck(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    action: &str,
    scope: &Scope,
) -> Result<()> {
    if &authorize(identity, services, action)? != scope {
        return Err(Failed(403, "voice_forbidden"));
    }
    Ok(())
}
fn string(o: &Object, key: &str) -> Option<String> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}
fn optional(o: &Object, key: &str) -> Result<Option<String>> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= 512 && !s.chars().any(char::is_control) => {
            Ok(if s.trim().is_empty() {
                None
            } else {
                Some(s.trim().into())
            })
        }
        _ => Err(Failed(422, "invalid_voice_request")),
    }
}
fn metadata(request: &Request) -> Result<Object> {
    if request.body.len() > 16384 {
        return Err(Failed(422, "invalid_voice_request"));
    }
    let Value::Object(body) = json::parse(
        std::str::from_utf8(&request.body).map_err(|_| Failed(422, "invalid_voice_request"))?,
    )
    .map_err(|_| Failed(422, "invalid_voice_request"))?
    else {
        return Err(Failed(422, "invalid_voice_request"));
    };
    let mut out = Object::new();
    for (key, default, allowed) in [
        ("voice", "960f89fc", &["960f89fc"][..]),
        ("mode", "chat", &["chat", "playback"][..]),
        ("playback_style", "verbatim", &["verbatim", "summary"][..]),
    ] {
        let value = match body.get(key) {
            None => default,
            Some(Value::String(s)) => s,
            _ => return Err(Failed(422, "invalid_voice_request")),
        };
        if !allowed.contains(&value) {
            return Err(Failed(400, "invalid_voice_option"));
        }
        out.insert(key.into(), Value::String(value.into()));
    }
    for key in ["workspace_id", "worker_id", "session_id"] {
        out.insert(
            key.into(),
            optional(&body, key)?
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    // Validate the legacy field's shape, but never use it as an identity.
    optional(&body, "user_id")?;
    Ok(out)
}
/// Keep authoritative target rows locked until room/dispatch/token creation ends.
fn lock_target(
    services: &Services<'_>,
    scope: &Scope,
    metadata: &mut Object,
) -> Result<Option<Session>> {
    let mut workspace = string(metadata, "workspace_id");
    let worker = string(metadata, "worker_id");
    let session = string(metadata, "session_id");
    if workspace.is_none() && session.is_none() {
        if worker.is_some() {
            return Err(Failed(400, "voice_worker_requires_workspace"));
        }
        return Ok(None);
    }
    let tenant = scope
        .tenant
        .as_deref()
        .ok_or(Failed(404, "voice_target_not_found"))?;
    let mut conn = services
        .database
        .connect()
        .map_err(|_| Failed(503, "voice_database_unavailable"))?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.batch(
        "SET LOCAL statement_timeout='10s'; SET LOCAL idle_in_transaction_session_timeout='60s'",
    )
    .map_err(|_| Failed(503, "voice_database_unavailable"))?;
    if let Some(session) = session {
        let row=one(&mut conn,"SELECT jsonb_build_object('workspace_id',s.workspace_id) FROM sessions s WHERE s.id=$1 AND (s.tenant_id=$2 OR s.tenant_id IS NULL) FOR SHARE",&[Some(&session),Some(tenant)])?.ok_or(Failed(404,"voice_target_not_found"))?;
        let actual = string(&row, "workspace_id").ok_or(Failed(404, "voice_target_not_found"))?;
        if workspace.as_ref().is_some_and(|w| w != &actual) {
            return Err(Failed(404, "voice_target_not_found"));
        }
        workspace = Some(actual);
    }
    let id = workspace
        .as_deref()
        .ok_or(Failed(404, "voice_target_not_found"))?;
    let row=one(&mut conn,"SELECT jsonb_build_object('worker_id',worker_id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(id),Some(tenant)])?.ok_or(Failed(404,"voice_target_not_found"))?;
    if worker
        .as_ref()
        .is_some_and(|worker| string(&row, "worker_id").as_ref() != Some(worker))
    {
        return Err(Failed(404, "voice_target_not_found"));
    }
    metadata.insert("workspace_id".into(), Value::String(id.into()));
    Ok(Some(conn))
}
fn token(
    config: &Config,
    scope: &Scope,
    room: &str,
    metadata: &Object,
    out: &mut Object,
) -> Result<()> {
    let now =
        crate::identity::local_tokens::now().map_err(|_| Failed(503, "voice_clock_unavailable"))?;
    let jwt = config.tokens.participant(
        &scope.user,
        room,
        &json::encode(&Value::Object(metadata.clone())),
        now,
    )?;
    let expires = Timestamp::from_epoch_seconds((now + 3600) as f64)
        .map_err(|_| Failed(503, "voice_clock_unavailable"))?
        .isoformat();
    out.insert("access_token".into(), Value::String(jwt));
    out.insert("expires_at".into(), Value::String(expires));
    Ok(())
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: Option<&Config>,
) -> Response {
    if request.path() == VOICES {
        return catalog(request);
    }
    match run(request, identity, &services, config) {
        Ok(r) => r,
        Err(Failed(status, code)) => failure(status, code),
    }
}
fn run(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    config: Option<&Config>,
) -> Result<Response> {
    let create = request.path() == ROOT;
    let (room, state) = if create {
        (String::new(), false)
    } else {
        let rest = request
            .path()
            .strip_prefix("/v1/voice/sessions/")
            .ok_or(Failed(404, "not_found"))?;
        let (rest, state) = rest
            .strip_suffix("/state")
            .map_or((rest, false), |s| (s, true));
        (
            crate::conversations::worker_sync_http::segment(rest)
                .ok_or(Failed(404, "not_found"))?,
            state,
        )
    };
    let action = match (create, state, request.method.as_str()) {
        (true, false, "POST") => "voice:write",
        (false, _, "GET") => "voice:read",
        (false, false, "DELETE") => "voice:delete",
        _ => {
            return Ok(method(if create {
                "POST"
            } else if state {
                "GET"
            } else {
                "GET, DELETE"
            }));
        }
    };
    let scope = authorize(identity, services, action)?;
    let config = config.ok_or(Failed(503, "voice_not_configured"))?;
    let check = || recheck(identity, services, action, &scope);
    if create {
        if request.target != request.path() {
            return Err(Failed(422, "invalid_voice_request"));
        }
        let mut metadata = metadata(request)?;
        let _target_lock = lock_target(services, &scope, &mut metadata)?;
        metadata.insert(
            "codebase_id".into(),
            metadata.get("workspace_id").cloned().unwrap_or(Value::Null),
        );
        metadata.insert(
            "target_worker_id".into(),
            metadata.get("worker_id").cloned().unwrap_or(Value::Null),
        );
        Owner::new(&scope.user, scope.tenant.as_deref())?.stamp(&mut metadata);
        let room = format!(
            "voice-{}",
            crate::ids::Uuid::generate()
                .map_err(|_| Failed(503, "voice_entropy_unavailable"))?
                .simple()
        );
        let text = json::encode(&Value::Object(metadata.clone()));
        let mut out = Object::from([
            ("room_name".into(), Value::String(room.clone())),
            (
                "livekit_url".into(),
                Value::String(config.public_url.clone()),
            ),
            ("user_id".into(), Value::String(scope.user.clone())),
        ]);
        // Prepare the token before any side effect; it is returned only after dispatch.
        token(config, &scope, &room, &metadata, &mut out)?;
        check()?;
        config.client.create_room(&room, &text)?;
        let finish = (|| -> Result<()> {
            check()?;
            config.client.dispatch(&room, &config.agent, &text)?;
            check()?;
            Ok(())
        })();
        if let Err(error) = finish {
            // Only clean up a room still owned by this caller and still authorized.
            if check().is_ok()
                && let Ok(Some(current)) = config.client.room(&room)
                && Owner::new(&scope.user, scope.tenant.as_deref())?
                    .room_metadata(&current)
                    .is_some()
                && check().is_ok()
            {
                let _ = config.client.delete_room(&room);
            }
            return Err(error);
        }
        for key in ["voice", "mode", "playback_style"] {
            out.insert(key.into(), metadata[key].clone());
        }
        return Ok(no_store(Response::json(200, &Value::Object(out))));
    }
    if !request.body.is_empty() {
        return Err(Failed(422, "invalid_voice_request"));
    }
    let mut reconnect = false;
    if let Some((_, query)) = request.target.split_once('?') {
        if state || request.method != "GET" {
            return Err(Failed(422, "invalid_voice_request"));
        }
        let mut seen = false;
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (key, value) = pair
                .split_once('=')
                .ok_or(Failed(422, "invalid_voice_request"))?;
            if key != "user_id" || seen {
                return Err(Failed(422, "invalid_voice_request"));
            }
            seen = true;
            let value = crate::conversations::session_listing_http::decode(value)
                .ok_or(Failed(422, "invalid_voice_request"))?;
            if value.len() > 512 || value.chars().any(char::is_control) {
                return Err(Failed(422, "invalid_voice_request"));
            }
            reconnect = !value.is_empty();
        }
    }
    check()?;
    let info = config
        .client
        .room(&room)?
        .ok_or(Failed(404, "voice_session_not_found"))?;
    let metadata = Owner::new(&scope.user, scope.tenant.as_deref())?
        .room_metadata(&info)
        .ok_or(Failed(404, "voice_session_not_found"))?;
    check()?;
    if request.method == "DELETE" {
        config.client.delete_room(&room)?;
        check()?;
        return Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("room_name".into(), Value::String(room)),
            ])),
        )));
    }
    if state {
        let participants = config.client.participants(&room)?;
        check()?;
        return Ok(no_store(Response::json(
            200,
            &Value::String(agent_state(&participants).into()),
        )));
    }
    let mut out = Object::from([
        ("room_name".into(), Value::String(room.clone())),
        ("status".into(), Value::String("active".into())),
        (
            "livekit_url".into(),
            Value::String(config.public_url.clone()),
        ),
    ]);
    for key in [
        "voice",
        "mode",
        "playback_style",
        "workspace_id",
        "worker_id",
        "session_id",
        "user_id",
    ] {
        out.insert(
            key.into(),
            metadata.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    for (outkey, camel, snake) in [
        ("num_participants", "numParticipants", "num_participants"),
        ("created_at", "creationTime", "creation_time"),
    ] {
        let value = info.get(camel).or_else(|| info.get(snake));
        let number = match value {
            None => 0,
            Some(Value::Number(n)) => n
                .as_str()
                .parse::<u64>()
                .map_err(|_| Failed(503, "invalid_voice_receipt"))?,
            Some(Value::String(s)) => s
                .parse::<u64>()
                .map_err(|_| Failed(503, "invalid_voice_receipt"))?,
            _ => return Err(Failed(503, "invalid_voice_receipt")),
        };
        out.insert(outkey.into(), Value::from(number));
    }
    if reconnect {
        token(config, &scope, &room, &metadata, &mut out)?;
    }
    check()?;
    Ok(no_store(Response::json(200, &Value::Object(out))))
}
