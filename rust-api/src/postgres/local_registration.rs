//! Compatibility adapter for local registration onto the durable signup coordinator.
use super::execution_rest::{failure, no_store};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
};
pub const PATH: &str = "/v1/users/register";
pub fn translate(request: &Request) -> Result<(Request, String), Response> {
    if request.target != PATH {
        return Err(failure(404, "not_found"));
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return Err(r);
    }
    if request.body.len() > 16384 {
        return Err(failure(413, "registration_too_large"));
    }
    let invalid = || failure(422, "invalid_registration");
    let Value::Object(body) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| invalid())?)
            .map_err(|_| invalid())?
    else {
        return Err(invalid());
    };
    if body.iter().any(|(k, _)| {
        !matches!(
            k.as_str(),
            "email" | "password" | "first_name" | "last_name" | "referral_source"
        )
    }) {
        return Err(invalid());
    }
    let (Some(Value::String(email)), Some(Value::String(password))) =
        (body.get("email"), body.get("password"))
    else {
        return Err(invalid());
    };
    let email = super::password_reset_issue::normalize(email).map_err(|_| invalid())?;
    let local = Object::from_iter(
        ["first_name", "last_name", "referral_source"]
            .map(|k| (k.into(), body.get(k).cloned().unwrap_or(Value::Null))),
    );
    let payload = Value::Object(Object::from([
        ("org_name".into(), Value::String("Workspace".into())),
        ("admin_email".into(), Value::String(email.clone())),
        ("admin_password".into(), Value::String(password.clone())),
        ("plan".into(), Value::String("free".into())),
        ("local_account".into(), Value::Object(local)),
    ]));
    let body = json::encode(&payload).into_bytes();
    crate::tenant_signup::Input::parse(&body).map_err(|_| invalid())?;
    Ok((
        Request {
            method: "POST".into(),
            target: super::tenant_signup_http::PATH.into(),
            headers: request.headers.clone(),
            trailers: vec![],
            body,
        },
        email,
    ))
}
pub fn response(response: Response, email: &str) -> Response {
    if response.status != 201 {
        return response;
    }
    let Ok(Value::Object(body)) = json::parse(std::str::from_utf8(&response.body).unwrap_or(""))
    else {
        return failure(503, "registration_unavailable");
    };
    let Some(Value::String(id)) = body.get("user_id") else {
        return failure(503, "registration_unavailable");
    };
    let mut result = Object::from([
        ("user_id".into(), Value::String(id.clone())),
        ("email".into(), Value::String(email.into())),
        (
            "message".into(),
            Value::String("Account created. Workspace provisioning status is shown below.".into()),
        ),
    ]);
    for field in [
        "tenant_id",
        "realm_name",
        "instance_url",
        "instance_namespace",
        "provisioning_status",
    ] {
        result.insert(
            field.into(),
            body.get(field).cloned().unwrap_or(Value::Null),
        );
    }
    no_store(Response::json(200, &Value::Object(result)))
}
