//! Evaluate complete admitted chunk coverage from live, locked task results.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_chunk_result::validated_output,
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::json::{self, Object, Value};
#[derive(Debug)]
pub struct Report {
    pub verdict: &'static str,
    pub detail: String,
    pub task_ids: Vec<String>,
    pub findings: Vec<Value>,
}
impl Report {
    fn blocked(reason: &str) -> Self {
        Self {
            verdict: "BLOCKED",
            detail: reason.into(),
            task_ids: vec![],
            findings: vec![],
        }
    }
}
pub fn evaluate(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    evaluate_inner(config, scope, attempt, false, authorize)
}
/// Freeze the evaluated decision before remote publication. Replays must still
/// validate live evidence and match the original decision exactly.
pub fn stage_decision(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    evaluate_inner(config, scope, attempt, true, authorize)
}
/// A preparation timeout has no complete snapshot to aggregate. Persist a
/// fixed blocked decision, never caller-provided error text or an approval.
pub fn stage_preparation_timeout(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    if attempt == 0 || attempt > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(m)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if !matches!(
        text(&owner, "status")?,
        Some("working" | "pending" | "running")
    ) || match m.get("review_attempt") {
        Some(v) => v != &attempt.into(),
        None => attempt != 1,
    } {
        return Err(Error::Conflict);
    }
    if one(&mut c,"SELECT jsonb_build_object('task',task_id) FROM forgejo_review_chunk_admissions WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint LIMIT 1",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string())])?.is_some() {return Err(Error::Conflict)}
    let report =
        Report::blocked("Review blocked: `review_legacy_drain_timeout`. No approval was issued.");
    stage(&mut c, scope, attempt, &report)?;
    c.query("UPDATE tasks SET status='working',metadata=metadata || jsonb_build_object('review_attempt',$3::bigint,'review_error_reason','review_legacy_drain_timeout') WHERE tenant_id=$1 AND id=$2",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string())]).map_err(|_|Error::Unavailable)?;
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(report)
}
fn evaluate_inner(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    persist: bool,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Report, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(&owner, "status")? != Some("working")
        || attempt == 0
        || meta.get("review_attempt") != Some(&attempt.into())
    {
        return Err(Error::Conflict);
    }
    let snapshot = snapshots::stored(&mut c, scope)?.ok_or(Error::Conflict)?;
    let journal = rows(
        &mut c,
        "SELECT to_jsonb(j) FROM forgejo_review_chunk_admissions j WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint ORDER BY chunk_index LIMIT 129",
        &[
            Some(scope.tenant),
            Some(scope.owner),
            Some(&attempt.to_string()),
        ],
    )?;
    if journal.len() != snapshot.chunks.len() {
        let report = Report::blocked("Exact chunk coverage was not established.");
        if persist {
            stage(&mut c, scope, attempt, &report)?;
        }
        authorize(&owner)?;
        command(
            &mut c,
            if persist { "COMMIT" } else { "ROLLBACK" },
            Transaction::Idle,
        )
        .map_err(|_| Error::OutcomeUnknown)?;
        return Ok(report);
    }
    let mut tasks = Vec::new();
    let mut ids = Vec::new();
    let mut outputs = Vec::new();
    let mut incomplete = false;
    for (row, chunk) in journal.iter().zip(&snapshot.chunks) {
        if row.get("chunk_index") != Some(&(chunk.index as u64).into()) {
            return Err(Error::Conflict);
        }
        let id = text(row, "task_id")?.ok_or(Error::Conflict)?;
        let task = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(id), Some(scope.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        authorize(&task)?;
        match validated_output(scope, attempt, chunk, &task)? {
            Some(output) => outputs.push(output),
            None => incomplete = true,
        }
        tasks.push(task);
        ids.push(id.to_owned());
    }
    let report = if incomplete {
        Report::blocked("Exact chunk coverage was not established.")
    } else {
        let mut verdict = "APPROVED";
        let mut findings = Vec::new();
        for output in outputs {
            match text(&output, "verdict")? {
                Some("BLOCKED") => verdict = "BLOCKED",
                Some("CHANGES_REQUESTED") if verdict != "BLOCKED" => verdict = "CHANGES_REQUESTED",
                _ => (),
            }
            let Some(Value::Array(values)) = output.get("findings") else {
                return Err(Error::Invalid);
            };
            findings.extend(values.iter().cloned());
        }
        if json::encode(&Value::Array(findings.clone())).len() > 512000 {
            Report::blocked("Review findings exceed the aggregate output limit.")
        } else {
            let digest = text(&snapshot.context, "complete_diff_sha256")?.ok_or(Error::Invalid)?;
            let mut detail = format!(
                "Exact coverage: {}/{} chunks; complete diff SHA-256 `{digest}`.\n",
                ids.len(),
                snapshot.chunks.len()
            );
            for finding in &findings {
                let Value::Object(f) = finding else {
                    return Err(Error::Invalid);
                };
                // Encode fields as JSON so malformed optional types remain data.
                let file = f
                    .get("file")
                    .cloned()
                    .unwrap_or(Value::String(String::new()));
                let description = f
                    .get("description")
                    .cloned()
                    .unwrap_or(Value::String(String::new()));
                detail.push_str(&format!(
                    "- {}: {} — {}\n",
                    text(f, "severity")?.unwrap_or(""),
                    json::encode(&file),
                    json::encode(&description)
                        .chars()
                        .take(2000)
                        .collect::<String>()
                ));
            }
            Report {
                verdict,
                detail,
                task_ids: ids,
                findings,
            }
        }
    };
    if persist {
        stage(&mut c, scope, attempt, &report)?;
    }
    authorize(&owner)?;
    for task in &tasks {
        authorize(task)?;
    }
    command(
        &mut c,
        if persist { "COMMIT" } else { "ROLLBACK" },
        Transaction::Idle,
    )
    .map_err(|_| Error::OutcomeUnknown)?;
    Ok(report)
}

fn stage(
    c: &mut super::Session,
    scope: &Scope<'_>,
    attempt: u64,
    report: &Report,
) -> Result<(), Error> {
    let decision = Value::Object(Object::from([
        ("verdict".into(), Value::String(report.verdict.into())),
        ("detail".into(), Value::String(report.detail.clone())),
        (
            "task_ids".into(),
            Value::Array(report.task_ids.iter().cloned().map(Value::String).collect()),
        ),
        ("findings".into(), Value::Array(report.findings.clone())),
    ]));
    let encoded = json::encode(&decision);
    if encoded.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let attempt = attempt.to_string();
    let args = [
        Some(scope.tenant),
        Some(scope.owner),
        Some(attempt.as_str()),
    ];
    if let Some(old) = one(
        c,
        "SELECT to_jsonb(d) FROM forgejo_review_decisions d WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR UPDATE",
        &args,
    )? {
        if old.get("decision") != Some(&decision)
            || text(&old, "repository")? != Some(scope.repository)
            || text(&old, "head_sha")? != Some(scope.head)
            || old.get("pr_number") != Some(&scope.number.into())
            || text(&old, "state")? != Some("pending")
        {
            return Err(Error::Conflict);
        }
    } else {
        c.query("INSERT INTO forgejo_review_decisions(tenant_id,owner_task_id,attempt,repository,pr_number,head_sha,decision) VALUES($1,$2,$3::bigint,$4,$5::bigint,$6,$7::jsonb)",&[args[0],args[1],args[2],Some(scope.repository),Some(&scope.number.to_string()),Some(scope.head),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    }
    Ok(())
}
