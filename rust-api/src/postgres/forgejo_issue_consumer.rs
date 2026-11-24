//! Bounded queue consumption with durable crash backoff and session ownership.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    usage::Config,
};
use crate::{
    forgejo::task_creation::Created,
    json::{self, Object, Value},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    Busy,
    Created { key: String, task: Created },
    Failed { key: String, error: Error },
}

/// Process at most one due receipt for an operator-configured binding. PostgreSQL
/// supplies time. A dedicated connection holds queue ownership across dispatch;
/// closing it (including process death) releases ownership. Persisted backoff
/// precedes remote IO, so a crashing consumer cannot create a tight retry loop.
pub fn consume_one(
    config: &Config,
    binding: &Binding<'_>,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let lock = format!(
        "forgejo-issue-consumer:{}",
        json::encode(&Value::Array(vec![
            Value::String(binding.tenant.into()),
            Value::String(binding.repository.into()),
            Value::String(binding.workspace.into())
        ]))
    );
    let locked = one(
        &mut c,
        "SELECT jsonb_build_object('locked',pg_try_advisory_lock(hashtextextended($1,0)))",
        &[Some(&lock)],
    )?
    .ok_or(Error::Unavailable)?;
    if locked.get("locked") != Some(&Value::Bool(true)) {
        return Ok(Outcome::Busy);
    }
    let candidate = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND workspace_id=$3 AND worker=$4 AND model=$5 AND context->'actionable'='true'::jsonb AND next_dispatch_at<=NOW() AND NOT EXISTS (SELECT 1 FROM forgejo_task_creation c WHERE c.tenant_id=r.tenant_id AND c.repository=r.repository AND c.delivery_key=r.delivery_key AND c.remote_task_id IS NOT NULL) ORDER BY next_dispatch_at,received_at,COALESCE(legacy_delivery_order,delivery_key),delivery_key LIMIT 1",
        &[
            Some(binding.tenant),
            Some(binding.repository),
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
        ],
    )?;
    let Some(candidate) = candidate else {
        return Ok(Outcome::Idle);
    };
    let key = text(&candidate, "delivery_key")?
        .ok_or(Error::Unavailable)?
        .to_owned();
    authorize(&workspace)?;
    // 5,10,20,... seconds, capped at 5 minutes. Saturate the counter too.
    c.query("UPDATE forgejo_issue_inbox SET next_dispatch_at=NOW()+make_interval(secs=>LEAST(300,5*power(2,LEAST(dispatch_attempts,6)))::double precision),dispatch_attempts=LEAST(dispatch_attempts,9223372036854775806)+1 WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",
        &[Some(binding.tenant),Some(binding.repository),Some(&key)]).map_err(|_|Error::OutcomeUnknown)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let result =
        super::forgejo_issue_dispatch::dispatch(config, binding, &key, target, &mut authorize);
    // Keep the lock alive until the dispatch's own durable result is established.
    let outcome = match result {
        Ok(task) => Outcome::Created { key, task },
        Err(error) => Outcome::Failed { key, error },
    };
    drop(c);
    Ok(outcome)
}
