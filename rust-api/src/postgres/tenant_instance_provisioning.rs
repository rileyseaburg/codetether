//! Ordered instance creation with immutable whole-plan admission. No rollback
//! deletions or unbounded polling; callers can resume using the same request.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    tenant_instance_resources, usage,
};
use crate::{
    http::client::LocalClient,
    instance_scaling::Plan,
    json::{self, Object, Value},
    tenant_instance::{
        self,
        api::{self, Receipt, readiness::State},
    },
};

pub struct Request<'a> {
    pub probe: Option<&'a crate::http::client::proxy::ProbeProxy>,
    pub cluster: &'a str,
    pub scope: tenant_instance::Scope<'a>,
    pub config: tenant_instance::Config<'a>,
    pub tier: Plan,
    pub operation: &'a str,
    /// Required for Gateway routing and absent for Ingress routing.
    pub gateway_controller: Option<&'a str>,
    pub service_account: Option<&'a api::ServiceAccount>,
    pub secret_copies: &'a [crate::tenant_instance::secret::Copy],
}
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub namespace: String,
    pub hostname: String,
    pub resources: Vec<Receipt>,
    pub secrets: Vec<Receipt>,
    pub service_account: Option<Receipt>,
    pub rollout: State,
    pub public_ready: Option<bool>,
    /// None for Ingress, whose reachability must be established separately.
    pub route_acceptance: Option<State>,
}
impl Observation {
    pub fn status(&self) -> &'static str {
        if self.rollout == State::Failed || self.route_acceptance == Some(State::Failed) {
            "instance_failed"
        } else if self.rollout == State::Ready && self.public_ready == Some(true) {
            "completed"
        } else if self.public_ready == Some(false) {
            "public_pending"
        } else if self.rollout == State::Ready && self.route_acceptance == Some(State::Ready) {
            "controller_ready"
        } else {
            "instance_pending"
        }
    }
}
/// Authorize the complete request (including supplied pod spec and cluster).
/// Namespace precedes Deployment, Service and route. Referenced secrets,
/// service accounts, Gateway/TLS and other infrastructure must be supplied by
/// the operator. Missing prerequisites leave rollout pending rather than ready.
pub fn run(
    database: &usage::Config,
    client: &LocalClient,
    request: Request<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Observation, Error> {
    let Request {
        probe,
        cluster,
        scope,
        config,
        tier,
        operation,
        gateway_controller,
        secret_copies,
        service_account,
    } = request;
    if cluster.is_empty()
        || cluster.len() > 255
        || cluster.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid);
    }
    match (&config.routing, gateway_controller) {
        (tenant_instance::Routing::Gateway { .. }, Some(controller))
            if !controller.is_empty()
                && controller.len() <= 253
                && !controller
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace()) => {}
        (tenant_instance::Routing::Ingress { .. }, None) => {}
        _ => return Err(Error::Invalid),
    }
    let tenant = scope.tenant;
    let namespace = format!("tenant-{tenant}");
    let hostname = format!("{}.{}", scope.slug, config.domain);
    let external_url = format!("https://{hostname}");
    let internal_url = format!("http://a2a-{tenant}-svc.{namespace}:{}", config.port);
    let copies = crate::tenant_instance::secret::prepare_copies(secret_copies, scope, operation)
        .map_err(tenant_instance_resources::remote)?;
    let account = service_account
        .map(|account| {
            if config.pod.get("serviceAccountName") != Some(&Value::String(account.name.clone())) {
                return Err(api::Error::Invalid);
            }
            api::prepare_service_account(scope, account, operation)
        })
        .transpose()
        .map_err(tenant_instance_resources::remote)?;
    let resources =
        api::prepare(scope, config, tier, operation).map_err(tenant_instance_resources::remote)?;
    let mut plan = Object::new();
    plan.insert(
        "gateway_controller".into(),
        gateway_controller
            .map(|s| Value::String(s.into()))
            .unwrap_or(Value::Null),
    );
    plan.insert(
        "resources".into(),
        Value::Array(
            resources
                .iter()
                .map(|r| {
                    Value::Object(Object::from_iter([
                        ("path".into(), Value::String(r.path().into())),
                        ("body".into(), r.intent().clone()),
                    ]))
                })
                .collect(),
        ),
    );
    if !copies.is_empty() {
        plan.insert(
            "secret_copies".into(),
            Value::Array(copies.iter().map(|p| p.intent()).collect()),
        );
    }
    if let Some(account) = &account {
        plan.insert("service_account".into(), account.intent().clone());
    }
    let intent = json::encode(&Value::Object(plan));
    let key = json::encode(&Value::Array(vec![
        Value::String(cluster.into()),
        Value::String(tenant.into()),
    ]));
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    c.query(
        "SELECT pg_advisory_lock(hashtextextended($1,133))",
        &[Some(&key)],
    )
    .map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR SHARE",
        &[Some(tenant)],
    )?
    .ok_or(Error::Conflict)?;
    one(
        &mut c,
        "WITH added AS (INSERT INTO tenant_instance_plans(cluster_key,tenant_id,intent) VALUES($1,$2,$3::jsonb) ON CONFLICT DO NOTHING RETURNING tenant_id) SELECT to_jsonb(added) FROM added",
        &[Some(cluster), Some(tenant), Some(&intent)],
    )?;
    one(&mut c,"SELECT jsonb_build_object('tenant_id',tenant_id) FROM tenant_instance_plans WHERE cluster_key=$1 AND tenant_id=$2 AND intent=$3::jsonb FOR UPDATE",&[Some(cluster),Some(tenant),Some(&intent)])?.ok_or(Error::Conflict)?;
    // Bind endpoints atomically with the complete plan before cluster writes.
    // An existing binding may only be refreshed by the exact same target.
    one(&mut c,"WITH changed AS (UPDATE tenants SET instance_cluster_key=$2,k8s_namespace=$3,k8s_external_url=$4,k8s_internal_url=$5,instance_provisioning_status='instance_pending',instance_observed_at=NULL,updated_at=clock_timestamp() WHERE id=$1 AND instance_provisioning_status IS DISTINCT FROM 'deleted' AND ((instance_cluster_key IS NULL AND k8s_namespace IS NULL AND k8s_external_url IS NULL AND k8s_internal_url IS NULL) OR (instance_cluster_key=$2 AND k8s_namespace=$3 AND k8s_external_url=$4 AND k8s_internal_url=$5)) RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(tenant),Some(cluster),Some(&namespace),Some(&external_url),Some(&internal_url)])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut receipts = Vec::with_capacity(resources.len());
    let mut account_receipt = None;
    let mut secret_receipts = Vec::with_capacity(copies.len());
    for (index, resource) in resources.iter().enumerate() {
        receipts.push(tenant_instance_resources::ensure(
            database,
            client,
            cluster,
            tenant,
            resource,
            &mut authorize,
        )?);
        if index == 0 {
            if let Some(account) = &account {
                account_receipt = Some(tenant_instance_resources::ensure(
                    database,
                    client,
                    cluster,
                    tenant,
                    account,
                    &mut authorize,
                )?);
            }
            for copy in &copies {
                secret_receipts.push(tenant_instance_resources::ensure_secret(
                    database,
                    client,
                    cluster,
                    tenant,
                    copy,
                    &mut authorize,
                )?);
            }
        }
    }
    let rollout = resources[1]
        .rollout(client, &mut authorize)
        .map_err(tenant_instance_resources::remote)?
        .ok_or(Error::OutcomeUnknown)?;
    if rollout.receipt.uid != receipts[1].uid {
        return Err(Error::Conflict);
    }
    let route_acceptance = if let Some(controller) = gateway_controller {
        let observation = resources[3]
            .route_acceptance(client, controller, &mut authorize)
            .map_err(tenant_instance_resources::remote)?
            .ok_or(Error::OutcomeUnknown)?;
        if observation.receipt.uid != receipts[3].uid {
            return Err(Error::Conflict);
        }
        Some(observation.state)
    } else {
        None
    };
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let public_ready = if rollout.state == State::Ready
        && route_acceptance != Some(State::Pending)
        && route_acceptance != Some(State::Failed)
    {
        probe.map(|proxy| {
            proxy.readiness(&hostname).is_ok_and(|response| {
                response.status == 200 && public_identity(&response.body, tenant)
            })
        })
    } else {
        None
    };
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let observation = Observation {
        public_ready,
        namespace,
        hostname,
        resources: receipts,
        secrets: secret_receipts,
        service_account: account_receipt,
        rollout: rollout.state,
        route_acceptance,
    };
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"WITH changed AS (UPDATE tenants SET instance_provisioning_status=$6,instance_observed_at=clock_timestamp(),updated_at=clock_timestamp() WHERE id=$1 AND instance_cluster_key=$2 AND k8s_namespace=$3 AND k8s_external_url=$4 AND k8s_internal_url=$5 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(tenant),Some(cluster),Some(&observation.namespace),Some(&external_url),Some(&internal_url),Some(observation.status())])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(observation)
}

// An unrelated 200 page or another tenant's healthy endpoint is not readiness.
fn public_identity(body: &[u8], tenant: &str) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let Ok(Value::Object(value)) = json::parse(text) else {
        return false;
    };
    value.get("status") == Some(&Value::String("ready".into()))
        && value.get("tenant_id") == Some(&Value::String(tenant.into()))
}
#[cfg(test)]
mod probe_tests {
    use super::*;
    #[test]
    fn requires_explicit_readiness_for_the_expected_tenant() {
        assert!(public_identity(
            br#"{"status":"ready","tenant_id":"mine"}"#,
            "mine"
        ));
        for body in [
            br#"{"status":"ready","tenant_id":"other"}"#.as_slice(),
            br#"{"status":"not_ready","tenant_id":"mine"}"#.as_slice(),
            br#"{"status":"ready"}"#.as_slice(),
            b"<html>OK</html>".as_slice(),
        ] {
            assert!(!public_identity(body, "mine"));
        }
    }
}
