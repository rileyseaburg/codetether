//! Authorized agent registry operations use only the verified tenant namespace.
use super::loop_http::Services;
use crate::{
    json::{self, Object, Value},
    mcp::dispatch::HandlerError,
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    protocol::v1::{AgentCard, WireModel},
    redis::Client,
    registry::{Error, Registry},
    timestamp::Timestamp,
};
pub fn definitions() -> Vec<Value> {
    let Value::Array(v) = json::parse(r#"[
 {"name":"register_agent","description":"Register a complete A2A agent card in your tenant. Registration does not verify identity or endpoint reachability.","inputSchema":{"type":"object","properties":{"card":{"type":"object","description":"Complete A2A card, including supportedInterfaces and explicit protocol versions."},"role":{"type":"string","minLength":1,"maxLength":512},"instance_id":{"type":"string","minLength":1,"maxLength":512},"models_supported":{"type":"array","maxItems":256,"items":{"type":"string","minLength":1,"maxLength":512}}},"required":["card"],"additionalProperties":false}},
 {"name":"unregister_agent","description":"Mark an agent inactive in your tenant and remove it from discovery. Retains the stored card. Does not stop the agent process or revoke its credentials.","inputSchema":{"type":"object","properties":{"agent_name":{"type":"string","minLength":1,"maxLength":512}},"required":["agent_name"],"additionalProperties":false}},
 {"name":"get_agent","description":"Get an agent card by its exact registered name in your tenant.","inputSchema":{"type":"object","properties":{"agent_name":{"type":"string","minLength":1,"maxLength":512}},"required":["agent_name"],"additionalProperties":false}},
 {"name":"refresh_agent_heartbeat","description":"Refresh an existing agent registration in your tenant without reactivating an inactive agent.","inputSchema":{"type":"object","properties":{"agent_name":{"type":"string","minLength":1,"maxLength":512}},"required":["agent_name"],"additionalProperties":false}}
 ]"#).expect("static registry schemas") else { unreachable!() };
    v
}
pub fn invoke(
    name: &str,
    args: &Object,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: Option<&Client>,
    now: &Timestamp,
) -> Result<Object, HandlerError> {
    let permission = if name == "get_agent" {
        "agent:read"
    } else {
        "agent:write"
    };
    let tenant = authorize(identity, &services, permission)?;
    let registry = Registry::for_tenant(client.ok_or(HandlerError::Unavailable)?.clone(), &tenant)
        .map_err(|_| HandlerError::Unavailable)?;
    match name {
        "register_agent" => {
            if args.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "card" | "role" | "instance_id" | "models_supported"
                )
            }) {
                return Err(HandlerError::InvalidParams);
            }
            let card = AgentCard::from_value(args.get("card").ok_or(HandlerError::InvalidParams)?)
                .map_err(|_| HandlerError::InvalidParams)?;
            if json::encode(&card.to_value()).len() > 256 * 1024 {
                return Err(HandlerError::InvalidParams);
            }
            let role = optional(args, "role")?;
            let instance = optional(args, "instance_id")?;
            let models = match args.get("models_supported") {
                None => vec![],
                Some(Value::Array(values)) if values.len() <= 256 => values
                    .iter()
                    .map(|v| match v {
                        Value::String(s) if valid(s) => Ok(s.clone()),
                        _ => Err(HandlerError::InvalidParams),
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                _ => return Err(HandlerError::InvalidParams),
            };
            if let Err(error) = registry.register_card(&card, role, instance, &models, now) {
                return write_error(error, card.name());
            }
            let Value::Array(interfaces) = &card.fields()["supportedInterfaces"] else {
                unreachable!()
            };
            let Value::Object(interface) = &interfaces[0] else {
                unreachable!()
            };
            output(
                false,
                Object::from([
                    ("success".into(), Value::Bool(true)),
                    ("name".into(), Value::String(card.name().into())),
                    ("description".into(), card.fields()["description"].clone()),
                    ("url".into(), interface["url"].clone()),
                    ("agent_card".into(), card.to_value()),
                    (
                        "message".into(),
                        Value::String("Agent registered in your tenant".into()),
                    ),
                ]),
            )
        }
        "get_agent" | "refresh_agent_heartbeat" | "unregister_agent" => {
            if args.len() != 1 {
                return Err(HandlerError::InvalidParams);
            }
            let agent = optional(args, "agent_name")?.ok_or(HandlerError::InvalidParams)?;
            if name == "unregister_agent" {
                return match registry.unregister(agent, now) {
                    Ok(()) => output(
                        false,
                        Object::from([
                            ("success".into(), Value::Bool(true)),
                            ("agent_name".into(), Value::String(agent.into())),
                            (
                                "message".into(),
                                Value::String("Agent marked inactive in your tenant".into()),
                            ),
                        ]),
                    ),
                    Err(error) => write_error(error, agent),
                };
            }
            if name == "get_agent" {
                match registry.get_card(agent).map_err(|e| match e {
                    Error::InvalidRecord => HandlerError::InvalidParams,
                    _ => HandlerError::Unavailable,
                })? {
                    Some(card) => crate::mcp::agent_card::invoke(&Object::new(), Some(&card)),
                    None => output(
                        true,
                        Object::from([(
                            "error".into(),
                            Value::String("Agent not found in your tenant".into()),
                        )]),
                    ),
                }
            } else {
                match registry.heartbeat(agent, now) {
                    Ok(found) => output(
                        !found,
                        Object::from([
                            ("success".into(), Value::Bool(found)),
                            ("agent_name".into(), Value::String(agent.into())),
                            (
                                "message".into(),
                                Value::String(
                                    if found {
                                        "Heartbeat refreshed"
                                    } else {
                                        "Agent not found; register first"
                                    }
                                    .into(),
                                ),
                            ),
                        ]),
                    ),
                    Err(error) => write_error(error, agent),
                }
            }
        }
        _ => Err(HandlerError::Unsupported),
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
fn optional<'a>(args: &'a Object, key: &str) -> Result<Option<&'a str>, HandlerError> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if valid(s) => Ok(Some(s)),
        _ => Err(HandlerError::InvalidParams),
    }
}
fn write_error(error: Error, name: &str) -> Result<Object, HandlerError> {
    if error == Error::InvalidRecord {
        return Err(HandlerError::InvalidParams);
    }
    output(
        true,
        Object::from([
            (
                "error".into(),
                Value::String("agent_registry_write_unconfirmed".into()),
            ),
            ("agent_name".into(), Value::String(name.into())),
            (
                "message".into(),
                Value::String(
                    "Inspect the registration before retrying; the write may have committed."
                        .into(),
                ),
            ),
        ]),
    )
}
pub(super) fn output(error: bool, body: Object) -> Result<Object, HandlerError> {
    let body = Value::Object(body);
    let text = json::encode(&body);
    if text.len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(error)),
        ("structuredContent".into(), body),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text".into())),
                ("text".into(), Value::String(text)),
            ]))]),
        ),
    ]))
}

pub(super) fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    permission: &str,
) -> Result<String, HandlerError> {
    let user = identity.verify().map_err(|e| match e {
        AccessError::Unauthenticated => HandlerError::Unauthorized,
        AccessError::Forbidden => HandlerError::Forbidden,
        AccessError::Unavailable => HandlerError::Unavailable,
    })?;
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return Err(HandlerError::Forbidden);
    };
    let resource = Object::from([
        ("tenant_id".into(), Value::String(tenant.clone())),
        ("type".into(), Value::String("agent".into())),
    ]);
    let input = build_input(&user, permission, &resource, services.roles)
        .map_err(|_| HandlerError::Unauthorized)?;
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(HandlerError::Forbidden),
        Err(_) => return Err(HandlerError::Unavailable),
    }
    Ok(tenant.clone())
}
