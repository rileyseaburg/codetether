//! Owned-worker custom agent definition mutations.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};
fn fields(request: &Request) -> Result<Object, u16> {
    if request.body.len() > 256 * 1024 {
        return Err(413);
    }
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
    let Value::Object(fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| 422_u16)?)
            .map_err(|_| 422_u16)?
    else {
        return Err(422);
    };
    if fields.is_empty() {
        return Err(422);
    }
    for (key, value) in fields.iter() {
        let valid = match key.as_str() {
            "name" => {
                matches!(value,Value::String(s) if !s.trim().is_empty() && s.len()<=255 && !s.contains('\0'))
            }
            "description" | "system_prompt" | "model" => {
                *value == Value::Null || matches!(value,Value::String(s) if !s.contains('\0'))
            }
            "mode" => {
                matches!(value,Value::String(s) if matches!(s.as_str(),"primary"|"subagent"|"all"))
            }
            "hidden" => matches!(value, Value::Bool(_)),
            "temperature" | "top_p" => {
                *value == Value::Null
                    || matches!(value, Value::Number(_))
                        && json::encode(value).parse::<f64>().is_ok_and(|n| {
                            n.is_finite() && n >= 0.0 && n <= if key == "top_p" { 1.0 } else { 2.0 }
                        })
            }
            "max_steps" => {
                *value == Value::Null
                    || matches!(value, Value::Number(_))
                        && json::encode(value).parse::<i32>().is_ok_and(|n| n > 0)
            }
            _ => false,
        };
        if !valid {
            return Err(422);
        }
    }
    if request.method == "POST" && !fields.contains_key("name") {
        return Err(422);
    }
    Ok(fields)
}
pub(super) fn handle(
    request: &Request,
    user: &Object,
    services: Services<'_>,
    worker: &str,
    id: Option<&str>,
    now: &Timestamp,
) -> Response {
    if request.target.contains('?') || (request.method == "DELETE" && !request.body.is_empty()) {
        return failure(422, "invalid_agent_definition_request");
    }
    let fields = if request.method == "DELETE" {
        Object::new()
    } else {
        match fields(request) {
            Ok(fields) => fields,
            Err(status) => return failure(status, "invalid_agent_definition_fields"),
        }
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return failure(403, "tenant_required");
    };
    let generated = if request.method == "POST" {
        match Uuid::generate() {
            Ok(id) => Some(id.hyphenated()),
            Err(_) => return failure(503, "id_unavailable"),
        }
    } else {
        None
    };
    let Some(id) = generated.as_deref().or(id) else {
        return failure(422, "agent_definition_id_required");
    };
    let result = (|| {
        let config = services.database;
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        if one(&mut connection, "SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE", &[Some(worker),Some(tenant)])?.is_none() { return Ok(None); }
        if request.method!="POST"  && one(&mut connection,
            "SELECT jsonb_build_object('id',id) FROM agent_definitions WHERE id=$1 AND tenant_id=$2 AND native=false AND worker_id=$3 FOR UPDATE",
            &[Some(id),Some(tenant),Some(worker)])?.is_none() {return Ok(None);}
        let mut args = vec![
            Some(id.to_owned()),
            Some(tenant.clone()),
            Some(now.isoformat()),
        ];
        let mut columns = Vec::new();
        let mut values = Vec::new();
        for (key, value) in fields.iter() {
            // Identifiers come exclusively from the whitelist; values are bound.
            columns.push(key.clone());
            args.push(match value {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                v => Some(json::encode(v)),
            });
            values.push(format!("{}{}", "$", args.len()));
        }
        let sql = if request.method == "POST" {
            args.push(Some(worker.to_owned()));
            let worker_param = format!("{}{}", "$", args.len());
            format!(
                "INSERT INTO agent_definitions(id,tenant_id,created_at,updated_at,worker_id,native,{}) VALUES ($1,$2,$3::timestamptz,$3::timestamptz,{worker_param},false,{}) RETURNING id",
                columns.join(","),
                values.join(",")
            )
        } else if request.method == "DELETE" {
            args.pop();
            "DELETE FROM agent_definitions WHERE id=$1 AND tenant_id=$2 AND native=false RETURNING id".into()
        } else {
            let updates: Vec<_> = columns
                .iter()
                .zip(&values)
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            format!(
                "UPDATE agent_definitions SET {},updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2 AND native=false RETURNING id",
                updates.join(",")
            )
        };
        let refs: Vec<_> = args.iter().map(|a| a.as_deref()).collect();
        let changed = connection.query(&sql, &refs).map_err(|error| {
            if error == super::Error::Server(*b"23505") {
                Error::Conflict
            } else {
                Error::Unavailable
            }
        })?;
        if changed.rows.len() != 1 {
            return Err(Error::Unavailable);
        }
        let value = if request.method == "DELETE" {
            Value::Object(Object::from([("success".into(), Value::Bool(true))]))
        } else {
            let row=one(&mut connection,
                "SELECT CASE WHEN octet_length(to_jsonb(p)::text)>1000000 THEN jsonb_build_object('__oversized_agent_definition',true) ELSE to_jsonb(p) END FROM agent_definitions p WHERE id=$1 AND tenant_id=$2",
                &[Some(id),Some(tenant)])?.ok_or(Error::Unavailable)?;
            if row.get("__oversized_agent_definition") == Some(&Value::Bool(true)) {
                return Err(Error::Invalid);
            }
            Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("agent".into(), Value::Object(row)),
            ]))
        };
        if json::encode(&value).len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok::<_, Error>(Some(value))
    })();
    match result {
        Ok(Some(value)) => no_store(Response::json(
            if request.method == "POST" { 201 } else { 200 },
            &value,
        )),
        Ok(None) => failure(404, "custom_agent_definition_not_found"),
        Err(Error::Conflict) => failure(409, "agent_definition_name_unavailable"),
        Err(Error::Invalid) => failure(413, "agent_definition_response_too_large"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("agent_definition_mutation_outcome_unknown".into()),
                ),
                ("agent_definition_id".into(), Value::String(id.into())),
            ])),
        )),
        Err(_) => failure(503, "agent_definition_mutation_unavailable"),
    }
}
