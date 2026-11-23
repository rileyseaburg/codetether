//! Per-resource durable Kubernetes admission and reconciliation. Every writer
//! must use the same stable cluster key and database for the target cluster.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage,
};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
    tenant_instance::api::{self, Prepared, Receipt},
};
pub(super) fn remote(error: api::Error) -> Error {
    match error {
        api::Error::Invalid => Error::Invalid,
        api::Error::Forbidden => Error::Forbidden,
        api::Error::Conflict => Error::Conflict,
        api::Error::Unavailable => Error::Unavailable,
        api::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
// Kept private so callers cannot supply an arbitrary implementation that
// mislabels credentials as a persistable intent or redirects a resource path.
enum Resource<'a> {
    Manifest(&'a Prepared),
    Secret(&'a crate::tenant_instance::secret::Plan),
}
impl Resource<'_> {
    fn intent(&self) -> Value {
        match self {
            Self::Manifest(r) => r.intent().clone(),
            Self::Secret(r) => r.intent(),
        }
    }
    fn metadata_key(&self) -> &'static str {
        match self {
            Self::Manifest(_) => "metadata",
            Self::Secret(_) => "target",
        }
    }
    fn path(&self) -> &str {
        match self {
            Self::Manifest(r) => r.path(),
            Self::Secret(r) => r.path(),
        }
    }
    fn create(
        &self,
        client: &LocalClient,
        authorize: &mut impl FnMut() -> bool,
    ) -> Result<Receipt, api::Error> {
        match self {
            Self::Manifest(r) => r.create(client, authorize),
            Self::Secret(r) => r.create(client, authorize),
        }
    }
    fn inspect(
        &self,
        client: &LocalClient,
        authorize: &mut impl FnMut() -> bool,
    ) -> Result<Option<Receipt>, api::Error> {
        match self {
            Self::Manifest(r) => r.lookup(client, authorize),
            Self::Secret(r) => r.inspect(client, authorize),
        }
    }
}
/// Journal only source/target references for a secret copy. Credential data is
/// loaded inside the adapter after admission and is never written to PostgreSQL.
pub fn ensure_secret(
    database: &usage::Config,
    client: &LocalClient,
    cluster: &str,
    tenant: &str,
    plan: &crate::tenant_instance::secret::Plan,
    authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    ensure_inner(
        database,
        client,
        cluster,
        tenant,
        Resource::Secret(plan),
        authorize,
    )
}
/// The policy callback must authorize this tenant, cluster and complete intent.
/// New writes are admitted only after their reservation commits. Every replay
/// reads existing state; an absent resource after an uncertain write stays
/// uncertain. Confirmed UIDs cannot be silently replaced by a new object.
/// Namespace, secrets and service-account prerequisites remain caller-owned.
pub fn ensure(
    database: &usage::Config,
    client: &LocalClient,
    cluster: &str,
    tenant: &str,
    resource: &Prepared,
    authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    ensure_inner(
        database,
        client,
        cluster,
        tenant,
        Resource::Manifest(resource),
        authorize,
    )
}
fn ensure_inner(
    database: &usage::Config,
    client: &LocalClient,
    cluster: &str,
    tenant: &str,
    resource: Resource<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    if cluster.is_empty()
        || cluster.len() > 255
        || cluster.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid);
    }
    let desired = resource.intent();
    let Value::Object(root) = &desired else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(meta)) = root.get(resource.metadata_key()) else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(labels)) = meta.get("labels") else {
        return Err(Error::Invalid);
    };
    if labels.get("codetether.run/tenant-id") != Some(&Value::String(tenant.into())) {
        return Err(Error::Conflict);
    }
    let intent = json::encode(&desired);
    let path = resource.path();
    let key = json::encode(&Value::Array(vec![
        Value::String(cluster.into()),
        Value::String(path.into()),
    ]));
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    c.query(
        "SELECT pg_advisory_lock(hashtextextended($1,132))",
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
    let initial=one(&mut c,"WITH added AS (INSERT INTO tenant_instance_resources(cluster_key,resource_path,tenant_id,intent,phase) VALUES($1,$2,$3,$4::jsonb,'started') ON CONFLICT DO NOTHING RETURNING resource_path) SELECT to_jsonb(added) FROM added",&[Some(cluster),Some(path),Some(tenant),Some(&intent)])?.is_some();
    let row=one(&mut c,"SELECT to_jsonb(r)-'intent' FROM tenant_instance_resources r WHERE cluster_key=$1 AND resource_path=$2 AND tenant_id=$3 AND intent=$4::jsonb FOR UPDATE",&[Some(cluster),Some(path),Some(tenant),Some(&intent)])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let receipt = if initial {
        match resource.create(client, &mut authorize) {
            Ok(receipt) => receipt,
            // These errors guarantee the adapter sent no write. Release the
            // reservation so restoring permission does not strand provisioning.
            Err(error @ (api::Error::Forbidden | api::Error::Invalid)) => {
                command(&mut c, "BEGIN", Transaction::InTransaction)?;
                one(&mut c, "WITH removed AS (DELETE FROM tenant_instance_resources WHERE cluster_key=$1 AND resource_path=$2 AND tenant_id=$3 AND intent=$4::jsonb AND phase='started' RETURNING resource_path) SELECT to_jsonb(removed) FROM removed", &[Some(cluster),Some(path),Some(tenant),Some(&intent)])?.ok_or(Error::Conflict)?;
                command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
                return Err(remote(error));
            }
            Err(error) => return Err(remote(error)),
        }
    } else {
        resource
            .inspect(client, &mut authorize)
            .map_err(remote)?
            .ok_or(Error::OutcomeUnknown)?
    };
    if text(&row, "resource_uid")?.is_some_and(|uid| uid != receipt.uid) {
        return Err(Error::Conflict);
    }
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"WITH changed AS (UPDATE tenant_instance_resources SET phase='confirmed',resource_uid=$5,resource_version=$6,updated_at=clock_timestamp() WHERE cluster_key=$1 AND resource_path=$2 AND tenant_id=$3 AND intent=$4::jsonb AND (resource_uid IS NULL OR resource_uid=$5) RETURNING resource_path) SELECT to_jsonb(changed) FROM changed",&[Some(cluster),Some(path),Some(tenant),Some(&intent),Some(&receipt.uid),Some(&receipt.resource_version)])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    Ok(receipt)
}
