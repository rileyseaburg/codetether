//! Atomic, tenant-bound analytics identity linking and history backfill.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/analytics/identify";
fn body(request: &Request) -> Result<String, ()> {
    if request.target.contains('?') || request.body.len() > 65536 {
        return Err(());
    }
    let value = json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?;
    let Value::Object(ref fields) = value else {
        return Err(());
    };
    for (key, value) in fields.iter() {
        match key.as_str() {
            "anonymous_id" | "user_id" | "workspace_id" | "email" => match value {
                Value::String(s)
                    if !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control) => {}
                Value::Null if key != "anonymous_id" => {}
                _ => return Err(()),
            },
            "traits" if matches!(value, Value::Object(_)) => {}
            _ => return Err(()),
        }
    }
    if !fields.contains_key("anonymous_id") {
        return Err(());
    }
    Ok(json::encode(&value))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "analytics:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let body = match body(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_analytics_identity"),
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let value = one(
            &mut conn,
            include_str!("../../sql/analytics_identify.sql"),
            &[Some(&tenant), Some(&body)],
        )?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(Some(v)) => no_store(Response::json(200, &Value::Object(v))),
        Ok(None) => failure(409, "analytics_identity_unavailable"),
        Err(_) => failure(503, "analytics_identity_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_identity_before_database_access() {
        let request = |s: &str| Request {
            method: "POST".into(),
            target: PATH.into(),
            body: s.as_bytes().to_vec(),
            headers: vec![],
            trailers: vec![],
        };
        assert!(
            body(&request(
                r#"{"anonymous_id":"visitor","traits":{"plan":"free"}}"#
            ))
            .is_ok()
        );
        for s in [
            "{}",
            "null",
            r#"{"anonymous_id":null}"#,
            r#"{"anonymous_id":""}"#,
            r#"{"anonymous_id":"a","tenant_id":"other"}"#,
            r#"{"anonymous_id":"a","traits":[]}"#,
            r#"{"anonymous_id":"a","user_id":17}"#,
        ] {
            assert!(body(&request(s)).is_err());
        }
    }
}
