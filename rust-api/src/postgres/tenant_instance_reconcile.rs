//! Bounded restart reconciliation from immutable stored plans. No signup
//! password, Vault bundle, or Keycloak token is needed to resume cluster work.
use super::{
    Transaction,
    execution_claim::{Error, command, rows, text},
    tenant_instance_provisioning::{self, Observation, Request},
    tenant_signup_stored::Instance,
    usage,
};
use crate::{
    instance_scaling::Plan,
    json::{Object, Value},
    tenant_instance::Scope,
};

pub struct Candidate {
    pub tenant: String,
    pub user: String,
    pub operation: String,
    pub slug: String,
    pub tier: Plan,
}
pub struct Entry {
    pub tenant: String,
    pub result: Result<Observation, Error>,
}
pub struct Report {
    pub entries: Vec<Entry>,
    /// Pass this cursor to the next page. None means this scan is complete;
    /// a subsequent polling cycle starts again from the beginning.
    pub next: Option<String>,
}
/// `authorize(None)` must permit scanning the configured cluster. For each
/// candidate, authorize its complete scope and the supplied operator config.
/// Permission is checked again throughout provisioning. Changed config or
/// stored intent conflicts; reconciliation never substitutes a different plan.
pub fn page(
    database: &usage::Config,
    instance: Instance<'_>,
    after: Option<&str>,
    limit: u32,
    mut authorize: impl FnMut(Option<&Candidate>) -> bool,
) -> Result<Report, Error> {
    if !(1..=25).contains(&limit)
        || after.is_some_and(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    if !authorize(None) {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let size = (limit + 1).to_string();
    let stored = rows(
        &mut c,
        "SELECT jsonb_build_object('tenant',p.tenant_id,'intent',p.intent) FROM tenant_instance_plans p JOIN tenants t ON t.id=p.tenant_id WHERE p.cluster_key=$1 AND t.instance_cluster_key=$1 AND (t.instance_provisioning_status IN ('instance_pending','instance_failed') OR ($4::boolean AND t.instance_provisioning_status IN ('controller_ready','public_pending'))) AND ($2::text IS NULL OR p.tenant_id>$2) ORDER BY p.tenant_id LIMIT $3::integer",
        &[
            Some(instance.cluster),
            after,
            Some(&size),
            Some(if instance.probe.is_some() {
                "true"
            } else {
                "false"
            }),
        ],
    )?;
    if !authorize(None) {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle)?;
    drop(c);
    let more = stored.len() > limit as usize;
    let mut report = Report {
        entries: Vec::new(),
        next: None,
    };
    for row in stored.into_iter().take(limit as usize) {
        let tenant = text(&row, "tenant")?.ok_or(Error::Unavailable)?.to_owned();
        // Advance even malformed/conflicting plans, so one bad tenant cannot
        // prevent later tenants from being visited on subsequent pages.
        if more {
            report.next = Some(tenant.clone());
        }
        let result = (|| {
            let candidate = decode(&row, instance.config.domain)?;
            let mut allowed = || authorize(Some(&candidate));
            if !allowed() {
                return Err(Error::Forbidden);
            }
            tenant_instance_provisioning::run(
                database,
                instance.client,
                Request {
                    cluster: instance.cluster,
                    scope: Scope {
                        tenant: &candidate.tenant,
                        user: &candidate.user,
                        slug: &candidate.slug,
                    },
                    config: instance.config,
                    tier: candidate.tier,
                    operation: &candidate.operation,
                    gateway_controller: instance.gateway_controller,
                    secret_copies: instance.secret_copies,
                    service_account: instance.service_account,
                    probe: instance.probe,
                },
                &mut allowed,
            )
        })();
        if matches!(result, Err(Error::Forbidden)) {
            return Err(Error::Forbidden);
        }
        report.entries.push(Entry { tenant, result });
    }
    Ok(report)
}
fn object(v: &Value) -> Result<&Object, Error> {
    if let Value::Object(o) = v {
        Ok(o)
    } else {
        Err(Error::Conflict)
    }
}
fn child<'a>(o: &'a Object, key: &str) -> Result<&'a Object, Error> {
    object(o.get(key).ok_or(Error::Conflict)?)
}
fn array<'a>(o: &'a Object, key: &str) -> Result<&'a [Value], Error> {
    match o.get(key) {
        Some(Value::Array(v)) => Ok(v),
        _ => Err(Error::Conflict),
    }
}
fn string<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    text(o, key)?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)
}
fn decode(row: &Object, domain: &str) -> Result<Candidate, Error> {
    let tenant = string(row, "tenant")?;
    let plan = child(row, "intent")?;
    let resources = array(plan, "resources")?;
    if resources.len() != 4 {
        return Err(Error::Conflict);
    }
    let namespace = child(object(&resources[0])?, "body")?;
    let meta = child(namespace, "metadata")?;
    if string(child(meta, "labels")?, "codetether.run/tenant-id")? != tenant {
        return Err(Error::Conflict);
    }
    let annotations = child(meta, "annotations")?;
    let deployment = child(object(&resources[1])?, "body")?;
    let spec = child(deployment, "spec")?;
    let containers = array(child(child(spec, "template")?, "spec")?, "containers")?;
    let mut matching = containers
        .iter()
        .filter_map(|v| object(v).ok())
        .filter(|o| string(o, "name") == Ok("a2a-server"));
    let app = matching.next().ok_or(Error::Conflict)?;
    if matching.next().is_some() {
        return Err(Error::Conflict);
    }
    let r = child(app, "resources")?;
    let requests = child(r, "requests")?;
    let limits = child(r, "limits")?;
    let tier = [Plan::Free, Plan::Pro, Plan::Agency, Plan::Enterprise]
        .into_iter()
        .find(|p| {
            let (replicas, cr, cl, mr, ml) = p.resources();
            spec.get("replicas") == Some(&Value::from(replicas))
                && string(requests, "cpu") == Ok(cr)
                && string(limits, "cpu") == Ok(cl)
                && string(requests, "memory") == Ok(mr)
                && string(limits, "memory") == Ok(ml)
        })
        .ok_or(Error::Conflict)?;
    let route = child(object(&resources[3])?, "body")?;
    let route_spec = child(route, "spec")?;
    let hostname = match string(route, "kind")? {
        "HTTPRoute" => match array(route_spec, "hostnames")? {
            [Value::String(host)] => host.as_str(),
            _ => return Err(Error::Conflict),
        },
        "Ingress" => match array(route_spec, "rules")? {
            [rule] => string(object(rule)?, "host")?,
            _ => return Err(Error::Conflict),
        },
        _ => return Err(Error::Conflict),
    };
    let slug = hostname
        .strip_suffix(&format!(".{domain}"))
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)?;
    Ok(Candidate {
        tenant: tenant.into(),
        user: string(annotations, "codetether.run/user-id")?.into(),
        operation: string(annotations, "codetether.run/provisioning-id")?.into(),
        slug: slug.into(),
        tier,
    })
}

