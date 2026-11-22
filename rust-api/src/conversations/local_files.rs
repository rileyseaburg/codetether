//! Read-only legacy .codetether/state/session history fallback.
use super::{
    access::{SessionBinding, WorkspaceBinding},
    history::check_message,
};
use crate::json::{self, Object, Value};
use std::path::Path;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    UnsafePath,
    Unavailable,
    InvalidHistory,
    Limit,
    UnsupportedPlatform,
}
pub fn history(session: &SessionBinding<'_>) -> Result<Option<Vec<Value>>, Error> {
    messages(details(session)?)
}
#[cfg(test)]
fn read(workspace: &Path, id: &str) -> Result<Option<Vec<Value>>, Error> {
    messages(read_details(workspace, id)?)
}
fn messages(row: Option<Object>) -> Result<Option<Vec<Value>>, Error> {
    let Some(mut data) = row else { return Ok(None) };
    let messages = match data.remove("messages") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(messages)) => messages,
        _ => return Err(Error::InvalidHistory),
    };
    Ok((!messages.is_empty()).then_some(messages))
}
pub fn details(session: &SessionBinding<'_>) -> Result<Option<Object>, Error> {
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
    let row = read_details(Path::new(session.workspace().path()), session.id())?;
    if let Some(row) = &row {
        let mut scoped = row.clone();
        // Legacy files can omit the ID; their validated filename supplies it.
        if !scoped.contains_key("id") {
            scoped.insert("id".into(), Value::String(session.id().into()));
        }
        super::session_cache::validate(session.workspace(), &scoped)
            .map_err(|_| Error::InvalidHistory)?;
    }
    Ok(row)
}
fn read_details(workspace: &Path, id: &str) -> Result<Option<Object>, Error> {
    if id.is_empty()
        || matches!(id, "." | "..")
        || id.contains(['/', '\\', '\0'])
        || !workspace.is_absolute()
    {
        return Err(Error::UnsafePath);
    }
    let Some(raw) = read_file(workspace, &format!("{id}.json"))? else {
        return Ok(None);
    };
    let value = json::parse(std::str::from_utf8(&raw).map_err(|_| Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?;
    let Value::Object(data) = value else {
        return Err(Error::InvalidHistory);
    };
    if data
        .get("id")
        .is_some_and(|value| value != &Value::String(id.into()))
    {
        return Err(Error::InvalidHistory);
    }
    if let Some(messages) = data.get("messages").filter(|value| **value != Value::Null) {
        let Value::Array(messages) = messages else {
            return Err(Error::InvalidHistory);
        };
        if messages.len() > 4096 {
            return Err(Error::Limit);
        }
        for message in messages {
            check_message(message, id).map_err(|_| Error::InvalidHistory)?;
        }
    }
    Ok(Some(data))
}
/// Local state is read only after the workspace's read permission is resolved.
pub struct LocalFiles;
impl super::session_listing::Reader for LocalFiles {
    fn read(
        &self,
        workspace: &WorkspaceBinding,
    ) -> Result<Option<Vec<Object>>, super::session_listing::Unavailable> {
        sessions(workspace).map_err(|_| super::session_listing::Unavailable)
    }
}
pub fn sessions(workspace: &WorkspaceBinding) -> Result<Option<Vec<Object>>, Error> {
    if !workspace.may_read() {
        return Err(Error::Forbidden);
    }
    list_at(Path::new(workspace.path()), |row| {
        // Validate original scope before projecting the public session fields.
        super::session_cache::validate(workspace, row).map_err(|_| Error::InvalidHistory)
    })
}
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn summary(mut row: Object, name: &str) -> Result<(Object, Object), Error> {
    if !row.contains_key("id") {
        row.insert("id".into(), Value::String(name.replace(".json", "")));
    }
    if !matches!(row.get("id"), Some(Value::String(id)) if !id.is_empty()) {
        return Err(Error::InvalidHistory);
    }
    let count = match row.get("messages") {
        None => 0,
        Some(Value::Array(messages)) => messages.len(),
        _ => return Err(Error::InvalidHistory),
    };
    let mut result = Object::new();
    for field in ["id", "created", "updated", "agent", "model"] {
        result.insert(field.into(), row.get(field).cloned().unwrap_or(Value::Null));
    }
    result.insert(
        "title".into(),
        row.get("title")
            .cloned()
            .unwrap_or(Value::String("Untitled Session".into())),
    );
    result.insert(
        "messageCount".into(),
        json::parse(&count.to_string()).expect("usize is a JSON number"),
    );
    Ok((row, result))
}
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn list_at(
    workspace: &Path,
    validate: impl Fn(&Object) -> Result<(), Error>,
) -> Result<Option<Vec<Object>>, Error> {
    use std::os::fd::AsRawFd;
    let Some(directory) = open_directory(workspace)? else {
        return Ok(None);
    };
    let entries = std::fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        .map_err(|_| Error::Unavailable)?;
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    for (index, entry) in entries.enumerate() {
        // Bound all entries, including irrelevant files, and aggregate JSON bytes.
        if index >= 4096 {
            return Err(Error::Limit);
        }
        let entry = entry.map_err(|_| Error::Unavailable)?;
        let name = entry.file_name();
        let Some(name) = name
            .to_str()
            .filter(|name| name.ends_with(".json") && !name.starts_with('.'))
        else {
            continue;
        };
        let Some(raw) = read_from_directory(&directory, name)? else {
            continue;
        };
        bytes += raw.len();
        if bytes > 1024 * 1024 {
            return Err(Error::Limit);
        }
        let Ok(text) = std::str::from_utf8(&raw) else {
            continue;
        };
        let Ok(Value::Object(row)) = json::parse(text) else {
            continue;
        };
        let Ok((original, projected)) = summary(row, name) else {
            continue;
        };
        validate(&original)?;
        rows.push(projected);
    }
    Ok((!rows.is_empty()).then_some(rows))
}
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn list_at(
    _workspace: &Path,
    _validate: impl Fn(&Object) -> Result<(), Error>,
) -> Result<Option<Vec<Object>>, Error> {
    Err(Error::UnsupportedPlatform)
}
// Linux generic O_* values verified against asm-generic/fcntl.h. No unsafe or
// libc crate: /proc/self/fd anchors each open to the held directory descriptor.
// Every untrusted component is opened individually with O_NOFOLLOW, avoiding
// a canonicalize-then-open race through replaced ancestor symlinks.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn read_file(workspace: &Path, name: &str) -> Result<Option<Vec<u8>>, Error> {
    let Some(directory) = open_directory(workspace)? else {
        return Ok(None);
    };
    read_from_directory(&directory, name)
}
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn open_directory(workspace: &Path) -> Result<Option<std::fs::File>, Error> {
    if !workspace.is_absolute() {
        return Err(Error::UnsafePath);
    }
    use std::{
        fs::OpenOptions,
        io::ErrorKind,
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    };
    const NOFOLLOW: i32 = 0o400000;
    const DIRECTORY: i32 = 0o200000;
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW | DIRECTORY)
        .open(workspace)
        .map_err(|_| Error::Unavailable)?;
    for component in [".codetether", "state", "session"] {
        let path = format!("/proc/self/fd/{}/{}", directory.as_raw_fd(), component);
        directory = match OpenOptions::new()
            .read(true)
            .custom_flags(NOFOLLOW | DIRECTORY)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::Unavailable),
        };
    }
    Ok(Some(directory))
}
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn read_from_directory(directory: &std::fs::File, name: &str) -> Result<Option<Vec<u8>>, Error> {
    use std::{
        fs::OpenOptions,
        io::{ErrorKind, Read},
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    };
    const NOFOLLOW: i32 = 0o400000;
    const NONBLOCK: i32 = 0o4000;
    let path = format!("/proc/self/fd/{}/{}", directory.as_raw_fd(), name);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW | NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
    };
    if !file.metadata().map_err(|_| Error::Unavailable)?.is_file() {
        return Err(Error::UnsafePath);
    }
    let mut bytes = vec![];
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Limit);
    }
    Ok(Some(bytes))
}
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn read_file(_workspace: &Path, _name: &str) -> Result<Option<Vec<u8>>, Error> {
    Err(Error::UnsupportedPlatform)
}

