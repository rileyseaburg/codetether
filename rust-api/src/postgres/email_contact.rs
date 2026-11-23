//! Authenticated contact forwarding to a fixed operator-owned destination.
use super::execution_rest::{failure, no_store};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    notifications::email::address,
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
};
use std::time::Duration;
pub const PATH: &str = "/v1/email/contact";
pub struct Config {
    tenant: String,
    domain: String,
    destination: String,
    from: String,
    client: LocalClient,
}
impl Config {
    pub fn new(
        tenant: &str,
        domain: &str,
        destination: &str,
        from: &str,
        client: LocalClient,
    ) -> Option<Self> {
        if tenant.is_empty()
            || tenant.len() > 1024
            || tenant.chars().any(char::is_control)
            || client.address().port() == 0
        {
            return None;
        }
        address(&format!("contact@{domain}")).ok()?;
        address(destination).ok()?;
        address(from).ok()?;
        Some(Self {
            tenant: tenant.into(),
            domain: domain.into(),
            destination: destination.into(),
            from: from.into(),
            client,
        })
    }
    pub fn from_env() -> Option<Self> {
        let binding = super::email_config::Config::from_environment().ok()??;
        let key = crate::forgejo::config::read(&binding.api_key, 4096).ok()?;
        let client = LocalClient::new(binding.address, Duration::from_secs(30))
            .ok()?
            .with_bearer(key.trim())
            .ok()?;
        Self::new(
            &binding.tenant,
            &std::env::var("EMAIL_INBOUND_DOMAIN").ok()?,
            &std::env::var("CONTACT_FORWARD_EMAIL").ok()?,
            &binding.from,
            client,
        )
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    config: &Config,
) -> Response {
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH {
        return failure(422, "unexpected_query");
    }
    if request.body.len() > 1_048_576 {
        return failure(413, "email_too_large");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return failure(415, "expected_json");
    }
    let Some(Value::Object(fields)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_contact");
    };
    let names = ["from", "to", "subject", "text"];
    if fields.len() != 4
        || names
            .iter()
            .any(|k| !matches!(fields.get(*k), Some(Value::String(_))))
    {
        return failure(422, "invalid_contact");
    }
    let text = |key| match &fields[key] {
        Value::String(s) => s.as_str(),
        _ => unreachable!(),
    };
    let (sender, to, subject, body) = (text("from"), text("to"), text("subject"), text("text"));
    if address(sender).is_err()
        || address(to).is_err()
        || subject.len() > 4096
        || subject.chars().any(char::is_control)
        || body.trim().is_empty()
        || body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return failure(422, "invalid_contact");
    }
    let (local, domain) = to.split_once('@').unwrap();
    if !domain.eq_ignore_ascii_case(&config.domain)
        || !["info", "support", "hello", "contact", "help", "sales"].contains(
            &local
                .split('+')
                .next()
                .unwrap()
                .to_ascii_lowercase()
                .as_str(),
        )
    {
        return failure(422, "invalid_contact_destination");
    }
    let allowed = || {
        let user = identity.verify().ok()?;
        if user.get("tenant_id") != Some(&Value::String(config.tenant.clone()))
            || !super::email_inbound::sender_matches(&user, sender)
        {
            return Some(false);
        }
        let resource = Object::from([("tenant_id".into(), Value::String(config.tenant.clone()))]);
        let input = build_input(&user, "email:write", &resource, roles).ok()?;
        opa.evaluate(Rule::Access, &input).ok()
    };
    if allowed() != Some(true) {
        return failure(403, "contact_forbidden");
    }
    let mailbox = |email: &str| {
        Value::Object(Object::from([(
            "email".into(),
            Value::String(email.into()),
        )]))
    };
    let payload = Value::Object(Object::from([
        (
            "personalizations".into(),
            Value::Array(vec![Value::Object(Object::from([(
                "to".into(),
                Value::Array(vec![mailbox(&config.destination)]),
            )]))]),
        ),
        ("from".into(), mailbox(&config.from)),
        ("reply_to".into(), mailbox(sender)),
        (
            "subject".into(),
            Value::String(format!("[CodeTether Contact] {subject}")),
        ),
        (
            "content".into(),
            Value::Array(vec![Value::Object(Object::from([
                ("type".into(), Value::String("text/plain".into())),
                (
                    "value".into(),
                    Value::String(format!(
                        "From: {sender}\nTo: {to}\nSubject: {subject}\n\n{body}"
                    )),
                ),
            ]))]),
        ),
    ]));
    if allowed() != Some(true) {
        return failure(403, "contact_forbidden");
    }
    match config
        .client
        .post_json("/v3/mail/send", json::encode(&payload).as_bytes())
    {
        Ok(response) if matches!(response.status, 200 | 202) => no_store(Response::json(
            202,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("type".into(), Value::String("contact_forward".into())),
            ])),
        )),
        Ok(_) => failure(502, "contact_provider_rejected"),
        Err(_) => failure(503, "contact_delivery_outcome_unknown"),
    }
}
