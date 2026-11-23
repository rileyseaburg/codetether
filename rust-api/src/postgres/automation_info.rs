//! Public discovery and a minimal projection of the already verified OAuth user.
use super::execution_rest::{access_failure, failure, no_store};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/automation/";
pub const ME: &str = "/v1/automation/me";
pub fn discovery(request: &Request) -> Response {
    if let Some(r) = validate(request) {
        return r;
    }
    match json::parse(include_str!("automation_info.json")) {
        Ok(v) => no_store(Response::json(200, &v)),
        Err(_) => failure(503, "discovery_unavailable"),
    }
}
pub fn me(request: &Request, identity: &impl IdentityVerifier) -> Response {
    let user = match identity.verify() {
        Ok(u) => u,
        Err(e) => return access_failure(e),
    };
    // This OAuth connection-test endpoint is not a workload identity introspector.
    if user.get("auth_source") != Some(&Value::String("keycloak".into())) {
        return failure(401, "oauth_user_required");
    }
    if let Some(r) = validate(request) {
        return r;
    }
    let field = |key: &str| -> Result<Option<String>, ()> {
        match user.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.len() <= 4096 && !s.chars().any(char::is_control) => {
                Ok((!s.is_empty()).then(|| s.clone()))
            }
            _ => Err(()),
        }
    };
    let (Ok(Some(id)), Ok(email), Ok(name), Ok(username)) = (
        field("user_id"),
        field("email"),
        field("name"),
        field("username"),
    ) else {
        return failure(401, "invalid_identity");
    };
    let optional = |s: Option<String>| s.map_or(Value::Null, Value::String);
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("id".into(), Value::String(id)),
            ("email".into(), optional(email)),
            ("name".into(), optional(name.or(username))),
            ("authenticated".into(), Value::Bool(true)),
        ])),
    ))
}
fn validate(request: &Request) -> Option<Response> {
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return Some(r);
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return Some(failure(422, "invalid_automation_request"));
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::rpc::tasks::AccessError;
    struct Identity(Result<Object, AccessError>);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            self.0.clone()
        }
    }
    fn request(path: &str) -> Request {
        Request {
            method: "GET".into(),
            target: path.into(),
            body: vec![],
            headers: vec![],
            trailers: vec![],
        }
    }
    #[test]
    fn discovery_has_existing_models_and_required_auth() {
        let r = discovery(&request(PATH));
        assert_eq!(r.status, 200);
        let Value::Object(v) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap() else {
            panic!()
        };
        assert_eq!(v["base_url"], Value::String("/v1/automation".into()));
        let Value::Array(models) = &v["models"] else {
            panic!()
        };
        assert_eq!(models.len(), 27);
        assert!(models.contains(&Value::String("default".into())));
        assert_eq!(
            discovery(&request("/v1/automation/?tenant_id=x")).status,
            422
        );
    }
    #[test]
    fn projects_verified_user_without_leaking_claims() {
        let mut user = Object::from([
            ("auth_source".into(), Value::String("keycloak".into())),
            ("user_id".into(), Value::String("subject".into())),
            ("username".into(), Value::String("login".into())),
            ("access_token".into(), Value::String("secret".into())),
            ("tenant_id".into(), Value::Null),
        ]);
        let decode = |r: Response| {
            assert_eq!(r.status, 200);
            json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()
        };
        assert_eq!(
            decode(me(&request(ME), &Identity(Ok(user.clone())))),
            json::parse(r#"{"id":"subject","name":"login","email":null,"authenticated":true}"#)
                .unwrap()
        );
        user.insert("name".into(), Value::String("Display Name".into()));
        user.insert("email".into(), Value::String("name@example.invalid".into()));
        assert_eq!(decode(me(&request(ME),&Identity(Ok(user.clone())))),json::parse(r#"{"id":"subject","name":"Display Name","email":"name@example.invalid","authenticated":true}"#).unwrap());
        user.insert("auth_source".into(), Value::String("spiffe".into()));
        assert_eq!(me(&request(ME), &Identity(Ok(user.clone()))).status, 401);
        user.insert("auth_source".into(), Value::String("keycloak".into()));
        user.remove("user_id");
        assert_eq!(me(&request(ME), &Identity(Ok(user))).status, 401);
        assert_eq!(
            me(&request(ME), &Identity(Err(AccessError::Unauthenticated))).status,
            401
        );
        assert_eq!(
            me(&request(ME), &Identity(Err(AccessError::Unavailable))).status,
            503
        );
    }
}
