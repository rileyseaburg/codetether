//! Authorized durable run admission. Execution belongs to the managed poller.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs, ralph_runs,
};
use crate::{
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    let scope = || queue_runs::authorize(identity, &services, "ralph:write");
    let (tenant, user) = match scope() {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != ralph_runs::PATH {
        return failure(422, "invalid_ralph_query");
    }
    if request.body.len() > 256 * 1024 {
        return failure(413, "ralph_request_too_large");
    }
    let mut types = request.header_values("content-type");
    if !types.next().is_some_and(|v| {
        std::str::from_utf8(v).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    }) || types.next().is_some()
    {
        return failure(415, "json_required");
    }
    let parsed = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok());
    let Some(Value::Object(body)) = parsed else {
        return failure(422, "invalid_ralph_run");
    };
    if !clean(&Value::Object(body.clone())) {
        return failure(422, "invalid_ralph_run");
    };
    let id = match Uuid::generate() {
        Ok(v) => v.hyphenated(),
        Err(_) => return failure(503, "identifier_unavailable"),
    };
    let Some(run) = normalize(body, &id, now) else {
        return failure(422, "invalid_ralph_run");
    };
    let Some(Value::String(workspace)) = run.get("codebase_id") else {
        return failure(422, "workspace_required");
    };
    let binding = match runtime.authorize_rule_workspace(identity, workspace) {
        Ok(v) => v,
        Err(_) => return failure(403, "workspace_forbidden"),
    };
    if binding.tenant_id() != tenant {
        return failure(403, "workspace_forbidden");
    }
    if !runtime.loops.ralph_running(workspace) {
        return failure(503, "ralph_worker_unavailable");
    }
    match super::finops_guard::check(&runtime.database, &tenant, now) {
        Ok(v) if v.get("allowed") == Some(&Value::Bool(true)) => {}
        Ok(_) => return failure(403, "budget_exhausted"),
        Err(_) => return failure(503, "budget_unavailable"),
    }
    let result = (|| {
        let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(workspace),Some(&tenant),Some(binding.path())])?.ok_or(Error::Forbidden)?;
        let encoded = json::encode(&Value::Object(run.clone()));
        let stored=one(&mut c,"WITH inserted AS (INSERT INTO ralph_runs(id,tenant_id,workspace_id,prd,model,max_iterations,run_mode,max_parallel,status,current_iteration,created_at) VALUES($1,$2,$3,$4::jsonb->'prd',$4::jsonb->>'model',($4::jsonb->>'max_iterations')::integer,$4::jsonb->>'run_mode',($4::jsonb->>'max_parallel')::integer,'pending',0,$5::timestamptz) RETURNING *) SELECT to_jsonb(inserted) FROM inserted",&[Some(&id),Some(&tenant),Some(workspace),Some(&encoded),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        if scope().map_err(|_| Error::Forbidden)? != (tenant.clone(), user.clone()) {
            return Err(Error::Forbidden);
        }
        let current = runtime.authorize_rule_workspace(identity, workspace)?;
        if current.tenant_id() != tenant || current.path() != binding.path() {
            return Err(Error::Forbidden);
        }
        if !runtime.loops.ralph_running(workspace) {
            return Err(Error::Unavailable);
        }
        let response = ralph_runs::project(&stored, now).ok_or(Error::Invalid)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(response)
    })();
    match result {
        Ok(v) => no_store(Response::json(200, &Value::Object(v))),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                ("error".into(), Value::String("run_commit_unknown".into())),
                ("run_id".into(), Value::String(id)),
            ])),
        )),
        Err(_) => failure(503, "ralph_create_unavailable"),
    }
}
fn normalize(body: Object, id: &str, now: &Timestamp) -> Option<Object> {
    if body.keys().any(|k| {
        !matches!(
            k.as_str(),
            "prd" | "codebase_id" | "model" | "max_iterations" | "run_mode" | "max_parallel"
        )
    }) {
        return None;
    }
    let Value::String(workspace) = body.get("codebase_id")? else {
        return None;
    };
    if workspace.is_empty() || workspace.len() > 512 || workspace.chars().any(char::is_control) {
        return None;
    }
    let Value::Object(prd) = body.get("prd")? else {
        return None;
    };
    for key in ["project", "description"] {
        if !matches!(prd.get(key), Some(Value::String(_))) {
            return None;
        }
    }
    if !matches!(
        prd.get("branchName").or_else(|| prd.get("branch_name")),
        Some(Value::String(_))
    ) {
        return None;
    }
    let Some(Value::Array(stories)) = prd.get("userStories").or_else(|| prd.get("user_stories"))
    else {
        return None;
    };
    if stories.len() > 1000 {
        return None;
    }
    for story in stories {
        let Value::Object(story) = story else {
            return None;
        };
        for key in ["id", "title", "description"] {
            if !matches!(story.get(key), Some(Value::String(_))) {
                return None;
            }
        }
    }
    let workspace = workspace.clone();
    let mut raw = body;
    raw.insert("id".into(), Value::String(id.into()));
    raw.insert("workspace_id".into(), Value::String(workspace.clone()));
    raw.insert("status".into(), Value::String("pending".into()));
    raw.insert("current_iteration".into(), 0_i64.into());
    for (key, default) in [
        ("max_iterations", 10_i64.into()),
        ("max_parallel", 3_i64.into()),
        ("run_mode", Value::String("sequential".into())),
    ] {
        if !raw.contains_key(key) {
            raw.insert(key.into(), default);
        }
    }
    let run = ralph_runs::project(&raw, now)?;
    if let Some(Value::String(model)) = run.get("model")
        && (model.is_empty() || model.len() > 256 || model.chars().any(char::is_control))
    {
        return None;
    }
    // Check every story's identifiers and task representation before admitting it.
    let Value::Object(prd) = run.get("prd")? else {
        return None;
    };
    let Value::Array(stories) = prd.get("userStories")? else {
        return None;
    };
    let mut ids = std::collections::BTreeSet::new();
    for story in stories {
        let Value::Object(story) = story else {
            return None;
        };
        let Value::String(id) = story.get("id")? else {
            return None;
        };
        let Value::String(title) = story.get("title")? else {
            return None;
        };
        let Value::Number(priority) = story.get("priority")? else {
            return None;
        };
        let priority = priority.as_str().parse::<i64>().ok()?;
        if id.is_empty()
            || id.len() > 512
            || id.chars().any(char::is_control)
            || !ids.insert(id)
            || title.len() + id.len() + 10 > 1024
            || i32::try_from(10_i64.checked_sub(priority)?).is_err()
        {
            return None;
        }
    }
    super::ralph_execution::advance(&run, &Default::default(), now).ok()?;
    Some(run)
}

