//! Media agent commands through the existing authenticated MCP transport.
use super::{
    loop_http::Services,
    voice_http::{self, Config, Failed},
};
use crate::{
    json::{self, Object, Value},
    livekit::{
        Role,
        media::{self, Action},
        ownership::Owner,
    },
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn definition() -> Value {
    json::parse(r#"{"name":"media_session","description":"Create, join, or inspect a LiveKit media room owned by your authenticated user and tenant. Commands include 'create room MyRoom', 'join room MyRoom', and 'room info MyRoom'. Text never selects another user identity. Room listing is not supported.","inputSchema":{"type":"object","properties":{"command":{"type":"string","minLength":1,"maxLength":16384}},"required":["command"],"additionalProperties":false}}"#).expect("static media schema")
}
pub fn invoke(
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: Option<&Config>,
) -> Result<Object, HandlerError> {
    match run(args, identity, &services, config) {
        Ok(body) => super::mcp_registry::output(false, body),
        Err(Failed(400 | 422, _)) => Err(HandlerError::InvalidParams),
        Err(Failed(401, _)) => Err(HandlerError::Unauthorized),
        Err(Failed(403, _)) => Err(HandlerError::Forbidden),
        Err(Failed(404, _)) => super::mcp_registry::output(
            true,
            Object::from([("error".into(), Value::String("Media room not found".into()))]),
        ),
        Err(_) => Err(HandlerError::Unavailable),
    }
}
fn run(
    args: &Object,
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    config: Option<&Config>,
) -> Result<Object, Failed> {
    let Some(Value::String(text)) = args.get("command") else {
        return Err(Failed(422, "invalid_media_command"));
    };
    if args.len() != 1 || text.trim().is_empty() {
        return Err(Failed(422, "invalid_media_command"));
    }
    let command = media::parse(text).map_err(|_| Failed(422, "invalid_media_command"))?;
    let permission = if matches!(command.action, Action::Create | Action::Join) {
        "voice:write"
    } else {
        "voice:read"
    };
    let scope = voice_http::authorize(identity, services, permission)?;
    let check = || -> Result<(), Failed> {
        voice_http::recheck(identity, services, permission, &scope)?;
        if matches!(command.action, Action::Create | Action::Join) && command.role == Role::Admin {
            voice_http::recheck(identity, services, "voice:delete", &scope)?;
        }
        Ok(())
    };
    if command.action == Action::Help {
        return message(
            "Available commands: create room MyRoom; join room MyRoom; room info MyRoom.",
            None,
        );
    }
    if command.action == Action::List {
        return message(
            "Room listing is not supported. Join or inspect a room by name.",
            None,
        );
    }
    let room = match command.room {
        Some(room) => room,
        None if command.action == Action::Create => format!(
            "room-{}",
            crate::ids::Uuid::generate()
                .map_err(|_| Failed(503, "entropy_unavailable"))?
                .simple()
        ),
        None => return message("Please specify a room name.", None),
    };
    let config = config.ok_or(Failed(503, "voice_not_configured"))?;
    let owner = Owner::new(&scope.user, scope.tenant.as_deref())?;
    check()?;
    let info = match config.client.room(&room)? {
        Some(info) => info,
        None if command.action == Action::Create => {
            let mut metadata = Object::from([
                ("created_by".into(), Value::String(scope.user.clone())),
                ("a2a_agent".into(), Value::String("media".into())),
            ]);
            owner.stamp(&mut metadata);
            check()?;
            config
                .client
                .create_room(&room, &json::encode(&Value::Object(metadata)))?
        }
        None => return Err(Failed(404, "media_room_not_found")),
    };
    // CreateRoom can return a room concurrently created by another caller.
    if owner.room_metadata(&info).is_none() {
        return Err(Failed(404, "media_room_not_found"));
    }
    check()?;
    if command.action == Action::Info {
        let participants = config.client.participants(&room)?;
        check()?;
        let identities: Vec<_> = participants
            .iter()
            .filter_map(|p| match p.get("identity") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let text = format!(
            "Room Information for '{room}':\n- Current Participants: {}\n- Participants: {}",
            participants.len(),
            if identities.is_empty() {
                "None".into()
            } else {
                identities.join(", ")
            }
        );
        return message(&text, Some(info));
    }
    let now = crate::identity::local_tokens::now().map_err(|_| Failed(503, "clock_unavailable"))?;
    let metadata = format!("A2A participant {}", scope.user);
    let token = config
        .tokens
        .join(&scope.user, &room, command.role, Some(&metadata), 60, now)?;
    let expires = Timestamp::from_epoch_seconds((now + 3600) as f64)
        .map_err(|_| Failed(503, "clock_unavailable"))?
        .isoformat();
    let mut data = Object::from([
        ("room_name".into(), Value::String(room.clone())),
        (
            "join_url".into(),
            Value::String(
                config
                    .public_url
                    .replacen("wss://", "https://", 1)
                    .replacen("ws://", "http://", 1),
            ),
        ),
        ("access_token".into(), Value::String(token)),
        (
            "participant_identity".into(),
            Value::String(scope.user.clone()),
        ),
        ("role".into(), Value::String(command.role.as_str().into())),
        ("expires_at".into(), Value::String(expires)),
    ]);
    if command.action == Action::Create {
        data.insert(
            "room_sid".into(),
            info.get("sid").cloned().unwrap_or(Value::Null),
        );
        data.insert(
            "max_participants".into(),
            info.get("maxParticipants")
                .or_else(|| info.get("max_participants"))
                .cloned()
                .unwrap_or(Value::from(50u64)),
        );
    }
    check()?;
    message(
        &if command.action == Action::Create {
            format!("Media session created successfully! Room: {room}")
        } else {
            format!(
                "Access granted to room '{room}' as {}",
                command.role.as_str()
            )
        },
        Some(data),
    )
}
fn message(text: &str, data: Option<Object>) -> Result<Object, Failed> {
    let mut parts = vec![Value::Object(Object::from([
        ("kind".into(), Value::String("text".into())),
        ("text".into(), Value::String(text.into())),
    ]))];
    if let Some(data) = data {
        parts.push(Value::Object(Object::from([
            ("kind".into(), Value::String("data".into())),
            ("data".into(), Value::Object(data)),
        ])));
    }
    Ok(Object::from([(
        "message".into(),
        Value::Object(Object::from([
            ("role".into(), Value::String("agent".into())),
            ("parts".into(), Value::Array(parts)),
        ])),
    )]))
}
