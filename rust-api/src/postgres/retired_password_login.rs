//! Migration response for clients still calling the removed OAuth password grant.
use crate::{
    http::Response,
    json::{Object, Value},
};
pub const PATH: &str = "/v1/auth/login";
pub fn response() -> Response {
    super::execution_rest::no_store(Response::json(410,&Value::Object(Object::from([
        ("detail".into(),Value::String("Keycloak password login has been retired. Use OpenID Connect authorization code with PKCE through the application's SSO sign-in.".into())),
        ("code".into(),Value::String("password_grant_retired".into())),
    ]))))
}
