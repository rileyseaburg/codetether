//! Authorized, side-effect-free email reply diagnostics using production parsers.
use super::execution_rest::{failure, no_store};
use crate::{
    conversations::session_listing_http::decode,
    http::{Request, Response},
    json::{Object, Value},
    notifications::reply::{self, Routing},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
};
pub const BUILD: &str = "/v1/email/test-reply-address";
pub const MODEL: &str = "/v1/email/test-model-parsing";
pub const PREVIEW: &str = "/v1/email/preview";
pub const TEST: &str = "/v1/email/test";
pub const PARSE: &str = "/v1/email/inbound/parse-test";
pub const EXTRACT: &str = "/v1/email/inbound/extract-reply";
pub struct Config {
    routing: Routing,
    domain: String,
    prefix: String,
    format: String,
}
impl Config {
    pub fn new(domain: &str, prefix: &str) -> Option<Self> {
        Some(Self {
            routing: Routing::new(domain, prefix).ok()?,
            domain: domain.into(),
            prefix: prefix.into(),
            format: format!("{prefix}+{{session_id}}+{{codebase_id}}@{domain}"),
        })
    }
    pub fn from_env() -> Option<Self> {
        let domain = std::env::var("EMAIL_INBOUND_DOMAIN").ok()?;
        let prefix = match std::env::var("EMAIL_REPLY_PREFIX") {
            Ok(prefix) => prefix,
            Err(std::env::VarError::NotPresent) => "task".into(),
            Err(_) => return None,
        };
        Self::new(&domain, &prefix)
    }
}
pub fn recognizes(path: &str) -> bool {
    matches!(path, TEST | PREVIEW | PARSE | EXTRACT | BUILD | MODEL) || retired(path)
}
fn retired(path: &str) -> bool {
    matches!(
        path,
        "/v1/email/test/send"
            | "/v1/email/test/emails"
            | "/v1/email/inbound/test"
            | "/v1/email/test-inbound"
    ) || path.starts_with("/v1/email/test/emails/")
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    config: Option<&Config>,
) -> Response {
    let allowed = || {
        let user = identity.verify().ok()?;
        let input = build_input(&user, "email:admin", &Object::new(), roles).ok()?;
        opa.evaluate(Rule::Access, &input).ok()
    };
    if allowed() != Some(true) {
        return failure(403, "email_debug_forbidden");
    }
    if request.path() == PREVIEW {
        if request.method != "POST" {
            return failure(405, "method_not_allowed");
        }
        let Ok(Some(delivery)) = super::email_config::Config::from_environment() else {
            return failure(503, "email_delivery_not_configured");
        };
        let Ok(content) = crate::notifications::email::Config::new(
            &delivery.from,
            &delivery.worker,
            config.map(|c| c.domain.as_str()),
            config.map(|c| c.prefix.as_str()).unwrap_or("task"),
        ) else {
            return failure(503, "invalid_email_configuration");
        };
        let response = super::email_preview::render(request, &content);
        return if allowed() == Some(true) {
            response
        } else {
            failure(403, "email_debug_forbidden")
        };
    }
    if retired(request.path()) {
        return no_store(Response::json(
            410,
            &Value::Object(Object::from([
                (
                    "error".into(),
                    Value::String("email_simulator_retired".into()),
                ),
                ("preview".into(), Value::String(PREVIEW.into())),
                ("inbound".into(), Value::String("/v1/email/inbound".into())),
            ])),
        ));
    }
    let result = match request.path() {
        BUILD | MODEL => {
            if request.method != "GET" {
                return failure(405, "method_not_allowed");
            }
            let Some(query) = diagnostic_query(request) else {
                return failure(422, "invalid_email_debug_query");
            };
            if request.path() == BUILD {
                if query
                    .keys()
                    .any(|key| !["session_id", "codebase_id"].contains(&key.as_str()))
                {
                    return failure(422, "invalid_email_debug_query");
                }
                let Some(session) = query.get("session_id") else {
                    return failure(422, "missing_session_id");
                };
                let Some(config) = config else {
                    return failure(503, "email_ingress_not_configured");
                };
                let workspace = query.get("codebase_id").map(String::as_str);
                let Ok(address) = config.routing.build(session, workspace) else {
                    return failure(422, "invalid_reply_address");
                };
                Value::Object(Object::from([
                    ("reply_to_address".into(), Value::String(address)),
                    ("domain".into(), Value::String(config.domain.clone())),
                    ("prefix".into(), Value::String(config.prefix.clone())),
                    (
                        "parsed_back".into(),
                        Value::Object(Object::from([
                            ("session_id".into(), Value::String(session.clone())),
                            (
                                "codebase_id".into(),
                                workspace
                                    .map(|s| Value::String(s.into()))
                                    .unwrap_or(Value::Null),
                            ),
                            ("task_id".into(), Value::Null),
                        ])),
                    ),
                ]))
            } else {
                let Some(subject) = query.get("subject").filter(|_| query.len() == 1) else {
                    return failure(422, "invalid_email_debug_query");
                };
                let Ok((model, cleaned)) =
                    reply::subject_model(subject, &std::collections::BTreeMap::new())
                else {
                    return failure(422, "invalid_subject");
                };
                Value::Object(Object::from([
                    ("original_subject".into(), Value::String(subject.clone())),
                    ("cleaned_subject".into(), Value::String(cleaned)),
                    (
                        "parsed_model".into(),
                        model.map(Value::String).unwrap_or(Value::Null),
                    ),
                    ("available_aliases".into(), Value::Array(vec![])),
                ]))
            }
        }
        TEST => {
            if request.method != "POST" {
                return failure(405, "method_not_allowed");
            }
            if request.target != TEST || !request.body.is_empty() {
                return failure(422, "invalid_email_debug_request");
            }
            configuration_status(
                super::email_config::Config::from_environment(),
                config.is_some(),
            )
        }
        PARSE => {
            if request.method != "GET" {
                return failure(405, "method_not_allowed");
            }
            if request.target.len() > 4096 || !request.body.is_empty() {
                return failure(422, "invalid_email_debug_request");
            }
            let Some((_, query)) = request.target.split_once('?') else {
                return failure(422, "missing_to_address");
            };
            let Some(raw) = query
                .strip_prefix("to_address=")
                .filter(|s| !s.contains('&'))
            else {
                return failure(422, "invalid_to_address");
            };
            let Some(address) = decode(raw) else {
                return failure(422, "invalid_to_address");
            };
            let Some(config) = config else {
                return failure(503, "email_ingress_not_configured");
            };
            let parsed = config.routing.parse(address.trim()).ok();
            Value::Object(Object::from([
                ("input".into(), Value::String(address)),
                (
                    "parsed".into(),
                    Value::Object(Object::from([
                        (
                            "session_id".into(),
                            parsed
                                .as_ref()
                                .map(|p| Value::String(p.session.clone()))
                                .unwrap_or(Value::Null),
                        ),
                        (
                            "codebase_id".into(),
                            parsed
                                .and_then(|p| p.workspace)
                                .map(Value::String)
                                .unwrap_or(Value::Null),
                        ),
                        ("task_id".into(), Value::Null),
                    ])),
                ),
                (
                    "expected_format".into(),
                    Value::String(config.format.clone()),
                ),
            ]))
        }
        EXTRACT => {
            if request.method != "POST" {
                return failure(405, "method_not_allowed");
            }
            if request.target != EXTRACT {
                return failure(422, "unexpected_query");
            }
            if request.body.len() > 1_048_576 {
                return failure(413, "email_too_large");
            }
            let types = request.header_values("content-type").collect::<Vec<_>>();
            if types.len() != 1 {
                return failure(415, "unsupported_email_form");
            }
            let Ok(content_type) = std::str::from_utf8(types[0]) else {
                return failure(415, "unsupported_email_form");
            };
            let media = content_type.split(';').next().unwrap_or("").trim();
            let body = if media.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
                std::str::from_utf8(&request.body)
                    .ok()
                    .and_then(|s| s.strip_prefix("body="))
                    .filter(|s| !s.contains('&'))
                    .and_then(decode)
            } else if media.eq_ignore_ascii_case("multipart/form-data") {
                crate::http::form::decode(content_type, &request.body)
                    .ok()
                    .and_then(|mut f| if f.len() == 1 { f.remove("body") } else { None })
            } else {
                return failure(415, "unsupported_email_form");
            };
            let Some(body) = body else {
                return failure(422, "invalid_email_form");
            };
            let Ok(extracted) = reply::extract_text(&body) else {
                return failure(422, "invalid_email_content");
            };
            Value::Object(Object::from([
                (
                    "original_length".into(),
                    Value::from(body.chars().count() as u64),
                ),
                (
                    "extracted_length".into(),
                    Value::from(extracted.chars().count() as u64),
                ),
                ("extracted".into(), Value::String(extracted)),
            ]))
        }
        _ => return failure(404, "not_found"),
    };
    if allowed() != Some(true) {
        return failure(403, "email_debug_forbidden");
    }
    no_store(Response::json(200, &result))
}

