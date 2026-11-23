use super::Database;
use codetether_api::{
    http::{Header, Request, Response},
    json::{self, Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
    postgres::{loop_http::Services, okr, usage::Config},
    protocol::rpc::tasks::AccessError,
};
use std::cell::Cell;
struct Identity {
    tenant: &'static str,
    role: &'static str,
    revoke: bool,
    calls: Cell<u32>,
}
impl IdentityVerifier for Identity {
    fn verify(&self) -> Result<Object, AccessError> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        if self.revoke && n > 0 {
            return Err(AccessError::Forbidden);
        }
        Ok(Object::from([
            ("user_id".into(), Value::String("okr-owner".into())),
            ("tenant_id".into(), Value::String(self.tenant.into())),
            (
                "roles".into(),
                Value::Array(vec![Value::String(self.role.into())]),
            ),
            ("auth_source".into(), Value::String("keycloak".into())),
        ]))
    }
}
fn who(tenant: &'static str, role: &'static str, revoke: bool) -> Identity {
    Identity {
        tenant,
        role,
        revoke,
        calls: Cell::new(0),
    }
}
fn decode(response: &Response) -> Value {
    json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
}
pub(super) fn exercise(db: &Database, config: &Config, opa: &Opa) {
    let roles = RoleConfig::default();
    let call = |method: &str, path: &str, body: &str, user: &Identity| {
        okr::handle(
            &Request {
                method: method.into(),
                target: path.into(),
                headers: vec![Header {
                    name: "content-type".into(),
                    value: b"application/json".to_vec(),
                }],
                trailers: vec![],
                body: body.as_bytes().to_vec(),
            },
            user,
            Services {
                database: config,
                opa,
                roles: &roles,
            },
        )
    };
    let mut c = db.connect();
    let read = || who("okr-tenant", "viewer", false);
    let editor = || who("okr-tenant", "editor", false);
    let response = call("GET", "/v1/okr/stats", "", &read());
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    let Value::Object(stats) = decode(&response) else {
        panic!()
    };
    assert_eq!(stats["total"], Value::from(0u64));
    assert_eq!(stats["completion_rate"], Value::Null);
    assert_eq!(
        call("POST", "/v1/okr", r#"{"objective":"Denied"}"#, &read()).status,
        403
    );
    assert_eq!(
        call(
            "POST",
            "/v1/okr",
            r#"{"objective":"Revoked"}"#,
            &who("okr-tenant", "editor", true)
        )
        .status,
        403
    );
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM okrs WHERE tenant_id='okr-tenant'",
            &[]
        )
        .unwrap()
        .rows[0][0]
            .as_deref(),
        Some("0")
    );
    let response = call(
        "POST",
        "/v1/okr",
        r#"{"objective":"Ship native APIs"}"#,
        &editor(),
    );
    assert_eq!(response.status, 201, "{:?}", decode(&response));
    assert!(
        response
            .headers
            .iter()
            .any(|(k, v)| k == "Cache-Control" && v == "no-store")
    );
    let Value::Object(created) = decode(&response) else {
        panic!()
    };
    let Value::String(id) = &created["id"] else {
        panic!()
    };
    let path = format!("/v1/okr/{id}");
    let runs = format!("{path}/runs");
    assert_eq!(created["status"], Value::String("draft".into()));
    assert_eq!(created["key_results"], Value::Array(vec![]));
    for (method, body) in [
        ("GET", ""),
        ("PUT", r#"{"objective":"steal"}"#),
        ("DELETE", ""),
    ] {
        assert_eq!(
            call(method, &path, body, &who("okr-other", "admin", false)).status,
            404
        );
    }
    assert_eq!(call("POST", &runs, "", &editor()).status, 409);
    for body in [
        r#"{"objective":""}"#,
        r#"{"objective":"a","objective":"b"}"#,
        r#"{"objective":"a","tenant_id":"other"}"#,
        r#"{"objective":"a","status":"approved"}"#,
    ] {
        assert_eq!(call("POST", "/v1/okr", body, &editor()).status, 422);
    }
    assert_eq!(
        call("PUT", &path, r#"{"status":"invented"}"#, &editor()).status,
        422
    );
    assert_eq!(call("GET", "/v1/okr/not-a-uuid", "", &read()).status, 422);
    assert_eq!(call("GET", "/v1/okr?limit=0", "", &read()).status, 422);
    assert_eq!(
        call("GET", "/v1/okr?status=draft&status=approved", "", &read()).status,
        422
    );
    let response = call("GET", "/v1/okr/stats", "", &read());
    let Value::Object(stats) = decode(&response) else {
        panic!()
    };
    let Value::Number(rate) = &stats["completion_rate"] else {
        panic!()
    };
    assert_eq!(rate.as_str().parse::<f64>().unwrap(), 0.0);
    c.query("INSERT INTO okr_key_results(okr_id,description,progress,status) VALUES($1::uuid,'Port endpoints',25,'in-progress')",&[Some(id)]).unwrap();
    let response = call("GET", &path, "", &read());
    assert_eq!(response.status, 200);
    let Value::Object(detail) = decode(&response) else {
        panic!()
    };
    let Value::Array(keys) = &detail["key_results"] else {
        panic!()
    };
    assert_eq!(keys.len(), 1);
    let response = call(
        "PUT",
        &path,
        r#"{"status":"approved","objective":"Ship Rust"}"#,
        &editor(),
    );
    assert_eq!(response.status, 200, "{:?}", decode(&response));
    c.batch(
        "ALTER TABLE okrs ADD CONSTRAINT reject_okr_running CHECK(status<>'running') NOT VALID",
    )
    .unwrap();
    assert_eq!(call("POST", &runs, "", &editor()).status, 503);
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM okr_runs WHERE okr_id=$1::uuid",
            &[Some(id)]
        )
        .unwrap()
        .rows[0][0]
            .as_deref(),
        Some("0")
    );
    c.batch("ALTER TABLE okrs DROP CONSTRAINT reject_okr_running")
        .unwrap();
    let response = call("POST", &runs, "", &editor());
    assert_eq!(response.status, 201, "{:?}", decode(&response));
    let Value::Object(run) = decode(&response) else {
        panic!()
    };
    assert_eq!(run["okr_id"], Value::String(id.clone()));
    assert_eq!(run["status"], Value::String("running".into()));
    let response = call("GET", &runs, "", &read());
    let Value::Array(list) = decode(&response) else {
        panic!()
    };
    assert_eq!(list.len(), 1);
    assert_eq!(
        call("GET", &runs, "", &who("okr-other", "viewer", false)).status,
        404
    );
    assert_eq!(
        call("PUT", &path, r#"{"status":"completed"}"#, &editor()).status,
        200
    );
    let response = call(
        "GET",
        "/v1/okr?status=completed&limit=1&offset=0",
        "",
        &read(),
    );
    let Value::Array(list) = decode(&response) else {
        panic!()
    };
    assert_eq!(list.len(), 1);
    let response = call("GET", "/v1/okr?status=draft", "", &read());
    assert_eq!(decode(&response), Value::Array(vec![]));
    let response = call("GET", "/v1/okr", "", &who("okr-other", "viewer", false));
    assert_eq!(decode(&response), Value::Array(vec![]));
    assert_eq!(
        call("DELETE", &path, "", &who("okr-tenant", "editor", true)).status,
        403
    );
    assert_eq!(call("GET", &path, "", &read()).status, 200);
    assert_eq!(call("DELETE", &path, "", &editor()).status, 200);
    assert_eq!(call("GET", &path, "", &read()).status, 404);
    assert_eq!(c.query("SELECT (SELECT count(*) FROM okr_key_results WHERE okr_id=$1::uuid)::text,(SELECT count(*) FROM okr_runs WHERE okr_id=$1::uuid)::text",&[Some(id)]).unwrap().rows[0],vec![Some("0".into()),Some("0".into())]);
}
