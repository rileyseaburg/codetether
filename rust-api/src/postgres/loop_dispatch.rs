//! Atomic loop iteration/task creation under a verified workspace binding.
use super::{
    Session, Transaction,
    decision_audit::{self, Decision},
    execution_claim::{Error, command, one, text},
    execution_create::{Created, create_in_transaction},
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding,
    dispatch::{self, Job},
    execution::store::Publisher,
    json::{self, Object, Value},
    routing,
    timestamp::Timestamp,
};

pub struct Iteration<'a> {
    pub workspace: &'a WorkspaceBinding,
    pub loop_id: &'a str,
    pub iteration_id: &'a str,
    pub task_id: &'a str,
    pub now: &'a Timestamp,
    /// Server configuration, not worker/request input.
    pub downgrade_threshold: f64,
}

/// None means not due, capped, billing-denied, or newly budget-exhausted.
/// Stable IDs allow reconciliation after an unknown commit.
pub fn dispatch<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    request: Iteration<'_>,
    publisher: &P,
) -> Result<Option<Created<P::Error>>, Error> {
    let Iteration {
        workspace,
        loop_id,
        iteration_id,
        task_id,
        now,
        downgrade_threshold,
    } = request;
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if [loop_id, iteration_id, task_id]
        .iter()
        .any(|s| s.is_empty() || s.len() > 1024 || s.contains('\0'))
        || !downgrade_threshold.is_finite()
        || !(0.0..=1.0).contains(&downgrade_threshold)
    {
        return Err(Error::Invalid);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let row=one(&mut connection,
        "SELECT to_jsonb(l) FROM perpetual_loops l JOIN workspaces w ON w.id=l.workspace_id AND w.tenant_id=l.tenant_id WHERE l.id=$1 AND l.tenant_id=$2 AND l.workspace_id=$3 AND w.path=$4 FOR UPDATE OF l FOR SHARE OF w",
        &[Some(loop_id),Some(workspace.tenant_id()),Some(workspace.id()),Some(workspace.path())])?.ok_or(Error::Forbidden)?;
    let due = one(
        &mut connection,
        "SELECT jsonb_build_object('due',true) FROM perpetual_loops WHERE id=$1 AND status='running' AND iterations_today < max_iterations_per_day AND (last_iteration_at IS NULL OR last_iteration_at + iteration_interval_seconds * interval '1 second' <= $2::timestamptz)",
        &[Some(loop_id), Some(&now.isoformat())],
    )?;
    if due.is_none() {
        return Ok(None);
    }
    let integer = |key: &str| -> Result<i64, Error> {
        match row.get(key) {
            Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid),
            _ => Err(Error::Invalid),
        }
    };
    let user = text(&row, "user_id")?;
    let ceiling = integer("daily_cost_ceiling_cents")?;
    let spent = integer("cost_today_cents")?;
    if ceiling > 0 && spent >= ceiling {
        one(&mut connection,
            "WITH changed AS (UPDATE perpetual_loops SET status='budget_exhausted',updated_at=$2::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",
            &[Some(loop_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        decision_audit::record_loop(
            &mut connection,
            workspace.tenant_id(),
            user,
            now,
            Decision {
                kind: "budget_exhausted",
                description: &format!("Loop {loop_id} paused at its daily cost ceiling"),
                trigger: Value::Object(Object::from([
                    ("loop_id".into(), Value::String(loop_id.into())),
                    ("spent".into(), spent.into()),
                    ("ceiling".into(), ceiling.into()),
                ])),
                decision: Value::Object(Object::from([
                    ("action".into(), Value::String("status_change".into())),
                    (
                        "new_status".into(),
                        Value::String("budget_exhausted".into()),
                    ),
                ])),
                task: None,
                outcome: "success",
            },
        )?;
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(None);
    }
    if let Some(user) = user {
        let allowed = one(
            &mut connection,
            "SELECT jsonb_build_object('allowed',allowed) FROM check_user_task_limits($1)",
            &[Some(user)],
        )?
        .ok_or(Error::Unavailable)?;
        if allowed.get("allowed") != Some(&Value::Bool(true)) {
            return Ok(None);
        }
    }
    let number = integer("iteration_count")?
        .checked_add(1)
        .filter(|n| *n > 0 && *n <= i32::MAX as i64)
        .ok_or(Error::Invalid)?;
    let persona = text(&row, "persona_slug")?.ok_or(Error::Invalid)?;
    let profile = one(
        &mut connection,
        "SELECT jsonb_build_object('prompt',system_prompt) FROM worker_profiles WHERE slug=$1 AND (tenant_id=$2 OR (tenant_id IS NULL AND is_builtin=true))",
        &[Some(persona), Some(workspace.tenant_id())],
    )?;
    let fallback = format!("You are the {persona} agent.");
    let system = profile
        .as_ref()
        .map(|p| text(p, "prompt"))
        .transpose()?
        .flatten()
        .filter(|s| !s.is_empty())
        .unwrap_or(&fallback);
    let state = row
        .get("state")
        .filter(|v| **v != Value::Null)
        .cloned()
        .unwrap_or(Value::Object(Object::new()));
    let prompt = format!(
        "{system}\n\n---\n## Perpetual Loop Iteration #{number}\n\nYou are in a persistent cognition loop. Build on the carried observations and conclusions.\n\n### Carried State\n\x60\x60\x60json\n{}\n\x60\x60\x60\n\nReview the carried state, perform your persona's primary function, and record your findings, decisions, and actions. Return a JSON object in a json code block with \"next_state\" for the next iteration and \"summary\" for a brief human-readable account.\n",
        json::encode(&state)
    );
    let mut metadata = Object::from([
        ("perpetual_loop_id".into(), Value::String(loop_id.into())),
        ("iteration_number".into(), number.into()),
        ("loop_state".into(), state.clone()),
    ]);
    if ceiling > 0 && spent as f64 >= ceiling as f64 * downgrade_threshold {
        metadata.insert("budget_tier".into(), Value::String("fast".into()));
    }
    let prefix: String = loop_id.chars().take(8).collect();
    let template = Value::Object(Object::from([
        ("prompt".into(), Value::String(prompt)),
        (
            "title".into(),
            Value::String(format!("Loop {prefix}… iter #{number}")),
        ),
        ("agent_type".into(), Value::String("explore".into())),
        ("codebase_id".into(), Value::String(workspace.id().into())),
        ("worker_personality".into(), Value::String(persona.into())),
        ("metadata".into(), Value::Object(metadata)),
    ]));
    let prepared = dispatch::prepare(
        routing,
        Job {
            id: loop_id,
            run_id: iteration_id,
            name: &format!("loop:{persona}:{prefix}"),
            template: &template,
            tenant_id: Some(workspace.tenant_id()),
            user_id: user,
            trigger_mode: "perpetual_loop",
        },
    )
    .map_err(|_| Error::Invalid)?;
    let task = create_in_transaction(&mut connection, workspace, &prepared, task_id, now)?;
    one(&mut connection,
        "WITH inserted AS (INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id,input_state,started_at) VALUES ($1,$2,$3::integer,$4,$5::jsonb,$6::timestamptz) RETURNING id) SELECT to_jsonb(inserted) FROM inserted",
        &[Some(iteration_id),Some(loop_id),Some(&number.to_string()),Some(task_id),Some(&json::encode(&state)),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    one(&mut connection,
        "WITH changed AS (UPDATE perpetual_loops SET iteration_count=iteration_count+1,iterations_today=iterations_today+1,last_iteration_at=$2::timestamptz,last_heartbeat=$2::timestamptz,updated_at=$2::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",
        &[Some(loop_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    decision_audit::record_loop(
        &mut connection,
        workspace.tenant_id(),
        user,
        now,
        Decision {
            kind: "dispatch_iteration",
            description: &format!("Loop {prefix}… iter #{number} dispatched"),
            trigger: Value::Object(Object::from([
                ("loop_id".into(), Value::String(loop_id.into())),
                ("iteration".into(), number.into()),
            ])),
            decision: Value::Object(Object::from([
                ("task_id".into(), Value::String(task_id.into())),
                ("iteration_id".into(), Value::String(iteration_id.into())),
                ("persona".into(), Value::String(persona.into())),
                ("routing".into(), prepared.routing.to_value()),
            ])),
            task: Some(task_id),
            outcome: "pending",
        },
    )?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(connection);
    Ok(Some(Created {
        publication: publisher.publish(&task),
        task,
    }))
}
