//! Read recovery admission inputs inside the caller's ownership transaction.
//! No cached approval or caller-provided history authorizes a recovery writer.
use super::{
    Session,
    execution_claim::{Error, one, rows, text},
    forgejo_review_snapshot::{self as snapshot, Scope},
};
use crate::{
    forgejo::recovery_plan::{Gate, History},
    json::{Object, Value},
};
pub enum State {
    Skip,
    Waiting,
    Existing(String),
    NeedsInput {
        blocker: String,
        domain: &'static str,
    },
    Ready {
        owner: Object,
        source: Object,
        history: History,
        blocked_evidence: bool,
    },
}
fn attempt(meta: &Object) -> Result<u64, Error> {
    match meta.get("review_attempt") {
        None => Ok(1),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
/// Caller must hold the native issue ownership lock and tenant admission lock.
/// All selected task rows are tenant-scoped and passed through authorization.
/// Returned Ready is a planning input, not proof of remote writer ownership.
pub fn load(
    c: &mut Session,
    scope: &Scope<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<State, Error> {
    let owner = snapshot::owner(c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    let current = attempt(meta)?;
    match crate::forgejo::recovery_plan::gate(&owner, true).map_err(|_| Error::Invalid)? {
        Gate::Skip => return Ok(State::Skip),
        Gate::NeedsInput { blocker, domain } => return Ok(State::NeedsInput { blocker, domain }),
        Gate::Eligible => (),
    }
    let mut blocked_evidence = false;
    if text(meta, "review_error_reason")? == Some("review_chunk_blocked")
        && let Some(stored) = snapshot::stored(c, scope)?
    {
        let admissions = rows(
            c,
            "SELECT to_jsonb(a) FROM forgejo_review_chunk_admissions a WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint ORDER BY chunk_index LIMIT 129",
            &[
                Some(scope.tenant),
                Some(scope.owner),
                Some(&current.to_string()),
            ],
        )?;
        if admissions.len() > 128 {
            return Err(Error::Conflict);
        }
        for admission in admissions {
            let Some(Value::Number(index)) = admission.get("chunk_index") else {
                return Err(Error::Invalid);
            };
            let index = index
                .as_str()
                .parse::<usize>()
                .map_err(|_| Error::Invalid)?;
            let chunk = stored
                .chunks
                .iter()
                .find(|chunk| chunk.index == index)
                .ok_or(Error::Conflict)?;
            let task = one(
                c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
                &[text(&admission, "task_id")?, Some(scope.tenant)],
            )?
            .ok_or(Error::Conflict)?;
            authorize(&task)?;
            if let Some(output) =
                super::forgejo_chunk_result::validated_output(scope, current, chunk, &task)?
            {
                blocked_evidence |= text(&output, "verdict")? == Some("BLOCKED");
            }
        }
    }
    match crate::forgejo::recovery_plan::gate(&owner, blocked_evidence)
        .map_err(|_| Error::Invalid)?
    {
        Gate::Skip => return Ok(State::Skip),
        Gate::NeedsInput { blocker, domain } => return Ok(State::NeedsInput { blocker, domain }),
        Gate::Eligible => (),
    }
    let sources = rows(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND metadata->>'source'='forgejo-webhook' AND metadata->>'repo'=$2 AND metadata->'forgejo_published_pr'->>'number'=$3 AND metadata->>'forgejo_agent_task_id' IS NOT NULL ORDER BY created_at DESC,id DESC LIMIT 1 FOR SHARE",
        &[
            Some(scope.tenant),
            Some(scope.repository),
            Some(&scope.number.to_string()),
        ],
    )?;
    let Some(source) = sources.into_iter().next() else {
        return Ok(State::NeedsInput {
            blocker: "writer_authorization_missing".into(),
            domain: "writer_authorization",
        });
    };
    authorize(&source)?;
    let history = rows(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND metadata->>'source'='forgejo-webhook' AND metadata->>'repo'=$2 AND metadata->>'pr_number'=$3 AND metadata->>'workflow_stage'='review_recovery' ORDER BY created_at,id LIMIT 4 FOR SHARE",
        &[
            Some(scope.tenant),
            Some(scope.repository),
            Some(&scope.number.to_string()),
        ],
    )?;
    let mut active = false;
    for task in &history {
        authorize(task)?;
        let Some(Value::Object(m)) = task.get("metadata") else {
            return Err(Error::Invalid);
        };
        let prior = match m.get("recovery_review_attempt") {
            None => 1,
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        if text(m, "review_owner_id")? == Some(scope.owner) && prior == current {
            return Ok(State::Existing(
                text(task, "id")?.ok_or(Error::Invalid)?.into(),
            ));
        }
        active |= matches!(
            text(task, "status")?,
            Some("pending" | "queued" | "assigned" | "running" | "working" | "in_progress")
        );
        let run = one(
            c,
            "SELECT jsonb_build_object('active',true) FROM task_runs WHERE tenant_id=$1 AND task_id=$2 AND status IN ('queued','running','needs_input') LIMIT 1",
            &[Some(scope.tenant), text(task, "id")?],
        )?;
        active |= run.is_some();
    }
    if active {
        return Ok(State::Waiting);
    }
    if history.len() >= crate::forgejo::recovery_plan::MAX_RECOVERIES as usize {
        return Ok(State::NeedsInput {
            blocker: "recovery_attempts_exhausted".into(),
            domain: "recovery",
        });
    }
    authorize(&owner)?;
    authorize(&source)?;
    Ok(State::Ready {
        owner,
        source,
        history: History {
            total: history.len() as u64,
            active: false,
            same_attempt: false,
        },
        blocked_evidence,
    })
}
