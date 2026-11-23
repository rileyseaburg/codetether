//! JSON templates emitted by Helm; no YAML parser or text-to-code substitution.
use super::{Error, Scope, child, label, object, string};
use crate::json::{self, Object, Value};

pub struct Workspace<'a> {
    pub mount_path: &'a str,
    pub base_path: &'a str,
    pub pvc_name: Option<&'a str>,
}
pub struct Rendered {
    pub service: Value,
    pub trigger: Value,
}
/// Templates must come from trusted deployment configuration. Scope must come
/// from authorized database records. This function performs no cluster writes.
pub fn render(
    service: &str,
    trigger: &str,
    scope: &Scope<'_>,
    workspace: &Workspace<'_>,
) -> Result<Rendered, Error> {
    scope.service_name()?;
    for path in [workspace.mount_path, workspace.base_path] {
        if !path.starts_with('/')
            || path.len() > 4096
            || path.chars().any(char::is_control)
            || path.split('/').any(|p| matches!(p, ".." | "."))
        {
            return Err(Error::Invalid);
        }
    }
    if workspace.pvc_name.is_some_and(|v| !label(v, 63)) {
        return Err(Error::Invalid);
    }
    let replacements = [
        ("SESSION_ID", scope.session),
        ("TENANT_ID", scope.tenant),
        ("CODEBASE_ID", scope.workspace),
        ("WORKSPACE_MOUNT_PATH", workspace.mount_path),
        ("WORKSPACE_BASE_PATH", workspace.base_path),
        ("WORKSPACE_PVC_NAME", workspace.pvc_name.unwrap_or("")),
    ];
    let service = parse(service, &replacements, workspace.pvc_name.is_some())?;
    let trigger = parse(trigger, &replacements, workspace.pvc_name.is_some())?;
    let rendered = Rendered { service, trigger };
    validate_rendered(&rendered, scope)?;
    Ok(rendered)
}
pub(crate) fn validate_rendered(rendered: &Rendered, scope: &Scope<'_>) -> Result<(), Error> {
    let name = scope.service_name()?;
    validate(
        &rendered.service,
        scope,
        &name,
        "serving.knative.dev/v1",
        "Service",
    )?;
    validate(
        &rendered.trigger,
        scope,
        &format!("trigger-session-{}", scope.session),
        "eventing.knative.dev/v1",
        "Trigger",
    )?;
    let service_root = object(&rendered.service)?;
    let labels = child(child(service_root, "metadata")?, "labels")?;
    if string(labels, "codetether.run/codebase")? != scope.workspace {
        return Err(Error::Forbidden);
    }
    let spec = child(object(&rendered.trigger)?, "spec")?;
    let attributes = child(child(spec, "filter")?, "attributes")?;
    if string(attributes, "session")? != scope.session
        || string(attributes, "tenant")? != scope.tenant
        || string(attributes, "type")? != "codetether.task.created"
    {
        return Err(Error::Forbidden);
    }
    let subscriber = child(spec, "subscriber")?;
    let reference = child(subscriber, "ref")?;
    if string(reference, "apiVersion")? != "serving.knative.dev/v1"
        || string(reference, "kind")? != "Service"
        || reference
            .get("namespace")
            .is_some_and(|v| v != &Value::String(scope.namespace.into()))
        || string(reference, "name")? != name
        || string(subscriber, "uri")? != "/task"
    {
        return Err(Error::Forbidden);
    }
    Ok(())
}

fn validate(
    value: &Value,
    scope: &Scope<'_>,
    name: &str,
    version: &str,
    kind: &str,
) -> Result<(), Error> {
    let root = object(value)?;
    let meta = child(root, "metadata")?;
    let labels = child(meta, "labels")?;
    if string(root, "apiVersion")? != version
        || string(root, "kind")? != kind
        || string(meta, "name")? != name
        || string(meta, "namespace")? != scope.namespace
        || string(labels, "codetether.run/tenant")? != scope.tenant
        || string(labels, "codetether.run/session")? != scope.session
    {
        return Err(Error::Forbidden);
    }
    Ok(())
}
fn parse(text: &str, replacements: &[(&str, &str)], pvc: bool) -> Result<Value, Error> {
    if text.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let parsed = json::parse(text).map_err(|_| Error::Invalid)?;
    let rendered = replace(parsed, replacements, pvc, 0)?;
    if json::encode(&rendered).len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(rendered)
}
fn replace(
    value: Value,
    replacements: &[(&str, &str)],
    pvc: bool,
    depth: usize,
) -> Result<Value, Error> {
    if depth > 64 {
        return Err(Error::Invalid);
    }
    Ok(match value {
        Value::String(value) => {
            if !pvc && value.contains("WORKSPACE_PVC_NAME") {
                return Err(Error::Invalid);
            }
            let mut out = String::new();
            let mut rest = value.as_str();
            while !rest.is_empty() {
                let next = replacements
                    .iter()
                    .filter_map(|(key, value)| rest.find(key).map(|index| (index, *key, *value)))
                    .min_by_key(|v| v.0);
                if let Some((index, key, value)) = next {
                    out.push_str(&rest[..index]);
                    out.push_str(value);
                    rest = &rest[index + key.len()..];
                } else {
                    out.push_str(rest);
                    break;
                }
                if out.len() > 1024 * 1024 {
                    return Err(Error::Invalid);
                }
            }
            Value::String(out)
        }
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| replace(v, replacements, pvc, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(values) => {
            let mut out = Object::new();
            for (key, value) in values.iter() {
                out.insert(
                    key.clone(),
                    replace(value.clone(), replacements, pvc, depth + 1)?,
                );
            }
            Value::Object(out)
        }
        other => other,
    })
}
