//! Single-attempt Checks API writes. Callers must redact output, authorize the
//! workflow, and durably reserve each write. Never falls back after uncertainty.
use super::client::Client;
use crate::json::{self, Object, Value};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conclusion {
    Success,
    Failure,
    Neutral,
    Cancelled,
    TimedOut,
    ActionRequired,
    Skipped,
}
impl Conclusion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Neutral => "neutral",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::ActionRequired => "action_required",
            Self::Skipped => "skipped",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    InProgress,
    Completed(Conclusion),
}
impl State {
    fn status(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::InProgress => "in_progress",
            Self::Completed(_) => "completed",
        }
    }
    fn conclusion(self) -> Value {
        match self {
            Self::Completed(c) => Value::String(c.as_str().into()),
            _ => Value::Null,
        }
    }
}
pub struct Check<'a> {
    pub name: &'a str,
    pub external_id: &'a str,
    pub head: &'a str,
    pub app_slug: &'a str,
    pub state: State,
    pub title: &'a str,
    pub summary: &'a str,
    pub text: &'a str,
    pub details_url: Option<&'a str>,
    pub started_at: Option<&'a str>,
    pub completed_at: Option<&'a str>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Mismatch,
    Rejected(u16),
    PermissionDenied,
    OutcomeUnknown,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: u64,
}
impl Check<'_> {
    pub(crate) fn payload(&self, repository: &str, existing: Option<u64>) -> Result<Object, Error> {
        super::checkout::repository(repository).map_err(|_| Error::Invalid)?;
        let check = self;
        if !bounded(check.name, 100, false)
            || !bounded(check.external_id, 255, false)
            || !bounded(check.title, 80, false)
            || !bounded(check.summary, 60000, true)
            || !bounded(check.text, 65000, true)
            || check.head.len() != 40
            || !check.head.bytes().all(|b| b.is_ascii_hexdigit())
            || check.app_slug.is_empty()
            || check.app_slug.len() > 100
            || !check
                .app_slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || existing.is_some_and(|id| id == 0 || id > i64::MAX as u64)
        {
            return Err(Error::Invalid);
        }
        for time in [check.started_at, check.completed_at].into_iter().flatten() {
            if crate::timestamp::ProtoTimestamp::parse(time).is_err() {
                return Err(Error::Invalid);
            }
        }
        if check.completed_at.is_some() && !matches!(check.state, State::Completed(_)) {
            return Err(Error::Invalid);
        }
        if check
            .details_url
            .is_some_and(|url| !details_url(repository, url))
        {
            return Err(Error::Invalid);
        }
        let mut payload = Object::from([
            ("name".into(), Value::String(check.name.into())),
            (
                "external_id".into(),
                Value::String(check.external_id.into()),
            ),
            ("status".into(), Value::String(check.state.status().into())),
            (
                "output".into(),
                Value::Object(
                    [
                        ("title".into(), Value::String(check.title.into())),
                        ("summary".into(), Value::String(check.summary.into())),
                        ("text".into(), Value::String(check.text.into())),
                    ]
                    .into(),
                ),
            ),
        ]);
        if existing.is_none() {
            payload.insert(
                "head_sha".into(),
                Value::String(check.head.to_ascii_lowercase()),
            );
        }
        if matches!(check.state, State::Completed(_)) {
            payload.insert("conclusion".into(), check.state.conclusion());
        }
        for (key, value) in [
            ("details_url", check.details_url),
            ("started_at", check.started_at),
            ("completed_at", check.completed_at),
        ] {
            if let Some(value) = value {
                payload.insert(key.into(), Value::String(value.into()));
            }
        }
        Ok(payload)
    }
}
impl Client {
    /// Updating first verifies the stored check's repository, head, external ID,
    /// and app. A check ID supplied by worker metadata is never sufficient.
    pub fn publish_check(
        &self,
        check: &Check<'_>,
        existing: Option<u64>,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        let payload = check.payload(&self.repository, existing)?;
        let path = existing.map_or_else(
            || format!("{}/check-runs", self.path),
            |id| format!("{}/check-runs/{id}", self.path),
        );
        if let Some(id) = existing {
            authorize()?;
            let response = self
                .http
                .get_github_json(&path)
                .map_err(|_| Error::Unavailable)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let row = parse(&response.body).map_err(|_| Error::Mismatch)?;
            if identity(&row, &self.repository, check) != Some(id) {
                return Err(Error::Mismatch);
            }
        }
        let body = json::encode(&Value::Object(payload));
        authorize()?;
        let response = if existing.is_some() {
            self.http.patch_github_json(&path, body.as_bytes())
        } else {
            self.http.post_github_json(&path, body.as_bytes())
        }
        .map_err(|_| Error::OutcomeUnknown)?;
        if response.status == 403
            && parse(&response.body).ok().is_some_and(|row| {
                row.get("message")
                    == Some(&Value::String(
                        "Resource not accessible by integration".into(),
                    ))
            })
        {
            return Err(Error::PermissionDenied);
        }
        if response.status != if existing.is_some() { 200 } else { 201 } {
            return Err(match response.status {
                400 | 401 | 403 | 404 | 409 | 422 | 429 => Error::Rejected(response.status),
                _ => Error::OutcomeUnknown,
            });
        }
        let row = parse(&response.body)?;
        let id = identity(&row, &self.repository, check).ok_or(Error::OutcomeUnknown)?;
        let Some(Value::Object(output)) = row.get("output") else {
            return Err(Error::OutcomeUnknown);
        };
        if existing.is_some_and(|expected| expected != id)
            || row.get("status") != Some(&Value::String(check.state.status().into()))
            || row.get("conclusion") != Some(&check.state.conclusion())
            || output.get("title") != Some(&Value::String(check.title.into()))
            || output.get("summary") != Some(&Value::String(check.summary.into()))
            || output.get("text") != Some(&Value::String(check.text.into()))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(Receipt { id })
    }
}
pub(super) fn details_url(repository: &str, url: &str) -> bool {
    let root = format!("https://github.com/{repository}");
    url == root
        || ["/pull/", "/issues/"].iter().any(|path| {
            url.strip_prefix(&format!("{root}{path}"))
                .is_some_and(|number| {
                    !number.is_empty()
                        && number.bytes().all(|b| b.is_ascii_digit())
                        && number
                            .parse::<u64>()
                            .is_ok_and(|n| n > 0 && n <= i64::MAX as u64)
                })
        })
}
fn bounded(s: &str, max: usize, empty: bool) -> bool {
    s.len() <= max && !s.contains('\0') && (empty || !s.trim().is_empty())
}
fn parse(bytes: &[u8]) -> Result<Object, Error> {
    match json::parse(std::str::from_utf8(bytes).map_err(|_| Error::OutcomeUnknown)?)
        .map_err(|_| Error::OutcomeUnknown)?
    {
        Value::Object(row) => Ok(row),
        _ => Err(Error::OutcomeUnknown),
    }
}
fn identity(row: &Object, repo: &str, check: &Check<'_>) -> Option<u64> {
    let Value::Number(id) = row.get("id")? else {
        return None;
    };
    let id = id.as_str().parse::<u64>().ok()?;
    let Value::Object(app) = row.get("app")? else {
        return None;
    };
    if id == 0
        || id > i64::MAX as u64
        || row.get("url")
            != Some(&Value::String(format!(
                "https://api.github.com/repos/{repo}/check-runs/{id}"
            )))
        || row.get("name") != Some(&Value::String(check.name.into()))
        || row.get("external_id") != Some(&Value::String(check.external_id.into()))
        || row.get("head_sha") != Some(&Value::String(check.head.to_ascii_lowercase()))
        || app.get("slug") != Some(&Value::String(check.app_slug.into()))
    {
        return None;
    }
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    #[test]
    fn distinguishes_explicit_integration_permission_denial() {
        assert_eq!(
            execute(
                None,
                State::Queued,
                vec![(
                    "POST",
                    403,
                    r#"{"message":"Resource not accessible by integration"}"#.into()
                )],
                false
            ),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            execute(
                None,
                State::Queued,
                vec![(
                    "POST",
                    403,
                    r#"{"message":"Resource not accessible by integration: unrelated"}"#.into()
                )],
                false
            ),
            Err(Error::Rejected(403))
        );
        assert_eq!(
            execute(
                None,
                State::Queued,
                vec![(
                    "POST",
                    500,
                    r#"{"message":"Resource not accessible by integration"}"#.into()
                )],
                false
            ),
            Err(Error::OutcomeUnknown)
        );
    }
    fn check(state: State) -> Check<'static> {
        Check {
            name: "CodeTether / review",
            external_id: "task-1",
            head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            app_slug: "codetether",
            state,
            title: "Review",
            summary: "Validated café",
            text: "Evidence",
            details_url: Some("https://github.com/owner/repo/pull/42"),
            started_at: None,
            completed_at: matches!(state, State::Completed(_)).then_some("2026-11-23T00:00:00Z"),
        }
    }
    fn response(state: State) -> String {
        let c = check(state);
        json::encode(&Value::Object(
            [
                ("id".into(), Value::from(17u64)),
                (
                    "url".into(),
                    Value::String("https://api.github.com/repos/owner/repo/check-runs/17".into()),
                ),
                ("name".into(), Value::String(c.name.into())),
                ("external_id".into(), Value::String(c.external_id.into())),
                ("head_sha".into(), Value::String(c.head.into())),
                (
                    "app".into(),
                    Value::Object([("slug".into(), Value::String(c.app_slug.into()))].into()),
                ),
                ("status".into(), Value::String(state.status().into())),
                ("conclusion".into(), state.conclusion()),
                (
                    "output".into(),
                    Value::Object(
                        [
                            ("title".into(), Value::String(c.title.into())),
                            ("summary".into(), Value::String(c.summary.into())),
                            ("text".into(), Value::String(c.text.into())),
                        ]
                        .into(),
                    ),
                ),
            ]
            .into(),
        ))
    }
    fn execute(
        existing: Option<u64>,
        state: State,
        steps: Vec<(&'static str, u16, String)>,
        revoke: bool,
    ) -> Result<Receipt, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let monitor = listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            for (method, status, body) in steps {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let suffix = if method == "POST" { "" } else { "/17" };
                assert_eq!(
                    line,
                    format!("{method} /repos/owner/repo/check-runs{suffix} HTTP/1.1\r\n")
                );
                let mut length = 0;
                let mut headers = String::new();
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        length = n.trim().parse().unwrap();
                    }
                    headers.push_str(&line);
                }
                assert!(headers.contains("X-GitHub-Api-Version: 2026-03-10\r\n"));
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                if method != "GET" {
                    let Value::Object(payload) =
                        json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(
                        payload["details_url"],
                        Value::String("https://github.com/owner/repo/pull/42".into())
                    );
                    assert_eq!(
                        payload
                            .get("completed_at")
                            .and_then(|v| if let Value::String(s) = v {
                                Some(s.as_str())
                            } else {
                                None
                            }),
                        matches!(state, State::Completed(_)).then_some("2026-11-23T00:00:00Z")
                    );
                    assert_eq!(payload.contains_key("head_sha"), method == "POST");
                    assert_eq!(payload["external_id"], Value::String("task-1".into()));
                    assert_eq!(payload["status"], Value::String(state.status().into()));
                    assert_eq!(
                        payload.get("conclusion").cloned().unwrap_or(Value::Null),
                        state.conclusion()
                    );
                }
                if status != 0 {
                    write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                }
            }
        });
        let mut calls = 0;
        let result = Client::new(address, "synthetic-token", "owner/repo")
            .unwrap()
            .publish_check(&check(state), existing, || {
                calls += 1;
                if revoke && calls == 2 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
        server.join().unwrap();
        monitor.set_nonblocking(true).unwrap();
        assert!(matches!(monitor.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        result
    }
    #[test]
    fn creates_all_states_and_updates_only_matching_identity() {
        for state in [
            State::Queued,
            State::InProgress,
            State::Completed(Conclusion::Success),
            State::Completed(Conclusion::Failure),
            State::Completed(Conclusion::Neutral),
            State::Completed(Conclusion::Cancelled),
            State::Completed(Conclusion::TimedOut),
            State::Completed(Conclusion::ActionRequired),
            State::Completed(Conclusion::Skipped),
        ] {
            assert_eq!(
                execute(None, state, vec![("POST", 201, response(state))], false),
                Ok(Receipt { id: 17 })
            );
        }
        let state = State::Completed(Conclusion::Success);
        assert_eq!(
            execute(
                Some(17),
                state,
                vec![
                    ("GET", 200, response(State::InProgress)),
                    ("PATCH", 200, response(state))
                ],
                false
            ),
            Ok(Receipt { id: 17 })
        );
    }
    #[test]
    fn mismatched_or_revoked_preflight_never_updates() {
        for body in [
            response(State::Queued).replace("task-1", "task-2"),
            response(State::Queued).replace("codetether", "other"),
            response(State::Queued).replace(&"a".repeat(40), &"b".repeat(40)),
        ] {
            assert_eq!(
                execute(Some(17), State::InProgress, vec![("GET", 200, body)], false),
                Err(Error::Mismatch)
            );
        }
        assert_eq!(
            execute(
                Some(17),
                State::InProgress,
                vec![("GET", 200, response(State::Queued))],
                true
            ),
            Err(Error::Forbidden)
        );
    }
    #[test]
    fn failed_or_mismatched_writes_are_not_retried() {
        for status in [0, 200, 302, 500] {
            assert_eq!(
                execute(
                    None,
                    State::Queued,
                    vec![("POST", status, response(State::Queued))],
                    false
                ),
                Err(Error::OutcomeUnknown)
            );
        }
        assert_eq!(
            execute(None, State::Queued, vec![("POST", 403, "{}".into())], false),
            Err(Error::Rejected(403))
        );
        for body in [
            response(State::InProgress),
            response(State::Queued).replace("Validated café", "changed"),
            response(State::Queued).replace("task-1", "other"),
        ] {
            assert_eq!(
                execute(None, State::Queued, vec![("POST", 201, body)], false),
                Err(Error::OutcomeUnknown)
            );
        }
    }
}
