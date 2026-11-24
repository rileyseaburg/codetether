//! Incident HTTP adapter. The host must supply an enrolled repository binding
//! and a refreshed installation token; request content never selects credentials.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    github_inbox::Binding,
    github_incident_runtime::{Outcome, Report},
    github_issue_publish,
    github_publish::{self, Gateway},
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
};
pub const PATH: &str = "/v1/integrations/rudder/log-incidents";
/// Resolve only operator-enrolled repositories in the authenticated tenant.
/// Configuration is reloaded for each request; caller fields cannot select a key.
pub fn from_env<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    use crate::policy::access::IdentityVerifier;
    use crate::protocol::rpc::tasks::AccessError;
    let (_, body) = match parse(request) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let user = match runtime
        .authentication
        .authenticate(request)
        .and_then(|i| i.verify())
    {
        Ok(user) => user,
        Err(error) => {
            return failure(
                match error {
                    AccessError::Unauthenticated => 401,
                    AccessError::Forbidden => 403,
                    _ => 503,
                },
                "incident_identity_unavailable",
            );
        }
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return failure(403, "incident_tenant_required");
    };
    let incident = match crate::github::incident::Incident::parse(&body) {
        Ok(incident) => incident,
        Err(_) => return failure(400, "invalid_incident"),
    };
    let Some(path) = std::env::var_os("CODETETHER_GITHUB_WEBHOOK_FILE") else {
        return failure(503, "github_incident_not_configured");
    };
    let config = match crate::github::webhook_config::Config::load(std::path::Path::new(&path)) {
        Ok(config) => config,
        Err(_) => return failure(503, "github_incident_configuration_unavailable"),
    };
    let mut matches = config.repositories.iter().filter(|r| {
        r.tenant == *tenant
            && r.repository == incident.repository()
            && r.installation == incident.installation()
    });
    let Some(repo) = matches.next() else {
        return failure(403, "repository_not_enrolled");
    };
    if matches.next().is_some() {
        return failure(503, "ambiguous_incident_repository");
    }
    let binding = Binding {
        tenant: &repo.tenant,
        repository: &repo.repository,
        installation: repo.installation,
        workspace: &repo.workspace,
        worker: &repo.worker,
        model: &repo.model,
    };
    let credentials = match crate::github::workspace_credentials::Config::from_env() {
        Ok(Some(config)) => config,
        _ => return failure(503, "github_incident_credentials_unavailable"),
    };
    let (mut session, signer) = match credentials.session_for(&binding) {
        Ok(value) => value,
        Err(_) => return failure(503, "github_incident_credentials_not_enrolled"),
    };
    handle_session(runtime, &binding, &mut session, request, |input| {
        signer
            .sign(input, || true)
            .map_err(|_| crate::github::installation_token::Error::Unavailable)
    })
}

fn header<'a>(request: &'a Request, name: &'a str) -> Result<Option<&'a str>, ()> {
    let mut values = request.header_values(name);
    let value = values
        .next()
        .map(std::str::from_utf8)
        .transpose()
        .map_err(|_| ())?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(value)
}
fn parse(request: &Request) -> Result<(&str, Object), Response> {
    if request.target != PATH {
        return Err(failure(400, "invalid_incident_target"));
    }
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return Err(response);
    }
    let kind = header(request, "Content-Type").map_err(|_| failure(400, "invalid_content_type"))?;
    if !kind.is_some_and(|s| {
        s.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    }) {
        return Err(failure(415, "json_required"));
    }
    let key = header(request, "Idempotency-Key")
        .map_err(|_| failure(400, "invalid_idempotency_key"))?
        .ok_or_else(|| failure(400, "idempotency_key_required"))?;
    if key.is_empty() || key.len() > 255 || key.trim() != key || key.chars().any(char::is_control) {
        return Err(failure(400, "invalid_idempotency_key"));
    }
    if request.body.len() > 256 * 1024 {
        return Err(failure(413, "incident_too_large"));
    }
    let body =
        std::str::from_utf8(&request.body).map_err(|_| failure(400, "invalid_incident_json"))?;
    let Value::Object(body) =
        json::parse(body).map_err(|_| failure(400, "invalid_incident_json"))?
    else {
        return Err(failure(400, "incident_object_required"));
    };
    Ok((key, body))
}
pub fn handle<A: Authenticate>(
    runtime: &Runtime<A>,
    binding: &Binding<'_>,
    gateway: &Gateway<'_>,
    request: &Request,
) -> Response {
    dispatch(request, |key, body| {
        runtime.reconcile_github_incident(binding, gateway, key, body, request)
    })
}
/// The host owns the session and signer; this adapter never reads a private
/// key or accepts installation credentials from the incident payload.
pub fn handle_session<A: Authenticate>(
    runtime: &Runtime<A>,
    binding: &Binding<'_>,
    session: &mut crate::github::session::Session<'_>,
    request: &Request,
    sign: impl FnMut(&[u8]) -> Result<Vec<u8>, crate::github::installation_token::Error>,
) -> Response {
    dispatch(request, |key, body| {
        runtime.reconcile_github_incident_session(session, binding, key, body, request, sign)
    })
}

