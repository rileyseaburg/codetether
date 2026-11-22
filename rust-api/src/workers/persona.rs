//! Persona restrictions must come from trusted profile storage, not task input.
use crate::json::{self, Object, Value};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeError {
    InvalidTask,
    InvalidProfile,
    MissingProfile,
    Unavailable,
    MissingTenant,
}
/// SQL NULL means unrestricted; an empty array is a real, empty allow-list.
#[derive(Clone)]
pub struct Profile {
    tools: Option<Vec<String>>,
    paths: Option<Vec<String>>,
    namespaces: Option<Vec<String>>,
}
impl Profile {
    /// Decode all three columns from a trusted worker_profiles query result.
    pub fn from_row(row: &Object) -> Result<Self, ScopeError> {
        Ok(Self {
            tools: column(row, "allowed_tools")?,
            paths: column(row, "allowed_paths")?,
            namespaces: column(row, "allowed_namespaces")?,
        })
    }
    fn scoping(&self) -> Object {
        [
            ("allowed_tools", &self.tools),
            ("allowed_paths", &self.paths),
            ("allowed_namespaces", &self.namespaces),
        ]
        .into_iter()
        .filter_map(|(key, value)| {
            value.as_ref().map(|values| {
                (
                    key.into(),
                    Value::Array(values.iter().cloned().map(Value::String).collect()),
                )
            })
        })
        .collect()
    }
}
/// Constructible only after persona lookup/validation (or no requested persona).
/// This is not proof of user/workload authorization.
pub struct ScopedTask {
    value: Value,
    tenant: String,
}
impl ScopedTask {
    pub fn tenant(&self) -> &str {
        &self.tenant
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
}
/// The caller supplies authenticated tenant context separately from metadata.
/// Lookup must enforce profile visibility for that tenant, including any shared
/// system profiles. No process-global or unscoped lookup fallback exists here.
pub fn scope_task(
    task: &Value,
    tenant: &str,
    lookup: impl FnOnce(&str, &str) -> Result<Option<Profile>, ScopeError>,
) -> Result<ScopedTask, ScopeError> {
    if tenant.is_empty() || tenant.len() > 512 {
        return Err(ScopeError::MissingTenant);
    }
    let Value::Object(task) = task else {
        return Err(ScopeError::InvalidTask);
    };
    let empty = Object::new();
    let metadata = match task.get("metadata") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(meta)) => meta,
        _ => return Err(ScopeError::InvalidTask),
    };
    let personality = match metadata.get("worker_personality") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return Err(ScopeError::InvalidTask),
    };
    let Some(personality) = personality else {
        return Ok(ScopedTask {
            value: Value::Object(task.clone()),
            tenant: tenant.into(),
        });
    };
    let profile = lookup(tenant, personality)?.ok_or(ScopeError::MissingProfile)?;
    let scoping = profile.scoping();
    if scoping.is_empty() {
        return Ok(ScopedTask {
            value: Value::Object(task.clone()),
            tenant: tenant.into(),
        });
    }
    let mut task = task.clone();
    let mut metadata = metadata.clone();
    metadata.insert("persona_scoping".into(), Value::Object(scoping));
    task.insert("metadata".into(), Value::Object(metadata));
    Ok(ScopedTask {
        value: Value::Object(task),
        tenant: tenant.into(),
    })
}
fn column(row: &Object, key: &str) -> Result<Option<Vec<String>>, ScopeError> {
    let raw = row.get(key).ok_or(ScopeError::InvalidProfile)?;
    if *raw == Value::Null {
        return Ok(None);
    }
    let decoded = if let Value::String(text) = raw {
        json::parse(text).map_err(|_| ScopeError::InvalidProfile)?
    } else {
        raw.clone()
    };
    let Value::Array(values) = decoded else {
        return Err(ScopeError::InvalidProfile);
    };
    if values.len() > 4096 {
        return Err(ScopeError::InvalidProfile);
    }
    values
        .into_iter()
        .map(|value| match value {
            Value::String(text) if text.len() <= 4096 => Ok(text),
            _ => Err(ScopeError::InvalidProfile),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}
