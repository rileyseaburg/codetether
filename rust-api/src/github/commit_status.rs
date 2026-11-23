//! Commit status publication through the same fixed gateway as Checks. A caller
//! must durably reserve the operation before sending; uncertain writes are not retried.
use super::{
    check_plan::Plan,
    check_redaction,
    check_run::{Conclusion, State},
    client::Client,
};
use crate::json::{self, Object, Value};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    Success,
    Failure,
    Error,
}
impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Error => "error",
        }
    }
    pub fn from_check(state: State) -> Self {
        match state {
            State::Queued | State::InProgress => Self::Pending,
            State::Completed(Conclusion::Success) => Self::Success,
            State::Completed(
                Conclusion::Failure
                | Conclusion::TimedOut
                | Conclusion::Cancelled
                | Conclusion::ActionRequired,
            ) => Self::Failure,
            State::Completed(_) => Self::Error,
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub struct Publication {
    pub head: String,
    pub state: Status,
    pub context: String,
    pub description: String,
    pub target_url: String,
}
impl Publication {
    pub fn from_plan(plan: &Plan) -> Result<Self, Error> {
        let state = Status::from_check(plan.state);
        let description = check_redaction::markdown(
            &format!(
                "{} task {} is {}",
                plan.name,
                plan.external_id,
                state.as_str()
            ),
            140,
        )
        .map_err(|_| Error::Invalid)?
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
        Ok(Self {
            head: plan.head.clone(),
            state,
            context: plan
                .name
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect(),
            description,
            target_url: plan.details_url.clone(),
        })
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Rejected(u16),
    OutcomeUnknown,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: u64,
}
impl Publication {
    pub(crate) fn payload(&self, repository: &str) -> Result<Object, Error> {
        super::checkout::repository(repository).map_err(|_| Error::Invalid)?;
        let p = self;
        if p.head.len() != 40
            || !p.head.bytes().all(|b| b.is_ascii_hexdigit())
            || p.context.trim().is_empty()
            || p.context.len() > 100
            || p.description.len() > 140
            || p.context.chars().any(char::is_control)
            || p.description.chars().any(char::is_control)
            || !super::check_run::details_url(repository, &p.target_url)
        {
            return Err(Error::Invalid);
        }
        Ok(Object::from([
            ("state".into(), Value::String(p.state.as_str().into())),
            ("context".into(), Value::String(p.context.clone())),
            ("description".into(), Value::String(p.description.clone())),
            ("target_url".into(), Value::String(p.target_url.clone())),
        ]))
    }
}
impl Client {
    pub fn publish_commit_status(
        &self,
        publication: &Publication,
        authorize: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        let p = publication;
        let payload = p.payload(&self.repository)?;
        let body = json::encode(&Value::Object(payload.clone()));
        let path = format!("{}/statuses/{}", self.path, p.head.to_ascii_lowercase());
        authorize()?;
        let response = self
            .http
            .post_github_json(&path, body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 201 {
            return Err(match response.status {
                400 | 401 | 403 | 404 | 409 | 422 | 429 => Error::Rejected(response.status),
                _ => Error::OutcomeUnknown,
            });
        }
        let Value::Object(row) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::OutcomeUnknown)?)
                .map_err(|_| Error::OutcomeUnknown)?
        else {
            return Err(Error::OutcomeUnknown);
        };
        if payload.iter().any(|(k, v)| row.get(k) != Some(v))
            || row.get("url") != Some(&Value::String(format!("https://api.github.com{path}")))
        {
            return Err(Error::OutcomeUnknown);
        }
        let Some(Value::Number(id)) = row.get("id") else {
            return Err(Error::OutcomeUnknown);
        };
        let id = id
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0 && *id <= i64::MAX as u64)
            .ok_or(Error::OutcomeUnknown)?;
        Ok(Receipt { id })
    }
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
    fn publication() -> Publication {
        Publication {
            head: "a".repeat(40),
            state: Status::Success,
            context: "CodeTether / review".into(),
            description: "Review completed".into(),
            target_url: "https://github.com/owner/repo/pull/42".into(),
        }
    }
    #[test]
    fn long_plan_output_is_bounded_and_single_line() {
        let task = Object::from([
            ("id".into(), Value::String("t".repeat(255))),
            ("status".into(), Value::String("completed".into())),
        ]);
        let meta = Object::from([
            ("repo".into(), Value::String("owner/repo".into())),
            ("head_sha".into(), Value::String("a".repeat(40))),
            (
                "workflow_stage".into(),
                Value::String("review\n".repeat(100)),
            ),
        ]);
        let plan = super::super::check_plan::build(
            &task,
            &meta,
            super::super::check_plan::Phase::Completed,
            &crate::timestamp::Timestamp::from_epoch_seconds(0.0).unwrap(),
        )
        .unwrap();
        let publication = Publication::from_plan(&plan).unwrap();
        assert!(publication.description.len() <= 140);
        assert!(publication.context.len() <= 100);
        assert!(!publication.description.chars().any(char::is_control));
        assert!(!publication.context.chars().any(char::is_control));
        assert_eq!(publication.state, Status::Success);
    }
    #[test]
    fn maps_all_check_states() {
        for state in [State::Queued, State::InProgress] {
            assert_eq!(Status::from_check(state), Status::Pending);
        }
        assert_eq!(
            Status::from_check(State::Completed(Conclusion::Success)),
            Status::Success
        );
        for conclusion in [
            Conclusion::Failure,
            Conclusion::TimedOut,
            Conclusion::Cancelled,
            Conclusion::ActionRequired,
        ] {
            assert_eq!(
                Status::from_check(State::Completed(conclusion)),
                Status::Failure
            );
        }
        for conclusion in [Conclusion::Neutral, Conclusion::Skipped] {
            assert_eq!(
                Status::from_check(State::Completed(conclusion)),
                Status::Error
            );
        }
    }
    fn execute(
        status: u16,
        mutate: Option<(&'static str, &'static str)>,
    ) -> Result<Receipt, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let monitor = listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(
                line,
                format!(
                    "POST /repos/owner/repo/statuses/{} HTTP/1.1\r\n",
                    "a".repeat(40)
                )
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
            let Value::Object(mut row) = json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(row["state"], Value::String("success".into()));
            row.insert("id".into(), Value::from(17u64));
            row.insert(
                "url".into(),
                Value::String(format!(
                    "https://api.github.com/repos/owner/repo/statuses/{}",
                    "a".repeat(40)
                )),
            );
            if let Some((key, value)) = mutate {
                row.insert(key.into(), Value::String(value.into()));
            }
            if status != 0 {
                let body = json::encode(&Value::Object(row));
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let result = Client::new(address, "synthetic-token", "owner/repo")
            .unwrap()
            .publish_commit_status(&publication(), || Ok(()));
        server.join().unwrap();
        monitor.set_nonblocking(true).unwrap();
        assert!(monitor.accept().is_err());
        result
    }
    #[test]
    fn writes_once_and_requires_matching_receipt() {
        assert_eq!(execute(201, None), Ok(Receipt { id: 17 }));
        for code in [403, 422, 429] {
            assert_eq!(execute(code, None), Err(Error::Rejected(code)));
        }
        for code in [0, 200, 302, 500] {
            assert_eq!(execute(code, None), Err(Error::OutcomeUnknown));
        }
        for field in ["url", "state", "context", "description", "target_url", "id"] {
            assert_eq!(
                execute(201, Some((field, "wrong"))),
                Err(Error::OutcomeUnknown)
            );
        }
    }
    #[test]
    fn invalid_or_unauthorized_never_connects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(
            listener.local_addr().unwrap(),
            "synthetic-token",
            "owner/repo",
        )
        .unwrap();
        assert_eq!(
            client.publish_commit_status(&publication(), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        let mut bad = publication();
        bad.target_url = "https://github.com/attacker/repo".into();
        assert_eq!(
            client.publish_commit_status(&bad, || panic!()),
            Err(Error::Invalid)
        );
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }
}
