//! Single-attempt issue creation. Callers must persist a publication intent
//! before sending; an uncertain outcome is never permission to send again.
use super::client::Client;
use crate::json::{self, Object, Value};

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
    pub number: u64,
    pub url: String,
}
pub struct Issue<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub labels: &'a [String],
}
impl Issue<'_> {
    pub(crate) fn payload(&self) -> Result<Value, Error> {
        if self.title.trim().is_empty()
            || self.title.len() > 256
            || self.title.chars().any(char::is_control)
            || self.body.trim().is_empty()
            || self.body.len() > 65000
            || self.body.contains('\0')
            || self.labels.len() > 100
            || self
                .labels
                .iter()
                .any(|s| s.is_empty() || s.len() > 50 || s.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        Ok(Value::Object(
            [
                ("title".into(), Value::String(self.title.into())),
                ("body".into(), Value::String(self.body.into())),
                (
                    "labels".into(),
                    Value::Array(self.labels.iter().cloned().map(Value::String).collect()),
                ),
            ]
            .into(),
        ))
    }
}
impl Client {
    /// Gate must recheck live authorization and installation-token expiry.
    /// Labels may be omitted by GitHub when the token lacks sufficient access;
    /// the receipt confirms the issue identity and content, not label application.
    pub fn create_issue(
        &self,
        issue: &Issue<'_>,
        authorize: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        let payload = json::encode(&issue.payload()?);
        authorize()?;
        let response = self
            .http
            .post_github_json(&format!("{}/issues", self.path), payload.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        match response.status {
            201 => receipt(&response.body, &self.repository, issue),
            400 | 401 | 403 | 404 | 410 | 422 | 429 => Err(Error::Rejected(response.status)),
            _ => Err(Error::OutcomeUnknown),
        }
    }
}
fn positive(o: &Object, key: &str) -> Result<u64, Error> {
    match o.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::OutcomeUnknown),
        _ => Err(Error::OutcomeUnknown),
    }
}
fn receipt(bytes: &[u8], repo: &str, issue: &Issue<'_>) -> Result<Receipt, Error> {
    let Value::Object(row) =
        json::parse(std::str::from_utf8(bytes).map_err(|_| Error::OutcomeUnknown)?)
            .map_err(|_| Error::OutcomeUnknown)?
    else {
        return Err(Error::OutcomeUnknown);
    };
    let id = positive(&row, "id")?;
    let number = positive(&row, "number")?;
    let url = format!("https://github.com/{repo}/issues/{number}");
    if row.contains_key("pull_request")
        || row.get("title") != Some(&Value::String(issue.title.into()))
        || row.get("body") != Some(&Value::String(issue.body.into()))
        || row.get("url")
            != Some(&Value::String(format!(
                "https://api.github.com/repos/{repo}/issues/{number}"
            )))
        || row.get("html_url") != Some(&Value::String(url.clone()))
    {
        return Err(Error::OutcomeUnknown);
    }
    Ok(Receipt { id, number, url })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener},
        thread,
        time::Duration,
    };
    fn issue() -> Issue<'static> {
        Issue {
            title: "[ERROR] prod: crash",
            body: "Incident details",
            labels: &[],
        }
    }
    fn response() -> Object {
        [
            ("id".into(), Value::from(700u64)),
            ("number".into(), Value::from(42u64)),
            ("title".into(), Value::String(issue().title.into())),
            ("body".into(), Value::String(issue().body.into())),
            (
                "url".into(),
                Value::String("https://api.github.com/repos/owner/repo/issues/42".into()),
            ),
            (
                "html_url".into(),
                Value::String("https://github.com/owner/repo/issues/42".into()),
            ),
        ]
        .into()
    }
    fn server(status: u16, body: String) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /repos/owner/repo/issues HTTP/1.1\r\n");
            let mut headers = String::new();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    length = n.trim().parse::<usize>().unwrap();
                }
                headers.push_str(&line);
            }
            assert!(headers.contains("X-GitHub-Api-Version: 2026-03-10\r\n"));
            assert!(headers.contains("Authorization: Bearer synthetic-token\r\n"));
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            assert_eq!(
                json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap(),
                issue().payload().unwrap()
            );
            if status != 0 {
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        (address, handle)
    }
    #[test]
    fn confirms_created_issue_and_preserves_uncertain_outcomes() {
        for status in [
            201, 400, 401, 403, 404, 410, 422, 429, 200, 202, 302, 409, 500, 0,
        ] {
            let (address, server) = server(status, json::encode(&Value::Object(response())));
            let client = Client::new(address, "synthetic-token", "owner/repo").unwrap();
            let mut authorized = false;
            let result = client.create_issue(&issue(), || {
                authorized = true;
                Ok(())
            });
            assert!(authorized);
            match status {
                201 => assert_eq!(
                    result,
                    Ok(Receipt {
                        id: 700,
                        number: 42,
                        url: "https://github.com/owner/repo/issues/42".into()
                    })
                ),
                400 | 401 | 403 | 404 | 410 | 422 | 429 => {
                    assert_eq!(result, Err(Error::Rejected(status)))
                }
                _ => assert_eq!(result, Err(Error::OutcomeUnknown)),
            }
            server.join().unwrap();
        }
    }
    #[test]
    fn receipt_must_match_repo_type_ids_and_content() {
        for (key, value) in [
            ("id", Value::from(0u64)),
            ("number", Value::from(0u64)),
            ("title", Value::String("other".into())),
            ("body", Value::String("other".into())),
            (
                "url",
                Value::String("https://api.github.com/repos/foreign/repo/issues/42".into()),
            ),
            (
                "html_url",
                Value::String("https://github.com/foreign/repo/issues/42".into()),
            ),
            ("pull_request", Value::Object(Object::new())),
        ] {
            let mut row = response();
            row.insert(key.into(), value);
            assert_eq!(
                receipt(
                    json::encode(&Value::Object(row)).as_bytes(),
                    "owner/repo",
                    &issue()
                ),
                Err(Error::OutcomeUnknown)
            );
        }
        for body in [b"bad json".as_slice(), b"[]", b"{}"] {
            assert_eq!(
                receipt(body, "owner/repo", &issue()),
                Err(Error::OutcomeUnknown)
            );
        }
        let (address, server) = server(201, "{}".into());
        let client = Client::new(address, "synthetic-token", "owner/repo").unwrap();
        assert_eq!(
            client.create_issue(&issue(), || Ok(())),
            Err(Error::OutcomeUnknown)
        );
        server.join().unwrap();
    }
    #[test]
    fn invalid_input_and_revocation_never_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(
            listener.local_addr().unwrap(),
            "synthetic-token",
            "owner/repo",
        )
        .unwrap();
        assert_eq!(
            client.create_issue(&issue(), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        for title in ["", "line\nbreak"] {
            assert_eq!(
                client.create_issue(&Issue { title, ..issue() }, || panic!()),
                Err(Error::Invalid)
            );
        }
        for body in ["".to_owned(), "x".repeat(65001), "contains\0null".into()] {
            assert_eq!(
                client.create_issue(
                    &Issue {
                        body: &body,
                        ..issue()
                    },
                    || panic!()
                ),
                Err(Error::Invalid)
            );
        }
        for labels in [vec!["x".repeat(51)], vec!["x".into(); 101]] {
            assert_eq!(
                client.create_issue(
                    &Issue {
                        labels: &labels,
                        ..issue()
                    },
                    || panic!()
                ),
                Err(Error::Invalid)
            );
        }
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }
}
