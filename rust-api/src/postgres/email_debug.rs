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
pub const PARSE: &str = "/v1/email/inbound/parse-test";
pub const EXTRACT: &str = "/v1/email/inbound/extract-reply";
pub struct Config {
    routing: Routing,
    format: String,
}
impl Config {
    pub fn new(domain: &str, prefix: &str) -> Option<Self> {
        Some(Self {
            routing: Routing::new(domain, prefix).ok()?,
            format: format!("{prefix}+{{session_id}}+{{codebase_id}}@{domain}"),
        })
    }
    pub fn from_env() -> Option<Self> {
        let domain = std::env::var("EMAIL_INBOUND_DOMAIN").ok()?;
        let prefix = std::env::var("EMAIL_REPLY_PREFIX").unwrap_or_else(|_| "task".into());
        Self::new(&domain, &prefix)
    }
}
pub fn recognizes(path: &str) -> bool {
    matches!(path, PARSE | EXTRACT)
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
    let result = match request.path() {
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
