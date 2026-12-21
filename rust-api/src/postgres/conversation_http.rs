//! Durable conversation HTTP reads with request-scoped identity and OPA checks.
//! The caller supplies a cryptographic identity verifier for this request.
use super::conversations::Database;
use crate::{
    conversations::{
        access, history_http, history_reader, session_details, session_details_http,
        session_listing, session_listing_http,
    },
    http::{Request, Response},
    json::{Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
};

/// Workspace binding endpoint used before durable session recovery.
pub fn session_access_route(path: &str) -> Option<String> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 6 || parts[..4] != ["", "v1", "agent", "workspaces"]
        || parts[5] != "session-access" {
        return None;
    }
    crate::conversations::worker_sync_http::segment(parts[4])
}

pub fn session_access(
    request: &Request,
    workspace: &str,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    database: &Database,
) -> Response {
    if request.method != "POST" {
        let mut response = no_store(Response::json(405, &Value::Object(Object::from([
            ("detail".into(), Value::String("method_not_allowed".into())),
        ]))));
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    match access::authorize_workspace(workspace, identity, database, opa, roles) {
        Ok(binding) => no_store(Response::json(200, &binding.to_value())),
        Err(error) => failure(error),
    }
}

/// Handle the three durable read routes; return None for unrelated paths.
/// Ownership is loaded from the same database used by the eventual read.
/// No identity, binding, or authorization decision is cached across requests.
pub fn read(
    request: &Request,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    database: &Database,
) -> Option<Response> {
    enum Route {
        List(String),
        Active(String),
        History(history_http::Route),
        Details(session_details_http::Route),
    }
    let route = if let Some(id) = active_messages_route(request.path()) {
        Route::Active(id)
    } else if let Some(route) = history_http::route(request.path()) {
        Route::History(route)
    } else if let Some(route) = session_details_http::route(request.path()) {
        Route::Details(route)
    } else {
        Route::List(session_listing_http::route(request.path())?)
    };
    let workspace_id = match &route {
        Route::List(id) | Route::Active(id) => id,
        Route::History(route) => &route.workspace,
        Route::Details(route) => &route.workspace,
    };
    let workspace =
        match access::authorize_history_workspace(workspace_id, identity, database, opa, roles) {
            Ok(workspace) => workspace,
            Err(error) => return Some(failure(error)),
        };
    let response = match route {
        Route::Active(_) => active_messages(request, &workspace, database),
        Route::List(_) => session_listing_http::handle(
            request,
            &workspace,
            session_listing::Inputs {
                redis: None,
                memory: None,
                agent: None,
                local: None,
            },
            |workspace, limit| {
                database
                    .sessions(workspace, limit)
                    .map_err(|_| session_listing::Unavailable)
            },
        ),
        Route::History(route) => {
            let session = match workspace.bind_session(&route.session, database) {
                Ok(session) => session,
                Err(error) => return Some(failure(error)),
            };
            history_http::handle(
                request,
                &session,
                history_reader::Inputs {
                    redis: None,
                    memory: None,
                    agent: None,
                    read_local_files: false,
                },
                |session, limit| {
                    database
                        .history(session, limit)
                        .map_err(|_| history_reader::DatabaseUnavailable)
                },
            )
        }
        Route::Details(route) => {
            let session = match workspace.bind_session(&route.session, database) {
                Ok(session) => session,
                Err(error) => return Some(failure(error)),
            };
            session_details_http::handle(
                request,
                &session,
                session_details::Inputs {
                    agent: None,
                    read_local_files: false,
                },
                |session| {
                    database
                        .details(session)
                        .map_err(|_| session_details::DatabaseUnavailable)
                },
            )
        }
    };
    Some(no_store(response))
}
fn failure(error: access::Error) -> Response {
    let (status, detail) = match error {
        access::Error::Unauthenticated => (401, "unauthenticated"),
        access::Error::Forbidden => (403, "forbidden"),
        access::Error::NotFound => (404, "not_found"),
        access::Error::Unavailable => (503, "conversation_unavailable"),
    };
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    ))
}
fn no_store(mut response: Response) -> Response {
    if !response
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
    {
        response
            .headers
            .push(("Cache-Control".into(), "no-store".into()));
    }
    response
}

