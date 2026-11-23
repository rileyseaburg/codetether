//! Rule changes after proactive authorization, serialized with dispatch.
use super::{
    Session, Transaction,
    conversations::Database,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::access,
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
};
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
fn patch(request: &Request) -> Result<(Object, [Option<String>; 7]), u16> {
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(415);
    }
    if request.body.len() > 256 * 1024 {
        return Err(413);
    }
    let Value::Object(row) = json::parse(std::str::from_utf8(&request.body).map_err(|_| 422_u16)?)
        .map_err(|_| 422_u16)?
    else {
        return Err(422);
    };
    let names = [
        "name",
        "description",
        "enabled",
        "cooldown_seconds",
        "trigger_config",
        "action",
        "trigger_type",
    ];
    let mut fields: [Option<String>; 7] = Default::default();
    if row.is_empty() {
        return Err(422);
    }
    for (key, value) in row.iter() {
        let i = names.iter().position(|s| s == key).ok_or(422_u16)?;
        fields[i] = Some(match (i, value) {
            (0, Value::String(s))
                if !s.is_empty() && s.chars().count() <= 255 && !s.contains('\0') =>
            {
                s.clone()
            }
            (1, Value::String(s)) if !s.contains('\0') => s.clone(),
            (2, Value::Bool(v)) => v.to_string(),
            (3, Value::Number(n)) => {
                let n = n.as_str().parse::<i32>().map_err(|_| 422_u16)?;
                if n < 0 {
                    return Err(422);
                }
                n.to_string()
            }
            (4 | 5, Value::Object(_)) => json::encode(value),
            (6, Value::String(kind)) if request.method == "POST"
                && matches!(kind.as_str(), "event" | "cron" | "threshold") => kind.clone(),
            _ => return Err(422),
        });
    }
    if request.method == "POST" && [0, 4, 5, 6].iter().any(|&i| fields[i].is_none()) {
        return Err(422);
    }
    Ok((row, fields))
}
pub(super) fn handle(
    request: &Request,
    user: &Object,
    services: Services<'_>,
    id: &str,
    now: &crate::timestamp::Timestamp,
) -> Response {
    if request.target.contains('?') || (request.method == "DELETE" && !request.body.is_empty()) {
        return failure(422, "invalid_rule_request");
    }
    let (patch, fields) = if matches!(request.method.as_str(), "PUT" | "POST") {
        match patch(request) {
            Ok(v) => v,
            Err(status) => return failure(status, "invalid_rule_patch"),
        }
    } else {
        (Object::new(), Default::default())
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return failure(403, "tenant_required");
    };
    let created_id = if request.method == "POST" {
        match crate::ids::Uuid::generate() {
            Ok(id) => Some(id.hyphenated()),
            Err(_) => return failure(503, "id_unavailable"),
        }
    } else { None };
    let id = created_id.as_deref().unwrap_or(id);
    let owner = ["user_id", "id", "sub"].iter().find_map(|key| match user.get(*key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    });
    let config = services.database;
    let binding = if let Some(Value::Object(action)) = patch.get("action") {
        let Some(Value::String(workspace)) = action
            .get("codebase_id")
            .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
        else {
            return failure(422, "action_workspace_required");
        };
        let input = match build_input(
            user,
            "tasks:write",
            &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
            services.roles,
        ) {
            Ok(i) => i,
            Err(_) => return failure(401, "invalid_identity"),
        };
        match services.opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return failure(403, "forbidden"),
            Err(_) => return failure(503, "policy_unavailable"),
        }
        let database = match Database::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        ) {
            Ok(db) => db,
            Err(_) => return failure(503, "workspace_unavailable"),
        };
        match access::authorize_workspace(
            workspace,
            &Verified(user.clone()),
            &database,
            services.opa,
            services.roles,
        ) {
            Ok(b) => Some(b),
            Err(access::Error::Unavailable) => return failure(503, "workspace_unavailable"),
            Err(_) => return failure(403, "workspace_denied"),
        }
    } else {
        None
    };
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let current = if request.method == "POST" { patch.clone() } else {
        let Some(current) = one(
            &mut connection,
            "SELECT to_jsonb(r) FROM agent_rules r WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(id), Some(tenant)],
        )?
        else {
            return Ok(None);
        };
        current
        };
        if let Some(binding) = binding {
            one(&mut connection,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(binding.id()),Some(tenant),Some(binding.path())])?.ok_or(Error::Forbidden)?;
        }
        if let Some(Value::Object(trigger)) = patch.get("trigger_config")
            && text(&current, "trigger_type")? == Some("threshold")
        {
            let Some(Value::String(check)) = trigger.get("health_check_id") else {
                return Err(Error::Invalid);
            };
            one(&mut connection,"SELECT jsonb_build_object('id',id) FROM health_checks WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(check),Some(tenant)])?.ok_or(Error::Forbidden)?;
        }
        if let Some(Value::Object(trigger)) = patch.get("trigger_config") {
            validate_trigger(text(&current, "trigger_type")?.ok_or(Error::Invalid)?, trigger)?;
        }
        let next_run = if matches!(request.method.as_str(), "PUT" | "POST")
            && text(&current, "trigger_type")? == Some("cron")
            && (patch.get("trigger_config").is_some() || patch.get("enabled") == Some(&Value::Bool(true)))
        {
            let Value::Object(trigger) = patch.get("trigger_config")
                .or_else(|| current.get("trigger_config")).ok_or(Error::Invalid)? else {
                    return Err(Error::Invalid);
                };
            Some(crate::cron::configuration::next_run(trigger, now)
                .map_err(|_| Error::Invalid)?.isoformat())
        } else { None };
        let row=if request.method=="DELETE"{
            one(&mut connection,"WITH removed AS (DELETE FROM agent_rules WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(removed) FROM removed",&[Some(id),Some(tenant)])?
        }else if request.method == "POST" {
            one(&mut connection,include_str!("../../sql/create_rule.sql"),&[
                Some(id),Some(tenant),owner,fields[0].as_deref(),fields[1].as_deref(),
                fields[6].as_deref(),fields[4].as_deref(),fields[5].as_deref(),
                fields[2].as_deref(),fields[3].as_deref(),next_run.as_deref(),Some(&now.isoformat()),
            ])?
        }else{
            one(&mut connection,include_str!("../../sql/update_rule.sql"),&[
                Some(id),Some(tenant),fields[0].as_deref(),fields[1].as_deref(),fields[2].as_deref(),fields[3].as_deref(),fields[4].as_deref(),fields[5].as_deref(),next_run.as_deref(),
            ])?
        }.ok_or(Error::Unavailable)?;
        let value = Value::Object(row);
        if json::encode(&value).len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok::<_, Error>(Some(value))
    })();
    match result {
        Ok(None) => failure(404, "rule_not_found"),
        Ok(Some(_)) if request.method == "DELETE" => no_store(Response {
            status: 204,
            headers: vec![],
            body: vec![],
        }),
        Ok(Some(row)) => no_store(Response::json(if request.method == "POST" { 201 } else { 200 }, &row)),
        Err(Error::Forbidden) => failure(403, "rule_scope_denied"),
        Err(Error::Invalid) => failure(422, "invalid_rule_configuration"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("rule_mutation_outcome_unknown".into()),
                ),
                ("rule_id".into(), Value::String(id.into())),
            ])),
        )),
        Err(_) => failure(503, "rule_mutation_unavailable"),
    }
}

fn validate_trigger(kind: &str, trigger: &Object) -> Result<(), Error> {
    let keys: &[&str] = match kind {
        "event" => &["event_type", "filter"],
        "threshold" => &["health_check_id", "condition", "consecutive"],
        "cron" => return Ok(()), // Validated by the occurrence evaluator.
        _ => return Err(Error::Invalid),
    };
    if trigger.iter().any(|(key, _)| !keys.contains(&key.as_str())) {
        return Err(Error::Invalid);
    }
    if kind == "event" {
        let Some(Value::String(event)) = trigger.get("event_type") else { return Err(Error::Invalid); };
        if event.is_empty() || event.len() > 256 || event.contains('\0') { return Err(Error::Invalid); }
        if !matches!(trigger.get("filter"), None | Some(Value::Null | Value::Object(_))) {
            return Err(Error::Invalid);
        }
    } else {
        super::rule_condition::health(trigger, "failed", &Value::Object(Object::new()), i64::MAX)
            .map_err(|_| Error::Invalid)?;
    }
    Ok(())
}