#[cfg(all(
    test,
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "ct-history-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn state(&self) -> PathBuf {
            self.0.join(".codetether/state/session")
        }
        fn write(&self, value: &str) {
            fs::create_dir_all(self.state()).unwrap();
            fs::write(self.state().join("s.json"), value).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn details_preserve_legacy_fields_and_validate_embedded_messages() {
        let f = Fixture::new();
        assert_eq!(read_details(&f.0, "s"), Ok(None));
        f.write(r#"{"title":"saved","custom":{"a":1}}"#);
        let row = read_details(&f.0, "s").unwrap().unwrap();
        assert_eq!(row.get("title"), Some(&Value::String("saved".into())));
        assert!(row.contains_key("custom"));
        assert!(!row.contains_key("id"));
        f.write(r#"{"id":"s","messages":[{"sessionID":"foreign"}]}"#);
        assert_eq!(read_details(&f.0, "s"), Err(Error::InvalidHistory));
        f.write(r#"{"id":"wrong"}"#);
        assert_eq!(read_details(&f.0, "s"), Err(Error::InvalidHistory));
    }
    #[test]
    fn lists_public_summaries_skipping_invalid_files_and_preserving_scope_validation() {
        let f = Fixture::new();
        assert_eq!(list_at(&f.0, |_| Ok(())), Ok(None));
        f.write(r#"{"tenant_id":"t","created":1,"updated":2,"messages":[{"content":"private"}]}"#);
        fs::write(f.state().join("broken.json"), "not json").unwrap();
        fs::write(f.state().join(".hidden.json"), "{}").unwrap();
        fs::write(f.state().join("ignore.txt"), "{}").unwrap();
        let rows = list_at(&f.0, |original| {
            assert_eq!(original.get("tenant_id"), Some(&Value::String("t".into())));
            Ok(())
        })
        .unwrap()
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("id"), Some(&Value::String("s".into())));
        assert_eq!(
            rows[0].get("title"),
            Some(&Value::String("Untitled Session".into()))
        );
        assert_eq!(
            rows[0].get("messageCount"),
            Some(&json::parse("1").unwrap())
        );
        assert!(!rows[0].contains_key("messages"));
        assert!(!rows[0].contains_key("tenant_id"));
        assert_eq!(
            list_at(&f.0, |_| Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
    }
    #[test]
    fn listing_rejects_symlinks_and_bounds_total_input() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        f.write("{}");
        let outside = Fixture::new();
        outside.write("{}");
        symlink(
            outside.state().join("s.json"),
            f.state().join("linked.json"),
        )
        .unwrap();
        assert_eq!(list_at(&f.0, |_| Ok(())), Err(Error::Unavailable));
        fs::remove_file(f.state().join("linked.json")).unwrap();
        let body = format!("{{\"padding\":\"{}\"}}", "x".repeat(600_000));
        f.write(&body);
        fs::write(f.state().join("second.json"), &body).unwrap();
        assert_eq!(list_at(&f.0, |_| Ok(())), Err(Error::Limit));
    }
    #[test]
    fn reads_legacy_history_and_distinguishes_missing_from_corruption() {
        let f = Fixture::new();
        assert_eq!(read(&f.0, "s"), Ok(None));
        f.write(r#"{"id":"s","messages":[{"sessionID":"s","content":"hello"}]}"#);
        assert_eq!(read(&f.0, "s").unwrap().unwrap().len(), 1);
        for value in [
            "not-json",
            r#"{"id":"wrong","messages":[]}"#,
            r#"{"messages":[{"sessionID":"other"}]}"#,
        ] {
            f.write(value);
            assert_eq!(read(&f.0, "s"), Err(Error::InvalidHistory));
        }
        f.write(r#"{"messages":[]}"#);
        assert_eq!(read(&f.0, "s"), Ok(None));
        f.write(&" ".repeat(1024 * 1024 + 1));
        assert_eq!(read(&f.0, "s"), Err(Error::Limit));
    }
    #[test]
    fn traversal_and_symlinked_files_or_ancestors_are_rejected() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let outside = Fixture::new();
        outside.write(r#"{"messages":[{"content":"outside"}]}"#);
        for id in ["", "..", "../s", "a/b", "a\\b", "a\0b"] {
            assert_eq!(read(&f.0, id), Err(Error::UnsafePath));
        }
        fs::create_dir_all(f.state()).unwrap();
        symlink(outside.state().join("s.json"), f.state().join("s.json")).unwrap();
        assert_eq!(read(&f.0, "s"), Err(Error::Unavailable));
        fs::remove_dir_all(f.0.join(".codetether")).unwrap();
        symlink(outside.0.join(".codetether"), f.0.join(".codetether")).unwrap();
        assert_eq!(read(&f.0, "s"), Err(Error::Unavailable));
    }
}
