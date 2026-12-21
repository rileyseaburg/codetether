//! User-owned queue run inspection, with tenant scope enforced in SQL.
use super::{
    Transaction,
    execution_claim::{Error, command, rows},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
use std::collections::BTreeSet;

pub const LIST_SQL: &str = include_str!("../../sql/list_queue_runs.sql");
pub const GET_SQL: &str = include_str!("../../sql/get_queue_run.sql");
const PATH: &str = "/v1/queue/runs";

pub fn recognizes(path: &str) -> bool {
    path == PATH || path.starts_with("/v1/queue/runs/")
}
#[derive(Debug, PartialEq)]
struct Query {
    id: Option<String>,
    status: Option<String>,
    limit: u32,
}
impl Query {
    fn parse(request: &Request) -> Option<Self> {
        if !request.body.is_empty() {
            return None;
        }
        let id = if request.path() == PATH {
            None
        } else {
            Some(crate::conversations::worker_sync_http::segment(
                request.path().strip_prefix("/v1/queue/runs/")?,
            )?)
        };
        let mut query = Self {
            id,
            status: None,
            limit: 50,
        };
        if let Some((_, tail)) = request.target.split_once('?') {
            if query.id.is_some() {
                return None;
            }
            let mut seen = BTreeSet::new();
            for pair in tail.split('&').filter(|s| !s.is_empty()) {
                let (key, value) = pair.split_once('=')?;
                let decode = crate::conversations::session_listing_http::decode;
                let key = decode(key)?;
                let value = decode(value)?;
                if !seen.insert(key.clone()) {
                    return None;
                }
                match key.as_str() {
                    "status"
                        if matches!(
                            value.as_str(),
                            "queued"
                                | "running"
                                | "needs_input"
                                | "completed"
                                | "failed"
                                | "cancelled"
                        ) =>
                    {
                        query.status = Some(value)
                    }
                    "limit" => {
                        query.limit = value.parse().ok()?;
                        if !(1..=100).contains(&query.limit) {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        }
        Some(query)
    }
}

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, user_id) = match authorize(identity, &services, "tasks:read") {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let Some(query) = Query::parse(request) else {
        return failure(422, "invalid_run_query");
    };
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let data = if let Some(id) = &query.id {
            rows(
                &mut connection,
                GET_SQL,
                &[Some(&tenant), Some(&user_id), Some(id)],
            )?
        } else {
            rows(
                &mut connection,
                LIST_SQL,
                &[
                    Some(&tenant),
                    Some(&user_id),
                    query.status.as_deref(),
                    Some(&query.limit.to_string()),
                ],
            )?
        };
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(data)
    })();
    match result {
        Ok(mut data) => {
            let value = if query.id.is_some() {
                if data.is_empty() {
                    return failure(404, "run_not_found");
                }
                Value::Object(data.remove(0))
            } else {
                Value::Object(Object::from([
                    ("count".into(), Value::from(data.len() as u64)),
                    (
                        "runs".into(),
                        Value::Array(data.into_iter().map(Value::Object).collect()),
                    ),
                ]))
            };
            if json::encode(&value).len() > 1024 * 1024 {
                return failure(413, "run_page_too_large");
            }
            no_store(Response::json(200, &value))
        }
        Err(_) => failure(503, "queue_unavailable"),
    }
}

pub(super) fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    permission: &str,
) -> Result<(String, String), Response> {
    authorize_resource(identity, services, permission, "task_run")
}

pub(super) fn authorize_resource(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    permission: &str,
    resource: &str,
) -> Result<(String, String), Response> {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return Err(access_failure(error)),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return Err(failure(403, "tenant_required"));
    };
    let input = match build_input(
        &user,
        permission,
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String(resource.into())),
        ]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return Err(failure(401, "invalid_identity")),
    };
    let Some(Value::Object(subject)) = input.get("user") else {
        return Err(failure(401, "invalid_identity"));
    };
    let Some(Value::String(user_id)) = subject.get("user_id") else {
        return Err(failure(401, "invalid_identity"));
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(failure(403, "forbidden")),
        Err(_) => return Err(failure(503, "policy_unavailable")),
    }
    Ok((tenant.clone(), user_id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        policy::{Opa, input::RoleConfig},
        protocol::rpc::tasks::AccessError,
    };
    fn request(target: &str) -> Request {
        Request {
            method: "GET".into(),
            target: target.into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        }
    }
    #[test]
    fn bounded_queries_and_encoded_run_ids() {
        let query = Query::parse(&request("/v1/queue/runs?status=needs_input&limit=100")).unwrap();
        assert_eq!(query.limit, 100);
        assert_eq!(query.status.as_deref(), Some("needs_input"));
        assert_eq!(
            Query::parse(&request("/v1/queue/runs/run%2D1"))
                .unwrap()
                .id
                .as_deref(),
            Some("run-1")
        );
        for target in [
            "/v1/queue/runs?limit=0",
            "/v1/queue/runs?limit=101",
            "/v1/queue/runs?limit=2&limit=3",
            "/v1/queue/runs?tenant_id=other",
            "/v1/queue/runs?status=unknown",
            "/v1/queue/runs/x?limit=1",
            "/v1/queue/runs/x/y",
            "/v1/queue/runs/%00",
        ] {
            assert!(Query::parse(&request(target)).is_none(), "{target}");
        }
    }
    struct Identity(Result<Object, AccessError>);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            self.0.clone()
        }
    }
    #[test]
    fn credentials_and_tenant_are_required_before_database_access() {
        let database = super::super::usage::Config::from_url(
            "postgresql://nobody@127.0.0.1:1/missing",
            std::time::Duration::from_millis(50),
        )
        .unwrap();
        let opa = Opa::new("127.0.0.1:1".parse().unwrap()).unwrap();
        let roles = RoleConfig::default();
        let services = || Services {
            database: &database,
            opa: &opa,
            roles: &roles,
        };
        assert_eq!(
            handle(
                &request(PATH),
                &Identity(Err(AccessError::Unauthenticated)),
                services()
            )
            .status,
            401
        );
        assert_eq!(
            handle(&request(PATH), &Identity(Ok(Object::new())), services()).status,
            403
        );
        let user = Object::from([
            ("user_id".into(), Value::String("user".into())),
            ("tenant_id".into(), Value::String("tenant".into())),
        ]);
        assert_eq!(
            handle(&request(PATH), &Identity(Ok(user)), services()).status,
            503
        );
    }
    #[test]
    fn verified_user_is_sent_to_opa_and_denial_stops_the_request() {
        use std::{
            io::{BufReader, Write},
            net::TcpListener,
            thread,
        };
        for (allowed, summary) in [(false, false), (true, false), (false, true), (true, true)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let opa = Opa::new(listener.local_addr().unwrap()).unwrap();
            let policy = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&mut stream)).unwrap();
                let Value::Object(body) =
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                let Some(Value::Object(input)) = body.get("input") else {
                    panic!()
                };
                assert_eq!(
                    input.get("action"),
                    Some(&Value::String(
                        if summary { "queue:read" } else { "tasks:read" }.into()
                    ))
                );
                let Some(Value::Object(user)) = input.get("user") else {
                    panic!()
                };
                assert_eq!(
                    user.get("user_id"),
                    Some(&Value::String("verified-user".into()))
                );
                let body = format!("{{\"result\":{allowed}}}");
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            let database = super::super::usage::Config::from_url(
                "postgresql://nobody@127.0.0.1:1/missing",
                std::time::Duration::from_millis(50),
            )
            .unwrap();
            let roles = RoleConfig::default();
            let identity = Identity(Ok(Object::from([
                ("id".into(), Value::String("verified-user".into())),
                ("tenant_id".into(), Value::String("tenant".into())),
            ])));
            let mut request = request(if summary {
                super::super::queue_summary::PATH
            } else {
                PATH
            });
            request.method = "POST".into();
            let handler = if summary {
                super::super::queue_summary::handle
            } else {
                handle
            };
            let response = handler(
                &request,
                &identity,
                Services {
                    database: &database,
                    opa: &opa,
                    roles: &roles,
                },
            );
            assert_eq!(response.status, if allowed { 405 } else { 403 });
            policy.join().unwrap();
        }
    }
}
