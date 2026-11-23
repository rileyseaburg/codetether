//! MCP's server identity is projected from the public native A2A card.
use super::dispatch::HandlerError;
use crate::{
    json::{self, Object, Value},
    protocol::v1::{AgentCard, WireModel},
};

pub fn definition() -> Value {
    json::parse(r#"{"name":"get_agent_card","description":"Read this server's public A2A card, supported interfaces, capabilities, and skills.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}"#).expect("static agent card schema")
}

pub fn invoke(args: &Object, card: Option<&AgentCard>) -> Result<Object, HandlerError> {
    if !args.is_empty() {
        return Err(HandlerError::InvalidParams);
    }
    let card = card.ok_or(HandlerError::Unavailable)?;
    let fields = card.fields();
    let Some(Value::Array(interfaces)) = fields.get("supportedInterfaces") else {
        return Err(HandlerError::Unavailable);
    };
    let Some(Value::Object(interface)) = interfaces.first() else {
        return Err(HandlerError::Unavailable);
    };
    let url = interface
        .get("url")
        .ok_or(HandlerError::Unavailable)?
        .clone();
    let Some(Value::Object(capabilities)) = fields.get("capabilities") else {
        return Err(HandlerError::Unavailable);
    };
    let Some(Value::Array(skills)) = fields.get("skills") else {
        return Err(HandlerError::Unavailable);
    };
    let mut summaries = Vec::new();
    for skill in skills {
        let Value::Object(skill) = skill else {
            return Err(HandlerError::Unavailable);
        };
        let mut summary = Object::new();
        for field in ["id", "name", "description"] {
            summary.insert(
                field.into(),
                skill.get(field).ok_or(HandlerError::Unavailable)?.clone(),
            );
        }
        summaries.push(Value::Object(summary));
    }
    let body = Value::Object(Object::from([
        ("name".into(), Value::String(card.name().into())),
        (
            "description".into(),
            fields
                .get("description")
                .ok_or(HandlerError::Unavailable)?
                .clone(),
        ),
        ("url".into(), url),
        (
            "provider".into(),
            fields.get("provider").cloned().unwrap_or(Value::Null),
        ),
        (
            "capabilities".into(),
            Value::Object(Object::from([
                (
                    "streaming".into(),
                    capabilities
                        .get("streaming")
                        .cloned()
                        .unwrap_or(Value::Bool(false)),
                ),
                (
                    "push_notifications".into(),
                    capabilities
                        .get("pushNotifications")
                        .cloned()
                        .unwrap_or(Value::Bool(false)),
                ),
            ])),
        ),
        ("skills".into(), Value::Array(summaries)),
        ("agent_card".into(), card.to_value()),
    ]));
    let text = json::encode(&body);
    if text.len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(Object::from([
        ("resultType".into(), Value::String("complete".into())),
        ("isError".into(), Value::Bool(false)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::v1::discovery::Discovery;
    #[test]
    fn uses_the_configured_public_card_without_inventing_provider_or_capabilities() {
        let discovery = Discovery::new("https://api.example.test/prefix").unwrap();
        let result = invoke(&Object::new(), Some(discovery.card())).unwrap();
        let Value::Object(body) = &result["structuredContent"] else {
            panic!()
        };
        assert_eq!(body["agent_card"], discovery.card().to_value());
        assert_eq!(
            body["url"],
            Value::String("https://api.example.test/prefix/v1/a2a".into())
        );
        assert_eq!(body["provider"], Value::Null);
        let Value::Object(capabilities) = &body["capabilities"] else {
            panic!()
        };
        assert_eq!(capabilities["streaming"], Value::Bool(true));
        assert_eq!(capabilities["push_notifications"], Value::Bool(false));
    }
    #[test]
    fn requires_configured_card_and_rejects_identity_overrides() {
        assert_eq!(invoke(&Object::new(), None), Err(HandlerError::Unavailable));
        let args = Object::from([(
            "url".into(),
            Value::String("https://forged.example.test".into()),
        )]);
        assert_eq!(invoke(&args, None), Err(HandlerError::InvalidParams));
    }
}
