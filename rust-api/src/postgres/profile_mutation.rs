//! Custom persona writes. Builtins and ownership fields are immutable.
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
            "slug" => {
                matches!(value,Value::String(s) if !s.is_empty() && s.len()<=128 && s.bytes().all(|b|b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)))
            }
            "name" => {
                matches!(value,Value::String(s) if !s.is_empty() && s.chars().count()<=255 && !s.contains('\0'))
            }
            "description" | "system_prompt" => {
                matches!(value,Value::String(s) if !s.contains('\0'))
            }
            "default_model_tier" => {
                matches!(value,Value::String(s) if matches!(s.as_str(),"fast"|"balanced"|"heavy"))
            }
            "default_model_ref" => {
                matches!(value, Value::Null)
                    || matches!(value,Value::String(s) if s.len()<=1024 && !s.contains('\0'))
            }
            "default_agent_type" | "icon" | "color" => {
                matches!(value,Value::String(s) if !s.is_empty() && s.len()<=128 && !s.contains('\0'))
            }
            "default_capabilities" | "allowed_tools" | "allowed_paths" | "allowed_namespaces" => {
                (key != "default_capabilities" && *value == Value::Null)
                    || matches!(value,Value::Array(a) if a.len()<=256 && a.iter().all(|v|matches!(v,Value::String(s) if !s.is_empty() && s.len()<=4096 && !s.contains('\0'))))
            }
            _ => false,
        };
        if !valid {
            return Err(422);
        }
    }
    if request.method == "POST" && (!fields.contains_key("slug") || !fields.contains_key("name")) {
        return Err(422);
    }
    Ok(fields)
}
pub(super) fn handle(
    request: &Request,
    user: &Object,
    services: Services<'_>,
    id: Option<&str>,
    now: &Timestamp,
) -> Response {
    if request.target.contains('?') || (request.method == "DELETE" && !request.body.is_empty()) {
        return failure(422, "invalid_profile_request");
    }
    let fields = if request.method == "DELETE" {
        Object::new()
    } else {
        match fields(request) {
            Ok(fields) => fields,
            Err(status) => return failure(status, "invalid_profile_fields"),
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
        return failure(422, "profile_id_required");
    };
    let owner = ["user_id", "id", "sub"]
        .iter()
        .find_map(|key| match user.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        });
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
        if request.method!="POST" && one(&mut connection,
            "SELECT jsonb_build_object('id',id) FROM worker_profiles WHERE id=$1 AND tenant_id=$2 AND is_builtin=false FOR UPDATE",
            &[Some(id),Some(tenant)])?.is_none() {return Ok(None);}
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
            let cast = if matches!(
                key.as_str(),
                "default_capabilities" | "allowed_tools" | "allowed_paths" | "allowed_namespaces"
            ) {
                "::jsonb"
            } else {
                ""
            };
            values.push(format!("{}{}{cast}", "$", args.len()));
        }
        let sql = if request.method == "POST" {
            args.push(owner);
            let owner_param = format!("{}{}", "$", args.len());
            format!(
                "INSERT INTO worker_profiles(id,tenant_id,created_at,updated_at,user_id,is_builtin,{}) VALUES ($1,$2,$3::timestamptz,$3::timestamptz,{owner_param},false,{}) RETURNING id",
                columns.join(","),
                values.join(",")
            )
        } else if request.method == "DELETE" {
            args.pop();
            "DELETE FROM worker_profiles WHERE id=$1 AND tenant_id=$2 AND is_builtin=false RETURNING id".into()
        } else {
            let updates: Vec<_> = columns
                .iter()
                .zip(&values)
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            format!(
                "UPDATE worker_profiles SET {},updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2 AND is_builtin=false RETURNING id",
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
                "SELECT CASE WHEN octet_length(to_jsonb(p)::text)>1000000 THEN jsonb_build_object('__oversized_profile',true) ELSE to_jsonb(p) END FROM worker_profiles p WHERE id=$1 AND tenant_id=$2",
                &[Some(id),Some(tenant)])?.ok_or(Error::Unavailable)?;
            if row.get("__oversized_profile") == Some(&Value::Bool(true)) {
                return Err(Error::Invalid);
            }
            Value::Object(row)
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
        Ok(None) => failure(404, "custom_profile_not_found"),
        Err(Error::Conflict) => failure(409, "profile_slug_unavailable"),
        Err(Error::Invalid) => failure(413, "profile_response_too_large"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("profile_mutation_outcome_unknown".into()),
                ),
                ("profile_id".into(), Value::String(id.into())),
            ])),
        )),
        Err(_) => failure(503, "profile_mutation_unavailable"),
    }
}
