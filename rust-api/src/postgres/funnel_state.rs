//! Global marketing snapshot inspection for platform administrators.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/proactive/conversions/funnel-state";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let input = match build_input(
        &user,
        "admin:access",
        &Object::from([
            ("tenant_id".into(), Value::Null),
            ("type".into(), Value::String("funnel_snapshot".into())),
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
        return failure(422, "invalid_snapshot_request");
    }
    let result = (|| {
        let config = services.database;
        let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let data = one(
            &mut connection,
            "SELECT CASE WHEN COALESCE(octet_length(funnel_brain_state::text),4)+COALESCE(octet_length(ad_brain_state::text),4)>1000000 THEN jsonb_build_object('too_large',true) ELSE jsonb_build_object('funnelBrain',funnel_brain_state,'adBrain',ad_brain_state,'snapshotAt',created_at) END FROM funnel_state_snapshots ORDER BY created_at DESC NULLS LAST,id DESC LIMIT 1",
            &[],
        )?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        if data
            .as_ref()
            .is_some_and(|row| row.get("too_large") == Some(&Value::Bool(true)))
        {
            return Ok(Value::Null);
        }
        Ok::<_, Error>(Value::Object(match data {
            Some(row) => Object::from([("snapshot".into(), Value::Object(row))]),
            None => Object::from([
                ("snapshot".into(), Value::Null),
                (
                    "message".into(),
                    Value::String("No snapshots available".into()),
                ),
            ]),
        }))
    })();
    match result {
        Ok(Value::Null) => failure(413, "snapshot_too_large"),
        Ok(data) if json::encode(&data).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &data))
        }
        Ok(_) => failure(413, "snapshot_too_large"),
        Err(_) => failure(503, "snapshot_unavailable"),
    }
}
