//! Durable admin role changes, with verified Keycloak state before snapshot commit.
use super::{
    Transaction,
    admin_rbac::allowed,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    keycloak_admin,
    policy::{access::IdentityVerifier, editor},
};
use std::{collections::BTreeSet, path::Path};
pub fn matches(path: &str) -> bool {
    path.strip_prefix("/v1/admin/rbac/users/")
        .is_some_and(|s| s.ends_with("/roles"))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: &LocalClient,
    fallback: &str,
    policy_path: &Path,
) -> Response {
    let mut operation = None;
    let result = (|| -> Result<Value, Error> {
        let user = allowed(identity, &services)?;
        if request.method != "PUT" || request.target.contains('?') || request.body.len() > 65536 {
            return Err(Error::Invalid);
        }
        let raw = request
            .path()
            .strip_prefix("/v1/admin/rbac/users/")
            .and_then(|s| s.strip_suffix("/roles"))
            .filter(|s| !s.is_empty() && !s.contains('/'))
            .ok_or(Error::Invalid)?;
        let target =
            crate::conversations::session_listing_http::decode(raw).ok_or(Error::Invalid)?;
        if target.is_empty()
            || target.len() > 256
            || target == "."
            || target == ".."
            || target.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if body.keys().any(|k| {
            !matches!(
                k.as_str(),
                "roles" | "realm_name" | "sync_missing_roles" | "add_only"
            )
        }) {
            return Err(Error::Invalid);
        }
        let realm = match body.get("realm_name") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            None | Some(Value::Null) | Some(Value::String(_)) => text(&user, "realm_name")?
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback)
                .to_string(),
            _ => return Err(Error::Invalid),
        };
        if !keycloak_admin::valid_realm(&realm) {
            return Err(Error::Invalid);
        }
        let sync = match body.get("sync_missing_roles") {
            Some(Value::Bool(b)) => *b,
            None => true,
            _ => return Err(Error::Invalid),
        };
        let Value::Object(catalog) =
            editor::catalog(policy_path).map_err(|_| Error::Unavailable)?
        else {
            return Err(Error::Unavailable);
        };
        let Some(Value::Object(roles)) = catalog.get("roles") else {
            return Err(Error::Unavailable);
        };
        let managed: BTreeSet<_> = roles.keys().cloned().collect();
        let Some(Value::Array(roles)) = body.get("roles") else {
            return Err(Error::Invalid);
        };
        if roles.len() > 1024 {
            return Err(Error::Invalid);
        }
        let mut desired = BTreeSet::new();
        for role in roles {
            let Value::String(s) = role else {
                return Err(Error::Invalid);
            };
            let s = s.trim();
            if !managed.contains(s) {
                return Err(Error::Invalid);
            }
            desired.insert(s.to_string());
        }
        let add_only = match body.get("add_only") {
            None | Some(Value::Bool(false)) => false,
            Some(Value::Bool(true)) => true,
            _ => return Err(Error::Invalid),
        };
        let actor = text(&user, "user_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?;
        let id = super::admin_instance_control::operation_id(request)?;
        operation = Some(id.clone());
        let values =
            |set: &BTreeSet<String>| Value::Array(set.iter().cloned().map(Value::String).collect());
        let mut intent = Object::from([
            ("roles".into(), values(&desired)),
            ("managed".into(), values(&managed)),
            ("sync_missing_roles".into(), Value::Bool(sync)),
        ]);
        if add_only {
            intent.insert("add_only".into(), Value::Bool(true));
        }
        let intent = Value::Object(intent);
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.query(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
            &[Some(&format!("admin-role:{realm}:{target}"))],
        )
        .map_err(|_| Error::Unavailable)?;
        if let Some(row) = one(
            &mut c,
            "SELECT to_jsonb(o) FROM admin_role_operations o WHERE id=$1",
            &[Some(&id)],
        )? {
            if text(&row, "actor_id")? != Some(actor)
                || text(&row, "realm_name")? != Some(&realm)
                || text(&row, "user_id")? != Some(&target)
                || row.get("request") != Some(&intent)
                || text(&row, "status")? != Some("completed")
            {
                return Err(Error::Conflict);
            }
            let value = row.get("result").cloned().ok_or(Error::Unavailable)?;
            command(&mut c, "COMMIT", Transaction::Idle)?;
            return Ok(value);
        }
        if one(&mut c,"SELECT jsonb_build_object('id',id) FROM admin_role_operations WHERE realm_name=$1 AND user_id=$2 AND status IN ('running','unknown')",&[Some(&realm),Some(&target)])?.is_some(){return Err(Error::Conflict)}
        c.query("INSERT INTO admin_role_operations(id,actor_id,realm_name,user_id,request,status) VALUES($1,$2,$3,$4,$5::jsonb,'running')",&[Some(&id),Some(actor),Some(&realm),Some(&target),Some(&json::encode(&intent))]).map_err(|_|Error::Unavailable)?;
        command(&mut c, "COMMIT", Transaction::Idle)?;
        let execute = (|| -> Result<Value, Error> {
            let mut check = || {
                allowed(identity, &services).map(|_| ()).map_err(|e| {
                    if e == Error::Forbidden {
                        keycloak_admin::Error::Forbidden
                    } else {
                        keycloak_admin::Error::Unavailable
                    }
                })
            };
            if sync {
                let synced = keycloak_admin::ensure_roles(client, &realm, &managed, &mut check)
                    .map_err(|_| Error::OutcomeUnknown)?;
                let Value::Object(synced) = synced else {
                    return Err(Error::OutcomeUnknown);
                };
                if !matches!(synced.get("failed"),Some(Value::Object(o)) if o.is_empty()) {
                    return Err(Error::OutcomeUnknown);
                }
            }
            let Value::Object(changed) = crate::keycloak_role_assignment::assign(
                client,
                &realm,
                &target,
                if add_only { &desired } else { &managed },
                &desired,
                &mut check,
            )
            .map_err(|_| Error::OutcomeUnknown)?
            else {
                return Err(Error::OutcomeUnknown);
            };
            let Some(Value::Array(current)) = changed.get("current") else {
                return Err(Error::OutcomeUnknown);
            };
            let snapshot = Value::Array(
                current
                    .iter()
                    .filter(|v| matches!(v,Value::String(role) if managed.contains(role)))
                    .cloned()
                    .collect(),
            );
            allowed(identity, &services)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let info=one(&mut c,"SELECT jsonb_build_object('tenant_id',(SELECT id FROM tenants WHERE realm_name=$1),'postgres_rls_enabled',COALESCE((SELECT relrowsecurity FROM pg_class WHERE oid=to_regclass('rbac_user_roles')),false))",&[Some(&realm)])?.ok_or(Error::Unavailable)?;
            let tenant = text(&info, "tenant_id")?;
            if let Some(t) = tenant {
                one(
                    &mut c,
                    "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
                    &[Some(t)],
                )?;
                c.query("INSERT INTO rbac_user_roles(tenant_id,realm_name,user_id,roles,source,updated_by) VALUES($1,$2,$3,ARRAY(SELECT jsonb_array_elements_text($4::jsonb)),'admin_update',$5) ON CONFLICT(tenant_id,user_id) DO UPDATE SET realm_name=EXCLUDED.realm_name,roles=EXCLUDED.roles,source=EXCLUDED.source,updated_by=EXCLUDED.updated_by,updated_at=NOW()",&[Some(t),Some(&realm),Some(&target),Some(&json::encode(&snapshot)),Some(actor)]).map_err(|_|Error::OutcomeUnknown)?;
            }
            let mut meta = info.clone();
            meta.insert("opa_managed_roles".into(), values(&managed));
            meta.insert(
                "postgres_sync_enabled".into(),
                Value::Bool(tenant.is_some()),
            );
            meta.insert(
                "postgres_table".into(),
                Value::String("rbac_user_roles".into()),
            );
            let value = Value::Object(Object::from([
                ("realm_name".into(), Value::String(realm.clone())),
                ("user_id".into(), Value::String(target.clone())),
                (
                    "assigned".into(),
                    changed.get("assigned").cloned().ok_or(Error::Unavailable)?,
                ),
                (
                    "removed".into(),
                    changed.get("removed").cloned().ok_or(Error::Unavailable)?,
                ),
                (
                    "roles".into(),
                    changed.get("current").cloned().ok_or(Error::Unavailable)?,
                ),
                (
                    "tenant_id".into(),
                    info.get("tenant_id").cloned().unwrap_or(Value::Null),
                ),
                ("postgres_synced".into(), Value::Bool(tenant.is_some())),
                ("metadata".into(), Value::Object(meta)),
            ]));
            allowed(identity, &services)?;
            let updated = c.query("UPDATE admin_role_operations SET status='completed',result=$2::jsonb,updated_at=NOW() WHERE id=$1 AND status='running'",&[Some(&id),Some(&json::encode(&value))]).map_err(|_|Error::OutcomeUnknown)?;
            if updated.command != "UPDATE 1" {
                return Err(Error::OutcomeUnknown);
            }
            command(&mut c, "COMMIT", Transaction::Idle)?;
            Ok(value)
        })();
        if execute.is_err() {
            drop(c);
            if let Ok(mut c) = services.database.connect() {
                let _=c.query("UPDATE admin_role_operations SET status='unknown',updated_at=NOW() WHERE id=$1 AND status='running'",&[Some(&id)]);
            }
        }
        execute
    })();
    let mut response = match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(e) => failure(
            match e {
                Error::Forbidden => 403,
                Error::Invalid => 422,
                Error::Conflict => 409,
                _ => 503,
            },
            "admin_role_assignment_failed",
        ),
    };
    if let Some(id) = operation {
        response
            .headers
            .push(("X-CodeTether-Operation-Id".into(), id));
    }
    response
}
