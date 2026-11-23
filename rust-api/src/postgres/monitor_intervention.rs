//! Record a human monitoring intervention and its log entry in one transaction.
//! This retains the legacy recording contract; it does not execute agent input.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    monitor_http::authorize,
    usage::Config,
};
use crate::{
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/monitor/intervene";
pub fn record(
    config: &Config,
    tenant: &str,
    agent: &str,
    message: &str,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    if [(tenant, 1024), (agent, 512)]
        .iter()
        .any(|(v, max)| v.is_empty() || v.len() > *max || v.chars().any(char::is_control))
        || message.len() > 64000
        || message.contains('\0')
    {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.batch("SET LOCAL statement_timeout='15s'")
        .map_err(|_| Error::Unavailable)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',id,'type','monitor') FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&owner)?;
    let registered = one(
        &mut conn,
        "SELECT jsonb_build_object('name',name) FROM monitor_agents WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(tenant), Some(agent)],
    )?;
    let name = match registered.as_ref().and_then(|a| a.get("name")) {
        Some(Value::String(name)) if name.len() <= 255 => name.as_str(),
        None => "Unknown",
        _ => return Err(Error::Unavailable),
    };
    let content = format!("Intervention to {name}: {message}");
    let id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let log_id = format!("intervention-{id}");
    let stamp = now.isoformat();
    let metadata = json::encode(&Value::Object(Object::from([
        ("intervention".into(), Value::Bool(true)),
        ("target_agent".into(), Value::String(agent.into())),
    ])));
    one(&mut conn,"WITH inserted AS (INSERT INTO monitor_interventions(tenant_id,id,agent_id,message,timestamp) VALUES ($1,$2,$3,$4,$5::timestamptz) RETURNING agent_id,message,timestamp) SELECT to_jsonb(inserted) FROM inserted",&[Some(tenant),Some(&id),Some(agent),Some(message),Some(&stamp)])?.ok_or(Error::Unavailable)?;
    one(&mut conn,"WITH inserted AS (INSERT INTO monitor_messages(id,tenant_id,timestamp,type,agent_name,content,metadata) VALUES ($1,$2,$3::timestamptz,'human','Human Operator',$4,$5::jsonb) RETURNING id) SELECT jsonb_build_object('id',id) FROM inserted",&[Some(&log_id),Some(tenant),Some(&stamp),Some(&content),Some(&metadata)])?.ok_or(Error::Unavailable)?;
    authorize(&owner)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(Object::from([
        ("agent_id".into(), Value::String(agent.into())),
        ("message".into(), Value::String(message.into())),
        ("timestamp".into(), Value::String(stamp)),
    ])))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let result = (|| -> Result<Response, Error> {
        let scope = authorize(identity, &services, "monitor:write")?;
        if request.method != "POST" {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push(("Allow".into(), "POST".into()));
            return Ok(r);
        }
        if request.path() != PATH || request.target != PATH || request.body.len() > 131072 {
            return Err(Error::Invalid);
        }
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if body
            .keys()
            .any(|k| !matches!(k.as_str(), "agent_id" | "message" | "timestamp"))
        {
            return Err(Error::Invalid);
        }
        let field = |key| match body.get(key) {
            Some(Value::String(v)) => Ok(v.as_str()),
            _ => Err(Error::Invalid),
        };
        let agent = field("agent_id")?;
        let message = field("message")?;
        // The old API requires this field but records trusted server time.
        if field("timestamp")?.len() > 128 {
            return Err(Error::Invalid);
        }
        let saved = record(services.database, &scope.0, agent, message, now, |_| {
            if authorize(identity, &services, "monitor:write")? != scope {
                return Err(Error::Forbidden);
            }
            Ok(())
        })?;
        let Some(saved) = saved else {
            return Ok(failure(404, "tenant_not_found"));
        };
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("intervention".into(), Value::Object(saved)),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_monitor_intervention"),
        Err(Error::Forbidden) => failure(403, "monitor_forbidden"),
        Err(_) => failure(503, "monitor_intervention_unavailable"),
    }
}
