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
        History(history_http::Route),
        Details(session_details_http::Route),
    }
    let route = if let Some(route) = history_http::route(request.path()) {
        Route::History(route)
    } else if let Some(route) = session_details_http::route(request.path()) {
        Route::Details(route)
    } else {
        Route::List(session_listing_http::route(request.path())?)
    };
    let workspace_id = match &route {
        Route::List(id) => id,
        Route::History(route) => &route.workspace,
        Route::Details(route) => &route.workspace,
    };
    let workspace =
        match access::authorize_history_workspace(workspace_id, identity, database, opa, roles) {
            Ok(workspace) => workspace,
            Err(error) => return Some(failure(error)),
        };
    let response = match route {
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
