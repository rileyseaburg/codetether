//! Manual reconciliation uses the same locked transitions as the managed pollers.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
    ralph_runtime::Page,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/ralph/recover";
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    let scope = || queue_runs::authorize(identity, &services, "ralph:write");
    let initial = match scope() {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "invalid_recovery");
    }
    let result = (|| {
        let mut connection = runtime.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let workspaces = rows(
            &mut connection,
            "SELECT jsonb_build_object('workspace',workspace_id) FROM ralph_runs WHERE tenant_id=$1 AND status IN ('pending','running') AND created_at<=$2::timestamptz GROUP BY workspace_id ORDER BY workspace_id LIMIT 101",
            &[Some(&initial.0), Some(&now.isoformat())],
        )?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        drop(connection);
        if workspaces.len() > 100 {
            return Err(Error::Invalid);
        }
        // Check every workspace before beginning a sweep. The poller continues any
        // work still active after this request, using its own live service identity.
        for row in &workspaces {
            let workspace = text(row, "workspace")?.ok_or(Error::Forbidden)?;
            if runtime
                .authorize_rule_workspace(identity, workspace)?
                .tenant_id()
                != initial.0
            {
                return Err(Error::Forbidden);
            }
            if !runtime.loops.ralph_running(workspace) {
                return Err(Error::Unavailable);
            }
        }
        let mut processed = 0u64;
        let mut dispatched = 0u64;
        let mut pending = false;
        let mut failed = 0u64;
        let mut publication_failed = 0u64;
        for row in &workspaces {
            let workspace = text(row, "workspace")?.ok_or(Error::Forbidden)?;
            let report = runtime.evaluate_ralph_page(
                identity,
                workspace,
                Page {
                    after: None,
                    limit: 100,
                    now,
                },
            )?;
            if let Some((_, error)) = report.halted {
                return Err(error);
            }
            processed += report.processed;
            dispatched += report.dispatched;
            failed += report.failed.len() as u64;
            publication_failed += report.publication_failed + report.notification_failed;
            pending |= report.next_cursor.is_some();
        }
        if scope().map_err(|_| Error::Forbidden)? != initial {
            return Err(Error::Forbidden);
        }
        Ok((processed, dispatched, pending, failed, publication_failed))
    })();
    match result {
        Ok((processed, dispatched, pending, failed, publication_failed)) => {
            no_store(Response::json(
                if failed > 0 {
                    503
                } else if pending {
                    202
                } else {
                    200
                },
                &Value::Object(Object::from([
                    (
                        "status".into(),
                        Value::String(
                            if failed > 0 {
                                "recovery_incomplete"
                            } else if pending {
                                "recovery_scheduled"
                            } else {
                                "recovery_complete"
                            }
                            .into(),
                        ),
                    ),
                    ("processed".into(), Value::from(processed)),
                    ("dispatched".into(), Value::from(dispatched)),
                    ("failed".into(), Value::from(failed)),
                    ("publication_failed".into(), Value::from(publication_failed)),
                ])),
            ))
        }
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::Invalid) => failure(413, "recovery_scope_too_large"),
        Err(_) => failure(503, "ralph_recovery_unavailable"),
    }
}
