//! Atomic event/health/cron rule dispatch under a verified workspace grant.
use super::{
    Session, Transaction,
    decision_audit::{self, Decision},
    execution_claim::{Error, command, one, text},
    execution_create::{Created, create_in_transaction},
    rule_condition,
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding,
    dispatch::{self, Job},
    execution::store::Publisher,
    json::{self, Object, Value},
    routing,
    timestamp::Timestamp,
};
#[derive(Clone, Copy)]
pub enum Trigger<'a> {
    /// Due time is rechecked under the rule lock using trusted server time.
    Cron,
    /// Tenant must come from the authenticated event source, not event data.
    Event {
        tenant: &'a str,
        kind: &'a str,
        data: &'a Value,
    },
    /// Re-read the tenant-owned health result; don't trust supplied status.
    Health { check_id: &'a str },
}
pub struct Request<'a> {
    pub workspace: &'a WorkspaceBinding,
    pub rule_id: &'a str,
    pub run_id: &'a str,
    pub task_id: &'a str,
    pub now: &'a Timestamp,
    pub trigger: Trigger<'a>,
}
pub fn dispatch<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    request: Request<'_>,
    publisher: &P,
) -> Result<Option<Created<P::Error>>, Error> {
    dispatch_inner(config, routing, request, publisher, None)
}
/// Stable source/event identity for authenticated internal event producers.
/// Receipt, rule run, task, and audit commit atomically; repeats publish nothing.
pub fn dispatch_event_once<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    request: Request<'_>,
    publisher: &P,
    source: &str,
    event_id: &str,
) -> Result<Option<Created<P::Error>>, Error> {
    if !matches!(request.trigger, Trigger::Event { .. })
        || source.is_empty()
        || source.len() > 128
        || event_id.is_empty()
        || event_id.len() > 255
        || source.chars().any(char::is_control)
        || event_id.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    dispatch_inner(
        config,
        routing,
        request,
        publisher,
        Some((source, event_id)),
    )
}
fn dispatch_inner<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    request: Request<'_>,
    publisher: &P,
    receipt: Option<(&str, &str)>,
) -> Result<Option<Created<P::Error>>, Error> {
    let Request {
        workspace,
        rule_id,
        run_id,
        task_id,
        now,
        trigger,
    } = request;
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if [rule_id, run_id, task_id]
        .iter()
        .any(|s| s.is_empty() || s.len() > 1024 || s.contains('\0'))
    {
        return Err(Error::Invalid);
    }
    let tenant = workspace.tenant_id();
    if let Trigger::Event {
        tenant: event_tenant,
        ..
    } = &trigger
        && *event_tenant != tenant
    {
        return Err(Error::Forbidden);
    }
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let row = one(
        &mut connection,
        "SELECT to_jsonb(r) FROM agent_rules r WHERE id=$1 AND tenant_id=$2 AND ($3::text IS NULL OR action->>'codebase_id'=$3) FOR UPDATE",
        &[Some(rule_id), Some(tenant), receipt.map(|_| workspace.id())],
    )?
    .ok_or(Error::Forbidden)?;
    one(&mut connection,
        "SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",
        &[Some(workspace.id()),Some(tenant),Some(workspace.path())])?.ok_or(Error::Forbidden)?;
    if let Some((source, event_id)) = receipt {
        let inserted = one(
            &mut connection,
            "WITH added AS (INSERT INTO rule_event_receipts(source,event_id,rule_id,tenant_id,planned_run_id,planned_task_id,processed_at) VALUES ($1,$2,$3,$4,$5,$6,$7::timestamptz) ON CONFLICT DO NOTHING RETURNING event_id) SELECT to_jsonb(added) FROM added",
            &[
                Some(source),
                Some(event_id),
                Some(rule_id),
                Some(tenant),
                Some(run_id),
                Some(task_id),
                Some(&now.isoformat()),
            ],
        )?;
        if inserted.is_none() {
            return Ok(None);
        }
    }
    if row.get("enabled") != Some(&Value::Bool(true)) {
        return skip(&mut connection, receipt.is_some());
    }
    let Some(Value::Object(rule_config)) = row.get("trigger_config") else {
        return Err(Error::Invalid);
    };
    let action = row.get("action").ok_or(Error::Invalid)?;
    let Value::Object(action_object) = action else {
        return Err(Error::Invalid);
    };
    if action_object.get("codebase_id") != Some(&Value::String(workspace.id().into())) {
        return Err(Error::Forbidden);
    }
    let payload = match trigger {
        Trigger::Cron => {
            if text(&row, "trigger_type")? != Some("cron") {
                return skip(&mut connection, receipt.is_some());
            }
            if let Some(value) = row.get("next_run_at").filter(|v| **v != Value::Null) {
                let due = Timestamp::from_value(value).map_err(|_| Error::Invalid)?;
                if now.elapsed_utc_micros(&due) < 0 {
                    return skip(&mut connection, receipt.is_some());
                }
            }
            let next = crate::cron::configuration::next_run(rule_config, now)
                .map_err(|_| Error::Invalid)?;
            // Advance with the task/run/audit transaction, including a deliberate
            // cooldown skip. Any failed task creation rolls this update back.
            one(&mut connection,
                "WITH updated AS (UPDATE agent_rules SET next_run_at=$2::timestamptz,updated_at=$3::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(updated) FROM updated",
                &[Some(rule_id),Some(&next.isoformat()),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
            Value::Object(Object::from([(
                "trigger".into(),
                Value::String("cron".into()),
            )]))
        }
        Trigger::Event { kind, data, .. } => {
            if text(&row, "trigger_type")? != Some("event") {
                return skip(&mut connection, receipt.is_some());
            }
            if kind.is_empty() || kind.len() > 256 || json::encode(data).len() > 256 * 1024 {
                return Err(Error::Invalid);
            }
            if !rule_condition::event(rule_config, kind, data).map_err(|_| Error::Invalid)? {
                return skip(&mut connection, receipt.is_some());
            }
            Value::Object(Object::from([
                ("trigger".into(), Value::String("event".into())),
                ("event_type".into(), Value::String(kind.into())),
                ("event_data".into(), data.clone()),
            ]))
        }
        Trigger::Health { check_id } => {
            if text(&row, "trigger_type")? != Some("threshold")
                || rule_config.get("health_check_id") != Some(&Value::String(check_id.into()))
            {
                return skip(&mut connection, receipt.is_some());
            }
            let health=one(&mut connection,
                "SELECT jsonb_build_object('status',last_status,'result',last_result,'consecutive',consecutive_failures) FROM health_checks WHERE id=$1 AND tenant_id=$2 AND last_checked_at IS NOT NULL FOR SHARE",
                &[Some(check_id),Some(tenant)])?.ok_or(Error::Forbidden)?;
            let status = text(&health, "status")?.ok_or(Error::Invalid)?;
            let result = health.get("result").ok_or(Error::Invalid)?;
            let Some(Value::Number(n)) = health.get("consecutive") else {
                return Err(Error::Invalid);
            };
            let consecutive = n.as_str().parse::<i64>().map_err(|_| Error::Invalid)?;
            if !rule_condition::health(rule_config, status, result, consecutive)
                .map_err(|_| Error::Invalid)?
            {
                return skip(&mut connection, receipt.is_some());
            }
            Value::Object(Object::from([
                ("trigger".into(), Value::String("threshold".into())),
                ("health_check_id".into(), Value::String(check_id.into())),
                ("check_status".into(), Value::String(status.into())),
                ("check_result".into(), result.clone()),
            ]))
        }
    };
    if json::encode(&payload).len() > 256 * 1024 {
        return Err(Error::Invalid);
    }
    let due=one(&mut connection,
        "SELECT jsonb_build_object('due',true) FROM agent_rules WHERE id=$1 AND (last_triggered_at IS NULL OR COALESCE(cooldown_seconds,0)<=0 OR last_triggered_at+cooldown_seconds*interval '1 second'<=$2::timestamptz)",
        &[Some(rule_id),Some(&now.isoformat())])?.is_some();
    if !due {
        record_run(
            &mut connection,
            run_id,
            rule_id,
            tenant,
            &payload,
            None,
            "cooldown_skipped",
            now,
        )?;
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(None);
    }
    let user = text(&row, "user_id")?;
    if let Some(user) = user {
        let allowed = one(
            &mut connection,
            "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
            &[Some(user)],
        )?
        .ok_or(Error::Unavailable)?;
        if allowed.get("allowed") != Some(&Value::Bool(true)) {
            return skip(&mut connection, receipt.is_some());
        }
    }
    let name = text(&row, "name")?.ok_or(Error::Invalid)?;
    let mut prepared = dispatch::prepare(
        routing,
        Job {
            id: rule_id,
            run_id,
            name: &format!("rule:{name}"),
            template: action,
            tenant_id: Some(tenant),
            user_id: user,
            trigger_mode: "proactive_rule",
        },
    )
    .map_err(|_| Error::Invalid)?;
    let Some(Value::Object(mut metadata)) = prepared.arguments.remove("metadata") else {
        return Err(Error::Invalid);
    };
    for (key, value) in [
        ("tenant_id", tenant),
        ("rule_id", rule_id),
        ("rule_run_id", run_id),
        ("cronjob_id", rule_id),
        ("cronjob_run_id", run_id),
        ("trigger_mode", "proactive_rule"),
    ] {
        metadata.insert(key.into(), Value::String(value.into()));
    }
    metadata.remove("user_id");
    if let Some(user) = user {
        metadata.insert("user_id".into(), Value::String(user.into()));
    }
    prepared
        .arguments
        .insert("metadata".into(), Value::Object(metadata));
    let task = create_in_transaction(&mut connection, workspace, &prepared, task_id, now)?;
    record_run(
        &mut connection,
        run_id,
        rule_id,
        tenant,
        &payload,
        Some(task_id),
        "task_created",
        now,
    )?;
    one(&mut connection,
        "WITH updated AS (UPDATE agent_rules SET last_triggered_at=$2::timestamptz,trigger_count=COALESCE(trigger_count,0)+1,updated_at=$2::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(updated) FROM updated",
        &[Some(rule_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    decision_audit::record_rule(
        &mut connection,
        tenant,
        user,
        now,
        Decision {
            kind: "trigger_rule",
            description: &format!("Rule {name} triggered"),
            trigger: payload,
            decision: Value::Object(Object::from([
                ("rule_id".into(), Value::String(rule_id.into())),
                ("run_id".into(), Value::String(run_id.into())),
                ("routing".into(), prepared.routing.to_value()),
            ])),
            task: Some(task_id),
            outcome: "pending",
        },
    )?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(connection);
    Ok(Some(Created {
        publication: publisher.publish(&task),
        task,
    }))
}
fn skip<E>(connection: &mut Session, receipt: bool) -> Result<Option<Created<E>>, Error> {
    if receipt {
        command(connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    }
    Ok(None)
}
#[allow(clippy::too_many_arguments)]
fn record_run(
    connection: &mut Session,
    id: &str,
    rule: &str,
    tenant: &str,
    payload: &Value,
    task: Option<&str>,
    status: &str,
    now: &Timestamp,
) -> Result<(), Error> {
    one(connection,
        "WITH inserted AS (INSERT INTO agent_rule_runs(id,rule_id,tenant_id,trigger_payload,task_id,status,started_at,completed_at) VALUES ($1,$2,$3,$4::jsonb,$5,$6,$7::timestamptz,$7::timestamptz) RETURNING id) SELECT to_jsonb(inserted) FROM inserted",
        &[Some(id),Some(rule),Some(tenant),Some(&json::encode(payload)),task,Some(status),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    Ok(())
}