/// Resume HTTP composition. Read and write connections must address the
/// same database. The separate read connection also checks post-commit delivery.
pub struct ResumeEndpoint<'a, I> {
    pub identity: &'a I,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
    pub reads: &'a Database,
    pub writes: &'a mut Database,
    pub workers: &'a crate::workers::ConnectedRegistry,
    pub routing: &'a crate::routing::Config,
    /// Credential for the local agent service, not the inbound user's token.
    pub local_bearer: Option<&'a str>,
    pub local_runtime: Option<&'a super::agent_runtime::Runtime>,
}
impl<I: IdentityVerifier> ResumeEndpoint<'_, I> {
    pub fn handle(&mut self, request: &Request, now: &crate::timestamp::Timestamp) -> Option<Response> {
        self.handle_mode(request, now, false)
    }
    /// Queue-only callers must never start or invoke a local agent.
    pub fn handle_queued(&mut self, request: &Request, now: &crate::timestamp::Timestamp) -> Option<Response> {
        self.handle_mode(request, now, true)
    }
    fn handle_mode(&mut self, request: &Request, now: &crate::timestamp::Timestamp, queued_only: bool) -> Option<Response> {
        use crate::conversations::resume_request;
        let route=resume_request::route(request.path())?;
        let workspace=match access::authorize_workspace(&route.workspace,self.identity,self.reads,self.opa,self.roles) {Ok(w)=>w,Err(e)=>return Some(failure(e))};
        let session=match workspace.bind_session(&route.session,self.reads) {Ok(s)=>s,Err(e)=>return Some(failure(e))};
        if let Err(rejected)=resume_request::validate(request,&session) {
            let mut response=detail(rejected.status,rejected.code);
            if let Some(method)=rejected.allow {response.headers.push(("Allow".into(),method.into()));}
            return Some(response);
        }
        if queued_only {
            use crate::conversations::resume_target;
            match resume_target::resolve(&session, self.reads) {
                Ok(resume_target::Target::Remote { .. }) => (),
                Ok(_) => return Some(detail(409, "async_requires_remote_worker")),
                Err(_) => return Some(detail(503, "resume_target_unavailable")),
            }
        }
        let operation=match self.reads.begin_interactive(&session) {
            Ok(id)=>id,
            Err(super::execution_claim::Error::Conflict)=>return Some(detail(409,"workspace_cleanup_in_progress")),
            Err(super::execution_claim::Error::Forbidden)=>return Some(detail(403,"forbidden")),
            Err(_)=>return Some(detail(503,"interactive_admission_unavailable")),
        };
        let response=self.handle_inner(request,now,queued_only);
        let completed=response.as_ref().is_some_and(|r|(200..300).contains(&r.status));
        if self.reads.finish_interactive(&operation,completed).is_err() {
            return Some(detail(503,"interactive_outcome_unknown"));
        }
        response
    }
    fn handle_inner(
        &mut self,
        request: &Request,
        now: &crate::timestamp::Timestamp,
        queued_only: bool,
    ) -> Option<Response> {
        use crate::conversations::{
            resume_notify, resume_remote, resume_remote_http, resume_request, resume_target,
        };
        let route = resume_request::route(request.path())?;
        let workspace = match access::authorize_workspace(
            &route.workspace,
            self.identity,
            self.reads,
            self.opa,
            self.roles,
        ) {
            Ok(workspace) => workspace,
            Err(error) => return Some(failure(error)),
        };
        let session = match workspace.bind_session(&route.session, self.reads) {
            Ok(session) => session,
            Err(error) => return Some(failure(error)),
        };
        if let Err(rejected) = resume_request::validate(request, &session) {
            let mut response = detail(rejected.status, rejected.code);
            if let Some(method) = rejected.allow {
                response.headers.push(("Allow".into(), method.into()));
            }
            return Some(response);
        }
        match resume_target::resolve(&session, self.reads) {
            Ok(resume_target::Target::Remote { .. }) => (),
            Ok(_) if queued_only => return Some(detail(409, "async_requires_remote_worker")),
            Ok(resume_target::Target::Local { port }) => {
                use crate::conversations::{
                    local_agent::LocalAgent, resume_local, resume_local_http,
                };
                let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                if self.local_bearer.is_none() && self.local_runtime.is_none() {
                    return Some(detail(503, "local_agent_credentials_unavailable"));
                }
                let selected = if let Some(runtime) = self.local_runtime {
                    runtime.session_agent(&workspace, port).map_err(|_| ())
                } else {
                    LocalAgent::new(address, std::time::Duration::from_secs(30))
                        .and_then(|agent| agent.with_bearer(self.local_bearer.unwrap()))
                        .map_err(|_| ())
                };
                let agent = match selected {
                    Ok(agent) => agent,
                    Err(_) => return Some(detail(503, "local_agent_unavailable")),
                };
                return Some(no_store(resume_local_http::handle(
                    request,
                    &session,
                    self.routing,
                    now,
                    resume_local::Services {
                        agent: &agent,
                        database: self.writes,
                        memory: None,
                        redis: None,
                    },
                )));
            }
            Ok(resume_target::Target::Start) => {
                use crate::conversations::{resume_local, resume_local_http};
                let Some(runtime) = self.local_runtime else {
                    return Some(detail(503, "local_agent_start_unavailable"));
                };
                let agent = match runtime.start(&workspace) {
                    Ok(agent) => agent,
                    Err(super::agent_runtime::Error::Registry(
                        super::agent_registry::Error::Launch(
                            super::agent_start::LaunchError::Persistence(
                                super::agent_start::Error::OutcomeUnknown,
                            ),
                        ),
                    )) => return Some(detail(503, "local_agent_start_outcome_unknown")),
                    Err(_) => return Some(detail(503, "local_agent_start_failed")),
                };
                return Some(no_store(resume_local_http::handle(
                    request,
                    &session,
                    self.routing,
                    now,
                    resume_local::Services {
                        agent: &agent,
                        database: self.writes,
                        memory: None,
                        redis: None,
                    },
                )));
            }
            Err(resume_target::Error::NotFound) => return Some(detail(404, "not_found")),
            Err(resume_target::Error::Forbidden | resume_target::Error::WrongScope) => {
                return Some(detail(403, "forbidden"));
            }
            Err(resume_target::Error::ChangedWorkspace) => {
                return Some(detail(409, "workspace_changed"));
            }
            Err(_) => return Some(detail(503, "resume_target_unavailable")),
        }
        let profiles = |tenant: &str, slug: &str| self.reads.worker_profile(tenant, slug);
        let owns = |tenant: &str, worker: &str, workspace: &str| {
            self.reads
                .worker_owns(tenant, worker, workspace)
                .map_err(|_| ())
        };
        let notifier = resume_notify::Notifier {
            registry: self.workers,
            profiles: &profiles,
            owns: &owns,
        };
        Some(no_store(resume_remote_http::handle(
            request,
            &session,
            self.routing,
            now,
            resume_remote::Services {
                database: self.writes,
                memory: None,
                redis: None,
            },
            &notifier,
        )))
    }
}
fn detail(status: u16, code: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(code.into()),
        )])),
    ))
}

