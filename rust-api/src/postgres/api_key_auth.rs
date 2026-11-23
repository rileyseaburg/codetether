//! Database API-key authentication with live revocation and scope checks.
use super::{Transaction, usage::Config};
use crate::{
    hash::sha256,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};

/// Stores a digest, never the bearer secret. Each verification reads current authority.
pub struct AuthenticatedKey {
    database: Config,
    digest: String,
    key_id: String,
    owner: String,
    tenant: Value,
}
impl AuthenticatedKey {
    pub fn authenticate(database: Config, raw: &str) -> Result<Self, AccessError> {
        if !raw.starts_with("ct_")
            || raw.len() < 35
            || raw.len() > 259
            || !raw[3..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(AccessError::Unauthenticated);
        }
        let digest = sha256(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let context = lookup(&database, &digest, true)?;
        let key_id = field(&context, "api_key_id")?.to_owned();
        let owner = field(&context, "user_id")?.to_owned();
        let tenant = context
            .get("tenant_id")
            .cloned()
            .ok_or(AccessError::Unavailable)?;
        Ok(Self {
            database,
            digest,
            key_id,
            owner,
            tenant,
        })
    }
}
impl IdentityVerifier for AuthenticatedKey {
    fn verify(&self) -> Result<Object, AccessError> {
        let context = lookup(&self.database, &self.digest, false)?;
        if field(&context, "api_key_id")? != self.key_id
            || field(&context, "user_id")? != self.owner
            || context.get("tenant_id") != Some(&self.tenant)
        {
            return Err(AccessError::Unauthenticated);
        }
        Ok(context)
    }
}
fn field<'a>(context: &'a Object, name: &str) -> Result<&'a str, AccessError> {
    match context.get(name) {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 512 => Ok(s),
        _ => Err(AccessError::Unavailable),
    }
}
fn lookup(database: &Config, digest: &str, touch: bool) -> Result<Object, AccessError> {
    let mut c = database.connect().map_err(|_| AccessError::Unavailable)?;
    // Reject ambiguous hashes rather than selecting an arbitrary owner.
    let sql = "SELECT jsonb_build_object('api_key_id',k.id,'user_id',u.id,'tenant_id',u.tenant_id,'email',u.email,'first_name',u.first_name,'last_name',u.last_name,'status',u.status,'tasks_used_this_month',u.tasks_used_this_month,'tasks_limit',u.tasks_limit,'auth_source','api_key','roles','[]'::jsonb,'scopes',COALESCE(to_jsonb(k.scopes),'[]'::jsonb)) FROM api_keys k JOIN users u ON u.id=k.user_id WHERE k.key_hash=$1 AND k.status='active' AND (k.expires_at IS NULL OR k.expires_at>clock_timestamp()) AND u.status='active' AND (SELECT count(*) FROM api_keys WHERE key_hash=$1)=1";
    let result = c
        .query(sql, &[Some(digest)])
        .map_err(|_| AccessError::Unavailable)?;
    if result.transaction != Transaction::Idle
        || !result.command.starts_with("SELECT ")
        || result.columns.len() != 1
    {
        return Err(AccessError::Unavailable);
    }
    let [row] = result.rows.as_slice() else {
        return Err(AccessError::Unauthenticated);
    };
    let [Some(raw)] = row.as_slice() else {
        return Err(AccessError::Unavailable);
    };
    let Value::Object(context) = json::parse(raw).map_err(|_| AccessError::Unavailable)? else {
        return Err(AccessError::Unavailable);
    };
    field(&context, "user_id")?;
    let id = field(&context, "api_key_id")?;
    if !matches!(context.get("scopes"),Some(Value::Array(scopes)) if scopes.len()<=128 && scopes.iter().all(|v|matches!(v,Value::String(s) if !s.is_empty()&&s.len()<=256)))
    {
        return Err(AccessError::Unauthenticated);
    }
    if touch {
        let updated=c.query("UPDATE api_keys SET last_used_at=clock_timestamp() WHERE id=$1 AND key_hash=$2 AND status='active' AND (expires_at IS NULL OR expires_at>clock_timestamp())",&[Some(id),Some(digest)]).map_err(|_|AccessError::Unavailable)?;
        if updated.transaction != Transaction::Idle || updated.command != "UPDATE 1" {
            return Err(AccessError::Unauthenticated);
        }
    }
    Ok(context)
}