fn clean(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.contains('\0'),
        Value::Array(v) => v.iter().all(clean),
        Value::Object(o) => o.iter().all(|(k, v)| !k.contains('\0') && clean(v)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input() -> Object {
        let Value::Object(v)=json::parse(r#"{"codebase_id":"workspace","prd":{"project":"P","branch_name":"main","description":"D","user_stories":[{"id":"one","title":"One","description":"D","acceptance_criteria":["Pass"]}]}}"#).unwrap()else{panic!()};
        v
    }
    #[test]
    fn aliases_and_defaults_are_normalized() {
        let run = normalize(input(), "run", &Timestamp::now_naive_utc().unwrap()).unwrap();
        assert_eq!(run["max_iterations"], 10_i64.into());
        assert_eq!(run["max_parallel"], 3_i64.into());
        let Value::Object(prd) = &run["prd"] else {
            panic!()
        };
        assert_eq!(prd["branchName"], Value::String("main".into()));
        assert!(prd.contains_key("userStories"));
    }
    #[test]
    fn refuses_invalid_limits_forged_fields_and_duplicate_stories() {
        let now = Timestamp::now_naive_utc().unwrap();
        for (k, v) in [
            ("max_iterations", 0_i64.into()),
            ("max_iterations", 51_i64.into()),
            ("max_parallel", 11_i64.into()),
            ("run_mode", Value::String("bad".into())),
            ("tenant_id", Value::String("foreign".into())),
            ("codebase_id", Value::Null),
        ] {
            let mut body = input();
            body.insert(k.into(), v);
            assert!(normalize(body, "run", &now).is_none());
        }
        let mut body = input();
        let Some(Value::Object(mut prd)) = body.remove("prd") else {
            panic!()
        };
        let Some(Value::Array(mut stories)) = prd.remove("user_stories") else {
            panic!()
        };
        stories.push(stories[0].clone());
        prd.insert("user_stories".into(), Value::Array(stories));
        body.insert("prd".into(), Value::Object(prd));
        assert!(normalize(body, "run", &now).is_none());
        assert!(!clean(&Value::Array(vec![Value::String(
            "nul\0value".into()
        )])));
    }
}
