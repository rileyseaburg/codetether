//! Existing agent provenance trailer protocol; not proof of a Forgejo commit signer.
use super::remediation::Request;
use crate::{hash, json::Value};
use std::collections::BTreeMap;

const ORDER: [&str; 13] = [
    "CodeTether-Provenance-ID",
    "CodeTether-Session-ID",
    "CodeTether-Task-ID",
    "CodeTether-Run-ID",
    "CodeTether-Attempt-ID",
    "CodeTether-Tenant-ID",
    "CodeTether-Agent-Identity",
    "CodeTether-Agent-Name",
    "CodeTether-Origin",
    "CodeTether-Worker-ID",
    "CodeTether-Key-ID",
    "CodeTether-GitHub-Installation-ID",
    "CodeTether-GitHub-App-ID",
];
const REQUIRED: [usize; 7] = [0, 1, 5, 6, 7, 8, 10];
const SIGNATURE: &str = "CodeTether-Signature";

/// Operator-owned key binding. Never derive this from the incoming request.
pub struct Key<'a> {
    pub id: &'a str,
    pub secret: &'a [u8],
    pub tenant: &'a str,
    pub agent: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Configuration,
    Binding,
    Signature,
}

/// Verifies the existing newline-delimited HMAC payload against an independent
/// key binding and the accepted request. Does not authenticate the message's
/// origin, current PR head, Forgejo author, or finding checklist.
pub fn verify(message: &str, request: &Request, tenant: &str, key: &Key<'_>) -> Result<(), Error> {
    if key.secret.is_empty()
        || key.secret.len() > 65536
        || [key.id, key.tenant, key.agent]
            .iter()
            .any(|s| s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control))
    {
        return Err(Error::Configuration);
    }
    if message.len() > 1024 * 1024 || message.contains('\0') {
        return Err(Error::Invalid);
    }
    let mut fields = BTreeMap::new();
    for line in message.lines() {
        let Some((label, value)) = line.split_once(':') else {
            continue;
        };
        if !ORDER.contains(&label) && label != SIGNATURE {
            continue;
        }
        let value = value.trim();
        if value.is_empty()
            || value.len() > 4096
            || value.chars().any(char::is_control)
            || fields.insert(label, value).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    if REQUIRED.iter().any(|&i| !fields.contains_key(ORDER[i])) {
        return Err(Error::Invalid);
    }
    let claims = request.claimed_metadata();
    for (label, claim) in [
        (ORDER[0], "author_provenance_id"),
        (ORDER[1], "resume_session_id"),
        (ORDER[6], "target_agent_name"),
    ] {
        if claims.get(claim) != Some(&Value::String(fields[label].into())) {
            return Err(Error::Binding);
        }
    }
    if fields[ORDER[5]] != tenant
        || tenant != key.tenant
        || fields[ORDER[6]] != key.agent
        || fields[ORDER[10]] != key.id
    {
        return Err(Error::Binding);
    }
    let signature = fields.get(SIGNATURE).ok_or(Error::Invalid)?;
    if signature.len() != 64 || !signature.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let payload = ORDER
        .iter()
        .map(|label| fields.get(label).copied().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let expected = hash::hmac(key.secret, payload.as_bytes());
    let mut diff = 0u8;
    for (byte, pair) in expected
        .iter()
        .zip(signature.as_bytes().as_chunks::<2>().0.iter())
    {
        let nibble = |v: u8| {
            if v.is_ascii_digit() {
                v - b'0'
            } else {
                v.to_ascii_lowercase() - b'a' + 10
            }
        };
        diff |= std::hint::black_box(byte ^ (nibble(pair[0]) * 16 + nibble(pair[1])));
    }
    if diff != 0 {
        return Err(Error::Signature);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const AGENT: &str = "ctforgejo_9e1fbe45a595b21bd9146db4a011cae0de38f193";
    fn request() -> Request {
        let Value::Object(mut fields)=crate::json::parse(r#"{"repository":"owner/repo","pull_request_number":7,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","prompt":"Fix","target_agent_name":"placeholder","resume_session_id":"author-session","context_id":"context:1","author_provenance_id":"ctprov_1234567890abcdef","forgejo_author_login":"author","git_signer":"forgejo:author","blocking_findings":1,"nonblocking_findings":0,"finding_ids":["chunk-1-finding-1"]}"#).unwrap() else {panic!()};
        fields.insert("target_agent_name".into(), Value::String(AGENT.into()));
        Request::parse(fields).unwrap()
    }
    fn key() -> Key<'static> {
        Key {
            id: "author-key",
            secret: b"test-provenance-secret",
            tenant: "tenant",
            agent: AGENT,
        }
    }
    fn message() -> String {
        format!(
            "Commit message\n\nCodeTether-Provenance-ID: ctprov_1234567890abcdef\nCodeTether-Session-ID: author-session\nCodeTether-Tenant-ID: tenant\nCodeTether-Agent-Identity: {AGENT}\nCodeTether-Agent-Name: author\nCodeTether-Origin: worker\nCodeTether-Key-ID: author-key\nCodeTether-Signature: 72bc4744ef5ec3461ed0279c9a0d716d12b87d29e711dd8f6263cfe7149005be\n"
        )
    }
    #[test]
    fn matches_existing_agent_signer_vector() {
        assert_eq!(verify(&message(), &request(), "tenant", &key()), Ok(()));
    }
    #[test]
    fn binds_tenant_agent_session_and_key() {
        for (old, new) in [
            ("author-session", "other-session"),
            ("ctprov_1234567890abcdef", "ctprov_0000000000000000"),
            ("tenant", "other"),
            (AGENT, "other-agent"),
            ("author-key", "other-key"),
        ] {
            assert_eq!(
                verify(&message().replace(old, new), &request(), "tenant", &key()),
                Err(Error::Binding)
            );
        }
        assert_eq!(
            verify(&message(), &request(), "other", &key()),
            Err(Error::Binding)
        );
        assert_eq!(
            verify(
                &message(),
                &request(),
                "tenant",
                &Key {
                    secret: b"wrong",
                    ..key()
                }
            ),
            Err(Error::Signature)
        );
    }
    #[test]
    fn rejects_ambiguous_missing_and_tampered_trailers() {
        for tail in [
            "CodeTether-Session-ID: author-session\n",
            "CodeTether-Task-ID: a\nCodeTether-Task-ID: b\n",
            "CodeTether-Task-ID: \n",
        ] {
            assert_eq!(
                verify(&(message() + tail), &request(), "tenant", &key()),
                Err(Error::Invalid)
            );
        }
        assert_eq!(
            verify(
                &message().replace("CodeTether-Origin: worker\n", ""),
                &request(),
                "tenant",
                &key()
            ),
            Err(Error::Invalid)
        );
        for tail in [
            "CodeTether-Task-ID: task\n",
            "CodeTether-Run-ID: run\n",
            "CodeTether-Worker-ID: worker\n",
        ] {
            assert_eq!(
                verify(&(message() + tail), &request(), "tenant", &key()),
                Err(Error::Signature)
            );
        }
        assert_eq!(
            verify(
                &message().replace(
                    "CodeTether-Agent-Name: author",
                    "CodeTether-Agent-Name: other"
                ),
                &request(),
                "tenant",
                &key()
            ),
            Err(Error::Signature)
        );
    }
}
