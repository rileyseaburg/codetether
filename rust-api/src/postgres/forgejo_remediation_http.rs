//! Authenticated remediation intake with operator-owned routing and credentials.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    forgejo_issue_inbox::Binding,
    forgejo_remediation_creation::Target,
};
use crate::{
    forgejo::{
        config::{self, Config},
        remediation,
        remediation_provenance::Key,
        task_creation::Created,
    },
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};
pub const PATH: &str = "/v1/agent/forgejo/review-remediations";

pub fn from_env<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    let input = match parse(request) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let user = match runtime
        .authentication
        .authenticate(request)
        .and_then(|i| i.verify())
    {
        Ok(v) => v,
        Err(e) => {
            return failure(
                match e {
                    AccessError::Unauthenticated => 401,
                    AccessError::Forbidden => 403,
                    _ => 503,
                },
                "remediation_identity_unavailable",
            );
        }
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return failure(403, "remediation_tenant_required");
    };
    let Some(subject) = user.get("user_id") else {
        return failure(403, "remediation_identity_required");
    };
    let Ok(Some(config)) = Config::from_environment() else {
        return failure(503, "remediation_configuration_unavailable");
    };
    dispatch(&config, tenant, &input, |binding, target, input| {
        runtime.submit_forgejo_remediation(binding, input, target, request, subject)
    })
}
fn parse(request: &Request) -> Result<remediation::Request, Response> {
    if request.target != PATH {
        return Err(failure(400, "invalid_remediation_target"));
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return Err(r);
    }
    let mut kinds = request.header_values("content-type");
    let kind = kinds.next().and_then(|v| std::str::from_utf8(v).ok());
    if kinds.next().is_some()
        || !kind.is_some_and(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return Err(failure(415, "json_required"));
    }
    if request.body.len() > 2 * 1024 * 1024 {
        return Err(failure(413, "remediation_too_large"));
    }
    let body =
        std::str::from_utf8(&request.body).map_err(|_| failure(400, "invalid_remediation_json"))?;
    let Value::Object(fields) =
        json::parse(body).map_err(|_| failure(400, "invalid_remediation_json"))?
    else {
        return Err(failure(400, "remediation_object_required"));
    };
    remediation::Request::parse(fields).map_err(|_| failure(422, "invalid_remediation"))
}
fn dispatch(
    config: &Config,
    tenant: &str,
    input: &remediation::Request,
    mut submit: impl FnMut(&Binding<'_>, &Target<'_>, &remediation::Request) -> Result<Created, Error>,
) -> Response {
    let metadata = input.claimed_metadata();
    let mut matches = config.remediations.iter().filter(|r| {
        r.tenant == tenant
            && r.repository == input.repository()
            && metadata.get("target_agent_name") == Some(&Value::String(r.worker.clone()))
    });
    let Some(repo) = matches.next() else {
        return failure(403, "remediation_repository_not_enrolled");
    };
    if matches.next().is_some() {
        return failure(503, "ambiguous_remediation_repository");
    }
    let Ok(token) = config::read(&config.forgejo_token, 4096) else {
        return failure(503, "remediation_credentials_unavailable");
    };
    if token.trim().is_empty() || token.trim().chars().any(char::is_control) {
        return failure(503, "remediation_credentials_unavailable");
    }
    let Ok(secret) = config::read(&repo.secret_file, 65536) else {
        return failure(503, "remediation_credentials_unavailable");
    };
    if secret.is_empty() {
        return failure(503, "remediation_credentials_unavailable");
    }
    let binding = Binding {
        tenant: &repo.tenant,
        repository: &repo.repository,
        workspace: &repo.workspace,
        worker: &repo.worker,
        model: &repo.model,
    };
    let target = Target {
        address: config.address,
        token: token.trim(),
        key: Key {
            id: &repo.key_id,
            secret: secret.as_bytes(),
            tenant: &repo.tenant,
            agent: &repo.worker,
        },
    };
    match submit(&binding, &target, input) {
        Ok(created) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("id".into(), Value::String(created.id.to_string())),
                ("forgejo_task_id".into(), created.id.into()),
                (
                    "workflow_id".into(),
                    Value::String(format!("forgejo-agent-task-{}", created.id)),
                ),
                ("html_url".into(), Value::String(created.html_url)),
            ])),
        )),
        Err(e) => failure(
            match e {
                Error::Forbidden => 403,
                Error::Conflict => 409,
                Error::Invalid => 422,
                _ => 503,
            },
            match e {
                Error::Forbidden => "remediation_forbidden",
                Error::Conflict => "remediation_conflict",
                Error::Invalid => "invalid_remediation",
                Error::OutcomeUnknown => "remediation_outcome_unknown",
                Error::Unavailable => "remediation_unavailable",
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    fn request() -> Request {
        Request{method:"POST".into(),target:PATH.into(),headers:vec![Header{name:"Content-Type".into(),value:b"application/json".to_vec()}],trailers:vec![],body:br#"{"repository":"owner/repo","pull_request_number":7,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","prompt":"Fix every finding","target_agent_name":"author","resume_session_id":"session:1","context_id":"forgejo_pr_7_4b7ac3b8dcf3e10797ad","author_provenance_id":"ctprov_0123456789abcdef","forgejo_author_login":"author","git_signer":"forgejo:author","blocking_findings":1,"nonblocking_findings":0,"finding_ids":["chunk-1-finding-1"]}"#.to_vec()}
    }
    #[test]
    fn ingress_rejects_wrong_method_target_content_and_untrusted_fields() {
        let r = request();
        assert!(parse(&r).is_ok());
        let mut r = request();
        r.method = "GET".into();
        assert_eq!(parse(&r).unwrap_err().status, 405);
        let mut r = request();
        r.target.push_str("?repository=other");
        assert_eq!(parse(&r).unwrap_err().status, 400);
        let mut r = request();
        r.headers.clear();
        assert_eq!(parse(&r).unwrap_err().status, 415);
        let mut r = request();
        r.headers.push(r.headers[0].clone());
        assert_eq!(parse(&r).unwrap_err().status, 415);
        let mut r = request();
        r.body = vec![b'a'; 2 * 1024 * 1024 + 1];
        assert_eq!(parse(&r).unwrap_err().status, 413);
        for (body, status) in [
            (b"[".as_slice(), 400),
            (b"[]", 400),
            (b"{}", 422),
            (b"\xff", 400),
        ] {
            let mut r = request();
            r.body = body.to_vec();
            assert_eq!(parse(&r).unwrap_err().status, status);
        }
        let mut r = request();
        r.body.pop();
        r.body
            .extend_from_slice(br#", "provenance_verified":true}"#);
        assert_eq!(parse(&r).unwrap_err().status, 422);
    }
    #[test]
    fn ingress_routes_only_enrolled_tenant_and_returns_compatible_identifiers() {
        let dir = std::env::temp_dir().join(format!(
            "remediation-http-{}",
            crate::ids::Uuid::generate().unwrap().hyphenated()
        ));
        std::fs::create_dir(&dir).unwrap();
        let token = dir.join("token");
        let key = dir.join("key");
        let path = dir.join("config");
        std::fs::write(&token, "synthetic-token\n").unwrap();
        std::fs::write(&key, "exact-key\n").unwrap();
        std::fs::write(&path,format!(r#"{{"address":"127.0.0.1:3000","forgejo_token_file":"{}","service_token_file":"{}","interval_seconds":15,"bindings":[],"remediation_repositories":[{{"tenant_id":"tenant","workspace_id":"workspace","repository":"owner/repo","worker":"author","model":"provider:model","provenance_key_id":"key-id","provenance_secret_file":"{}"}}]}}"#,token.display(),token.display(),key.display())).unwrap();
        let mut config = Config::load(&path).unwrap();
        let input = parse(&request()).ok().unwrap();
        assert_eq!(
            dispatch(&config, "other-tenant", &input, |_, _, _| panic!()).status,
            403
        );
        let response = dispatch(&config, "tenant", &input, |b, t, i| {
            assert_eq!(
                (b.tenant, b.workspace, b.worker, b.model),
                ("tenant", "workspace", "author", "provider:model")
            );
            assert_eq!(t.token, "synthetic-token");
            assert_eq!(t.key.secret, b"exact-key\n");
            assert_eq!(t.key.id, "key-id");
            assert_eq!(i.head(), input.head());
            Ok(Created {
                id: 81,
                html_url: "https://forgejo.example/agent/tasks/81".into(),
            })
        });
        assert_eq!(response.status, 200);
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("forgejo-agent-task-81"));
        assert!(body.contains("\"id\":\"81\""));
        assert!(!body.contains("exact-key"));
        for (error, status) in [
            (Error::Forbidden, 403),
            (Error::Conflict, 409),
            (Error::Invalid, 422),
            (Error::OutcomeUnknown, 503),
            (Error::Unavailable, 503),
        ] {
            assert_eq!(
                dispatch(&config, "tenant", &input, |_, _, _| Err(error)).status,
                status
            );
        }
        config.remediations[0].worker = "other-worker".into();
        assert_eq!(
            dispatch(&config, "tenant", &input, |_, _, _| panic!()).status,
            403
        );
        config.remediations[0].worker = "author".into();
        std::fs::remove_file(&key).unwrap();
        assert_eq!(
            dispatch(&config, "tenant", &input, |_, _, _| panic!()).status,
            503
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