/// Native worker synchronization. Both verifiers must describe the credential
/// on this request. OPA and authoritative assignment checks precede writes.
/// Read, write and usage connections must address the same database.
pub struct SyncEndpoint<'a, I, W> {
    pub identity: &'a I,
    pub worker_identity: &'a W,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
    pub reads: &'a Database,
    pub writes: &'a mut Database,
    pub usage: &'a super::usage::Config,
}
impl<I: IdentityVerifier, W: crate::conversations::worker_sync::IdentityVerifier>
    SyncEndpoint<'_, I, W>
{
    pub fn handle(
        &mut self,
        request: &Request,
        now: &crate::timestamp::Timestamp,
    ) -> Option<Response> {
        use crate::conversations::{
            session_sync, session_sync_http, worker_sync, worker_sync_http,
        };
        let message_route = worker_sync_http::route(request.path());
        let workspace_id = match &message_route {
            Some(route) => route.workspace.clone(),
            None => session_sync_http::route(request.path())?,
        };
        let workspace = match access::authorize_workspace(
            &workspace_id,
            self.identity,
            self.reads,
            self.opa,
            self.roles,
        ) {
            Ok(workspace) => workspace,
            Err(error) => return Some(failure(error)),
        };
        // Freeze the verified worker for this request; payload IDs cannot select
        // a different identity or cause a second credential resolution.
        struct Verified(worker_sync::WorkerIdentity);
        impl worker_sync::IdentityVerifier for Verified {
            fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
                Ok(worker_sync::WorkerIdentity {
                    id: self.0.id.clone(),
                    tenant: self.0.tenant.clone(),
                })
            }
        }
        let worker = match self.worker_identity.verify_worker() {
            Ok(worker) => Verified(worker),
            Err(error) => return Some(sync_failure(error)),
        };
        let response = if let Some(route) = message_route {
            let session = match workspace.bind_session(&route.session, self.reads) {
                Ok(session) => session,
                Err(error) => return Some(failure(error)),
            };
            let permit = match worker_sync::authorize(&session, &worker.0.id, &worker, self.reads) {
                Ok(permit) => permit,
                Err(error) => return Some(sync_failure(error)),
            };
            worker_sync_http::handle(
                request,
                &permit,
                self.writes,
                worker_sync::Caches {
                    memory: None,
                    redis: None,
                },
                now,
                |request| self.usage.record(request),
            )
        } else {
            let permit = match worker_sync::authorize_workspace(
                &workspace,
                &worker.0.id,
                &worker,
                self.reads,
            ) {
                Ok(permit) => permit,
                Err(error) => return Some(sync_failure(error)),
            };
            session_sync_http::handle(
                request,
                &permit,
                self.writes,
                session_sync::Caches {
                    memory: None,
                    redis: None,
                },
                now,
            )
        };
        Some(no_store(response))
    }
}
fn sync_failure(error: crate::conversations::worker_sync::Error) -> Response {
    use crate::conversations::worker_sync::Error;
    failure(match error {
        Error::Unauthenticated => access::Error::Unauthenticated,
        Error::Forbidden => access::Error::Forbidden,
        _ => access::Error::Unavailable,
    })
}

