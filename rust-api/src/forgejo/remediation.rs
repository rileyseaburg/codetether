//! Author-directed review remediation input. Validation is not provenance verification.
use crate::json::{Object, Value};
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;
#[derive(Debug)]
pub struct Request {
    fields: Object,
}
impl Request {
    pub fn parse(mut fields: Object) -> Result<Self, Invalid> {
        let repository = string(&fields, "repository")?;
        if repository.len() > 255 {
            return Err(Invalid);
        }
        let (owner, repo) = repository.split_once('/').ok_or(Invalid)?;
        if !repo_component(owner) || !repo_component(repo) {
            return Err(Invalid);
        }
        integer(&fields, "pull_request_number", 1, i64::MAX as u64)?;
        let head = string(&fields, "head_sha")?;
        if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Invalid);
        }
        let head = head.to_ascii_lowercase();
        let prompt = string(&fields, "prompt")?;
        if prompt.is_empty()
            || prompt.len() > 2_000_000
            || prompt.chars().count() > 500_000
            || prompt.contains('\0')
        {
            return Err(Invalid);
        }
        for key in [
            "target_agent_name",
            "resume_session_id",
            "context_id",
            "forgejo_author_login",
        ] {
            let value = string(&fields, key)?;
            if value.is_empty()
                || value.len() > 128
                || !value.as_bytes()[0].is_ascii_alphanumeric()
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:@-".contains(&b))
            {
                return Err(Invalid);
            }
        }
        let provenance = string(&fields, "author_provenance_id")?
            .strip_prefix("ctprov_")
            .ok_or(Invalid)?;
        if !(16..=80).contains(&provenance.len())
            || !provenance
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err(Invalid);
        }
        let signer = string(&fields, "git_signer")?;
        if signer.is_empty()
            || signer.len() > 1020
            || signer.chars().count() > 255
            || signer.chars().any(char::is_control)
        {
            return Err(Invalid);
        }
        let blocking = integer(&fields, "blocking_findings", 0, 1000)?;
        let nonblocking = integer(&fields, "nonblocking_findings", 0, 1000)?;
        let Some(Value::Array(findings)) = fields.get("finding_ids") else {
            return Err(Invalid);
        };
        if findings.is_empty()
            || findings.len() > 2000
            || findings.len() as u64 != blocking + nonblocking
        {
            return Err(Invalid);
        }
        let mut seen = BTreeSet::new();
        for finding in findings {
            let Value::String(id) = finding else {
                return Err(Invalid);
            };
            if id.len() > 128 || !seen.insert(id) {
                return Err(Invalid);
            }
            let Some((chunk, number)) = id
                .strip_prefix("chunk-")
                .and_then(|v| v.split_once("-finding-"))
            else {
                return Err(Invalid);
            };
            if !positive_digits(chunk) || !positive_digits(number) {
                return Err(Invalid);
            }
        }
        // Unknown fields, especially provenance_verified or a destination, cannot
        // enter the later trusted admission payload through this request.
        const KEYS: [&str; 13] = [
            "repository",
            "pull_request_number",
            "head_sha",
            "prompt",
            "target_agent_name",
            "resume_session_id",
            "context_id",
            "author_provenance_id",
            "forgejo_author_login",
            "git_signer",
            "blocking_findings",
            "nonblocking_findings",
            "finding_ids",
        ];
        if fields.len() != KEYS.len() || fields.keys().any(|key| !KEYS.contains(&key.as_str())) {
            return Err(Invalid);
        }
        fields.insert("head_sha".into(), Value::String(head));
        Ok(Self { fields })
    }
    /// Canonical input for durable replay; contains unverified claims.
    pub fn to_value(&self) -> Value {
        Value::Object(self.fields.clone())
    }
    pub fn repository(&self) -> &str {
        string(&self.fields, "repository").expect("validated request")
    }
    pub fn head(&self) -> &str {
        string(&self.fields, "head_sha").expect("validated request")
    }
    pub fn pull_request(&self) -> u64 {
        integer(&self.fields, "pull_request_number", 1, i64::MAX as u64).expect("validated request")
    }
    pub fn prompt(&self) -> &str {
        string(&self.fields, "prompt").expect("validated request")
    }
    pub fn idempotency_key(&self) -> String {
        format!("review-remediation:{}", self.head())
    }
    /// Current review producer's Git SHA-1 blob identifier, scoped to repository
    /// and PR. This identifier is not a proof of author or session ownership.
    pub fn conversation_id(&self) -> String {
        let content = format!("{}#{}", self.repository(), self.pull_request());
        let mut blob = format!("blob {}\0", content.len()).into_bytes();
        blob.extend_from_slice(content.as_bytes());
        let digest: String = super::owner_identity::sha1(&blob)
            .iter()
            .take(10)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("forgejo_pr_{}_{}", self.pull_request(), digest)
    }

    pub fn has_bound_conversation(&self) -> bool {
        string(&self.fields, "context_id").expect("validated request") == self.conversation_id()
    }
    /// Stable remote creation intent, suitable for persistence before sending.
    /// Provenance remains a claim until checked by the admission layer.
    pub fn creation_payload(&self) -> Value {
        let mut metadata = self.claimed_metadata();
        metadata.insert("source".into(), Value::String("forgejo-pr-review".into()));
        metadata.insert("workflow_stage".into(), Value::String("remediate".into()));
        metadata.insert("preserve_session_workspace".into(), Value::Bool(true));
        Value::Object(Object::from([
            (
                "operation".into(),
                Value::String("review-remediation".into()),
            ),
            ("prompt".into(), Value::String(self.prompt().into())),
            ("issue_index".into(), 0_u64.into()),
            ("pull_request_index".into(), self.pull_request().into()),
            ("head_sha".into(), Value::String(self.head().into())),
            (
                "idempotency_key".into(),
                Value::String(self.idempotency_key()),
            ),
            ("metadata".into(), Value::Object(metadata)),
        ]))
    }
    /// Claims only. Admission must verify author/session ownership separately.
    pub fn claimed_metadata(&self) -> Object {
        let mut out = Object::new();
        for key in [
            "target_agent_name",
            "resume_session_id",
            "context_id",
            "author_provenance_id",
            "forgejo_author_login",
            "git_signer",
        ] {
            out.insert(key.into(), self.fields[key].clone());
        }
        out.insert("conversation_id".into(), self.fields["context_id"].clone());
        for (input, output) in [
            ("blocking_findings", "review_blocking_findings"),
            ("nonblocking_findings", "review_nonblocking_findings"),
            ("finding_ids", "review_finding_ids"),
        ] {
            out.insert(output.into(), self.fields[input].clone());
        }
        out
    }
}
fn string<'a>(fields: &'a Object, key: &str) -> Result<&'a str, Invalid> {
    match fields.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Invalid),
    }
}
fn integer(fields: &Object, key: &str, min: u64, max: u64) -> Result<u64, Invalid> {
    match fields.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n >= min && *n <= max)
            .ok_or(Invalid),
        _ => Err(Invalid),
    }
}
fn repo_component(s: &str) -> bool {
    !s.is_empty()
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}
fn positive_digits(s: &str) -> bool {
    !s.is_empty() && matches!(s.as_bytes()[0], b'1'..=b'9') && s.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fields() -> Object {
        let Value::Object(fields)=crate::json::parse(r#"{"repository":"owner/repo","pull_request_number":7,"head_sha":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","prompt":"Fix the reported parser defect","target_agent_name":"worker-1","resume_session_id":"session:1","context_id":"context:1","author_provenance_id":"ctprov_0123456789abcdef","forgejo_author_login":"author","git_signer":"SHA256:signer","blocking_findings":1,"nonblocking_findings":0,"finding_ids":["chunk-1-finding-1"]}"#).unwrap() else{panic!()};
        fields
    }
    #[test]
    fn validates_claims_without_turning_them_into_authority() {
        let request = Request::parse(fields()).unwrap();
        assert_eq!(request.repository(), "owner/repo");
        assert_eq!(request.pull_request(), 7);
        assert_eq!(request.head(), "a".repeat(40));
        assert_eq!(
            request.idempotency_key(),
            format!("review-remediation:{}", "a".repeat(40))
        );
        let claims = request.claimed_metadata();
        assert_eq!(claims["conversation_id"], claims["context_id"]);
        assert!(!claims.contains_key("provenance_verified"));
        assert!(!claims.contains_key("prompt"));
    }
    #[test]
    fn conversation_matches_current_git_blob_protocol_and_is_stable_across_heads() {
        // Independently obtained with: printf 'owner/repo#7' | git hash-object --stdin
        let expected = "forgejo_pr_7_4b7ac3b8dcf3e10797ad";
        let mut f = fields();
        assert_eq!(
            Request::parse(f.clone()).unwrap().conversation_id(),
            expected
        );
        assert!(!Request::parse(f.clone()).unwrap().has_bound_conversation());
        f.insert("context_id".into(), Value::String(expected.into()));
        assert!(Request::parse(f.clone()).unwrap().has_bound_conversation());
        f.insert("head_sha".into(), Value::String("b".repeat(40)));
        f.insert(
            "target_agent_name".into(),
            Value::String("another-author".into()),
        );
        assert!(Request::parse(f.clone()).unwrap().has_bound_conversation());
        for (key, value) in [
            ("repository", Value::String("other/repo".into())),
            ("pull_request_number", 8_u64.into()),
        ] {
            let mut changed = f.clone();
            changed.insert(key.into(), value);
            assert!(!Request::parse(changed).unwrap().has_bound_conversation());
        }
    }
    #[test]
    fn rejects_unsafe_or_ambiguous_routing() {
        for (key, bad) in [
            ("repository", "owner/../repo"),
            ("repository", "https://host/repo"),
            ("target_agent_name", "-worker"),
            ("resume_session_id", "bad session"),
            ("git_signer", "signer\nInjected"),
            ("author_provenance_id", "ctprov_short"),
            ("head_sha", "not-a-head"),
        ] {
            let mut f = fields();
            f.insert(key.into(), Value::String(bad.into()));
            assert!(Request::parse(f).is_err(), "{key}");
        }
        let mut f = fields();
        f.insert("provenance_verified".into(), Value::Bool(true));
        assert!(Request::parse(f).is_err());
    }
    #[test]
    fn checklist_requires_unique_stable_ids_and_exact_counts() {
        for ids in [
            vec![],
            vec!["chunk-0-finding-1"],
            vec!["chunk-1-finding-01"],
            vec!["chunk-1-finding-1", "chunk-1-finding-1"],
            vec!["chunk-1-finding-1", "chunk-2-finding-1"],
        ] {
            let mut f = fields();
            f.insert(
                "finding_ids".into(),
                Value::Array(ids.into_iter().map(|s| Value::String(s.into())).collect()),
            );
            assert!(Request::parse(f).is_err());
        }
        let mut f = fields();
        f.insert("blocking_findings".into(), 1001_u64.into());
        assert!(Request::parse(f).is_err());
    }
    #[test]
    fn bounds_prompt_and_supports_both_git_object_id_lengths() {
        let mut f = fields();
        f.insert("head_sha".into(), Value::String("F".repeat(64)));
        assert_eq!(Request::parse(f).unwrap().head(), "f".repeat(64));
        for prompt in [String::new(), "x".repeat(500_001), "bad\0prompt".into()] {
            let mut f = fields();
            f.insert("prompt".into(), Value::String(prompt));
            assert!(Request::parse(f).is_err());
        }
    }
}
