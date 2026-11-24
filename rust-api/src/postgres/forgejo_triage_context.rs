//! Freeze code-stage triage evidence separately from the original remote prompt.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_workflow_journal,
    usage::Config,
};
use crate::{
    forgejo::{issue_plan::Plan, triage},
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Context {
    pub prefix: String,
    pub available: bool,
}
pub fn freeze(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Context, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // The journal fences the confirmed task receipt and current routing and
    // serializes concurrent first-time context preparation for this workflow.
    forgejo_workflow_journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Unavailable)?;
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let gateway = target.address.to_string();
    if plan.clone_url != target.clone_url
        || plan.repository != b.repository
        || text(&creation, "gateway")? != Some(gateway.as_str())
    {
        return Err(Error::Conflict);
    }
    let saved = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_triage_context t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",
        &[Some(b.tenant), Some(b.repository), Some(key)],
    )?;
    let result = if let Some(saved) = saved {
        if text(&saved, "gateway")? != Some(gateway.as_str()) {
            return Err(Error::Conflict);
        }
        let prefix = text(&saved, "prefix")?
            .ok_or(Error::Unavailable)?
            .to_owned();
        let Some(Value::Bool(available)) = saved.get("available") else {
            return Err(Error::Unavailable);
        };
        if prefix.len() > 64 * 1024 {
            return Err(Error::Unavailable);
        }
        Context {
            prefix,
            available: *available,
        }
    } else {
        let result = if plan.pull_request > 0 {
            Context {
                prefix: String::new(),
                available: true,
            }
        } else {
            let client = triage::Client::new(target.address, b.repository, target.token)
                .map_err(|_| Error::Invalid)?;
            let mut denied = None;
            let found = client.similar(plan.number, &plan.title, || {
                authorize(&workspace).map_err(|error| {
                    denied = Some(error);
                    triage::Error::Forbidden
                })
            });
            if let Some(error) = denied {
                return Err(error);
            }
            match found {
                Ok(candidates) => Context {
                    prefix: triage::instructions(plan.number, &candidates)
                        .map_err(|_| Error::Invalid)?,
                    available: true,
                },
                Err(triage::Error::Forbidden) => return Err(Error::Forbidden),
                // Legacy optional enrichment falls back to the base prompt on
                // provider failure. Persist that choice so retries stay exact.
                Err(_) => Context {
                    prefix: String::new(),
                    available: false,
                },
            }
        };
        c.query("INSERT INTO forgejo_triage_context(tenant_id,repository,delivery_key,gateway,prefix,available) VALUES($1,$2,$3,$4,$5,$6::boolean)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&gateway),Some(&result.prefix),Some(if result.available{"true"}else{"false"})]).map_err(|_|Error::Unavailable)?;
        result
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
