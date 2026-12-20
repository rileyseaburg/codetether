//! Board authorization and tenant transactions; example: `is_uuid("01234567-89ab-cdef-0123-456789abcdef")`.
use crate::{http::Request, json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    postgres::{Session, Transaction, execution_claim::{Error, command, one}, loop_http::Services}};
/// Authenticated board/ticket actor authorized by OPA for one tenant.
/// Example: `Actor { tenant_id: "t".into(), user_id: "u".into(), actor_type: "human" }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    /// Verified tenant; example: `"tenant-1".to_owned()`.
    pub tenant_id: String,
    /// Verified subject; example: `"user-1".to_owned()`.
    pub user_id: String,
    /// Identity kind; example: `"agent"` for SPIFFE or the `a2a-agent` role.
    pub actor_type: &'static str,
}
/// Verify identity and OPA permission; example: `authorize(identity, services, "boards:read", "board", "ENG")?`.
pub fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    permission: &str,
    resource_type: &str,
    resource_id: &str,
) -> Result<Actor, Error> {
    let ctx = identity.verify().map_err(|_| Error::Forbidden)?;
    let text = |key| match ctx.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= 1024 => Ok(s.clone()),
        _ => Err(Error::Forbidden),
    };
    let tenant_id = text("tenant_id")?;
    let user_id = text("user_id")?;
    let resource = Object::from([("tenant_id".into(), Value::String(tenant_id.clone())),
        ("type".into(), Value::String(resource_type.into())), ("id".into(), Value::String(resource_id.into()))]);
    let input = build_input(&ctx, permission, &resource, services.roles).map_err(|_| Error::Forbidden)?;
    if !services.opa.evaluate(Rule::Access, &input).map_err(|_| Error::Unavailable)? { return Err(Error::Forbidden); }
    let agent = matches!(ctx.get("auth_source"), Some(Value::String(s)) if s == "spiffe")
        || matches!(ctx.get("roles"), Some(Value::Array(roles)) if roles.iter().any(|r| matches!(r, Value::String(s) if s == "a2a-agent")));
    Ok(Actor { tenant_id, user_id, actor_type: if agent { "agent" } else { "human" } })
}
/// Begin a caller-owned transaction with tenant-local RLS; example: `open_tenant_tx(services, "tenant-1")?`.
pub fn open_tenant_tx(services: &Services<'_>, tenant_id: &str) -> Result<Session, Error> {
    if tenant_id.trim().is_empty() || tenant_id.chars().count() > 1024 { return Err(Error::Invalid); }
    let mut c = services.database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'").map_err(|_| Error::Unavailable)?;
    one(&mut c, "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))", &[Some(tenant_id)])?.ok_or(Error::Unavailable)?;
    Ok(c)
}
/// Require one JSON media type and a bounded object; example: `parse_json_object(request, 16384)?`.
pub fn parse_json_object(request: &Request, max_bytes: usize) -> Result<Object, Error> {
    if request.body.len() > max_bytes { return Err(Error::Invalid); }
    let mut types = request.header_values("content-type");
    let media = types.next().ok_or(Error::Invalid)?;
    if types.next().is_some() || !std::str::from_utf8(media).is_ok_and(|s|
        s.split(';').next().is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))) { return Err(Error::Invalid); }
    match json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?).map_err(|_| Error::Invalid)? {
        Value::Object(body) => Ok(body), _ => Err(Error::Invalid),
    }
}
/// Check canonical hyphenated hexadecimal UUID syntax.
/// ```rust
/// assert!(codetether_api::postgres::boards::auth::is_uuid("01234567-89ab-cdef-0123-456789abcdef"));
/// ```
pub fn is_uuid(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)|
        if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}