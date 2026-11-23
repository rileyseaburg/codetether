//! Native Keycloak user listing and tenant-scoped role snapshots.
use super::{
    Transaction,
    admin_rbac::allowed,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    keycloak_users,
    policy::{access::IdentityVerifier, editor},
};
use std::{collections::BTreeSet, path::Path};
pub const USERS: &str = "/v1/admin/rbac/users";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: &LocalClient,
    fallback: &str,
    policy_path: &Path,
) -> Response {
    let run = || -> Result<Response, Error> {
        let user = allowed(identity, &services)?;
        if request.method != "GET" {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push(("Allow".into(), "GET".into()));
            return Ok(r);
        }
        if request.path() != USERS || !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let mut seen = BTreeSet::new();
        let mut realm = String::new();
        let mut search = String::new();
        let mut limit = 50;
        let mut offset = 0;
        if let Some((_, query)) = request.target.split_once('?') {
            for part in query.split('&') {
                let (key, value) = part.split_once('=').ok_or(Error::Invalid)?;
                if !seen.insert(key) {
                    return Err(Error::Invalid);
                }
                let value = crate::conversations::session_listing_http::decode(value)
                    .ok_or(Error::Invalid)?;
                match key {
                    "realm_name" => realm = value.trim().into(),
                    "search" => search = value,
                    "limit" => limit = value.parse::<usize>().map_err(|_| Error::Invalid)?,
                    "offset" => offset = value.parse::<usize>().map_err(|_| Error::Invalid)?,
                    _ => return Err(Error::Invalid),
                }
            }
        }
        if realm.is_empty() {
            realm = match user.get("realm_name") {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                _ => fallback.into(),
            }
        }
        if !crate::keycloak_admin::valid_realm(&realm)
            || !(1..=200).contains(&limit)
            || offset > 1_000_000
            || search.len() > 512
            || search.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let Value::Object(catalog) =
            editor::catalog(policy_path).map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        let Some(Value::Object(roles)) = catalog.get("roles") else {
            return Err(Error::Unavailable);
        };
        let opa: BTreeSet<_> = roles.keys().cloned().collect();
        let mut rows = keycloak_users::list(client, &realm, &search, limit, offset, || {
            allowed(identity, &services).map(|_| ()).map_err(|e| {
                if e == Error::Forbidden {
                    crate::keycloak_admin::Error::Forbidden
                } else {
                    crate::keycloak_admin::Error::Unavailable
                }
            })
        })
        .map_err(|e| {
            if e == crate::keycloak_admin::Error::Forbidden {
                Error::Forbidden
            } else {
                Error::Unavailable
            }
        })?;
        allowed(identity, &services)?;
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let info=one(&mut c,"SELECT jsonb_build_object('tenant_id',(SELECT id FROM tenants WHERE realm_name=$1),'postgres_rls_enabled',COALESCE((SELECT relrowsecurity FROM pg_class WHERE oid=to_regclass('rbac_user_roles')),false))",&[Some(&realm)])?.ok_or(Error::Unavailable)?;
        let tenant = match info.get("tenant_id") {
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        };
        if let Some(t) = tenant {
            one(
                &mut c,
                "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
                &[Some(t)],
            )?;
        }
        for row in &mut rows {
            let Some(Value::String(id)) = row.get("id") else {
                return Err(Error::Unavailable);
            };
            let Some(Value::Array(all)) = row.get("roles") else {
                return Err(Error::Unavailable);
            };
            let current: Vec<_> = all
                .iter()
                .filter(|v| matches!(v,Value::String(s) if opa.contains(s)))
                .cloned()
                .collect();
            let previous = if let Some(t) = tenant {
                one(
                    &mut c,
                    "SELECT jsonb_build_object('roles',roles) FROM rbac_user_roles WHERE tenant_id=$1 AND user_id=$2",
                    &[Some(t), Some(id)],
                )?
            } else {
                None
            };
            let old: Vec<_> = match previous.as_ref().and_then(|p| p.get("roles")) {
                Some(Value::Array(a)) => {
                    let mut a: Vec<_> = a
                        .iter()
                        .filter_map(|v| match v {
                            Value::String(s) if opa.contains(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect();
                    a.sort();
                    a.dedup();
                    a.into_iter().map(Value::String).collect()
                }
                _ => vec![],
            };
            if let Some(t) = tenant {
                let encoded = json::encode(&Value::Array(current.clone()));
                let email = match row.get("email") {
                    Some(Value::String(s)) => s.as_str(),
                    _ => "",
                };
                let actor = match user.get("email").or_else(|| user.get("user_id")) {
                    Some(Value::String(s)) => s.as_str(),
                    _ => return Err(Error::Forbidden),
                };
                c.query("INSERT INTO rbac_user_roles(tenant_id,realm_name,user_id,email,roles,source,updated_by) VALUES($1,$2,$3,$4,ARRAY(SELECT jsonb_array_elements_text($5::jsonb)),'keycloak_sync',$6) ON CONFLICT(tenant_id,user_id) DO UPDATE SET realm_name=EXCLUDED.realm_name,email=CASE WHEN EXCLUDED.email='' THEN rbac_user_roles.email ELSE EXCLUDED.email END,roles=EXCLUDED.roles,source=EXCLUDED.source,updated_by=EXCLUDED.updated_by,updated_at=NOW()",&[Some(t),Some(&realm),Some(id),Some(email),Some(&encoded),Some(actor)]).map_err(|_|Error::Unavailable)?;
            }
            row.insert(
                "db_synced".into(),
                if tenant.is_some() {
                    Value::Bool(current == old)
                } else {
                    Value::Null
                },
            );
            row.insert("opa_roles".into(), Value::Array(current));
            row.insert("db_opa_roles".into(), Value::Array(old));
        }
        allowed(identity, &services)?;
        command(&mut c, "COMMIT", Transaction::Idle)?;
        let mut meta = info.clone();
        meta.insert(
            "opa_roles".into(),
            Value::Array(opa.into_iter().map(Value::String).collect()),
        );
        meta.insert(
            "postgres_sync_enabled".into(),
            Value::Bool(tenant.is_some()),
        );
        meta.insert(
            "postgres_synced".into(),
            Value::Bool(tenant.is_some() && !rows.is_empty()),
        );
        meta.insert(
            "postgres_table".into(),
            Value::String("rbac_user_roles".into()),
        );
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("realm_name".into(), Value::String(realm)),
                ("total".into(), Value::from(rows.len() as u64)),
                ("limit".into(), Value::from(limit as u64)),
                ("offset".into(), Value::from(offset as u64)),
                (
                    "users".into(),
                    Value::Array(rows.into_iter().map(Value::Object).collect()),
                ),
                ("metadata".into(), Value::Object(meta)),
            ])),
        )))
    };
    run().unwrap_or_else(|e| {
        failure(
            match e {
                Error::Forbidden => 403,
                Error::Invalid => 422,
                _ => 503,
            },
            "rbac_users_unavailable",
        )
    })
}
