use super::*;
use crate::{hash, http::Header};
const BODY: &str = r#"{"state":"failure","sha":"0123456789012345678901234567890123456789","context":"ci/test","description":"tests failed","target_url":"https://ci.example/run/1","repository":{"full_name":"owner/repo","token":"do-not-retain"},"sender":{"login":"builder"}}"#;
fn request(body: &str) -> Request {
    let signature: String = hash::hmac(b"secret", body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Request {
        method: "POST".into(),
        target: "/v1/webhooks/forgejo".into(),
        headers: vec![
            Header {
                name: "X-Forgejo-Event".into(),
                value: b"status".to_vec(),
            },
            Header {
                name: "X-Forgejo-Signature".into(),
                value: signature.into_bytes(),
            },
        ],
        trailers: vec![],
        body: body.as_bytes().to_vec(),
    }
}
fn parse(body: &str) -> Result<Option<Event>, Error> {
    verify(
        &request(body),
        b"secret",
        &Mentions::new("custom-bot", "other-bot"),
    )
}
#[test]
fn retains_only_failed_status_intent_after_authentication() {
    for state in ["failure", "ERROR", "warning"] {
        let event = parse(&BODY.replace("failure", state)).unwrap().unwrap();
        assert_eq!(event.repository(), "owner/repo");
        assert_eq!(event.head(), "0123456789012345678901234567890123456789");
        assert_eq!(event.context(), "ci/test");
        assert_eq!(event.state(), state.to_ascii_lowercase());
        assert_eq!(event.description(), "tests failed");
        assert_eq!(event.target_url(), "https://ci.example/run/1");
        assert!(!format!("{event:?}").contains("do-not-retain"));
    }
    let original = parse(BODY).unwrap().unwrap();
    let changed = parse(&BODY.replace("tests failed", "another failure"))
        .unwrap()
        .unwrap();
    assert_ne!(original.digest(), changed.digest());
    let mut tampered = request(BODY);
    tampered.body.push(b' ');
    assert!(matches!(
        verify(&tampered, b"secret", &Mentions::new("", "")),
        Err(Error::Signature)
    ));
}
#[test]
fn ignores_nonfailed_and_self_generated_events() {
    for state in ["pending", "success"] {
        assert!(parse(&BODY.replace("failure", state)).unwrap().is_none());
    }
    for bot in ["codetether", "codetether-bot", "custom-bot", "other-bot"] {
        assert!(parse(&BODY.replace("builder", bot)).unwrap().is_none());
    }
    for context in [
        "CodeTether / Harvester Review",
        "codetether/review",
        "CodeTether PR Review",
        "codetether review",
    ] {
        assert!(parse(&BODY.replace("ci/test", context)).unwrap().is_none());
    }
}
#[test]
fn rejects_malformed_identity_ambiguous_headers_and_duplicate_keys() {
    for body in [
        BODY.replace("owner/repo", "owner/../repo"),
        BODY.replace("0123456789012345678901234567890123456789", "not-a-sha"),
        BODY.replace("\"context\":\"ci/test\"", "\"context\":42"),
        BODY.replace(
            "\"state\":\"failure\"",
            "\"state\":\"failure\",\"state\":\"success\"",
        ),
    ] {
        assert!(parse(&body).is_err());
    }
    let mut ambiguous = request(BODY);
    ambiguous.headers.push(Header {
        name: "X-Gitea-Event".into(),
        value: b"pull_request".to_vec(),
    });
    assert!(matches!(
        verify(&ambiguous, b"secret", &Mentions::new("", "")),
        Err(Error::Invalid)
    ));
}
