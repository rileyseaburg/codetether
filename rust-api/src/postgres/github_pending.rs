//! Bounded discovery of durable GitHub work; reading does not consume or claim it.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::json::{Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub struct Pending {
    pub digest: String,
    pub number: u64,
    pub pull_request: bool,
    pub fix_requested: bool,
}
pub fn list(
    config: &Config,
    binding: &Binding<'_>,
    limit: u32,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Vec<Pending>, Error> {
    if !(1..=100).contains(&limit)
        || binding.installation == 0
        || binding.installation > i64::MAX as u64
    {
        return Err(Error::Invalid);
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let records = rows(
        &mut c,
        "SELECT to_jsonb(i) FROM github_mention_inbox i WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND consumed_at IS NULL AND task_id IS NULL ORDER BY received_at,payload_digest LIMIT $4::integer",
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(&limit.to_string()),
        ],
    )?;
    let mut pending = Vec::new();
    for row in records {
        if text(&row, "workspace_id")? != Some(binding.workspace)
            || text(&row, "worker")? != Some(binding.worker)
            || text(&row, "model")? != Some(binding.model)
        {
            return Err(Error::Conflict);
        };
        let digest = text(&row, "payload_digest")?.ok_or(Error::Invalid)?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Invalid);
        };
        let Some(Value::Object(context)) = row.get("context") else {
            return Err(Error::Invalid);
        };
        let number = parse_number(context, "issue_number")?;
        let pr = match context.get("pr_number") {
            Some(Value::Null) => false,
            Some(_) => {
                if parse_number(context, "pr_number")? != number {
                    return Err(Error::Invalid);
                };
                true
            }
            None => return Err(Error::Invalid),
        };
        let Some(Value::Bool(fix_requested)) = context.get("fix_requested") else {
            return Err(Error::Invalid);
        };
        pending.push(Pending {
            digest: digest.into(),
            number,
            pull_request: pr,
            fix_requested: *fix_requested,
        });
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(pending)
}
fn parse_number(context: &Object, key: &str) -> Result<u64, Error> {
    let Some(Value::Number(n)) = context.get(key) else {
        return Err(Error::Invalid);
    };
    n.as_str()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
