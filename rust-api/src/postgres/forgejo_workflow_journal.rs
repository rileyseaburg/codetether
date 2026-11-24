//! Authorized, ordered workflow history. State and next phase derive from replay.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::{
        issue_plan::Plan,
        workflow::{Event, State},
    },
    json::{self, Object, Value},
};
const MAX_EVENTS: u64 = 10000;
pub struct Delivery<'a> {
    pub id: &'a str,
    pub expected_revision: u64,
    pub event: &'a Event,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub state: State,
    pub revision: u64,
    pub duplicate: bool,
}
fn number(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}
/// Initialize/read a created task's workflow, or atomically append one event.
/// Event source authentication is the caller's responsibility; workspace
/// authorization is repeated even for exact duplicate deliveries.
pub fn advance(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    delivery: Option<Delivery<'_>>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let result = advance_on(&mut c, b, key, delivery, authorize)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}

pub(super) fn advance_on(
    c: &mut super::Session,
    b: &Binding<'_>,
    key: &str,
    delivery: Option<Delivery<'_>>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    advance_source_on(c, b, key, false, delivery, authorize)
}

/// Read or advance a confirmed remediation creation through the same workflow
/// state machine and event journal. This does not admit worker execution.
pub fn advance_remediation(
    config: &Config,
    b: &Binding<'_>,
    head: &str,
    delivery: Option<Delivery<'_>>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let result = advance_remediation_on(&mut c, b, head, delivery, authorize)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}

pub(super) fn advance_remediation_on(
    c: &mut super::Session,
    b: &Binding<'_>,
    head: &str,
    delivery: Option<Delivery<'_>>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    advance_source_on(c, b, head, true, delivery, authorize)
}

fn advance_source_on(
    c: &mut super::Session,
    b: &Binding<'_>,
    key: &str,
    remediation: bool,
    delivery: Option<Delivery<'_>>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    if let Some(d) = &delivery {
        if d.id.is_empty()
            || d.id.len() > 255
            || d.id.chars().any(char::is_control)
            || d.expected_revision >= MAX_EVENTS
        {
            return Err(Error::Invalid);
        }
        Event::from_value(&d.event.to_value()).map_err(|_| Error::Invalid)?;
    }
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let inbox_sql = if remediation {
        "SELECT to_jsonb(r) FROM forgejo_remediation_inbox r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR SHARE"
    } else {
        "SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR SHARE"
    };
    let inbox = one(
        c,
        inbox_sql,
        &[Some(b.tenant), Some(b.repository), Some(key)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&inbox, "workspace_id")? != Some(b.workspace)
        || text(&inbox, "worker")? != Some(b.worker)
        || text(&inbox, "model")? != Some(b.model)
    {
        return Err(Error::Conflict);
    }
    let creation_sql = if remediation {
        "SELECT to_jsonb(r) FROM forgejo_remediation_creation r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR SHARE"
    } else {
        "SELECT to_jsonb(r) FROM forgejo_task_creation r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR SHARE"
    };
    let creation = one(
        c,
        creation_sql,
        &[Some(b.tenant), Some(b.repository), Some(key)],
    )?
    .ok_or(Error::Conflict)?;
    let remote = number(&creation, "remote_task_id").map_err(|_| Error::Conflict)?;
    let is_pr = if remediation {
        let Some(Value::Object(fields)) = inbox.get("request") else {
            return Err(Error::Conflict);
        };
        let request = crate::forgejo::remediation::Request::parse(fields.clone())
            .map_err(|_| Error::Conflict)?;
        if request.repository() != b.repository
            || request.head() != key
            || !request.has_bound_conversation()
            || creation.get("payload") != Some(&request.creation_payload())
        {
            return Err(Error::Conflict);
        }
        true
    } else {
        let plan=one(c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR SHARE",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
        let plan = Plan::from_object(&plan).map_err(|_| Error::Unavailable)?;
        plan.pull_request > 0
    };
    c.query("INSERT INTO forgejo_workflow_journal(tenant_id,repository,delivery_key,remote_task_id,is_pr,remediation) VALUES($1,$2,$3,$4::bigint,$5::boolean,$6::boolean) ON CONFLICT DO NOTHING",&[Some(b.tenant),Some(b.repository),Some(key),Some(&remote.to_string()),Some(if is_pr {"true"}else{"false"}),Some(if remediation {"true"}else{"false"})]).map_err(|_|Error::Unavailable)?;
    let journal=one(c,"SELECT to_jsonb(j) FROM forgejo_workflow_journal j WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Unavailable)?;
    let mut revision = number(&journal, "revision")?;
    if number(&journal, "version")? != 1
        || number(&journal, "remote_task_id")? != remote
        || journal.get("is_pr") != Some(&Value::Bool(is_pr))
        || journal.get("remediation") != Some(&Value::Bool(remediation))
        || revision > MAX_EVENTS
    {
        return Err(Error::Conflict);
    }
    let history = rows(
        c,
        "SELECT to_jsonb(e) FROM forgejo_workflow_events e WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 ORDER BY revision LIMIT 10001",
        &[Some(b.tenant), Some(b.repository), Some(key)],
    )?;
    if history.len() as u64 != revision {
        return Err(Error::Unavailable);
    }
    let mut state = State::new(is_pr, remediation);
    let mut duplicate = false;
    for (index, row) in history.iter().enumerate() {
        if number(row, "revision")? != index as u64 + 1 {
            return Err(Error::Unavailable);
        }
        let payload = row.get("payload").ok_or(Error::Unavailable)?;
        state
            .apply(Event::from_value(payload).map_err(|_| Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?;
        if let Some(d) = &delivery
            && text(row, "event_id")? == Some(d.id)
        {
            if payload != &d.event.to_value() || d.expected_revision != index as u64 {
                return Err(Error::Conflict);
            }
            duplicate = true;
        }
    }
    if let Some(d) = delivery
        && !duplicate
    {
        if d.expected_revision != revision {
            return Err(Error::Conflict);
        }
        state.apply(d.event.clone()).map_err(|_| Error::Conflict)?;
        revision += 1;
        c.query("INSERT INTO forgejo_workflow_events(tenant_id,repository,delivery_key,revision,event_id,payload) VALUES($1,$2,$3,$4::bigint,$5,$6::jsonb)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&revision.to_string()),Some(d.id),Some(&json::encode(&d.event.to_value()))]).map_err(|_|Error::Unavailable)?;
        c.query("UPDATE forgejo_workflow_journal SET revision=$4::bigint WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key),Some(&revision.to_string())]).map_err(|_|Error::Unavailable)?;
    }
    authorize(&workspace)?;
    Ok(Snapshot {
        state,
        revision,
        duplicate,
    })
}
