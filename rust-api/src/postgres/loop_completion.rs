//! Best-effort loop feedback after a task commit. Iteration/state updates are
//! atomic and idempotent, so reconciliation can safely call this again.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    execution::{AgentTask, Status},
    json::{self, Object, Value},
    timestamp::Timestamp,
};

fn output(status: Status, result: Option<&str>) -> Object {
    if status == Status::Failed {
        return Object::from([
            (
                "error".into(),
                Value::String(
                    result
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Task failed")
                        .into(),
                ),
            ),
            ("_failed".into(), Value::Bool(true)),
        ]);
    }
    let Some(result) = result.filter(|s| !s.is_empty()) else {
        return Object::new();
    };
    // Match the first fenced JSON block, then try the entire response.
    if let Some((_, after)) = result.split_once("```json") {
        let after = after.trim_start_matches(|c: char| c.is_whitespace() && c != '\n');
        if let Some(after) = after.strip_prefix('\n')
            && let Some((body, _)) = after.split_once("\n```")
            && let Ok(Value::Object(object)) = json::parse(body)
        {
            return object;
        }
    }
    if let Ok(Value::Object(object)) = json::parse(result) {
        return object;
    }
    let summary: String = result.chars().take(500).collect();
    Object::from([
        ("summary".into(), Value::String(summary.clone())),
        (
            "next_state".into(),
            Value::Object(Object::from([(
                "last_result".into(),
                Value::String(summary),
            )])),
        ),
    ])
}
pub fn record(
    config: &Config,
    tenant: &str,
    task: &AgentTask,
    now: &Timestamp,
) -> Result<bool, Error> {
    if !matches!(task.status(), Status::Completed | Status::Failed) {
        return Ok(false);
    }
    let Value::Object(snapshot) = task.to_value() else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(metadata)) = snapshot.get("metadata") else {
        return Ok(false);
    };
    let Some(Value::String(loop_id)) = metadata.get("perpetual_loop_id") else {
        return Ok(false);
    };
    if loop_id.is_empty() {
        return Ok(false);
    }
    if tenant.is_empty() {
        return Err(Error::Forbidden);
    }
    let state = output(task.status(), text(&snapshot, "result")?);
    let next = state
        .get("next_state")
        .cloned()
        .unwrap_or_else(|| Value::Object(state.clone()));
    let mut connection = config.connect()
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    // Recheck durable task linkage and tenant; metadata is never authorization.
    let found = one(
        &mut connection,
        "SELECT jsonb_build_object('id',l.id) FROM perpetual_loops l JOIN tasks t ON t.metadata->>'perpetual_loop_id'=l.id AND t.tenant_id=l.tenant_id WHERE l.id=$1 AND l.tenant_id=$2 AND t.id=$3 AND t.status=$4 FOR UPDATE OF l",
        &[
            Some(loop_id),
            Some(tenant),
            Some(task.id()),
            Some(task.status().as_str()),
        ],
    )?;
    if found.is_none() {
        return Ok(false);
    }
    let iterations = rows(
        &mut connection,
        "SELECT to_jsonb(i) FROM perpetual_loop_iterations i WHERE loop_id=$1 AND task_id=$2 AND completed_at IS NULL ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(loop_id), Some(task.id())],
    )?;
    if iterations.is_empty() {
        return Ok(false);
    }
    if iterations.len() != 1 {
        return Err(Error::Conflict);
    }
    let id = text(&iterations[0], "id")?.ok_or(Error::Unavailable)?;
    let result=connection.query("UPDATE perpetual_loop_iterations SET output_state=$2::jsonb,completed_at=$3::timestamptz WHERE id=$1",&[Some(id),Some(&json::encode(&Value::Object(state))),Some(&now.isoformat())]).map_err(|_|Error::Unavailable)?;
    if result.command != "UPDATE 1" {
        return Err(Error::Unavailable);
    }
    let result = connection
        .query(
            "UPDATE perpetual_loops SET state=$2::jsonb,updated_at=$3::timestamptz WHERE id=$1 AND NOT EXISTS (SELECT 1 FROM perpetual_loop_iterations newer WHERE newer.loop_id=$1 AND newer.completed_at IS NOT NULL AND newer.iteration_number > (SELECT iteration_number FROM perpetual_loop_iterations WHERE id=$4))",
            &[
                Some(loop_id),
                Some(&json::encode(&next)),
                Some(&now.isoformat()),
                Some(id),
            ],
        )
        .map_err(|_| Error::Unavailable)?;
    if !matches!(result.command.as_str(), "UPDATE 0" | "UPDATE 1") {
        return Err(Error::Unavailable);
    }
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(true)
}

#[derive(Default)]
pub struct Recovery {
    pub recorded: usize,
    pub failed: usize,
    /// Stop this page and reconcile durable state before scheduling more work.
    pub uncertain: bool,
}
/// Recover missed feedback from durable terminal tasks, never replay execution.
pub fn reconcile(
    config: &Config,
    tenant: &str,
    now: &Timestamp,
    limit: u32,
) -> Result<Recovery, Error> {
    if tenant.is_empty()
        || tenant.len() > 1024
        || tenant.contains('\0')
        || !(1..=100).contains(&limit)
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect()
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let candidates = rows(
        &mut connection,
        "SELECT to_jsonb(t) FROM tasks t WHERE t.tenant_id=$1 AND t.status IN ('completed','failed') AND EXISTS (SELECT 1 FROM perpetual_loops l JOIN perpetual_loop_iterations i ON i.loop_id=l.id WHERE l.tenant_id=$1 AND l.id=t.metadata->>'perpetual_loop_id' AND i.task_id=t.id AND i.completed_at IS NULL) ORDER BY t.id LIMIT $2::integer",
        &[Some(tenant), Some(&limit.to_string())],
    )?;
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    drop(connection);
    let mut result = Recovery::default();
    for row in candidates {
        let recorded = AgentTask::from_row(&row, now)
            .map_err(|_| Error::Invalid)
            .and_then(|task| record(config, tenant, &task, now));
        match recorded {
            Ok(true) => result.recorded += 1,
            Ok(false) => (),
            Err(Error::OutcomeUnknown) => {
                result.failed += 1;
                result.uncertain = true;
                break;
            }
            Err(_) => result.failed += 1,
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_json_fences_and_preserves_unicode_summary_limit() {
        assert_eq!(
            output(
                Status::Completed,
                Some("Intro\n```json\n{\"next_state\":{\"n\":2}}\n```\nEnd")
            ),
            output(Status::Completed, Some("{\"next_state\":{\"n\":2}}"))
        );
        let row = output(Status::Completed, Some(&"é".repeat(501)));
        assert_eq!(row["summary"], Value::String("é".repeat(500)));
        assert_eq!(
            output(Status::Failed, None)["error"],
            Value::String("Task failed".into())
        );
    }
}