/// Configuration-only inspection; never reads credentials or probes the provider.
fn configuration_status(
    delivery: Result<Option<super::email_config::Config>, String>,
    ingress_configured: bool,
) -> Value {
    let (configured, issue) = match delivery {
        Ok(Some(_)) => (true, None),
        Ok(None) => (false, Some("email_delivery_not_configured")),
        Err(_) => (false, Some("invalid_email_delivery_configuration")),
    };
    Value::Object(Object::from([
        (
            "delivery_binding_configured".into(),
            Value::Bool(configured),
        ),
        (
            "inbound_routing_configured".into(),
            Value::Bool(ingress_configured),
        ),
        ("delivery_verified".into(), Value::Bool(false)),
        (
            "issues".into(),
            Value::Array(issue.into_iter().map(|s| Value::String(s.into())).collect()),
        ),
    ]))
}
fn diagnostic_query(request: &Request) -> Option<std::collections::BTreeMap<String, String>> {
    if request.target.len() > 16384 || !request.body.is_empty() {
        return None;
    }
    let (_, query) = request.target.split_once('?')?;
    let mut fields = std::collections::BTreeMap::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        let key = decode(key)?;
        let value = decode(value)?;
        if fields.insert(key, value).is_some() || fields.len() > 2 {
            return None;
        }
    }
    Some(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspection_distinguishes_missing_invalid_and_valid_without_reporting_secrets() {
        let missing = configuration_status(Ok(None), false);
        let invalid = configuration_status(Err("private path and credentials".into()), true);
        assert!(crate::json::encode(&missing).contains("email_delivery_not_configured"));
        assert!(crate::json::encode(&invalid).contains("invalid_email_delivery_configuration"));
        assert!(!crate::json::encode(&invalid).contains("private"));
        let config = super::super::email_config::Config {
            tenant: "tenant".into(),
            address: "127.0.0.1:8080".parse().unwrap(),
            from: "private@example.test".into(),
            worker: "worker".into(),
            service_token: "/secret/token".into(),
            api_key: "/secret/key".into(),
            interval: std::time::Duration::from_secs(30),
            batch: 10,
        };
        let Value::Object(valid) = configuration_status(Ok(Some(config)), true) else {
            panic!()
        };
        assert_eq!(valid["delivery_binding_configured"], Value::Bool(true));
        assert_eq!(valid["delivery_verified"], Value::Bool(false));
        assert_eq!(valid["issues"], Value::Array(vec![]));
    }
}
