//! Durable administrative scaling. Uncertain operations require reconciliation.
use super::{
    Transaction,
    admin_directory::authorize,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    instance_scaling::{self, Action, Plan},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
};
pub struct Control {
    namespace: String,
    verb: String,
    tier: Option<String>,
    action: Option<Action>,
}
pub fn matches(path: &str) -> bool {
    path.strip_prefix("/v1/admin/instances/")
        .is_some_and(|tail| {
            if let Some((_, action)) = tail.split_once('/') {
                matches!(action, "scale" | "suspend" | "resume")
            } else {
                !tail.is_empty()
            }
        })
}
impl Control {
    fn parse(request: &Request) -> Result<Self, Error> {
        if !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let (namespace, verb) = request
            .path()
            .strip_prefix("/v1/admin/instances/")
            .map(|s| s.split_once('/').unwrap_or((s, "delete")))
            .ok_or(Error::Invalid)?;
        if namespace.is_empty()
            || namespace.len() > 63
            || !namespace
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || namespace.starts_with('-')
            || namespace.ends_with('-')
        {
            return Err(Error::Invalid);
        }
        let tier = match request.target.split_once('?') {
            None => None,
            Some((_, q)) => Some(
                q.strip_prefix("tier=")
                    .filter(|_| matches!(verb, "scale" | "resume"))
                    .ok_or(Error::Invalid)?
                    .to_string(),
            ),
        };
        let tier = match verb {
            "suspend" | "delete" => None,
            "resume" => Some(tier.unwrap_or_else(|| "free".into())),
            "scale" => Some(tier.ok_or(Error::Invalid)?),
            _ => return Err(Error::Invalid),
        };
        let action = if verb == "delete" {
            None
        } else {
            Some(match tier.as_deref() {
                None => Action::Suspend,
                Some("free") => Action::Scale(Plan::Free),
                Some("pro") => Action::Scale(Plan::Pro),
                Some("agency") => Action::Scale(Plan::Agency),
                Some("enterprise") => Action::Scale(Plan::Enterprise),
                _ => return Err(Error::Invalid),
            })
        };
        Ok(Self {
            namespace: namespace.into(),
            verb: verb.into(),
            tier,
            action,
        })
    }
    fn value(&self) -> Value {
        Value::Object(Object::from([
            ("action".into(), Value::String(self.verb.clone())),
            (
                "tier".into(),
                self.tier.clone().map(Value::String).unwrap_or(Value::Null),
            ),
        ]))
    }
    fn result(&self) -> Value {
        let message = match self.verb.as_str() {
            "delete" => "Instance deletion accepted".into(),
            "suspend" => "Instance suspended".into(),
            "resume" => format!(
                "Instance resumed at {} tier",
                self.tier.as_deref().unwrap_or("free")
            ),
            _ => format!(
                "Instance scaled to {}",
                self.tier.as_deref().unwrap_or("free")
            ),
        };
        Value::Object(Object::from([
            ("success".into(), Value::Bool(true)),
            ("message".into(), Value::String(message)),
        ]))
    }
}
enum Claim {
    Cached(Value),
    New(String),
}
fn claim(
    services: &Services<'_>,
    actor: &str,
    id: &str,
    control: &Control,
) -> Result<Claim, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // Serializes lookup and admission for a namespace, including retries.
    c.query(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[Some(&format!("admin-instance:{}", control.namespace))],
    )
    .map_err(|_| Error::Unavailable)?;
    let request = control.value();
    if let Some(row) = one(
        &mut c,
        "SELECT to_jsonb(o) FROM admin_instance_operations o WHERE id=$1",
        &[Some(id)],
    )? {
        if text(&row, "actor_id")? != Some(actor)
            || text(&row, "namespace")? != Some(&control.namespace)
            || row.get("request") != Some(&request)
        {
            return Err(Error::Conflict);
        }
        if text(&row, "status")? != Some("completed") {
            return Err(Error::Conflict);
        }
        let result = row.get("result").cloned().ok_or(Error::Unavailable)?;
        command(&mut c, "COMMIT", Transaction::Idle)?;
        return Ok(Claim::Cached(result));
    }
    let owners = super::execution_claim::rows(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE k8s_namespace=$1 FOR UPDATE",
        &[Some(&control.namespace)],
    )?;
    if owners.len() != 1 {
        return Err(Error::Conflict);
    }
    let tenant = text(&owners[0], "id")?
        .ok_or(Error::Unavailable)?
        .to_string();
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM admin_instance_operations WHERE namespace=$1 AND status IN ('running','unknown')",&[Some(&control.namespace)])?.is_some(){return Err(Error::Conflict);}
    c.query("INSERT INTO admin_instance_operations(id,actor_id,tenant_id,namespace,request,status) VALUES($1,$2,$3,$4,$5::jsonb,'running')",&[Some(id),Some(actor),Some(&tenant),Some(&control.namespace),Some(&json::encode(&request))]).map_err(|_|Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle)?;
    Ok(Claim::New(tenant))
}
pub fn run(
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: &LocalClient,
    id: &str,
    control: &Control,
) -> Result<Value, Error> {
    authorize(identity, &services)?;
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let actor = text(&user, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let tenant = match claim(&services, actor, id, control)? {
        Claim::Cached(v) => return Ok(v),
        Claim::New(t) => t,
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        // Hold tenant ownership steady while conditionally patching deployments.
        let owner=one(&mut c,"SELECT jsonb_build_object('namespace',k8s_namespace) FROM tenants WHERE id=$1 FOR UPDATE",&[Some(&tenant)])?.ok_or(Error::Conflict)?;
        if text(&owner, "namespace")? != Some(&control.namespace) {
            return Err(Error::Conflict);
        }
        if let Some(action) = control.action {
            instance_scaling::apply_checked(client, &control.namespace, action, || {
                authorize(identity, &services).map_err(|_| instance_scaling::Error::Unavailable)
            })
            .map_err(|_| Error::OutcomeUnknown)?;
        } else {
            super::admin_instance_delete::execute(
                identity,
                &services,
                client,
                id,
                &control.namespace,
            )?;
            let cleared=c.query("UPDATE tenants SET k8s_namespace=NULL,k8s_external_url=NULL,k8s_internal_url=NULL,instance_cluster_key=NULL,instance_provisioning_status='deleted',instance_observed_at=clock_timestamp() WHERE id=$1 AND k8s_namespace=$2",&[Some(&tenant),Some(&control.namespace)]).map_err(|_|Error::OutcomeUnknown)?;
            if cleared.command != "UPDATE 1" {
                return Err(Error::OutcomeUnknown);
            }
        }
        let value = control.result();
        c.query("UPDATE admin_instance_operations SET status='completed',result=$2::jsonb,updated_at=NOW() WHERE id=$1 AND status='running'",&[Some(id),Some(&json::encode(&value))]).map_err(|_|Error::OutcomeUnknown)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(value)
    })();
    if result.is_err()
        && let Ok(mut c) = services.database.connect()
    {
        let _=c.query("UPDATE admin_instance_operations SET status='unknown',updated_at=NOW() WHERE id=$1 AND status='running'",&[Some(id)]);
    }
    result
}
pub(super) fn operation_id(request: &Request) -> Result<String, Error> {
    let mut keys = request.header_values("idempotency-key");
    let key = match keys.next() {
        Some(v) => std::str::from_utf8(v)
            .map_err(|_| Error::Invalid)?
            .to_string(),
        None => crate::ids::Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated(),
    };
    if keys.next().is_some()
        || key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    Ok(key)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: &LocalClient,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return failed(e);
    }
    let method = if request
        .path()
        .strip_prefix("/v1/admin/instances/")
        .is_some_and(|p| !p.contains('/'))
    {
        "DELETE"
    } else {
        "POST"
    };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    let control = match Control::parse(request) {
        Ok(c) => c,
        Err(e) => return failed(e),
    };
    let id = match operation_id(request) {
        Ok(id) => id,
        Err(e) => return failed(e),
    };
    let mut response = match run(identity, services, client, &id, &control) {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(e) => failed(e),
    };
    response
        .headers
        .push(("X-CodeTether-Operation-Id".into(), id));
    response
}
fn failed(e: Error) -> Response {
    failure(
        match e {
            Error::Invalid => 422,
            Error::Forbidden => 403,
            Error::Conflict => 409,
            _ => 503,
        },
        "admin_instance_operation_failed",
    )
}
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return failed(e);
    }
    match super::admin_health::Config::from_environment() {
        Ok(c) => match c.kubernetes {
            Some(client) => handle(request, identity, services, &client),
            None => failed(Error::Unavailable),
        },
        Err(e) => failed(e),
    }
}
