use crate::{
    http,
    identity::jwt,
    json::{self, Object, Value},
    livekit::{
        Client, Error, Tokens,
        ownership::{Owner, agent_state},
    },
};
use std::{
    io::{BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
fn object(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else {
        panic!()
    };
    o
}
fn claims(token: &str) -> Object {
    let parts: Vec<_> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(
        String::from_utf8(jwt::decode(parts[0], 1024).unwrap()).unwrap(),
        r#"{"alg":"HS256","typ":"JWT"}"#
    );
    object(&String::from_utf8(jwt::decode(parts[1], 32768).unwrap()).unwrap())
}
#[test]
fn participant_token_matches_independent_hmac_and_limited_grants() {
    let token = Tokens::new("test-key", b"test-secret")
        .unwrap()
        .participant("user", "voice-room", r#"{"tenant_id":"tenant"}"#, 100)
        .unwrap();
    assert_eq!(
        token,
        include_str!("../../tests/fixtures/livekit-participant.jwt").trim()
    );
    let c = claims(&token);
    assert_eq!(c.get("sub"), Some(&Value::String("user".into())));
    assert_eq!(c.get("exp"), Some(&Value::from(3700u64)));
    let Some(Value::Object(video)) = c.get("video") else {
        panic!()
    };
    for denied in [
        "roomAdmin",
        "canPublishData",
        "canUpdateOwnMetadata",
        "recorder",
    ] {
        assert_eq!(video.get(denied), Some(&Value::Bool(false)));
    }
    assert!(!c.contains_key("kind"));
    assert!(Tokens::new("key", b"").is_err());
    assert!(
        Tokens::new("key", b"secret")
            .unwrap()
            .participant("", "r", "", 100)
            .is_err()
    );
    assert!(
        Tokens::new("key", b"secret")
            .unwrap()
            .participant("u", "r", "", u64::MAX)
            .is_err()
    );
}
#[test]
fn twirp_methods_use_short_lived_minimal_service_grants() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "test-key",
        b"test-secret",
        Duration::from_secs(2),
    )
    .unwrap();
    let server = thread::spawn(move || {
        for (method, grant, response) in [
            (
                "RoomService/CreateRoom",
                "roomCreate",
                r#"{"name":"room","sid":"RM_1"}"#,
            ),
            (
                "RoomService/ListRooms",
                "roomList",
                r#"{"rooms":[{"name":"room","sid":"RM_1"}]}"#,
            ),
            (
                "AgentDispatchService/CreateDispatch",
                "roomAdmin",
                r#"{"room":"room","agentName":"agent","id":"AD_1"}"#,
            ),
            (
                "RoomService/ListParticipants",
                "roomAdmin",
                r#"{"participants":[{"kind":"AGENT"}]}"#,
            ),
            ("RoomService/DeleteRoom", "roomCreate", r#"{}"#),
        ] {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(request.target, format!("/twirp/livekit.{method}"));
            let auth = std::str::from_utf8(request.header_values("authorization").next().unwrap())
                .unwrap();
            let c = claims(auth.strip_prefix("Bearer ").unwrap());
            assert_eq!(c.get("iss"), Some(&Value::String("test-key".into())));
            assert!(!c.contains_key("sub"));
            let Some(Value::Object(video)) = c.get("video") else {
                panic!()
            };
            assert_eq!(video.get(grant), Some(&Value::Bool(true)));
            assert_eq!(video.len(), if grant == "roomAdmin" { 2 } else { 1 });
            if grant == "roomAdmin" {
                assert_eq!(video.get("room"), Some(&Value::String("room".into())));
            }
            let n = |key| match c.get(key).unwrap() {
                Value::Number(n) => n.as_str().parse::<u64>().unwrap(),
                _ => panic!(),
            };
            assert_eq!(n("exp") - n("nbf"), 60);
            let body = object(std::str::from_utf8(&request.body).unwrap());
            if method.ends_with("CreateRoom") {
                assert_eq!(body.get("departure_timeout"), Some(&Value::from(60u64)));
            }
            if method.ends_with("CreateDispatch") {
                assert_eq!(body.get("agent_name"), Some(&Value::String("agent".into())));
            }
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        }
    });
    client.create_room("room", "{}").unwrap();
    client.room("room").unwrap().unwrap();
    client.dispatch("room", "agent", "{}").unwrap();
    assert_eq!(client.participants("room").unwrap().len(), 1);
    client.delete_room("room").unwrap();
    server.join().unwrap();
}
fn response(status: u16, body: &str, mutation: bool) -> Result<(), Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        listener.local_addr().unwrap(),
        "key",
        b"secret",
        Duration::from_secs(2),
    )
    .unwrap();
    let body = body.to_owned();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket);
        http::read_request(&mut reader).unwrap();
        write!(
            reader.get_mut(),
            "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let result = if mutation {
        client.create_room("room", "{}").map(|_| ())
    } else {
        client.room("room").map(|_| ())
    };
    server.join().unwrap();
    result
}
#[test]
fn ambiguous_mutations_and_malformed_reads_are_not_successes() {
    for (status, body) in [
        (200, "{}"),
        (200, "[]"),
        (200, r#"{"name":"wrong","sid":"id"}"#),
        (302, "{}"),
        (503, "{}"),
        (200, "garbage"),
    ] {
        assert_eq!(response(status, body, true), Err(Error::OutcomeUnknown));
    }
    assert_eq!(response(403, "{}", true), Err(Error::Rejected(403)));
    for body in [
        r#"{"rooms":null}"#,
        r#"{"rooms":[{"name":"wrong"}]}"#,
        r#"{"rooms":[1]}"#,
    ] {
        assert_eq!(response(200, body, false), Err(Error::Unavailable));
    }
    assert_eq!(response(200, "{}", false), Ok(()));
    assert!(
        Client::new(
            "192.168.1.1:7880".parse().unwrap(),
            "key",
            b"secret",
            Duration::from_secs(2)
        )
        .is_err()
    );
}
#[test]
fn room_ownership_requires_verified_user_tenant_and_version() {
    let owner = Owner::new("user", Some("tenant")).unwrap();
    let mut meta = object(r#"{"user_id":"spoofed","voice":"960f89fc"}"#);
    owner.stamp(&mut meta);
    let room = Object::from([(
        "metadata".into(),
        Value::String(json::encode(&Value::Object(meta.clone()))),
    )]);
    assert_eq!(owner.room_metadata(&room), Some(meta));
    assert!(
        Owner::new("other", Some("tenant"))
            .unwrap()
            .room_metadata(&room)
            .is_none()
    );
    assert!(
        Owner::new("user", Some("other"))
            .unwrap()
            .room_metadata(&room)
            .is_none()
    );
    assert!(
        Owner::new("user", None)
            .unwrap()
            .room_metadata(&room)
            .is_none()
    );
    for metadata in [
        "{}",
        r#"{"user_id":"user","tenant_id":"tenant","ownership_version":2}"#,
        "null",
        "broken",
    ] {
        assert!(
            owner
                .room_metadata(&Object::from([(
                    "metadata".into(),
                    Value::String(metadata.into())
                )]))
                .is_none()
        );
    }
}
#[test]
fn only_server_agent_kind_can_supply_state() {
    let fake = object(
        r#"{"kind":"STANDARD","metadata":"agent","attributes":{"lk.agent.state":"speaking"}}"#,
    );
    assert_eq!(agent_state(std::slice::from_ref(&fake)), "idle");
    let agent = object(r#"{"kind":"AGENT","attributes":{"lk.agent.state":"thinking"}}"#);
    assert_eq!(agent_state(&[fake, agent.clone()]), "thinking");
    assert_eq!(agent_state(&[agent.clone(), agent]), "unknown");
    assert_eq!(
        agent_state(&[object(
            r#"{"kind":4,"attributes":{"lk.agent.state":"tool_calling"}}"#
        )]),
        "tool_calling"
    );
    assert_eq!(
        agent_state(&[object(
            r#"{"kind":"AGENT","attributes":{"lk.agent.state":"made-up"}}"#
        )]),
        "unknown"
    );
}

#[test]
fn media_roles_and_ttl_preserve_the_legacy_token_contract() {
    use super::Role;
    let tokens = Tokens::new("key", b"secret").unwrap();
    for (name, role, admin, publish, data, metadata) in [
        ("ADMIN", Role::Admin, true, true, true, true),
        ("moderator", Role::Moderator, false, true, true, true),
        ("publisher", Role::Publisher, false, true, true, false),
        ("participant", Role::Participant, false, true, false, false),
        ("viewer", Role::Viewer, false, false, false, false),
        ("unknown", Role::Participant, false, true, false, false),
    ] {
        assert_eq!(Role::from_name(name), role);
        let c = claims(&tokens.join("owner", "room", role, None, 1440, 100).unwrap());
        assert_eq!(c["exp"], Value::from(86500u64));
        assert!(!c.contains_key("metadata"));
        let Value::Object(video) = &c["video"] else {
            panic!()
        };
        for (key, expected) in [
            ("roomAdmin", admin),
            ("canPublish", publish),
            ("canPublishData", data),
            ("canUpdateOwnMetadata", metadata),
            ("recorder", admin),
        ] {
            assert_eq!(video[key], Value::Bool(expected));
        }
        assert_eq!(video["room"], Value::String("room".into()));
    }
    for ttl in [0, 1441, u64::MAX] {
        assert_eq!(
            tokens.join("owner", "room", Role::Admin, None, ttl, 100),
            Err(Error::Invalid)
        );
    }
}
