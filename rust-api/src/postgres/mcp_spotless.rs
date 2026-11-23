//! Account-scoped MCP execution with durable single-attempt mutation tracking.
use super::{
    conversation_runtime::Runtime,
    execution_claim::Error as StorageError,
    spotless_operation::{self as journal, Admission, Scope},
};
use crate::{
    json::{Object, Value},
    marketing::spotless::{
        self, access,
        execute::{self, Outcome},
    },
    mcp::dispatch::HandlerError,
    policy::access::IdentityVerifier,
};
pub fn definitions() -> Vec<Value> {
    spotless::definitions().into_iter().map(|mut d|{
        let Value::Object(ref mut d)=d else{unreachable!()};
        let Some(Value::String(name))=d.get("name")else{unreachable!()};
        if access::permission(name)==Ok("admin:access") {
            let Some(Value::Object(mut schema))=d.remove("inputSchema")else{unreachable!()};
            let Some(Value::Object(mut props))=schema.remove("properties")else{unreachable!()};
            props.insert("operation_key".into(),Value::Object(Object::from([("type".into(),Value::String("string".into())),("minLength".into(),1_u64.into()),("maxLength".into(),512_u64.into()),("description".into(),Value::String("Stable key for this logical operation. Replays return the stored outcome and do not repeat upstream requests.".into()))])));
            let mut required=match schema.remove("required"){Some(Value::Array(a))=>a,_=>vec![]};required.push(Value::String("operation_key".into()));
            schema.insert("properties".into(),Value::Object(props));schema.insert("required".into(),Value::Array(required));d.insert("inputSchema".into(),Value::Object(schema));
        }
        Value::Object(d.clone())
    }).collect()
}
fn allowed(outcome: &Value) -> bool {
    let Value::Object(o) = outcome else {
        return false;
    };
    if o.get("state") != Some(&Value::String("success".into())) {
        return false;
    }
    !matches!(o.get("body"),Some(Value::Object(body)) if body.get("success")==Some(&Value::Bool(false))||body.contains_key("error"))
}
fn output(mut row: Object, replayed: bool) -> Result<Object, HandlerError> {
    row.remove("request");
    row.remove("activation_request");
    let good = row.get("phase") == Some(&Value::String("completed".into()))
        && row.get("initial_outcome").is_some_and(allowed)
        && row
            .get("activation_outcome")
            .is_none_or(|v| *v == Value::Null || allowed(v));
    row.insert("replayed".into(), Value::Bool(replayed));
    super::mcp_registry::output(!good, row)
}
fn failed(
    key: &str,
    error: StorageError,
    initial: Option<&Outcome>,
    activation: Option<&Outcome>,
) -> Result<Object, HandlerError> {
    if error == StorageError::Invalid {
        return Err(HandlerError::InvalidParams);
    }
    if error == StorageError::Forbidden && initial.is_none() {
        return Err(HandlerError::Forbidden);
    }
    let mut row = Object::from([
        ("operation_key".into(), Value::String(key.into())),
        (
            "detail".into(),
            Value::String(
                match error {
                    StorageError::Conflict => "operation_conflict",
                    StorageError::Forbidden => "operation_permission_revoked",
                    _ => "operation_outcome_unknown",
                }
                .into(),
            ),
        ),
    ]);
    if let Some(o) = initial {
        row.insert("initial_outcome".into(), o.to_value());
    }
    if let Some(o) = activation {
        row.insert("activation_outcome".into(), o.to_value());
    }
    super::mcp_registry::output(true, row)
}
pub fn invoke<A>(
    name: &str,
    args: &Object,
    runtime: &Runtime<A>,
    identity: &impl IdentityVerifier,
) -> Result<Object, HandlerError> {
    let config = runtime
        .mcp
        .as_ref()
        .and_then(|c| c.spotless.as_ref())
        .ok_or(HandlerError::Unavailable)?;
    let owner = access::authorize(config, identity, &runtime.opa, &runtime.roles, name).map_err(
        |e| match e {
            access::Denied::Identity => HandlerError::Unauthorized,
            access::Denied::Forbidden => HandlerError::Forbidden,
            access::Denied::Unavailable => HandlerError::Unavailable,
        },
    )?;
    let mut authorize = || {
        access::authorize(config, identity, &runtime.opa, &runtime.roles, name).is_ok_and(
            |current| {
                current.tenant() == owner.tenant()
                    && current.user() == owner.user()
                    && current.binding().account() == owner.binding().account()
            },
        )
    };
    let mutation = access::permission(name) == Ok("admin:access");
    let mut args = args.clone();
    let key = if mutation {
        match args.remove("operation_key") {
            Some(Value::String(s))
                if !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control) =>
            {
                Some(s)
            }
            _ => return Err(HandlerError::InvalidParams),
        }
    } else {
        None
    };
    let plan = spotless::plan(name, &args).map_err(|_| HandlerError::InvalidParams)?;
    let transport = owner.binding().gateways();
    let Some(key) = key else {
        let outcome = execute::send(transport, &plan, &mut authorize);
        return output(
            Object::from([
                ("phase".into(), Value::String("completed".into())),
                ("initial_outcome".into(), outcome.to_value()),
            ]),
            false,
        );
    };
    let scope = Scope {
        tenant: owner.tenant(),
        user: owner.user(),
        key: &key,
    };
    let receipt = match journal::admit(
        &runtime.database,
        scope,
        owner.binding().account(),
        name,
        &args,
        &mut authorize,
    ) {
        Ok(Admission::Existing(row)) => return output(row, true),
        Ok(Admission::Started(receipt)) => receipt,
        Err(error) => return failed(&key, error, None, None),
    };
    let initial = execute::send(transport, &plan, &mut authorize);
    if let Err(error) = journal::record_initial(&runtime.database, &receipt, &initial) {
        return failed(&key, error, Some(&initial), None);
    }
    let activation = if execute::activation_request(&plan, &initial).is_some() {
        let plan = match journal::begin_activation(
            &runtime.database,
            &receipt,
            &initial,
            &mut authorize,
        ) {
            Ok(p) => p,
            Err(error) => return failed(&key, error, Some(&initial), None),
        };
        let outcome = execute::send(transport, &plan, &mut authorize);
        if let Err(error) = journal::record_activation(&runtime.database, &receipt, &outcome) {
            return failed(&key, error, Some(&initial), Some(&outcome));
        }
        Some(outcome)
    } else {
        None
    };
    let mut row = Object::from([
        ("operation_key".into(), Value::String(key)),
        ("phase".into(), Value::String("completed".into())),
        ("initial_outcome".into(), initial.to_value()),
    ]);
    if let Some(outcome) = activation {
        row.insert("activation_outcome".into(), outcome.to_value());
    }
    output(row, false)
}
