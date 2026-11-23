//! Durable creation for the in-process cron backend. Cluster reconciliation is separate.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    cron::{Driver, configuration},
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    driver: Driver,
    now: &Timestamp,
) -> Response {
    let (tenant, user) = match authorize(identity, &services, "cronjobs:write") {
        Ok(scope) => scope,
        Err(r) => return r,
    };
    if driver != Driver::App {
        return failure(
            503,
            if driver == Driver::Disabled {
                "cron_scheduler_disabled"
            } else {
                "cron_cluster_reconciliation_unavailable"
            },
        );
    }
    let Some(mut body) = parse(request, now) else {
        return failure(422, "invalid_cronjob");
    };
    let id = match Uuid::generate() {
        Ok(id) => id.hyphenated(),
        Err(_) => return failure(503, "identifier_unavailable"),
    };
    body.insert("id".into(), Value::String(id.clone()));
    body.insert("tenant_id".into(), Value::String(tenant.clone()));
    body.insert("user_id".into(), Value::String(user));
    body.insert("created_at".into(), Value::String(now.isoformat()));
    body.insert("updated_at".into(), Value::String(now.isoformat()));
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let setting = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if setting.command != "SET" || setting.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        // A supplied workspace must belong to this tenant. The template does not
        // confer execution authority; dispatch must recheck current ownership.
        if let Some(Value::Object(template)) = body.get("task_template") {
            for key in ["workspace_id", "codebase_id"] {
                if let Some(Value::String(workspace))=template.get(key).filter(|v|!matches!(v,Value::Null))
                    && !workspace.is_empty()
                    && one(&mut conn,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(workspace),Some(&tenant)])?.is_none() {
                        return Err(Error::Forbidden);
                    }
            }
        }
        let created = one(
            &mut conn,
            include_str!("../../sql/create_cronjob.sql"),
            &[Some(&json::encode(&Value::Object(body)))],
        )?
        .ok_or(Error::Unavailable)?;
        if created.get("id") != Some(&Value::String(id.clone())) {
            return Err(Error::Unavailable);
        }
        let mut row = one(
            &mut conn,
            include_str!("../../sql/cronjob_read.sql"),
            &[
                Some(&tenant),
                Some(&id),
                Some("false"),
                Some("1"),
                Some("0"),
                Some("1"),
                Some(driver.as_str()),
            ],
        )?
        .ok_or(Error::Unavailable)?;
        let Some(Value::Array(mut items)) = row.remove("items") else {
            return Err(Error::Unavailable);
        };
        if items.len() != 1 {
            return Err(Error::Unavailable);
        }
        let result = items.remove(0);
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(result)
    })();
    match result {
        Ok(row) => no_store(Response::json(201, &row)),
        Err(Error::Forbidden) => failure(403, "workspace_forbidden"),
        Err(error) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "error".into(),
                    Value::String(
                        if error == Error::OutcomeUnknown {
                            "cronjob_create_outcome_unknown"
                        } else {
                            "cronjob_create_failed"
                        }
                        .into(),
                    ),
                ),
                ("cronjob_id".into(), Value::String(id)),
            ])),
        )),
    }
}
fn parse(request: &Request, now: &Timestamp) -> Option<Object> {
    if request.method != "POST" || request.target.contains('?') || request.body.len() > 256 * 1024 {
        return None;
    }
    let Value::Object(body) = json::parse(std::str::from_utf8(&request.body).ok()?).ok()? else {
        return None;
    };
    validate(body, now)
}
pub(super) fn validate(mut body: Object, now: &Timestamp) -> Option<Object> {
    if body.keys().any(|key| {
        !matches!(
            key.as_str(),
            "name" | "description" | "cron_expression" | "task_template" | "timezone" | "enabled"
        )
    }) {
        return None;
    }
    let Some(Value::String(name)) = body.get("name") else {
        return None;
    };
    if name.trim().is_empty() || name.chars().count() > 255 || name.contains('\0') {
        return None;
    }
    let Some(Value::String(expression)) = body.get("cron_expression") else {
        return None;
    };
    if expression.is_empty() || expression.len() > 100 {
        return None;
    }
    let timezone = match body.get("timezone") {
        None => "UTC",
        Some(Value::String(zone)) if !zone.is_empty() && zone.len() <= 50 => zone,
        _ => return None,
    };
    let next = configuration::next_run(
        &Object::from([
            ("cron_expression".into(), Value::String(expression.clone())),
            ("timezone".into(), Value::String(timezone.into())),
        ]),
        now,
    )
    .ok()?;
    body.insert("timezone".into(), Value::String(timezone.into()));
    match body.get("description") {
        None => {
            body.insert("description".into(), Value::Null);
        }
        Some(Value::String(_) | Value::Null) => (),
        _ => return None,
    }
    match body.get("enabled") {
        None => {
            body.insert("enabled".into(), Value::Bool(true));
        }
        Some(Value::Bool(_)) => (),
        _ => return None,
    }
    match body.get("task_template") {
        None => {
            body.insert("task_template".into(), Value::Object(Object::new()));
        }
        Some(Value::Object(template)) => {
            for key in ["workspace_id", "codebase_id"] {
                if !matches!(
                    template.get(key),
                    None | Some(Value::String(_) | Value::Null)
                ) {
                    return None;
                }
            }
            if let (Some(Value::String(a)), Some(Value::String(b))) =
                (template.get("workspace_id"), template.get("codebase_id"))
                && a != b
            {
                return None;
            }
        }
        _ => return None,
    }
    body.insert("next_run_at".into(), Value::String(next.isoformat()));
    Some(body)
}
