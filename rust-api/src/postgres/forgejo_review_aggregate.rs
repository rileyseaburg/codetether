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
        authorize(&owner)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(Report::blocked("Exact chunk coverage was not established."));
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
    authorize(&owner)?;
    for task in &tasks {
        authorize(task)?;
    }
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(report)
}
