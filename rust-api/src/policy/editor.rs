//! Durable editing of the operator-configured policy data file.
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Conflict,
    Unavailable,
}
fn load(path: &Path) -> Result<Object, Error> {
    if !path.is_absolute()
        || !fs::metadata(path)
            .map_err(|_| Error::Unavailable)?
            .file_type()
            .is_file()
    {
        return Err(Error::Unavailable);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| Error::Unavailable)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    match json::parse(std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn role_map(data: &Object) -> Result<&Object, Error> {
    match data.get("roles") {
        Some(Value::Object(o)) if !o.is_empty() && o.len() <= 1024 => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn strings(value: Option<&Value>) -> Result<Vec<String>, Error> {
    match value {
        None => Ok(vec![]),
        Some(Value::Array(a)) if a.len() <= 4096 => {
            let mut result = BTreeSet::new();
            for v in a {
                let Value::String(s) = v else {
                    return Err(Error::Invalid);
                };
                if s.len() > 256 || s.chars().any(char::is_control) {
                    return Err(Error::Invalid);
                }
                if !s.trim().is_empty() {
                    result.insert(s.trim().to_string());
                }
            }
            Ok(result.into_iter().collect())
        }
        _ => Err(Error::Invalid),
    }
}
fn optional(o: &Object, k: &str, max: usize) -> Result<Option<String>, Error> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= max && !s.chars().any(|c| c == '\0') => {
            Ok(Some(s.trim().to_string()))
        }
        _ => Err(Error::Invalid),
    }
}
fn normalized(o: &Object) -> Result<Object, Error> {
    Ok(Object::from([
        (
            "description".into(),
            Value::String(optional(o, "description", 8192)?.unwrap_or_default()),
        ),
        (
            "permissions".into(),
            Value::Array(
                strings(o.get("permissions"))?
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        ),
        (
            "inherits".into(),
            optional(o, "inherits", 64)?
                .filter(|s| !s.is_empty())
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
    ]))
}
fn metadata(path: &Path) -> Value {
    let info = fs::metadata(path).ok();
    let regular = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file());
    let writable = regular
        && info.as_ref().is_some_and(|m| !m.permissions().readonly())
        && path
            .parent()
            .and_then(|p| fs::metadata(p).ok())
            .is_some_and(|m| !m.permissions().readonly());
    let modified = info
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| Timestamp::from_epoch_seconds(d.as_secs_f64()).ok())
        .map(|t| Value::String(t.isoformat()))
        .unwrap_or(Value::Null);
    Value::Object(Object::from([
        ("opa_local_mode".into(), Value::Bool(false)),
        ("changes_apply_immediately".into(), Value::Bool(false)),
        ("reload_required".into(), Value::Bool(true)),
        (
            "data_file".into(),
            Value::String(path.to_string_lossy().into_owned()),
        ),
        ("writable".into(), Value::Bool(writable)),
        ("updated_at".into(), modified),
    ]))
}
pub fn catalog(path: &Path) -> Result<Value, Error> {
    let data = load(path)?;
    let roles = role_map(&data)?;
    let mut normalized_roles = Object::new();
    let mut permissions = BTreeSet::new();
    for (name, role) in roles.iter() {
        let Value::Object(role) = role else {
            return Err(Error::Invalid);
        };
        let role = normalized(role)?;
        for permission in strings(role.get("permissions"))? {
            if permission.contains(':') {
                permissions.insert(permission);
            }
        }
        normalized_roles.insert(name.clone(), Value::Object(role));
    }
    let mut grouped = Object::new();
    for permission in &permissions {
        let resource = permission.split_once(':').unwrap().0;
        let mut list = match grouped.get(resource) {
            Some(Value::Array(a)) => a.clone(),
            _ => vec![],
        };
        list.push(Value::String(permission.clone()));
        grouped.insert(resource.into(), Value::Array(list));
    }
    Ok(Value::Object(Object::from([
        ("roles".into(), Value::Object(normalized_roles)),
        (
            "permissions".into(),
            Value::Array(permissions.into_iter().map(Value::String).collect()),
        ),
        ("permissions_by_resource".into(), Value::Object(grouped)),
        ("metadata".into(), metadata(path)),
    ])))
}
fn valid_name(name: &str) -> bool {
    (2..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}
fn permission(s: &str) -> bool {
    let Some((resource, action)) = s.split_once(':') else {
        return false;
    };
    !resource.is_empty()
        && (resource.as_bytes()[0].is_ascii_lowercase() || resource.starts_with('_'))
        && resource
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !action.is_empty()
        && (action.as_bytes()[0].is_ascii_lowercase() || action.starts_with('*'))
        && action
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_*-".contains(&b))
}
struct Remove(PathBuf);
impl Drop for Remove {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
pub fn update(path: &Path, name: &str, body: &[u8]) -> Result<Value, Error> {
    if !valid_name(name) || body.len() > 65536 {
        return Err(Error::Invalid);
    }
    let Value::Object(request) =
        json::parse(std::str::from_utf8(body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if request
        .keys()
        .any(|k| !["description", "permissions", "inherits"].contains(&k.as_str()))
    {
        return Err(Error::Invalid);
    }
    let role = normalized(&request)?;
    let perms = strings(role.get("permissions"))?;
    let inherits = optional(&role, "inherits", 64)?.filter(|s| !s.is_empty());
    if inherits.is_some() && !perms.is_empty()
        || inherits.is_none() && (perms.is_empty() || perms.iter().any(|s| !permission(s)))
    {
        return Err(Error::Invalid);
    }
    if !path.is_absolute() {
        return Err(Error::Invalid);
    }
    if !fs::symlink_metadata(path)
        .map_err(|_| Error::Unavailable)?
        .file_type()
        .is_file()
    {
        return Err(Error::Unavailable);
    }
    let parent = path.parent().ok_or(Error::Invalid)?;
    let filename = path
        .file_name()
        .ok_or(Error::Invalid)?
        .to_str()
        .ok_or(Error::Invalid)?;
    let lock = parent.join(format!(".{filename}.codetether-edit-lock"));
    let _file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Error::Conflict
            } else {
                Error::Unavailable
            }
        })?;
    let _lock = Remove(lock);
    let mut data = load(path)?;
    let mut roles = role_map(&data)?.clone();
    let mut stored = Object::from([(
        "description".into(),
        role.get("description").unwrap().clone(),
    )]);
    if let Some(base) = inherits {
        if !roles.contains_key(&base) {
            return Err(Error::Invalid);
        }
        stored.insert("inherits".into(), Value::String(base));
    } else {
        stored.insert(
            "permissions".into(),
            role.get("permissions").unwrap().clone(),
        );
    }
    roles.insert(name.into(), Value::Object(stored));
    if roles.len() > 1024 {
        return Err(Error::Invalid);
    }
    // Validate every chain, including cycles introduced through an existing child.
    for start in roles.keys() {
        let mut seen = BTreeSet::new();
        let mut current = start.clone();
        loop {
            if !seen.insert(current.clone()) {
                return Err(Error::Invalid);
            }
            let Some(Value::Object(r)) = roles.get(&current) else {
                return Err(Error::Invalid);
            };
            match optional(r, "inherits", 64)?.filter(|s| !s.is_empty()) {
                Some(next) => current = next,
                None => break,
            }
        }
    }
    data.insert("roles".into(), Value::Object(roles));
    let payload = json::encode(&Value::Object(data));
    if payload.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let temporary = parent.join(format!(
        ".{filename}.{}.tmp",
        crate::ids::Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated()
    ));
    let _temporary = Remove(temporary.clone());
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| Error::Unavailable)?;
    output
        .set_permissions(
            fs::metadata(path)
                .map_err(|_| Error::Unavailable)?
                .permissions(),
        )
        .map_err(|_| Error::Unavailable)?;
    output
        .write_all(payload.as_bytes())
        .map_err(|_| Error::Unavailable)?;
    output.write_all(b"\n").map_err(|_| Error::Unavailable)?;
    output.sync_all().map_err(|_| Error::Unavailable)?;
    fs::rename(&temporary, path).map_err(|_| Error::Unavailable)?;
    File::open(parent)
        .and_then(|d| d.sync_all())
        .map_err(|_| Error::Unavailable)?;
    Ok(Value::Object(Object::from([
        ("role_name".into(), Value::String(name.into())),
        ("role".into(), Value::Object(role)),
        ("metadata".into(), metadata(path)),
    ])))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edits_preserve_data_and_reject_cycles_and_conflicts() {
        let dir = std::env::temp_dir().join(format!(
            "ct-policy-{}",
            crate::ids::Uuid::generate().unwrap().hyphenated()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("data.json");
        fs::write(&path,r#"{"roles":{"admin":{"permissions":["admin:access"]},"child":{"inherits":"admin"}},"unrelated":{"keep":true}}"#).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(
            update(&path, "admin", br#"{"inherits":"child"}"#),
            Err(Error::Invalid)
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        for (name, body) in [
            ("../bad", br#"{"permissions":["tasks:read"]}"#.as_slice()),
            ("new", br#"{"permissions":["bad"]}"#),
            ("new", br#"{"inherits":"missing"}"#),
            (
                "new",
                br#"{"inherits":"admin","permissions":["tasks:read"]}"#,
            ),
        ] {
            assert_eq!(update(&path, name, body), Err(Error::Invalid));
        }
        update(&path,"auditor",br#"{"description":" Audit ","permissions":["tasks:read","tasks:read","billing:read"]}"#).unwrap();
        let data = load(&path).unwrap();
        assert!(data.contains_key("unrelated"));
        let Value::Object(result) = catalog(&path).unwrap() else {
            panic!()
        };
        assert_eq!(
            result.get("permissions"),
            Some(&json::parse(r#"["admin:access","billing:read","tasks:read"]"#).unwrap())
        );
        fs::write(dir.join(".data.json.codetether-edit-lock"), "held").unwrap();
        assert_eq!(
            update(&path, "other", br#"{"inherits":"admin"}"#),
            Err(Error::Conflict)
        );
        let link = dir.join("linked.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(catalog(&link).is_ok());
        assert_eq!(
            update(&link, "linked", br#"{"inherits":"admin"}"#),
            Err(Error::Unavailable)
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