fn dispatch(
    request: &Request,
    run: impl FnOnce(&str, &Object) -> Result<Report, Error>,
) -> Response {
    let (key, body) = match parse(request) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match run(key, &body) {
        Ok(report) => response(key, report),
        Err(error) => match error {
            Error::Invalid => failure(400, "invalid_incident"),
            Error::Forbidden => failure(403, "incident_forbidden"),
            Error::Conflict => failure(409, "incident_conflict"),
            Error::Unavailable => failure(503, "incident_unavailable"),
            Error::OutcomeUnknown => failure(503, "incident_outcome_unknown"),
        },
    }
}
fn response(key: &str, report: Report) -> Response {
    let mut body = Object::from([
        ("request_id".into(), Value::String(key.into())),
        ("report_id".into(), Value::String(report.report_id)),
    ]);
    body.insert(
        "token_expires_at".into(),
        Value::String(report.token_expires_at.as_str().into()),
    );
    let (status, action) = match report.outcome {
        Outcome::Draft => {
            body.insert("title".into(), Value::String(report.plan.title));
            body.insert("body".into(), Value::String(report.plan.body));
            body.insert(
                "existing_issue_url".into(),
                report
                    .plan
                    .existing_issue_url
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            (200, "drafted")
        }
        Outcome::Issue(github_issue_publish::Outcome::Sent(r)) => {
            body.insert("issue_number".into(), Value::from(r.number));
            body.insert("issue_url".into(), Value::String(r.url));
            (200, "created_issue")
        }
        Outcome::Comment(github_publish::Outcome::Sent(r)) => {
            let crate::github::incident::Action::Comment { number } = report.plan.action else {
                return failure(503, "invalid_incident_result");
            };
            body.insert("issue_number".into(), Value::from(number));
            body.insert(
                "issue_url".into(),
                report
                    .plan
                    .existing_issue_url
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            body.insert("comment_url".into(), Value::String(r.url));
            (200, "updated_existing_issue")
        }
        Outcome::Issue(github_issue_publish::Outcome::Existing(state))
        | Outcome::Comment(github_publish::Outcome::Existing(state)) => {
            body.insert("publication_state".into(), Value::String(state));
            (202, "already_recorded")
        }
        Outcome::Issue(github_issue_publish::Outcome::Rejected(status))
        | Outcome::Comment(github_publish::Outcome::Rejected(status)) => {
            body.insert("upstream_status".into(), Value::from(u64::from(status)));
            (502, "publication_rejected")
        }
    };
    body.insert("action".into(), Value::String(action.into()));
    no_store(Response::json(status, &Value::Object(body)))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        github::incident::{Action, Plan},
        http::Header,
    };
    fn request() -> Request {
        Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: vec![
                Header {
                    name: "Content-Type".into(),
                    value: b"application/json".to_vec(),
                },
                Header {
                    name: "Idempotency-Key".into(),
                    value: b"report-1".to_vec(),
                },
            ],
            trailers: vec![],
            body: b"{}".to_vec(),
        }
    }
    fn report(outcome: Outcome) -> Report {
        Report {
            report_id: "report-id".into(),
            token_expires_at: crate::timestamp::ProtoTimestamp::parse("2026-11-23T01:00:00Z")
                .unwrap(),
            plan: Plan {
                action: Action::Comment { number: 42 },
                title: "Title".into(),
                body: "Body".into(),
                labels: vec![],
                existing_issue_url: Some("https://github.com/owner/repo/issues/42".into()),
            },
            outcome,
        }
    }
    #[test]
    fn mounted_route_rejects_anonymous_before_configuration_or_network() {
        use crate::{conversations::worker_sync, policy, protocol::rpc::tasks::AccessError};
        struct Denied;
        impl policy::access::IdentityVerifier for Denied {
            fn verify(&self) -> Result<Object, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        impl worker_sync::IdentityVerifier for Denied {
            fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
                Err(worker_sync::Error::Unauthenticated)
            }
        }
        impl Authenticate for Denied {
            type Identity = Denied;
            fn authenticate(&self, _: &Request) -> Result<Denied, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = Runtime {
            authentication: Denied,
            signup: None,
            tenant_billing: None,
            billing_portal: None,
            execution_publisher: std::sync::Arc::new(|_: &crate::execution::AgentTask| Ok(())),
            loops: Default::default(),
            mcp: None,
            database: super::super::usage::Config {
                endpoint: super::super::usage::Endpoint::Tcp(address),
                password: None,
                user: "unused".into(),
                database: "unused".into(),
                timeout: std::time::Duration::from_secs(1),
            },
            opa: policy::Opa::new(address).unwrap(),
            roles: Default::default(),
            workers: crate::workers::ConnectedRegistry::new(1, 1).unwrap(),
            routing: Default::default(),
            local_bearer: None,
            local_runtime: None,
        };
        let now = crate::timestamp::Timestamp::now_naive_utc().unwrap();
        let response = runtime
            .handle(&request(), &now)
            .expect("mounted incident route");
        assert_eq!(response.status, 401);
        let mut invalid = request();
        invalid.method = "GET".into();
        assert_eq!(runtime.handle(&invalid, &now).unwrap().status, 405);
        invalid = request();
        invalid.headers.pop();
        assert_eq!(runtime.handle(&invalid, &now).unwrap().status, 400);
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }

    #[test]
    fn invalid_http_never_invokes_workflow() {
        let mut cases = vec![];
        let mut r = request();
        r.method = "GET".into();
        cases.push((r, 405));
        let mut r = request();
        r.target.push_str("?repo=other");
        cases.push((r, 400));
        let mut r = request();
        r.headers.remove(0);
        cases.push((r, 415));
        let mut r = request();
        r.headers.pop();
        cases.push((r, 400));
        let mut r = request();
        r.headers.push(Header {
            name: "idempotency-key".into(),
            value: b"other".to_vec(),
        });
        cases.push((r, 400));
        let mut r = request();
        r.body = b"[]".to_vec();
        cases.push((r, 400));
        let mut r = request();
        r.body = vec![b'x'; 256 * 1024 + 1];
        cases.push((r, 413));
        for (r, status) in cases {
            assert_eq!(dispatch(&r, |_, _| panic!()).status, status);
        }
    }
    #[test]
    fn maps_errors_without_leaking_context() {
        for (error, status) in [
            (Error::Invalid, 400),
            (Error::Forbidden, 403),
            (Error::Conflict, 409),
            (Error::Unavailable, 503),
            (Error::OutcomeUnknown, 503),
        ] {
            let response = dispatch(&request(), |_, _| Err(error));
            assert_eq!(response.status, status);
            assert!(
                response
                    .headers
                    .iter()
                    .any(|(k, v)| k == "Cache-Control" && v == "no-store")
            );
        }
    }
    #[test]
    fn projects_draft_confirmed_replayed_and_rejected_outcomes() {
        let outcomes = [
            (Outcome::Draft, 200, "drafted"),
            (
                Outcome::Issue(github_issue_publish::Outcome::Sent(
                    crate::github::issue_create::Receipt {
                        id: 700,
                        number: 42,
                        url: "https://github.com/owner/repo/issues/42".into(),
                    },
                )),
                200,
                "created_issue",
            ),
            (
                Outcome::Comment(github_publish::Outcome::Sent(
                    crate::github::comment::Receipt {
                        id: 701,
                        url: "https://github.com/owner/repo/issues/42#issuecomment-701".into(),
                    },
                )),
                200,
                "updated_existing_issue",
            ),
            (
                Outcome::Issue(github_issue_publish::Outcome::Existing("unknown".into())),
                202,
                "already_recorded",
            ),
            (
                Outcome::Comment(github_publish::Outcome::Rejected(403)),
                502,
                "publication_rejected",
            ),
        ];
        for (outcome, status, action) in outcomes {
            let r = dispatch(&request(), |key, _| {
                assert_eq!(key, "report-1");
                Ok(report(outcome))
            });
            assert_eq!(r.status, status);
            let Value::Object(body) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(body["action"], Value::String(action.into()));
            assert_eq!(
                body["token_expires_at"],
                Value::String("2026-11-23T01:00:00Z".into())
            );
            assert_eq!(body["request_id"], Value::String("report-1".into()));
        }
    }
}
