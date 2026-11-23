//! Durable tenant DNS setup. All writers to a shared Cloudflare tunnel must use
//! the same coordination key and database; external writers are not fenced.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage,
};
use crate::{
    cloudflare::{self, Config},
    http::client::LocalClient,
    json::{self, Object, Value},
};
fn remote(error: cloudflare::Error) -> Error {
    match error {
        cloudflare::Error::Invalid => Error::Invalid,
        cloudflare::Error::Forbidden => Error::Forbidden,
        cloudflare::Error::Conflict => Error::Conflict,
        cloudflare::Error::Rejected(_) => Error::Unavailable,
        cloudflare::Error::Unknown => Error::OutcomeUnknown,
    }
}
/// Authorize the tenant and every configured Cloudflare resource. New attempts
/// reserve before I/O. Existing unresolved attempts only inspect; absent/partial
/// observations never grant permission to repeat a potentially completed write.
pub fn setup(
    database: &usage::Config,
    config: &Config,
    client: &LocalClient,
    subdomain: &str,
    tenant: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    let intent = json::encode(&Value::Object(
        config.intent(subdomain, tenant).map_err(remote)?,
    ));
    let key = config.coordination_key();
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    // Session lock survives the reservation commit and is released when this
    // dedicated connection closes, including every error path.
    c.query(
        "SELECT pg_advisory_lock(hashtextextended($1,131))",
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
    if one(&mut c,"SELECT jsonb_build_object('tenant_id',tenant_id) FROM tenant_dns_operations WHERE tunnel_key=$1 AND tenant_id<>$2 AND phase='started' LIMIT 1",&[Some(&key),Some(tenant)])?.is_some(){return Err(Error::OutcomeUnknown)}
    let initial=one(&mut c,"WITH added AS (INSERT INTO tenant_dns_operations(tenant_id,tunnel_key,intent,phase) VALUES($1,$2,$3::jsonb,'started') ON CONFLICT DO NOTHING RETURNING tenant_id) SELECT to_jsonb(added) FROM added",&[Some(tenant),Some(&key),Some(&intent)])?.is_some();
    let row=one(&mut c,"SELECT to_jsonb(o)-'intent' FROM tenant_dns_operations o WHERE tenant_id=$1 AND tunnel_key=$2 AND intent=$3::jsonb FOR UPDATE",&[Some(tenant),Some(&key),Some(&intent)])?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if text(&row, "phase")? == Some("confirmed") {
        return Ok(row);
    }
    let record = if initial {
        cloudflare::setup(config, client, subdomain, tenant, &mut authorize)
            .map_err(|e| remote(e.cause))?
    } else {
        let observed = cloudflare::inspect(config, client, subdomain, tenant, &mut authorize)
            .map_err(remote)?;
        if !observed.complete() {
            return Err(Error::OutcomeUnknown);
        }
        observed.dns_record_id.ok_or(Error::OutcomeUnknown)?
    };
    // Receipt recording is internal bookkeeping, even if permission was revoked
    // after the accepted write. Authorization is rechecked before returning it.
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row=one(&mut c,"WITH changed AS (UPDATE tenant_dns_operations SET phase='confirmed',dns_record_id=$4,updated_at=clock_timestamp() WHERE tenant_id=$1 AND tunnel_key=$2 AND intent=$3::jsonb RETURNING *) SELECT to_jsonb(changed)-'intent' FROM changed",&[Some(tenant),Some(&key),Some(&intent),Some(&record)])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    Ok(row)
}
