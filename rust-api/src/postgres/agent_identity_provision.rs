//! Administrative orchestration of the native workload identity plane.
use super::{
    admin_rbac::allowed,
    agent_identity_operation::{self as operation, Claim, Phase},
    execution_claim::{Error, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    agent_identity::{self, Request as ProvisionRequest},
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
};
use std::{collections::BTreeSet, io::Read, net::SocketAddr, time::Duration};
pub const PATH: &str = "/v1/admin/agent-identities";
pub struct Config {
    pub kubernetes: LocalClient,
    pub keycloak: LocalClient,
    pub forgejo: LocalClient,
    pub namespace: String,
    pub trust_domain: String,
    pub realm: String,
    pub catalog: Value,
}
impl Config {
    pub fn from_environment() -> Result<Self, Error> {
        fn value(name: &str) -> Result<String, Error> {
            std::env::var(name)
                .ok()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Unavailable)
        }
        fn client(prefix: &str, token_scheme: bool) -> Result<LocalClient, Error> {
            let addr = value(&format!("{prefix}_ADDR"))?
                .parse::<SocketAddr>()
                .map_err(|_| Error::Unavailable)?;
            let client =
                LocalClient::new(addr, Duration::from_secs(5)).map_err(|_| Error::Unavailable)?;
            let token = value(&format!("{prefix}_TOKEN"))?;
            if token_scheme {
                client.with_token(&token)
            } else {
                client.with_bearer(&token)
            }
            .map_err(|_| Error::Unavailable)
        }
        let path = value("CODETETHER_POLICY_DATA_FILE")?;
        if !std::path::Path::new(&path).is_absolute() {
            return Err(Error::Unavailable);
        }
        let mut source = String::new();
        std::fs::File::open(path)
            .map_err(|_| Error::Unavailable)?
            .take(1024 * 1024 + 1)
            .read_to_string(&mut source)
            .map_err(|_| Error::Unavailable)?;
        if source.len() > 1024 * 1024 {
            return Err(Error::Unavailable);
        }
        let catalog = json::parse(&source).map_err(|_| Error::Unavailable)?;
        Ok(Self {
            kubernetes: client("CODETETHER_IDENTITY_KUBE_GATEWAY", false)?,
            keycloak: client("CODETETHER_IDENTITY_KEYCLOAK_GATEWAY", false)?,
            forgejo: client("CODETETHER_IDENTITY_FORGEJO_GATEWAY", true)?,
            namespace: std::env::var("AGENT_IDENTITY_NAMESPACE")
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| std::env::var("KUBERNETES_NAMESPACE").ok())
                .unwrap_or_else(|| "a2a-server".into()),
            trust_domain: value("SPIFFE_TRUST_DOMAIN")?,
            realm: value("KEYCLOAK_AGENT_REALM")?,
            catalog,
        })
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: &Config,
) -> Response {
    if request.method != "POST" {
        if allowed(identity, &services).is_err() {
            return failure(403, "identity_provisioning_forbidden");
        }
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let mut admitted = None;
    let result = (|| -> Result<Value, Error> {
        let actor = allowed(identity, &services)?;
        if request.path() != PATH || request.target.contains('?') {
            return Err(Error::Invalid);
        }
        let r =
            ProvisionRequest::parse(&request.body, &config.catalog).map_err(|_| Error::Invalid)?;
        if r.realm_name != config.realm {
            return Err(Error::Invalid);
        }
        let w = r
            .workload(&config.namespace, &config.trust_domain)
            .map_err(|_| Error::Invalid)?;
        let actor = text(&actor, "user_id")?.ok_or(Error::Forbidden)?;
        let intent = Value::Object(Object::from([
            (
                "request".into(),
                json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                    .map_err(|_| Error::Invalid)?,
            ),
            ("policy".into(), config.catalog.clone()),
            ("namespace".into(), Value::String(w.namespace.clone())),
            ("spiffe_id".into(), Value::String(w.spiffe_id.clone())),
            (
                "gateways".into(),
                Value::Array(
                    [&config.kubernetes, &config.keycloak, &config.forgejo]
                        .iter()
                        .map(|c| Value::String(c.address().to_string()))
                        .collect(),
                ),
            ),
        ]));
        match operation::begin(
            services.database,
            actor,
            &r.provisioning_id,
            &w.spiffe_id,
            &intent,
        )? {
            Claim::Cached(v) => return Ok(v),
            Claim::Published(Value::Object(state)) => {
                let receipt = state.get("keycloak").ok_or(Error::Unavailable)?;
                if state.get("publishing") != Some(receipt) {
                    return Err(Error::Conflict);
                }
                let Value::Object(fields) = receipt else {
                    return Err(Error::Unavailable);
                };
                let subject = text(fields, "keycloak_subject")?.ok_or(Error::Unavailable)?;
                if r.receipt(&w, subject, &config.catalog)
                    .map_err(|_| Error::Invalid)?
                    != *receipt
                {
                    return Err(Error::Conflict);
                }
                let Some(Value::Object(published)) = state.get("published") else {
                    return Err(Error::Unavailable);
                };
                let Some(Value::Number(number)) = published.get("id") else {
                    return Err(Error::Unavailable);
                };
                let id = number
                    .as_str()
                    .parse::<u64>()
                    .map_err(|_| Error::Unavailable)?;
                if id == 0 || id > i64::MAX as u64 {
                    return Err(Error::Unavailable);
                }
                let value = response(&r, &w, subject, receipt, id)?;
                allowed(identity, &services)?;
                operation::finish(services.database, &r.provisioning_id, &value)?;
                return Ok(value);
            }
            Claim::Published(_) => return Err(Error::Unavailable),
            Claim::New => admitted = Some(r.provisioning_id.clone()),
        }
        let uid = agent_identity::kubernetes::ensure(&config.kubernetes, &w, &r, || {
            allowed(identity, &services)
                .map(|_| ())
                .map_err(|_| agent_identity::kubernetes::Error::Forbidden)
        })
        .map_err(|_| Error::OutcomeUnknown)?;
        let artifact = |key: &str, value: Value| Value::Object(Object::from([(key.into(), value)]));
        operation::checkpoint(
            services.database,
            &r.provisioning_id,
            Phase::Admitted,
            Phase::Workload,
            &artifact("uid", Value::String(uid)),
        )?;
        let mut check = || {
            allowed(identity, &services)
                .map(|_| ())
                .map_err(|_| agent_identity::keycloak_client::Error::Forbidden)
        };
        let subject = agent_identity::keycloak_account::ensure(
            &config.keycloak,
            &r.realm_name,
            &config.realm,
            &w,
            &r.display_name,
            &mut check,
        )
        .map_err(|_| Error::OutcomeUnknown)?;
        let Value::Object(catalog) = &config.catalog else {
            return Err(Error::Invalid);
        };
        let Some(Value::Object(roles)) = catalog.get("roles") else {
            return Err(Error::Invalid);
        };
        let managed: BTreeSet<_> = roles.keys().cloned().collect();
        let desired = r.realm_roles.iter().cloned().collect();
        let mut role_check = || {
            allowed(identity, &services)
                .map(|_| ())
                .map_err(|_| crate::keycloak_admin::Error::Forbidden)
        };
        let Value::Object(sync) = crate::keycloak_admin::ensure_roles(
            &config.keycloak,
            &r.realm_name,
            &managed,
            &mut role_check,
        )
        .map_err(|_| Error::OutcomeUnknown)?
        else {
            return Err(Error::OutcomeUnknown);
        };
        if !matches!(sync.get("failed"),Some(Value::Object(f)) if f.is_empty()) {
            return Err(Error::OutcomeUnknown);
        }
        crate::keycloak_role_assignment::assign(
            &config.keycloak,
            &r.realm_name,
            &subject,
            &managed,
            &desired,
            &mut role_check,
        )
        .map_err(|_| Error::OutcomeUnknown)?;
        agent_identity::keycloak_groups::ensure(
            &config.keycloak,
            &r.realm_name,
            &subject,
            &r.groups,
            &mut check,
        )
        .map_err(|_| Error::OutcomeUnknown)?;
        let receipt = r
            .receipt(&w, &subject, &config.catalog)
            .map_err(|_| Error::Invalid)?;
        operation::checkpoint(
            services.database,
            &r.provisioning_id,
            Phase::Workload,
            Phase::Keycloak,
            &receipt,
        )?;
        allowed(identity, &services)?;
        let binding = super::agent_identity_binding::save(services.database, &receipt)?;
        operation::checkpoint(
            services.database,
            &r.provisioning_id,
            Phase::Keycloak,
            Phase::Bound,
            &Value::Object(binding),
        )?;
        allowed(identity, &services)?;
        operation::checkpoint(
            services.database,
            &r.provisioning_id,
            Phase::Bound,
            Phase::Publishing,
            &receipt,
        )?;
        let id = agent_identity::forgejo::publish(&config.forgejo, &receipt, || {
            allowed(identity, &services)
                .map(|_| ())
                .map_err(|_| agent_identity::forgejo::Error::Forbidden)
        })
        .map_err(|_| Error::OutcomeUnknown)?;
        operation::checkpoint(
            services.database,
            &r.provisioning_id,
            Phase::Publishing,
            Phase::Published,
            &artifact("id", Value::from(id)),
        )?;
        let value = response(&r, &w, &subject, &receipt, id)?;
        allowed(identity, &services)?;
        operation::finish(services.database, &r.provisioning_id, &value)?;
        Ok(value)
    })();
    if result.is_err()
        && let Some(id) = admitted
    {
        let _ = operation::mark_unknown(services.database, &id);
    }
    match result {
        Ok(v) => no_store(Response::json(201, &v)),
        Err(e) => failure(
            match e {
                Error::Invalid => 422,
                Error::Forbidden => 403,
                Error::Conflict => 409,
                _ => 503,
            },
            "identity_provisioning_failed",
        ),
    }
}
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if allowed(identity, &services).is_err() {
        return failure(403, "identity_provisioning_forbidden");
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    match Config::from_environment() {
        Ok(c) => handle(request, identity, services, &c),
        Err(_) => failure(503, "identity_provisioning_not_configured"),
    }
}

fn response(
    r: &ProvisionRequest,
    w: &agent_identity::Workload,
    subject: &str,
    receipt: &Value,
    id: u64,
) -> Result<Value, Error> {
    let Value::Object(receipt) = receipt else {
        return Err(Error::Invalid);
    };
    Ok(Value::Object(Object::from([
        (
            "provisioning_id".into(),
            Value::String(r.provisioning_id.clone()),
        ),
        ("persona_id".into(), Value::String(r.persona_id.clone())),
        ("namespace".into(), Value::String(w.namespace.clone())),
        (
            "service_account".into(),
            Value::String(w.service_account.clone()),
        ),
        ("spiffe_id".into(), Value::String(w.spiffe_id.clone())),
        ("keycloak_subject".into(), Value::String(subject.into())),
        (
            "realm_roles".into(),
            Value::Array(r.realm_roles.iter().cloned().map(Value::String).collect()),
        ),
        (
            "groups".into(),
            Value::Array(r.groups.iter().cloned().map(Value::String).collect()),
        ),
        (
            "policy_revision".into(),
            receipt
                .get("opa_policy_revision")
                .cloned()
                .ok_or(Error::Invalid)?,
        ),
        (
            "provenance_id".into(),
            receipt
                .get("provenance_id")
                .cloned()
                .ok_or(Error::Invalid)?,
        ),
        ("forgejo_identity_id".into(), Value::from(id)),
    ])))
}