/// The workspace alias reads the durable active session, never a host-local agent.
pub fn active_messages_route(path: &str) -> Option<String> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 6 || parts[..3] != ["", "v1", "agent"]
        || parts[3] != "workspaces" || parts[5] != "messages" { return None; }
    crate::conversations::worker_sync_http::segment(parts[4])
}
fn active_messages(request: &Request, workspace: &access::WorkspaceBinding, database: &Database) -> Response {
    if request.method != "GET" {
        let mut response = detail(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if !request.body.is_empty() { return detail(422, "unexpected_body"); }
    let mut limit = None;
    if let Some((_, query)) = request.target.split_once('?') {
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let Some((key, value)) = pair.split_once('=') else { return detail(422, "invalid_query"); };
            if session_listing_http::decode(key).as_deref() != Some("limit") || limit.is_some() {
                return detail(422, "invalid_query");
            }
            limit = session_listing_http::decode(value).and_then(|v| v.parse::<usize>().ok());
            if !matches!(limit, Some(1..=4096)) { return detail(422, "invalid_limit"); }
        }
    }
    let id = match database.active_session(workspace) {
        Ok(id) => id,
        Err(error) => return failure(error),
    };
    let Some(id) = id else {
        return Response::json(200, &Value::Object(Object::from([
            ("messages".into(), Value::Array(vec![])), ("session_id".into(), Value::Null),
        ])));
    };
    let session = match workspace.bind_session(&id, database) {
        Ok(session) => session,
        Err(error) => return failure(error),
    };
    match database.history(&session, limit.unwrap_or(50)) {
        Ok(messages) => match crate::conversations::history::database(&session, &messages) {
            Ok(Some(response)) => Response::json(200, &response),
            Ok(None) => Response::json(200, &Value::Object(Object::from([
                ("messages".into(), Value::Array(vec![])),
                ("session_id".into(), Value::String(id.clone())),
                ("source".into(), Value::String("database".into())),
            ]))),
            Err(_) => detail(503, "history_unavailable"),
        },
        Err(error) => failure(error),
    }
}

#[cfg(test)]
mod session_access_tests {
    use super::session_access_route;
    #[test]
    fn session_access_paths_are_exact_and_decode_once() {
        assert_eq!(session_access_route("/v1/agent/workspaces/work%20space/session-access").as_deref(), Some("work space"));
        for path in ["/v1/agent/workspaces//session-access", "/v1/agent/workspaces/a%2Fb/session-access", "/v1/agent/workspaces/../session-access", "/v1/agent/workspaces/a/session-access/", "/v1/agent/codebases/a/session-access"] {
            assert_eq!(session_access_route(path), None, "{path}");
        }
    }
}
