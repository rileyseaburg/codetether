//! Durable watch controls; worker claims are the execution authority.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Start,
    Stop,
    Status,
}
pub fn route(path: &str) -> Option<(String, Action)> {
    let tail = path.strip_prefix("/v1/agent/workspaces/")?;
    let (id, action) = tail.split_once("/watch/")?;
    let action = match action {
        "start" => Action::Start,
        "stop" => Action::Stop,
        "status" => Action::Status,
        _ => return None,
    };
    Some((crate::conversations::worker_sync_http::segment(id)?, action))
}
fn interval(request: &Request, action: Action) -> Result<u32, Error> {
    if request.target.contains('?') || request.body.len() > 4096 {
        return Err(Error::Invalid);
    }
    if action != Action::Start {
        return if request.body.is_empty() {
            Ok(5)
        } else {
            Err(Error::Invalid)
        };
    }
    if request.body.is_empty() {
        return Ok(5);
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(Error::Invalid);
    }
    let value = json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?;
    if value == Value::Null {
        return Ok(5);
    }
    let Value::Object(value) = value else {
        return Err(Error::Invalid);
    };
    if value.keys().any(|k| k != "interval") {
        return Err(Error::Invalid);
    }
    match value.get("interval") {
        None => Ok(5),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=3600).contains(n))
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let Some((id, action)) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let permission = if action == Action::Status {
        "codebases:read"
    } else {
        "codebases:write"
    };
    let (tenant, user) = match super::queue_runs::authorize(identity, &services, permission) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let method = if action == Action::Status {
        "GET"
    } else {
        "POST"
    };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    let interval = match interval(request, action) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_watch_request"),
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        if action != Action::Status {
            one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR UPDATE",&[Some(&id),Some(&tenant)])?.ok_or(Error::Forbidden)?;
            let enabled = if action == Action::Start {
                "true"
            } else {
                "false"
            };
            one(&mut c,"WITH saved AS (INSERT INTO workspace_watch_controls(workspace_id,tenant_id,enabled,interval_seconds,updated_by,updated_at) VALUES($1,$2,$3::boolean,$4::integer,$5,$6::timestamptz) ON CONFLICT(workspace_id) DO UPDATE SET enabled=EXCLUDED.enabled,interval_seconds=CASE WHEN EXCLUDED.enabled THEN EXCLUDED.interval_seconds ELSE workspace_watch_controls.interval_seconds END,updated_by=EXCLUDED.updated_by,updated_at=EXCLUDED.updated_at WHERE workspace_watch_controls.tenant_id=EXCLUDED.tenant_id RETURNING workspace_id) SELECT to_jsonb(saved) FROM saved",&[Some(&id),Some(&tenant),Some(enabled),Some(&interval.to_string()),Some(&user),Some(&now.isoformat())])?.ok_or(Error::Forbidden)?;
        }
        let row = one(
            &mut c,
            include_str!("../../sql/workspace_watch_status.sql"),
            &[Some(&id), Some(&tenant)],
        )?;
        if super::queue_runs::authorize(identity, &services, permission).ok()
            != Some((tenant.clone(), user.clone()))
        {
            return Err(Error::Forbidden);
        }
        command(
            &mut c,
            if action == Action::Status {
                "ROLLBACK"
            } else {
                "COMMIT"
            },
            Transaction::Idle,
        )
        .map_err(|_| Error::OutcomeUnknown)?;
        Ok(row)
    })();
    match result {
        Ok(Some(row)) => {
            let result = if action == Action::Status {
                row
            } else {
                let mut v = Object::from([
                    ("success".into(), Value::Bool(true)),
                    (
                        "message".into(),
                        Value::String(
                            if action == Action::Start {
                                "Watch mode enabled; registered workers may claim queued tasks."
                            } else {
                                "Watch mode stopped; existing runs may finish."
                            }
                            .into(),
                        ),
                    ),
                ]);
                if action == Action::Start {
                    v.insert("interval".into(), row["interval"].clone());
                }
                v
            };
            no_store(Response::json(200, &Value::Object(result)))
        }
        Ok(None) => failure(404, "workspace_not_found"),
        Err(Error::Forbidden) => failure(403, "watch_forbidden"),
        Err(Error::OutcomeUnknown) => failure(503, "watch_outcome_unknown"),
        Err(_) => failure(503, "watch_unavailable"),
    }
}
