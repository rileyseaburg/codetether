//! Single-attempt merge transport. Callers must reserve a durable intent and
//! verify authorization and review evidence before invoking this operation.
use super::{client::Client, merge_gates::Method};
use crate::json::{self, Value};

pub struct Merge<'a> {
    pub number: u64,
    pub head: &'a str,
    pub method: Method,
    pub title: &'a str,
    pub message: &'a str,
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
    pub commit: String,
}
impl Client {
    /// GitHub enforces the expected head atomically. Never retry or select a
    /// different merge method after a failure; reconcile uncertain outcomes.
    pub fn merge_pull_request(
        &self,
        merge: &Merge<'_>,
        authorize: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        if merge.number == 0
            || merge.number > i64::MAX as u64
            || !sha(merge.head)
            || merge.title.len() > 1024
            || merge.message.len() > 60_000
            || merge.title.contains(['\0', '\r', '\n'])
            || merge.message.contains('\0')
        {
            return Err(Error::Invalid);
        }
        let payload = json::encode(&Value::Object(
            [
                ("sha".into(), Value::String(merge.head.to_ascii_lowercase())),
                (
                    "merge_method".into(),
                    Value::String(merge.method.as_str().into()),
                ),
                ("commit_title".into(), Value::String(merge.title.into())),
                ("commit_message".into(), Value::String(merge.message.into())),
            ]
            .into(),
        ));
        authorize()?;
        let response = self
            .http
            .put_github_json(
                &format!("{}/pulls/{}/merge", self.path, merge.number),
                payload.as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        match response.status {
            200 => receipt(&response.body),
            400 | 401 | 403 | 404 | 405 | 409 | 422 | 429 => Err(Error::Rejected(response.status)),
            _ => Err(Error::OutcomeUnknown),
        }
    }
}
fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn receipt(bytes: &[u8]) -> Result<Receipt, Error> {
    let Value::Object(row) =
        json::parse(std::str::from_utf8(bytes).map_err(|_| Error::OutcomeUnknown)?)
            .map_err(|_| Error::OutcomeUnknown)?
    else {
        return Err(Error::OutcomeUnknown);
    };
    let Some(Value::String(commit)) = row.get("sha") else {
        return Err(Error::OutcomeUnknown);
    };
    if row.get("merged") != Some(&Value::Bool(true)) || !sha(commit) {
        return Err(Error::OutcomeUnknown);
    }
    Ok(Receipt {
        commit: commit.to_ascii_lowercase(),
    })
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
    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fn request(method: Method) -> Merge<'static> {
        Merge {
            number: 42,
            head: SHA,
            method,
            title: "Fix café",
            message: "Reviewed change\nDetails",
        }
    }
    fn send(status: u16, body: &str, method: Method) -> Result<Receipt, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = body.to_owned();
        let expected_method = method.as_str();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "PUT /repos/owner/repo/pulls/42/merge HTTP/1.1\r\n");
            let mut headers = String::new();
            let mut length = 0;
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
            assert!(headers.contains("Authorization: Bearer synthetic-token\r\n"));
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let Value::Object(payload) = json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(payload.get("sha"), Some(&Value::String(SHA.into())));
            assert_eq!(
                payload.get("merge_method"),
                Some(&Value::String(expected_method.into()))
            );
            assert_eq!(
                payload.get("commit_title"),
                Some(&Value::String("Fix café".into()))
            );
            assert_eq!(
                payload.get("commit_message"),
                Some(&Value::String("Reviewed change\nDetails".into()))
            );
            if status != 0 {
                write!(stream, "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let result = Client::new(addr, "synthetic-token", "owner/repo")
            .unwrap()
            .merge_pull_request(&request(method), || Ok(()));
        server.join().unwrap();
        result
    }
    #[test]
    fn sends_expected_head_and_explicit_method() {
        for method in [Method::Merge, Method::Squash, Method::Rebase] {
            assert_eq!(
                send(
                    200,
                    &format!(r#"{{"merged":true,"sha":"{}"}}"#, "b".repeat(40)),
                    method
                ),
                Ok(Receipt {
                    commit: "b".repeat(40)
                })
            );
        }
    }
    #[test]
    fn ambiguous_responses_never_become_success() {
        for body in [
            "{}",
            "[]",
            r#"{"merged":false,"sha":"bad"}"#,
            r#"{"merged":true,"sha":"bad"}"#,
        ] {
            assert_eq!(send(200, body, Method::Squash), Err(Error::OutcomeUnknown));
        }
        for status in [0, 202, 302, 500] {
            assert_eq!(
                send(status, "{}", Method::Merge),
                Err(Error::OutcomeUnknown)
            );
        }
        for status in [403, 404, 405, 409, 422, 429] {
            assert_eq!(
                send(status, "{}", Method::Merge),
                Err(Error::Rejected(status))
            );
        }
    }
    #[test]
    fn invalid_or_revoked_intent_never_connects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = Client::new(
            listener.local_addr().unwrap(),
            "synthetic-token",
            "owner/repo",
        )
        .unwrap();
        assert_eq!(
            client.merge_pull_request(&request(Method::Merge), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        for invalid in [
            Merge {
                number: 0,
                ..request(Method::Merge)
            },
            Merge {
                head: "bad",
                ..request(Method::Merge)
            },
            Merge {
                title: "bad\nTitle",
                ..request(Method::Merge)
            },
        ] {
            assert_eq!(
                client.merge_pull_request(&invalid, || panic!("invalid intent reached gate")),
                Err(Error::Invalid)
            );
        }
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }
}
