//! Tenant-scoped database summary; process health is not inferred from rows.
use super::{
    Transaction,
    execution_claim::{Error, command, rows},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/proactive/status";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    workers: &super::loop_runtime::Services,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    let input = match build_input(
        &user,
        "proactive:read",
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("proactive_status".into())),
        ]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_status_request");
    }
    let result = (|| {
        let config = services.database;
        let mut connection = config.connect()
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let mut data = rows(
            &mut connection,
            include_str!("../../sql/proactive_counts.sql"),
            &[Some(tenant)],
        )?;
        let tracked = Value::Array(workers.tracked_workspaces().into_iter().map(Value::String).collect());
        let owned = rows(&mut connection,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE tenant_id=$1 AND id IN (SELECT jsonb_array_elements_text($2::jsonb))",&[Some(tenant),Some(&crate::json::encode(&tracked))])?;
        let workspaces = owned.iter().filter_map(|r| match r.get("id") {Some(Value::String(id))=>Some(id.clone()),_=>None}).collect::<Vec<_>>();
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        if data.len() != 1 {
            return Err(Error::Unavailable);
        }
        let mut result = workers.proactive_health(tenant, &workspaces);
        result.insert("counts".into(),Value::Object(data.remove(0)));
        Ok::<_, Error>(Value::Object(result))
    })();
    match result {
        Ok(data) => no_store(Response::json(200, &data)),
        Err(_) => failure(503, "proactive_status_unavailable"),
    }
}