/// Authorize cluster scanning and each concrete plan with a live verified
/// principal. Background work uses tenants:write, never public signup authority.
pub fn authorized_page(
    services: super::loop_http::Services<'_>,
    identity: &impl crate::policy::access::IdentityVerifier,
    instance: Instance<'_>,
    after: Option<&str>,
    limit: u32,
) -> Result<Report, Error> {
    use crate::policy::{Rule, input::build_input};
    page(services.database, instance, after, limit, |candidate| {
        let Ok(user) = identity.verify() else {
            return false;
        };
        let mut resource = Object::from([
            (
                "type".into(),
                Value::String("tenant_instance_reconciliation".into()),
            ),
            ("cluster".into(), Value::String(instance.cluster.into())),
        ]);
        if let Some(candidate) = candidate {
            resource.insert("tenant_id".into(), Value::String(candidate.tenant.clone()));
            resource.insert("owner_id".into(), Value::String(candidate.user.clone()));
            resource.insert(
                "operation_id".into(),
                Value::String(candidate.operation.clone()),
            );
            resource.insert(
                "controller".into(),
                instance
                    .gateway_controller
                    .map(|s| Value::String(s.into()))
                    .unwrap_or(Value::Null),
            );
            let Ok(resources) = crate::tenant_instance::api::prepare(
                Scope {
                    tenant: &candidate.tenant,
                    user: &candidate.user,
                    slug: &candidate.slug,
                },
                instance.config,
                candidate.tier,
                &candidate.operation,
            ) else {
                return false;
            };
            if let Some(account) = instance.service_account {
                let Ok(account) = crate::tenant_instance::api::prepare_service_account(
                    Scope {
                        tenant: &candidate.tenant,
                        user: &candidate.user,
                        slug: &candidate.slug,
                    },
                    account,
                    &candidate.operation,
                ) else {
                    return false;
                };
                resource.insert("service_account".into(), account.intent().clone());
            }
            if let Some(proxy) = instance.probe {
                resource.insert(
                    "readiness_probe".into(),
                    Value::Object(Object::from([
                        ("gateway".into(), Value::String(proxy.address().to_string())),
                        (
                            "url".into(),
                            Value::String(format!(
                                "https://{}.{}/health/ready",
                                candidate.slug, instance.config.domain
                            )),
                        ),
                    ])),
                );
            }
            let Ok(copies) = crate::tenant_instance::secret::prepare_copies(
                instance.secret_copies,
                Scope {
                    tenant: &candidate.tenant,
                    user: &candidate.user,
                    slug: &candidate.slug,
                },
                &candidate.operation,
            ) else {
                return false;
            };
            if !copies.is_empty() {
                resource.insert(
                    "secret_copies".into(),
                    Value::Array(copies.iter().map(|p| p.intent()).collect()),
                );
            }
            resource.insert(
                "resources".into(),
                Value::Array(resources.iter().map(|r| r.intent().clone()).collect()),
            );
        }
        let Ok(input) = build_input(&user, "tenants:write", &resource, services.roles) else {
            return false;
        };
        services.opa.evaluate(Rule::Access, &input).unwrap_or(false)
    })
}
