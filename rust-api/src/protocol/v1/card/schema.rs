use super::super::{ModelError, error};
use crate::json::{Object, Value};
#[derive(Clone, Copy)]
enum Kind {
    Text,
    Nonempty,
    Bool,
    Object,
    Texts,
    TextMap,
    Model(&'static str),
    List(&'static str),
    Map(&'static str),
}
struct Field {
    name: &'static str,
    kind: Kind,
    required: bool,
}
fn f(name: &'static str, kind: Kind) -> Field {
    Field {
        name,
        kind,
        required: true,
    }
}
fn o(name: &'static str, kind: Kind) -> Field {
    Field {
        name,
        kind,
        required: false,
    }
}
fn spec(model: &'static str) -> Vec<Field> {
    use Kind::*;
    match model {
        "card" => vec![
            f("name", Nonempty),
            f("description", Text),
            f("supportedInterfaces", List("interface")),
            o("provider", Model("provider")),
            f("version", Nonempty),
            o("documentationUrl", Text),
            f("capabilities", Model("capabilities")),
            o("securitySchemes", Map("security")),
            o("securityRequirements", List("requirement")),
            f("defaultInputModes", Texts),
            f("defaultOutputModes", Texts),
            f("skills", List("skill")),
            o("signatures", List("signature")),
            o("iconUrl", Text),
        ],
        "interface" => vec![
            f("url", Nonempty),
            f("protocolBinding", Nonempty),
            o("tenant", Text),
            f("protocolVersion", Nonempty),
        ],
        "provider" => vec![f("url", Nonempty), f("organization", Nonempty)],
        "capabilities" => vec![
            o("streaming", Bool),
            o("pushNotifications", Bool),
            o("extensions", List("extension")),
            o("extendedAgentCard", Bool),
        ],
        "extension" => vec![
            f("uri", Nonempty),
            o("description", Text),
            o("required", Bool),
            o("params", Object),
        ],
        "skill" => vec![
            f("id", Nonempty),
            f("name", Nonempty),
            f("description", Text),
            f("tags", Texts),
            o("examples", Texts),
            o("inputModes", Texts),
            o("outputModes", Texts),
            o("securityRequirements", List("requirement")),
        ],
        "signature" => vec![
            f("protected", Nonempty),
            f("signature", Nonempty),
            o("header", Object),
        ],
        "requirement" => vec![o("schemes", Map("stringList"))],
        "stringList" => vec![o("list", Texts)],
        "security" => vec![
            o("apiKeySecurityScheme", Model("apiKey")),
            o("httpAuthSecurityScheme", Model("http")),
            o("oauth2SecurityScheme", Model("oauth2")),
            o("openIdConnectSecurityScheme", Model("oidc")),
            o("mtlsSecurityScheme", Model("mtls")),
        ],
        "apiKey" => vec![
            o("description", Text),
            f("location", Nonempty),
            f("name", Nonempty),
        ],
        "http" => vec![
            o("description", Text),
            f("scheme", Nonempty),
            o("bearerFormat", Text),
        ],
        "oidc" => vec![o("description", Text), f("openIdConnectUrl", Nonempty)],
        "mtls" => vec![o("description", Text)],
        "oauth2" => vec![
            o("description", Text),
            f("flows", Model("flows")),
            o("oauth2MetadataUrl", Text),
        ],
        "flows" => vec![
            o("authorizationCode", Model("authorization")),
            o("clientCredentials", Model("client")),
            o("implicit", Model("implicit")),
            o("password", Model("password")),
            o("deviceCode", Model("device")),
        ],
        "authorization" => vec![
            f("authorizationUrl", Nonempty),
            f("tokenUrl", Nonempty),
            o("refreshUrl", Text),
            f("scopes", TextMap),
            o("pkceRequired", Bool),
        ],
        "client" => vec![
            f("tokenUrl", Nonempty),
            o("refreshUrl", Text),
            f("scopes", TextMap),
        ],
        "device" => vec![
            f("deviceAuthorizationUrl", Nonempty),
            f("tokenUrl", Nonempty),
            o("refreshUrl", Text),
            f("scopes", TextMap),
        ],
        // Retain deprecated flow descriptions in received cards; advertising
        // them is a separate deployment-policy decision.
        "implicit" => vec![
            o("authorizationUrl", Text),
            o("refreshUrl", Text),
            o("scopes", TextMap),
        ],
        "password" => vec![
            o("tokenUrl", Text),
            o("refreshUrl", Text),
            o("scopes", TextMap),
        ],
        _ => unreachable!("internal card schema"),
    }
}
pub(super) fn normalize(value: &Value, model: &'static str) -> Result<Object, ModelError> {
    let Value::Object(input) = value else {
        return Err(error(model, "expected object"));
    };
    let fields = spec(model);
    let mut input = input.clone();
    let mut output = Object::new();
    for field in fields {
        let alias = snake(field.name);
        if alias != field.name
            && let Some(value) = input.remove(&alias)
        {
            if input.contains_key(field.name) {
                return Err(error(field.name, "duplicate field alias"));
            }
            input.insert(field.name.into(), value);
        }
        match input.remove(field.name) {
            None | Some(Value::Null) if !field.required => {}
            None | Some(Value::Null) => return Err(error(field.name, "required")),
            Some(value) => {
                output.insert(
                    field.name.into(),
                    normalize_value(value, field.kind, field.name)?,
                );
            }
        }
    }
    if !input.is_empty() {
        return Err(error(model, "unknown field"));
    }
    if matches!(model, "security" | "flows") && output.len() != 1 {
        return Err(error(model, "exactly one variant required"));
    }
    if model == "apiKey"
        && !matches!(output.get("location"), Some(Value::String(s)) if matches!(s.as_str(), "header" | "query" | "cookie"))
    {
        return Err(error("location", "invalid API key location"));
    }
    if model == "signature" {
        for key in ["protected", "signature"] {
            let Some(Value::String(value)) = output.get(key) else {
                unreachable!()
            };
            if value.len() % 4 == 1
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(error(key, "expected unpadded base64url"));
            }
        }
    }
    if model == "card" {
        if matches!(output.get("supportedInterfaces"), Some(Value::Array(values)) if values.is_empty())
        {
            return Err(error(
                "supportedInterfaces",
                "at least one interface required",
            ));
        }
        check_requirements(&output, &output)?;
        if let Some(Value::Array(skills)) = output.get("skills") {
            for skill in skills {
                let Value::Object(skill) = skill else {
                    unreachable!()
                };
                check_requirements(skill, &output)?;
            }
        }
    }
    Ok(output)
}
fn normalize_value(value: Value, kind: Kind, name: &'static str) -> Result<Value, ModelError> {
    use Kind::*;
    match (kind, value) {
        (Text, Value::String(text)) => Ok(Value::String(text)),
        (Nonempty, Value::String(text)) if !text.is_empty() => Ok(Value::String(text)),
        (Bool, Value::Bool(value)) => Ok(Value::Bool(value)),
        (Object, Value::Object(value)) => Ok(Value::Object(value)),
        (Texts, Value::Array(values)) if values.iter().all(|v| matches!(v, Value::String(_))) => {
            Ok(Value::Array(values))
        }
        (TextMap, Value::Object(value))
            if value.values().all(|v| matches!(v, Value::String(_))) =>
        {
            Ok(Value::Object(value))
        }
        (Model(model), value) => normalize(&value, model).map(Value::Object),
        (List(model), Value::Array(values)) => values
            .iter()
            .map(|v| normalize(v, model).map(Value::Object))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        (Map(model), Value::Object(values)) => {
            let mut output = crate::json::Object::new();
            for (key, value) in values.iter() {
                output.insert(key.clone(), Value::Object(normalize(value, model)?));
            }
            Ok(Value::Object(output))
        }
        _ => Err(error(name, "invalid field type")),
    }
}
fn snake(name: &str) -> String {
    let mut result = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            result.push('_');
            result.push(c.to_ascii_lowercase());
        } else {
            result.push(c);
        }
    }
    result
}
fn check_requirements(object: &Object, card: &Object) -> Result<(), ModelError> {
    let Some(Value::Array(requirements)) = object.get("securityRequirements") else {
        return Ok(());
    };
    for requirement in requirements {
        let Value::Object(requirement) = requirement else {
            unreachable!()
        };
        if let Some(Value::Object(schemes)) = requirement.get("schemes") {
            for name in schemes.keys() {
                if !matches!(card.get("securitySchemes"), Some(Value::Object(known)) if known.contains_key(name.as_str()))
                {
                    return Err(error("securityRequirements", "undefined security scheme"));
                }
            }
        }
    }
    Ok(())
}
