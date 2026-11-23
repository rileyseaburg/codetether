//! Restartable review preparation: immutable diff input plus refreshed CI context.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope, Snapshot},
    usage::Config,
};
use crate::{
    forgejo::{client::Client, publisher},
    json::{self, Object, Value},
};
pub struct Options<'a> {
    pub worker: &'a str,
    pub attempt: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    WaitingForWriter,
    Prepared { chunks: usize, reused: bool },
}
fn active(c: &mut super::Session, s: &Scope<'_>) -> Result<bool, Error> {
    let row=one(c,"SELECT jsonb_build_object('active',EXISTS(SELECT 1 FROM tasks WHERE tenant_id=$1 AND status IN ('pending','queued','assigned','running','in_progress','working') AND COALESCE(metadata->>'repo',metadata->>'repository')=$2 AND metadata->>'pr_number'=$3 AND ((metadata->>'source'='forgejo-webhook' AND metadata->>'workflow_stage'='review_recovery') OR (COALESCE(metadata->>'pr_head_sha',metadata->>'head_sha')=$4 AND ((metadata->>'source'='forgejo-webhook' AND metadata->>'workflow_stage'='review') OR metadata->>'source'='forgejo-pr-review')))))",&[Some(s.tenant),Some(s.repository),Some(&s.number.to_string()),Some(s.head)])?.ok_or(Error::Unavailable)?;
    Ok(row.get("active") == Some(&Value::Bool(true)))
}
fn check(
    config: &Config,
    s: &Scope<'_>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = snapshots::owner(&mut c, s)?;
    authorize(&task)?;
    if !matches!(
        text(&task, "status")?,
        Some("working" | "pending" | "running")
    ) {
        return Err(Error::Conflict);
    }
    let busy = active(&mut c, s)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(busy)
}
/// The callback must verify service identity, permission, and current operator holds.
/// The client and worker must come from trusted integration configuration.
pub fn prepare(
    config: &Config,
    scope: &Scope<'_>,
    client: &Client,
    options: &Options<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if client.repository() != scope.repository
        || options.worker.is_empty()
        || options.worker.len() > 255
        || options.worker.chars().any(char::is_control)
        || options.attempt == 0
        || options.attempt > i64::MAX as u64
    {
        return Err(Error::Invalid);
    }
    if check(config, scope, &mut authorize)? {
        return Ok(Outcome::WaitingForWriter);
    }
    let previous = snapshots::load(config, scope, &mut authorize)?;
    let reused = previous.is_some();
    let mut denied = None;
    let mut network_check = || match check(config, scope, &mut authorize) {
        Ok(false) => Ok(()),
        Ok(true) => {
            denied = Some(Error::Conflict);
            Err(publisher::Error::Unavailable)
        }
        Err(e) => {
            denied = Some(e);
            Err(publisher::Error::Unavailable)
        }
    };
    let captured = (|| -> Result<Snapshot, publisher::Error> {
        if let Some(mut snapshot) = previous {
            let (_, base) =
                client.bound_review_head(scope.number, scope.head, &mut network_check)?;
            if text(&snapshot.context, "base_sha").ok().flatten() != Some(base.as_str()) {
                return Err(publisher::Error::Invalid);
            }
            let checks = client.review_checks(scope.head, &mut network_check)?;
            let (_, after) =
                client.bound_review_head(scope.number, scope.head, &mut network_check)?;
            if after != base {
                return Err(publisher::Error::Unavailable);
            }
            snapshot.context.insert(
                "ci".into(),
                Value::Array(checks.into_iter().map(Value::Object).collect()),
            );
            Ok(snapshot)
        } else {
            let evidence =
                client.capture_review_evidence(scope.number, scope.head, &mut network_check)?;
            Ok(Snapshot {
                context: evidence.context(scope.repository),
                chunks: evidence.capture.chunks,
            })
        }
    })();
    if let Some(e) = denied {
        return Err(e);
    }
    let snapshot = captured.map_err(|_| Error::Unavailable)?;
    if !reused {
        snapshots::save(config, scope, &snapshot, &mut authorize)?;
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // Coordinate checkpointing with new-work admission in this tenant.
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let task = snapshots::owner(&mut c, scope)?;
    authorize(&task)?;
    if !matches!(
        text(&task, "status")?,
        Some("working" | "pending" | "running")
    ) {
        return Err(Error::Conflict);
    }
    if active(&mut c, scope)? {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(Outcome::WaitingForWriter);
    }
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    match meta.get("review_attempt") {
        None => (),
        Some(Value::Number(old)) => {
            if old.as_str().parse::<u64>().map_err(|_| Error::Invalid)? > options.attempt {
                return Err(Error::Conflict);
            }
        }
        _ => return Err(Error::Invalid),
    }
    let manifest = snapshot
        .chunks
        .iter()
        .map(|chunk| {
            Value::Object(Object::from([
                ("index".into(), (chunk.index as u64).into()),
                ("bytes".into(), (chunk.text.len() as u64).into()),
                ("sha256".into(), Value::String(chunk.sha256.clone())),
            ]))
        })
        .collect();
    let patch = Value::Object(Object::from([
        ("review_attempt".into(), options.attempt.into()),
        ("review_context".into(), Value::Object(snapshot.context)),
        ("review_manifest".into(), Value::Array(manifest)),
        (
            "review_safe_worker".into(),
            Value::String(options.worker.into()),
        ),
    ]));
    c.query("UPDATE tasks SET status='working',metadata=metadata || $3::jsonb,updated_at=NOW() WHERE id=$1 AND tenant_id=$2",&[Some(scope.owner),Some(scope.tenant),Some(&json::encode(&patch))]).map_err(|_|Error::Unavailable)?;
    authorize(&task)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Outcome::Prepared {
        chunks: snapshot.chunks.len(),
        reused,
    })
}
