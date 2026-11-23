use super::Database;
use codetether_api::{
    http::{Header, Request},
    identity::keycloak_verify::TrustedIssuer,
    json::{self, Value},
    mcp::authorization::Config,
    policy::access::IdentityVerifier,
    postgres::{keycloak_auth::KeycloakAuthentication, mcp_auth, usage},
    protocol::rpc::tasks::AccessError,
};
pub(super) fn exercise(db: &Database, database: &usage::Config) {
    let Value::Object(f) = json::parse(include_str!("../fixtures/keycloak-resource.json")).unwrap()
    else {
        panic!()
    };
    let Value::Object(tokens) = &f["tokens"] else {
        panic!()
    };
    let issuer = TrustedIssuer::new(
        "https://keycloak.example/realms/test".into(),
        "test".into(),
        ["test-api".into()].into(),
        json::encode(&f["jwks"]),
        4102444800,
    )
    .unwrap();
    let authentication = KeycloakAuthentication::new(issuer, database.clone());
    let resource = Config::new(
        "https://api.example".into(),
        "https://keycloak.example/realms/test".into(),
    )
    .unwrap();
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name) VALUES('mcp-resource-tenant','test')")
        .unwrap();
    for (name, token) in tokens.iter() {
        let Value::String(token) = token else {
            panic!()
        };
        let req = Request {
            method: "POST".into(),
            target: "/mcp".into(),
            headers: vec![Header {
                name: "authorization".into(),
                value: format!("Bearer {token}").into_bytes(),
            }],
            trailers: vec![],
            body: vec![],
        };
        let result = mcp_auth::authenticate(&authentication, &req, Some(&resource));
        if name == "valid" {
            let user = result.unwrap().verify().unwrap();
            assert_eq!(
                user["tenant_id"],
                Value::String("mcp-resource-tenant".into())
            );
            assert!(matches!(
                mcp_auth::authenticate(&authentication, &req, None),
                Err(AccessError::Unavailable)
            ));
            let wrong_issuer = Config::new(
                "https://api.example".into(),
                "https://other.example/realms/test".into(),
            )
            .unwrap();
            assert!(matches!(
                mcp_auth::authenticate(&authentication, &req, Some(&wrong_issuer)),
                Err(AccessError::Unauthenticated)
            ));
        } else {
            assert!(result.is_err(), "{name}");
        }
    }
    c.batch("DELETE FROM tenants WHERE id='mcp-resource-tenant'")
        .unwrap();
}
