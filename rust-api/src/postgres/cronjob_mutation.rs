//! Locked desired-state cronjob edits. Knative reconciliation is asynchronous.
use super::{
    Transaction, cronjob_create,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    cron::Driver,
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<(String, bool)> {
    let tail = path.strip_prefix("/v1/cronjobs/")?;
    let (tail, toggle) = tail
        .strip_suffix("/toggle")
        .map_or((tail, false), |s| (s, true));
    crate::conversations::worker_sync_http::segment(tail).map(|id| (id, toggle))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    driver: Driver,
    now: &Timestamp,
) -> Response {
    let delete = request.method == "DELETE";
    let (tenant, _) = match authorize(
        identity,
        &services,
        if delete {
            "cronjobs:delete"
        } else {
            "cronjobs:write"
        },
    ) {
        Ok(scope) => scope,
        Err(r) => return r,
    };
    let Some((id, toggle)) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if !(if toggle {
        request.method == "POST"
    } else {
        delete || request.method == "PUT"
    }) {
        return failure(405, "method_not_allowed");
    }
    if driver == Driver::Disabled {
        return failure(
            503,
            if driver == Driver::Disabled {
                "cron_scheduler_disabled"
            } else {
                "cron_cluster_reconciliation_unavailable"
            },
        );
    }
    if request.target.contains('?')
        || request.body.len() > 256 * 1024
        || ((toggle || delete) && !request.body.is_empty())
    {
        return failure(422, "invalid_cronjob_update");
    }
    let patch = if toggle || delete {
        Object::new()
    } else {
        match std::str::from_utf8(&request.body)
            .ok()
            .and_then(|s| json::parse(s).ok())
        {
            Some(Value::Object(row)) if !row.is_empty() => row,
            _ => return failure(422, "invalid_cronjob_update"),
        }
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let setting = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if setting.command != "SET" || setting.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let Some(mut stored) = one(
            &mut conn,
            "SELECT jsonb_build_object('config',jsonb_build_object('name',name,'description',description,'cron_expression',cron_expression,'timezone',timezone,'enabled',enabled,'task_template',task_template),'next_run_at',next_run_at,'deletion_requested_at',deletion_requested_at,'scheduler_resource_name',scheduler_resource_name) FROM cronjobs WHERE id::text=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(&id), Some(&tenant)],
        )?
        else {
            return Ok(None);
        };
        let pending = stored
            .get("deletion_requested_at")
            .is_some_and(|v| *v != Value::Null);
        if pending && !delete {
            return Ok(None);
        }
        let cluster_cleanup = driver == Driver::Knative
            || pending
            || stored
                .get("scheduler_resource_name")
                .is_some_and(|v| *v != Value::Null);
        let response = if delete && cluster_cleanup {
            one(&mut conn,"WITH changed AS (UPDATE cronjobs SET enabled=false,deletion_requested_at=COALESCE(deletion_requested_at,$3::timestamptz),updated_at=$3::timestamptz WHERE id::text=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&id),Some(&tenant),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
            Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("cleanup_pending".into(), Value::Bool(true)),
                (
                    "message".into(),
                    Value::String("Cronjob disabled; cluster cleanup pending".into()),
                ),
            ]))
        } else if delete {
            one(&mut conn,"WITH removed AS (DELETE FROM cronjobs WHERE id::text=$1 AND tenant_id=$2 RETURNING id) SELECT jsonb_build_object('id',id) FROM removed",&[Some(&id),Some(&tenant)])?.ok_or(Error::Unavailable)?;
            Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("message".into(), Value::String("Cronjob deleted".into())),
            ]))
        } else {
            let Some(Value::Object(mut config)) = stored.remove("config") else {
                return Err(Error::Unavailable);
            };
            let schedule_changed =
                patch.contains_key("cron_expression") || patch.contains_key("timezone");
            if toggle {
                let Some(Value::Bool(enabled)) = config.get("enabled") else {
                    return Err(Error::Invalid);
                };
                config.insert("enabled".into(), Value::Bool(!enabled));
            }
            for (key, value) in patch.iter() {
                config.insert(key.clone(), value.clone());
            }
            let mut config = cronjob_create::validate(config, now).ok_or(Error::Invalid)?;
            if !schedule_changed {
                config.insert(
                    "next_run_at".into(),
                    stored.remove("next_run_at").unwrap_or(Value::Null),
                );
            }
            if let Some(Value::Object(template)) = config.get("task_template") {
                for key in ["workspace_id", "codebase_id"] {
                    if let Some(Value::String(workspace))=template.get(key)
                        && !workspace.is_empty()
                        && one(&mut conn,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(workspace),Some(&tenant)])?.is_none(){return Err(Error::Forbidden);}
                }
            }
            config.insert("updated_at".into(), Value::String(now.isoformat()));
            one(
                &mut conn,
                include_str!("../../sql/update_cronjob.sql"),
                &[
                    Some(&id),
                    Some(&tenant),
                    Some(&json::encode(&Value::Object(config))),
                ],
            )?
            .ok_or(Error::Unavailable)?;
            let mut row = one(
                &mut conn,
                include_str!("../../sql/cronjob_read.sql"),
                &[
                    Some(&tenant),
                    Some(&id),
                    Some("false"),
                    Some("1"),
                    Some("0"),
                    Some("1"),
                    Some(driver.as_str()),
                ],
            )?
            .ok_or(Error::Unavailable)?;
            let Some(Value::Array(mut items)) = row.remove("items") else {
                return Err(Error::Unavailable);
            };
            if items.len() != 1 {
                return Err(Error::Unavailable);
            }
            items.remove(0)
        };
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(Some(response))
    })();
    match result {
        Ok(Some(value)) => {
            let pending = matches!(&value,Value::Object(row) if row.get("cleanup_pending")==Some(&Value::Bool(true)));
            no_store(Response::json(if pending { 202 } else { 200 }, &value))
        }
        Ok(None) => failure(404, "cronjob_not_found"),
        Err(Error::Invalid) => failure(422, "invalid_cronjob_update"),
        Err(Error::Forbidden) => failure(403, "workspace_forbidden"),
        Err(error) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "error".into(),
                    Value::String(
                        if error == Error::OutcomeUnknown {
                            "cronjob_mutation_outcome_unknown"
                        } else {
                            "cronjob_mutation_failed"
                        }
                        .into(),
                    ),
                ),
                ("cronjob_id".into(), Value::String(id)),
            ])),
        )),
    }
}
