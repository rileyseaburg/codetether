use super::{ModelError, fields};
use crate::json::{Object, Value};
#[derive(Clone, Copy)]
enum Kind {
    Text,
    Bool,
    Object,
    Model(&'static str),
    List(&'static str),
    Texts,
    Map(&'static str),
    Literal(&'static str),
}
struct Field {
    name: &'static str,
    alias: &'static str,
    kind: Kind,
    optional: bool,
    default: Option<Value>,
}
fn f(
    name: &'static str,
    alias: &'static str,
    kind: Kind,
    optional: bool,
    default: Option<Value>,
) -> Field {
    Field {
        name,
        alias,
        kind,
        optional,
        default,
    }
}
fn text(name: &'static str) -> Field {
    f(name, name, Kind::Text, false, None)
}
fn opt(name: &'static str, alias: &'static str) -> Field {
    f(name, alias, Kind::Text, true, Some(Value::Null))
}
fn texts(name: &'static str, alias: &'static str) -> Field {
    f(name, alias, Kind::Texts, false, Some(Value::Array(vec![])))
}
fn list(name: &'static str, alias: &'static str, model: &'static str, optional: bool) -> Field {
    f(
        name,
        alias,
        Kind::List(model),
        optional,
        Some(Value::Array(vec![])),
    )
}
fn model(name: &'static str, alias: &'static str, model: &'static str, optional: bool) -> Field {
    f(
        name,
        alias,
        Kind::Model(model),
        optional,
        Some(if optional {
            Value::Null
        } else {
            Value::Object(Object::new())
        }),
    )
}
fn boolean(name: &'static str, alias: &'static str) -> Field {
    f(name, alias, Kind::Bool, false, Some(Value::Bool(false)))
}
fn map(name: &'static str, alias: &'static str, model: &'static str) -> Field {
    f(
        name,
        alias,
        Kind::Map(model),
        false,
        Some(Value::Object(Object::new())),
    )
}
fn literal(value: &'static str) -> Field {
    f(
        "type",
        "type",
        Kind::Literal(value),
        false,
        Some(Value::String(value.into())),
    )
}
fn spec(name: &str) -> Vec<Field> {
    match name {
        "card" => vec![
            text("name"),
            text("description"),
            text("url"),
            f(
                "version",
                "version",
                Kind::Text,
                false,
                Some(Value::String("1.0".into())),
            ),
            f(
                "protocol_version",
                "protocolVersion",
                Kind::Text,
                false,
                Some(Value::String("0.3".into())),
            ),
            opt("preferred_transport", "preferredTransport"),
            list(
                "additional_interfaces",
                "additionalInterfaces",
                "interface",
                true,
            ),
            model("provider", "provider", "provider", true),
            model("capabilities", "capabilities", "capabilities", false),
            list("skills", "skills", "skill", false),
            texts("default_input_modes", "defaultInputModes"),
            texts("default_output_modes", "defaultOutputModes"),
            opt("icon_url", "iconUrl"),
            opt("documentation_url", "documentationUrl"),
            map("security_schemes", "securitySchemes", "security"),
            list("security", "security", "requirement", false),
            boolean(
                "supports_authenticated_extended_card",
                "supportsAuthenticatedExtendedCard",
            ),
            list("signatures", "signatures", "signature", false),
            list("authentication", "authentication", "authentication", false),
        ],
        "capabilities" => vec![
            boolean("streaming", "streaming"),
            boolean("push_notifications", "pushNotifications"),
            boolean("state_transition_history", "stateTransitionHistory"),
            list("extensions", "extensions", "extension", true),
            f("media", "media", Kind::Bool, true, Some(Value::Null)),
        ],
        "extension" => vec![
            text("uri"),
            opt("description", "description"),
            boolean("required", "required"),
            f("params", "params", Kind::Object, true, Some(Value::Null)),
        ],
        "interface" => vec![
            text("transport"),
            text("url"),
            texts("content_types", "contentTypes"),
        ],
        "provider" => vec![text("organization"), text("url")],
        "skill" => vec![
            text("id"),
            text("name"),
            text("description"),
            texts("tags", "tags"),
            texts("examples", "examples"),
            texts("input_modes", "inputModes"),
            texts("output_modes", "outputModes"),
        ],
        "signature" => vec![
            text("signature"),
            opt("algorithm", "algorithm"),
            opt("key_id", "keyId"),
        ],
        "authentication" => vec![text("scheme"), opt("description", "description")],
        "apiKey" => vec![
            literal("apiKey"),
            opt("description", "description"),
            text("name"),
            f("location", "in", Kind::Text, false, None),
        ],
        "http" => vec![
            literal("http"),
            opt("description", "description"),
            text("scheme"),
            opt("bearer_format", "bearerFormat"),
        ],
        "oauth2" => vec![
            literal("oauth2"),
            opt("description", "description"),
            model("flows", "flows", "flows", false),
            opt("oauth2_metadata_url", "oauth2MetadataUrl"),
        ],
        "openIdConnect" => vec![
            literal("openIdConnect"),
            opt("description", "description"),
            f(
                "open_id_connect_url",
                "openIdConnectUrl",
                Kind::Text,
                false,
                None,
            ),
        ],
        "mutualTLS" => vec![literal("mutualTLS"), opt("description", "description")],
        "flows" => vec![
            model("implicit", "implicit", "implicit", true),
            model(
                "authorization_code",
                "authorizationCode",
                "authorization",
                true,
            ),
            model("client_credentials", "clientCredentials", "client", true),
            model("device_code", "deviceCode", "device", true),
        ],
        "implicit" | "authorization" | "client" | "device" => {
            let mut fields = vec![];
            if matches!(name, "implicit" | "authorization") {
                fields.push(f(
                    "authorization_url",
                    "authorizationUrl",
                    Kind::Text,
                    false,
                    None,
                ));
            }
            if name == "device" {
                fields.push(f(
                    "device_authorization_url",
                    "deviceAuthorizationUrl",
                    Kind::Text,
                    false,
                    None,
                ));
            }
            if name != "implicit" {
                fields.push(f("token_url", "tokenUrl", Kind::Text, false, None));
            }
            fields.extend([
                opt("refresh_url", "refreshUrl"),
                map("scopes", "scopes", "text"),
            ]);
            fields
        }
        _ => unreachable!(),
    }
}
pub(super) fn normalize(
    value: &Value,
    model: &'static str,
    wire: bool,
) -> Result<(Value, usize), ModelError> {
    if model == "text" {
        return convert(value, Kind::Text, wire);
    }
    if model == "requirement" {
        return convert(value, Kind::Map("texts"), wire);
    }
    if model == "texts" {
        return convert(value, Kind::Texts, wire);
    }
    if model == "security" {
        let mut best = None;
        for variant in ["apiKey", "http", "oauth2", "openIdConnect", "mutualTLS"] {
            if let Ok(candidate) = normalize(value, variant, wire)
                && best.as_ref().is_none_or(|(_, score)| candidate.1 > *score)
            {
                best = Some(candidate);
            }
        }
        return best.ok_or_else(|| fields::error("securitySchemes", "invalid security scheme"));
    }
    let object = fields::object(value, "agentCard")?;
    let mut result = Object::new();
    let mut score = 0;
    for field in spec(model) {
        let raw = fields::get(object, field.name, field.alias);
        let value = raw
            .or(field.default.as_ref())
            .ok_or_else(|| fields::error(field.alias, "field required"))?;
        let (normalized, nested_score) = if *value == Value::Null && field.optional {
            (Value::Null, 0)
        } else {
            convert(value, field.kind, wire)?
        };
        if raw.is_some() {
            score += 1 + nested_score;
        }
        if !wire || normalized != Value::Null {
            result.insert(
                if wire { field.alias } else { field.name }.into(),
                normalized,
            );
        }
    }
    Ok((Value::Object(result), score))
}
fn convert(value: &Value, kind: Kind, wire: bool) -> Result<(Value, usize), ModelError> {
    let invalid = || fields::error("agentCard", "invalid field type");
    match kind {
        Kind::Text => match value {
            Value::String(_) => Ok((value.clone(), 0)),
            _ => Err(invalid()),
        },
        Kind::Literal(literal) => {
            if matches!(value, Value::String(text) if text == literal) {
                Ok((value.clone(), 0))
            } else {
                Err(invalid())
            }
        }
        Kind::Bool => {
            let boolean = match value {
                Value::Bool(b) => Some(*b),
                Value::Number(n) => match n.as_str().parse::<f64>() {
                    Ok(0.0) => Some(false),
                    Ok(1.0) => Some(true),
                    _ => None,
                },
                Value::String(s) => match s.to_ascii_lowercase().as_str() {
                    "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
                    "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
                    _ => None,
                },
                _ => None,
            }
            .ok_or_else(invalid)?;
            Ok((Value::Bool(boolean), 0))
        }
        Kind::Object => {
            fields::object(value, "agentCard")?;
            Ok((value.clone(), 0))
        }
        Kind::Model(model) => normalize(value, model, wire),
        Kind::Texts | Kind::List(_) => {
            let Value::Array(values) = value else {
                return Err(invalid());
            };
            let model = match kind {
                Kind::List(model) => model,
                _ => "text",
            };
            let mut score = 0;
            let mut result = vec![];
            for value in values {
                let (value, count) = normalize(value, model, wire)?;
                result.push(value);
                score += count;
            }
            Ok((Value::Array(result), score))
        }
        Kind::Map(model) => {
            let mut result = Object::new();
            let mut score = 0;
            for (key, value) in fields::object(value, "agentCard")?.iter() {
                let (value, count) = normalize(value, model, wire)?;
                result.insert(key.clone(), value);
                score += count;
            }
            Ok((Value::Object(result), score))
        }
    }
}
