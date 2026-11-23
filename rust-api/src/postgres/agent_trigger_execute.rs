//! Execute the admitted trigger plan without rebuilding templates or events.
use super::{
    agent_trigger_operation::{self as journal, Phase, Scope},
    execution_claim::{Error, text},
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    knative_worker::{self, template::Rendered, volume},
};

fn string<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    text(row, key)?.ok_or(Error::Invalid)
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn check(authorize: &mut impl FnMut() -> bool) -> Result<(), Error> {
    if authorize() {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}
fn response(plan: &Object, task: &str, session: &str) -> Result<Object, Error> {
    let result = object(plan, "response")?;
    if string(result, "task_id")? != task || string(result, "session_id")? != session {
        return Err(Error::Invalid);
    }
    Ok(result.clone())
}

/// Reject invalid deployment plans before task/quota admission.
pub(super) fn validate_admission(
    plan: &Object,
    scope: Scope<'_>,
    task: &str,
    session: &str,
) -> Result<(), Error> {
    response(plan, task, session)?;
    let worker = knative_worker::Scope {
        namespace: string(plan, "namespace")?,
        session,
        tenant: scope.tenant,
        workspace: scope.workspace,
    };
    worker.service_name().map_err(|_| Error::Invalid)?;
    let rendered = Rendered {
        service: Value::Object(object(plan, "service")?.clone()),
        trigger: Value::Object(object(plan, "trigger")?.clone()),
    };
    knative_worker::template::validate_rendered(&rendered, &worker).map_err(|_| Error::Invalid)?;
    let path = string(plan, "broker_path")?;
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.len() > 1500
        || !path.bytes().all(|b| (33..127).contains(&b) && b != b'#')
    {
        return Err(Error::Invalid);
    }
    validate_event(string(plan, "event_body")?, scope, task, session)?;
    let volume = volume_config(plan)?;
    validate_claims(&rendered.service, volume.as_ref())?;
    if let Some(volume) = volume {
        volume::manifest(&worker, &volume.borrow()).map_err(|_| Error::Invalid)?;
    }
    Ok(())
}

/// Authorization must verify the same tenant/user/workspace binding on every
/// callback. No API credentials are loaded from the stored plan. Gateways come
/// from trusted runtime configuration and must match the admitted addresses.
pub fn execute(
    config: &Config,
    s: Scope<'_>,
    kube: &LocalClient,
    broker: &LocalClient,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    check(&mut authorize)?;
    let row = journal::inspect(config, s)?.ok_or(Error::Conflict)?;
    check(&mut authorize)?;
    let task = string(&row, "task_id")?;
    let session = string(&row, "session_id")?;
    if string(&row, "status")? == "completed" {
        let result = object(&row, "result")?;
        if string(result, "task_id")? != task || string(result, "session_id")? != session {
            return Err(Error::Unavailable);
        }
        return Ok(result.clone());
    }
    let plan = object(&row, "plan")?;
    let result = response(plan, task, session)?;
    let mut phase = string(&row, "phase")?;
    // A recorded acknowledgement is sufficient to recover the local result;
    // this branch does not contact either gateway or publish again.
    if phase == "published" {
        journal::finish(config, s, &result)?;
        return Ok(result);
    }
    if string(&row, "status")? == "unknown" {
        return Err(Error::OutcomeUnknown);
    }
    if !matches!(phase, "admitted" | "provisioned") {
        return Err(Error::Conflict);
    }
    if string(plan, "kube_address")? != kube.address().to_string()
        || string(plan, "broker_address")? != broker.address().to_string()
    {
        return Err(Error::Conflict);
    }
    let workspace = knative_worker::Scope {
        namespace: string(plan, "namespace")?,
        session,
        tenant: s.tenant,
        workspace: s.workspace,
    };
    workspace.service_name().map_err(|_| Error::Invalid)?;
    let rendered = Rendered {
        service: Value::Object(object(plan, "service")?.clone()),
        trigger: Value::Object(object(plan, "trigger")?.clone()),
    };
    knative_worker::template::validate_rendered(&rendered, &workspace)
        .map_err(|_| Error::Invalid)?;
    let path = string(plan, "broker_path")?;
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.len() > 1500
        || !path.bytes().all(|b| (33..127).contains(&b) && b != b'#')
    {
        return Err(Error::Invalid);
    }
    let event = string(plan, "event_body")?;
    validate_event(event, s, task, session)?;
    let worker_operation =
        knative_worker::provision::session_operation(&workspace).map_err(|_| Error::Invalid)?;
    let volume = volume_config(plan)?;
    validate_claims(&rendered.service, volume.as_ref())?;
    if let Some(volume) = &volume {
        volume::manifest(&workspace, &volume.borrow()).map_err(|_| Error::Invalid)?;
    }
    if phase == "admitted" {
        check(&mut authorize)?;
        journal::advance(
            config,
            s,
            Phase::Admitted,
            Phase::Provisioning,
            &Object::new(),
        )?;
        let attempt = (|| {
            let mut receipt = Object::new();
            if let Some(volume) = &volume {
                let claim = volume::ensure(kube, &workspace, &volume.borrow(), &mut authorize)
                    .map_err(|_| Error::OutcomeUnknown)?;
                receipt.insert("pvc_name".into(), Value::String(claim.name));
                receipt.insert("pvc_uid".into(), Value::String(claim.uid));
            }
            let created = knative_worker::provision::ensure(
                kube,
                &workspace,
                &rendered,
                &worker_operation,
                &mut authorize,
            )
            .map_err(|_| Error::OutcomeUnknown)?;
            receipt.insert("service_uid".into(), Value::String(created.service_uid));
            receipt.insert("trigger_uid".into(), Value::String(created.trigger_uid));
            check(&mut authorize)?;
            journal::advance(config, s, Phase::Provisioning, Phase::Provisioned, &receipt)
        })();
        if let Err(error) = attempt {
            let _ = journal::mark_unknown(config, s);
            return Err(error);
        }
        phase = "provisioned";
    }
    if phase == "provisioned" {
        check(&mut authorize)?;
        journal::advance(
            config,
            s,
            Phase::Provisioned,
            Phase::Publishing,
            &Object::new(),
        )?;
        let attempt = (|| {
            check(&mut authorize)?;
            let ack = broker
                .post_cloudevent(path, event.as_bytes())
                .map_err(|_| Error::OutcomeUnknown)?;
            if !(200..300).contains(&ack.status) {
                return Err(Error::OutcomeUnknown);
            }
            check(&mut authorize)?;
            journal::advance(
                config,
                s,
                Phase::Publishing,
                Phase::Published,
                &Object::from([("broker_status".into(), Value::from(u64::from(ack.status)))]),
            )
        })();
        if let Err(error) = attempt {
            let _ = journal::mark_unknown(config, s);
            return Err(error);
        }
    }
    check(&mut authorize)?;
    journal::finish(config, s, &result)?;
    Ok(result)
}
fn validate_event(body: &str, s: Scope<'_>, task: &str, session: &str) -> Result<(), Error> {
    if body.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let Value::Object(event) = json::parse(body).map_err(|_| Error::Invalid)? else {
        return Err(Error::Invalid);
    };
    if string(&event, "specversion")? != "1.0"
        || string(&event, "type")? != "codetether.task.created"
        || string(&event, "id")?.is_empty()
        || string(&event, "source")?.is_empty()
        || string(&event, "datacontenttype")? != "application/json"
        || string(&event, "taskid")? != task
    {
        return Err(Error::Invalid);
    }
    let data = object(&event, "data")?;
    let metadata = object(data, "metadata")?;
    if string(metadata, "tenant_id")? != s.tenant
        || metadata
            .get("codebase_id")
            .is_some_and(|v| v != &Value::String(s.workspace.into()))
        || metadata
            .get("user_id")
            .is_some_and(|v| v != &Value::String(s.user.into()))
    {
        return Err(Error::Invalid);
    }

    if string(data, "task_id")? != task
        || string(data, "session_id")? != session
        || string(data, "tenant_id")? != s.tenant
        || string(&event, "session")? != session
        || string(&event, "tenant")? != s.tenant
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
struct Volume<'a> {
    name: &'a str,
    size: &'a str,
    storage_class: Option<&'a str>,
    modes: Vec<&'a str>,
}
impl Volume<'_> {
    fn borrow(&self) -> volume::Config<'_> {
        volume::Config {
            name: self.name,
            size: self.size,
            storage_class: self.storage_class,
            access_modes: &self.modes,
        }
    }
}
fn volume_config(plan: &Object) -> Result<Option<Volume<'_>>, Error> {
    let v = match plan.get("volume") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(v)) => v,
        _ => return Err(Error::Invalid),
    };
    let Some(Value::Array(modes)) = v.get("access_modes") else {
        return Err(Error::Invalid);
    };
    let modes = modes
        .iter()
        .map(|v| {
            if let Value::String(v) = v {
                Ok(v.as_str())
            } else {
                Err(Error::Invalid)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let storage_class = match v.get("storage_class") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) => Some(v.as_str()),
        _ => return Err(Error::Invalid),
    };
    Ok(Some(Volume {
        name: string(v, "name")?,
        size: string(v, "size")?,
        storage_class,
        modes,
    }))
}
fn validate_claims(service: &Value, volume: Option<&Volume<'_>>) -> Result<(), Error> {
    let Value::Object(service) = service else {
        return Err(Error::Invalid);
    };
    let spec = object(object(object(service, "spec")?, "template")?, "spec")?;
    let mut found = false;
    if let Some(volumes) = spec.get("volumes") {
        let Value::Array(volumes) = volumes else {
            return Err(Error::Invalid);
        };
        for item in volumes {
            let Value::Object(item) = item else {
                return Err(Error::Invalid);
            };
            if item.contains_key("persistentVolumeClaim") {
                let claim = object(item, "persistentVolumeClaim")?;
                if Some(string(claim, "claimName")?) != volume.map(|v| v.name) {
                    return Err(Error::Invalid);
                }
                found = true;
            }
        }
    }
    if found != volume.is_some() {
        return Err(Error::Invalid);
    }
    Ok(())
}
