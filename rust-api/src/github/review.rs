//! Single-attempt PR reviews. The caller must durably reserve publication first.
//! Unknown outcomes require reconciliation; this transport never retries.
use super::client::Client;
use crate::json::{self, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Approve,
    RequestChanges,
    Comment,
}
impl Event {
    pub fn request(self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
            Self::Comment => "COMMENT",
        }
    }
    pub fn state(self) -> &'static str {
        match self {
            Self::Approve => "APPROVED",
            Self::RequestChanges => "CHANGES_REQUESTED",
            Self::Comment => "COMMENTED",
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Rejected(u16),
    OutcomeUnknown,
}
pub struct Review<'a> {
    pub number: u64,
    pub commit: &'a str,
    pub body: &'a str,
    pub event: Event,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: u64,
    pub url: String,
    pub event: Event,
}
impl Client {
    /// Gate immediately before the write. A successful write is not hidden by
    /// authorization changes after it. No redirect, retry, or event fallback.
    pub fn post_review(
        &self,
        review: &Review<'_>,
        authorize: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        if review.number == 0
            || review.number > i64::MAX as u64
            || review.commit.len() != 40
            || !review.commit.bytes().all(|b| b.is_ascii_hexdigit())
            || review.body.trim().is_empty()
            || review.body.len() > 60_000
            || review.body.contains('\0')
        {
            return Err(Error::Invalid);
        }
        let payload = json::encode(&Value::Object(
            [
                ("commit_id".into(), Value::String(review.commit.into())),
                ("body".into(), Value::String(review.body.into())),
                ("event".into(), Value::String(review.event.request().into())),
            ]
            .into(),
        ));
        authorize()?;
        let response = self
            .http
            .post_github_json(
                &format!("{}/pulls/{}/reviews", self.path, review.number),
                payload.as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        match response.status {
            200 => receipt(&response.body, &self.repository, review),
            400 | 401 | 403 | 404 | 410 | 422 | 429 => Err(Error::Rejected(response.status)),
            _ => Err(Error::OutcomeUnknown),
        }
    }
}
pub(super) fn receipt(bytes: &[u8], repo: &str, review: &Review<'_>) -> Result<Receipt, Error> {
    let Value::Object(row) =
        json::parse(std::str::from_utf8(bytes).map_err(|_| Error::OutcomeUnknown)?)
            .map_err(|_| Error::OutcomeUnknown)?
    else {
        return Err(Error::OutcomeUnknown);
    };
    let Some(Value::Number(id)) = row.get("id") else {
        return Err(Error::OutcomeUnknown);
    };
    let id = id
        .as_str()
        .parse::<u64>()
        .map_err(|_| Error::OutcomeUnknown)?;
    let url = format!(
        "https://github.com/{repo}/pull/{}#pullrequestreview-{id}",
        review.number
    );
    if id == 0
        || id > i64::MAX as u64
        || row.get("body") != Some(&Value::String(review.body.into()))
        || row.get("commit_id") != Some(&Value::String(review.commit.into()))
        || row.get("state") != Some(&Value::String(review.event.state().into()))
        || row.get("pull_request_url")
            != Some(&Value::String(format!(
                "https://api.github.com/repos/{repo}/pulls/{}",
                review.number
            )))
        || row.get("html_url") != Some(&Value::String(url.clone()))
    {
        return Err(Error::OutcomeUnknown);
    }
    Ok(Receipt {
        id,
        url,
        event: review.event,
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
    fn review(event: Event) -> Review<'static> {
        Review {
            number: 42,
            commit: SHA,
            body: "Review café 🛠",
            event,
        }
    }
    fn response(r: &Review<'_>) -> String {
        json::encode(&Value::Object(
            [
                ("id".into(), Value::from(17u64)),
                ("body".into(), Value::String(r.body.into())),
                ("commit_id".into(), Value::String(r.commit.into())),
                ("state".into(), Value::String(r.event.state().into())),
                (
                    "pull_request_url".into(),
                    Value::String("https://api.github.com/repos/owner/repo/pulls/42".into()),
                ),
                (
                    "html_url".into(),
                    Value::String(
                        "https://github.com/owner/repo/pull/42#pullrequestreview-17".into(),
                    ),
                ),
            ]
            .into(),
        ))
    }
    fn send(status: u16, body: String, event: Event) -> Result<Receipt, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /repos/owner/repo/pulls/42/reviews HTTP/1.1\r\n");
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
            assert!(headers.contains("Authorization: Bearer synthetic-token\r\n"));
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let expected = Value::Object(
                [
                    ("commit_id".into(), Value::String(SHA.into())),
                    ("body".into(), Value::String(review(event).body.into())),
                    ("event".into(), Value::String(event.request().into())),
                ]
                .into(),
            );
            assert_eq!(
                json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap(),
                expected
            );
            if status != 0 {
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let result = Client::new(addr, "synthetic-token", "owner/repo")
            .unwrap()
            .post_review(&review(event), || Ok(()));
        server.join().unwrap();
        result
    }
    #[test]
    fn all_events_are_bound_to_commit_and_pr() {
        for event in [Event::Approve, Event::RequestChanges, Event::Comment] {
            let result = send(200, response(&review(event)), event).unwrap();
            assert_eq!(result.id, 17);
            assert_eq!(result.event, event);
        }
    }
    #[test]
    fn rejects_mismatched_receipts_and_uncertain_writes() {
        let original = response(&review(Event::Approve));
        for body in [
            original.replace(SHA, &"b".repeat(40)),
            original.replace("APPROVED", "PENDING"),
            original.replace("owner/repo", "other/repo"),
            original.replace("Review café 🛠", "Other"),
            "{}".into(),
        ] {
            assert_eq!(send(200, body, Event::Approve), Err(Error::OutcomeUnknown));
        }
        for status in [0, 201, 302, 500] {
            assert_eq!(
                send(status, original.clone(), Event::Approve),
                Err(Error::OutcomeUnknown)
            );
        }
        for status in [401, 403, 422, 429] {
            assert_eq!(
                send(status, "{}".into(), Event::Approve),
                Err(Error::Rejected(status))
            );
        }
    }
    #[test]
    fn invalid_or_revoked_review_sends_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = Client::new(
            listener.local_addr().unwrap(),
            "synthetic-token",
            "owner/repo",
        )
        .unwrap();
        assert_eq!(
            client.post_review(&review(Event::Approve), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        for r in [
            Review {
                number: 0,
                ..review(Event::Comment)
            },
            Review {
                commit: "bad",
                ..review(Event::Comment)
            },
            Review {
                body: "\0",
                ..review(Event::Comment)
            },
        ] {
            assert_eq!(
                client.post_review(&r, || panic!("invalid input reached gate")),
                Err(Error::Invalid)
            );
        }
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    }
}
