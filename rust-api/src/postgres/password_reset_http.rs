//! Reset confirmation behind the public-account origin and admission boundary.
use super::{
    execution_claim::Error,
    execution_rest::{failure, no_store},
    password_reset,
    usage::Config,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Opa, Rule},
};
pub const PATH: &str = "/v1/users/password-reset/confirm";
pub const REQUEST_PATH: &str = "/v1/users/password-reset/request";
fn allowed(opa: &Opa, action: &str) -> bool {
    let input = Object::from([
        ("action".into(), Value::String(action.into())),
        (
            "user".into(),
            Value::Object(Object::from([
                ("user_id".into(), Value::String(String::new())),
                ("roles".into(), Value::Array(vec![])),
                ("auth_source".into(), Value::String("public".into())),
            ])),
        ),
        (
            "resource".into(),
            Value::Object(Object::from([(
                "type".into(),
                Value::String("password_reset_confirmation".into()),
            )])),
        ),
    ]);
    opa.evaluate(Rule::Access, &input).unwrap_or(false)
}
/// Caller must enforce the configured origin and shared public-account quota.
pub fn handle(request: &Request, database: &Config, opa: &Opa) -> Response {
    if request.target != PATH && request.target != REQUEST_PATH {
        return failure(404, "not_found");
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.body.len() > 16384 {
        return failure(413, "reset_request_too_large");
    }
    let types = request.header_values("content-type").collect::<Vec<_>>();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return failure(415, "application_json_required");
    }
    if request.target == REQUEST_PATH {
        let Some(email) = email_input(&request.body) else {
            return failure(422, "invalid_reset_input");
        };
        return match super::password_reset_issue::issue(database, &email, || {
            allowed(opa, "auth:password_reset_request")
        }) {
            Ok(()) => no_store(Response::json(
                200,
                &Value::Object(Object::from([(
                    "message".into(),
                    Value::String(
                        "If that email exists, a password reset link has been queued.".into(),
                    ),
                )])),
            )),
            Err(Error::Forbidden) => failure(403, "reset_request_denied"),
            Err(_) => failure(503, "reset_request_unavailable"),
        };
    }
    let Some((token, password)) = input(&request.body) else {
        return failure(422, "invalid_reset_input");
    };
    match password_reset::confirm(database, &token, &password, || {
        allowed(opa, "auth:password_reset_confirm")
    }) {
        Ok(()) => no_store(Response::json(
            200,
            &Value::Object(Object::from([(
                "message".into(),
                Value::String("Password updated successfully".into()),
            )])),
        )),
        Err(Error::Invalid) => failure(400, "Invalid or expired reset token"),
        Err(Error::Forbidden) => failure(403, "reset_confirmation_denied"),
        Err(Error::OutcomeUnknown) => failure(503, "reset_confirmation_outcome_unknown"),
        Err(_) => failure(503, "reset_confirmation_unavailable"),
    }
}
fn input(body: &[u8]) -> Option<(String, String)> {
    let Value::Object(o) = json::parse(std::str::from_utf8(body).ok()?).ok()? else {
        return None;
    };
    if o.len() != 2 {
        return None;
    }
    let (Some(Value::String(token)), Some(Value::String(password))) =
        (o.get("token"), o.get("new_password"))
    else {
        return None;
    };
    super::password_reset::validate(token, password).ok()?;
    Some((token.clone(), password.clone()))
}
fn email_input(body: &[u8]) -> Option<String> {
    let Value::Object(o) = json::parse(std::str::from_utf8(body).ok()?).ok()? else {
        return None;
    };
    if o.len() != 1 {
        return None;
    }
    let Some(Value::String(email)) = o.get("email") else {
        return None;
    };
    super::password_reset_issue::normalize(email).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_requires_only_token_and_bounded_password() {
        assert!(
            input(br#"{"token":"synthetic-reset-token","new_password":"new password"}"#).is_some()
        );
        for body in [
            br#"{"token":"synthetic-reset-token","new_password":"short"}"#.as_slice(),
            br#"{"token":"synthetic-reset-token","new_password":"new password","user_id":"other"}"#
                .as_slice(),
            br#"{"token":null,"new_password":"new password"}"#.as_slice(),
        ] {
            assert!(input(body).is_none());
        }
    }
}
