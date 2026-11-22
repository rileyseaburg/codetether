//! Read-only legacy .codetether/state/session history fallback.
use super::{access::SessionBinding, history::check_message};
use crate::json::{self, Value};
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
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
    read(Path::new(session.workspace().path()), session.id())
}
fn read(workspace: &Path, id: &str) -> Result<Option<Vec<Value>>, Error> {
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
    let Value::Object(mut data) = value else {
        return Err(Error::InvalidHistory);
    };
    if data
        .get("id")
        .is_some_and(|value| value != &Value::String(id.into()))
    {
        return Err(Error::InvalidHistory);
    }
    let messages = match data.remove("messages") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(messages)) => messages,
        _ => return Err(Error::InvalidHistory),
    };
    for message in &messages {
        check_message(message, id).map_err(|_| Error::InvalidHistory)?;
    }
    Ok((!messages.is_empty()).then_some(messages))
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
    use std::{
        fs::OpenOptions,
        io::{ErrorKind, Read},
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    };
    const NOFOLLOW: i32 = 0o400000;
    const DIRECTORY: i32 = 0o200000;
    const NONBLOCK: i32 = 0o4000;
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
