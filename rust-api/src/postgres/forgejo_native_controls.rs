//! Signed controls enter the native workflow journal and dedupe ledger atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_workflow_journal::{self as journal, Delivery, Snapshot},
    usage::Config,
};
use crate::{
    forgejo::{control::Control, workflow::Event},
    ids::Uuid,
    json::Object,
    temporal::ControlAction,
};

/// The binding must come from operator configuration. The signed remote task
/// resolves through stored creation receipts, never a caller-supplied local ID.
pub fn admit(
    config: &Config,
    b: &Binding<'_>,
    control: &Control,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    admit_enrolled(config, std::slice::from_ref(b), control, |_, row| {
        authorize(row)
    })
}

/// Resolve one remote task across enrolled repositories before applying it.
/// A numeric Forgejo task ID alone is not a repository identity.
pub fn admit_enrolled(
    config: &Config,
    bindings: &[Binding<'_>],
    control: &Control,
    mut authorize: impl FnMut(&Binding<'_>, &Object) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    if bindings.is_empty() || bindings.len() > 1000 {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let tenants: std::collections::BTreeSet<_> = bindings.iter().map(|b| b.tenant).collect();
    for tenant in tenants {
        one(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
            &[Some(tenant)],
        )?
        .ok_or(Error::Forbidden)?;
    }
    let mut selected = None;
    let mut seen = std::collections::BTreeSet::new();
    for b in bindings {
        if !seen.insert((b.tenant, b.repository, b.workspace, b.worker, b.model)) {
            continue;
        }
        for remediation in [false, true] {
            let sql = if remediation {
                "SELECT jsonb_build_object('key',c.head_sha) FROM forgejo_remediation_creation c JOIN forgejo_remediation_inbox i USING(tenant_id,repository,head_sha) WHERE c.tenant_id=$1 AND c.repository=$2 AND c.remote_task_id=$3::bigint AND i.workspace_id=$4 AND i.worker=$5 AND i.model=$6 LIMIT 2 FOR SHARE OF c"
            } else {
                "SELECT jsonb_build_object('key',c.delivery_key) FROM forgejo_task_creation c JOIN forgejo_issue_inbox i USING(tenant_id,repository,delivery_key) WHERE c.tenant_id=$1 AND c.repository=$2 AND c.remote_task_id=$3::bigint AND i.workspace_id=$4 AND i.worker=$5 AND i.model=$6 LIMIT 2 FOR SHARE OF c"
            };
            let matches = rows(
                &mut c,
                sql,
                &[
                    Some(b.tenant),
                    Some(b.repository),
                    Some(&control.task().to_string()),
                    Some(b.workspace),
                    Some(b.worker),
                    Some(b.model),
                ],
            )?;
            for row in matches {
                let key = text(&row, "key")?.ok_or(Error::Conflict)?.to_owned();
                if selected.replace((b, key, remediation)).is_some() {
                    return Err(Error::Conflict);
                }
            }
        }
    }
    let (b, key, remediation) = selected.ok_or(Error::Forbidden)?;
    let key = key.as_str();
    let mut authorize = |row: &Object| authorize(b, row);
    let advance = if remediation {
        journal::advance_remediation_on
    } else {
        journal::advance_on
    };
    let mut snapshot = advance(&mut c, b, key, None, &mut authorize)?;
    let stored = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_native_controls r WHERE tenant_id=$1 AND request_id=$2 FOR UPDATE",
        &[Some(b.tenant), Some(control.request_id())],
    )?;
    if let Some(stored) = stored {
        if text(&stored, "digest")? != Some(control.digest())
            || text(&stored, "repository")? != Some(b.repository)
            || text(&stored, "delivery_key")? != Some(key)
        {
            return Err(Error::Conflict);
        }
        snapshot.duplicate = true;
    } else {
        let event = match control.signal().action {
            ControlAction::Cancel => Event::Cancel,
            ControlAction::Retry => Event::Retry,
        };
        let id = format!(
            "control:{}",
            Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated()
        );
        snapshot = advance(
            &mut c,
            b,
            key,
            Some(Delivery {
                id: &id,
                expected_revision: snapshot.revision,
                event: &event,
            }),
            &mut authorize,
        )?;
        c.query("INSERT INTO forgejo_native_controls(tenant_id,request_id,repository,delivery_key,digest,event_id) VALUES($1,$2,$3,$4,$5,$6)",&[Some(b.tenant),Some(control.request_id()),Some(b.repository),Some(key),Some(control.digest()),Some(&id)]).map_err(|_|Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(snapshot)
}
