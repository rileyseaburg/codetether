//! Single-attempt issue/PR comments. Callers must durably fence publication
//! before calling; an unknown outcome must be reconciled, never blindly retried.
use super::client::Client;
use crate::json::{self, Value};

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
    pub url: String,
}
#[derive(Debug, PartialEq, Eq)]
pub enum VerificationError {
    Invalid,
    Forbidden,
    Unavailable,
    Mismatch,
}
pub struct ExistingComment<'a> {
    pub number: u64,
    pub id: u64,
    pub body: &'a str,
    pub app_slug: &'a str,
}
impl Client {
    /// Verify a known comment without writing or following redirects. The
    /// expected body must come from the durable publication record.
    pub fn verify_issue_comment(
        &self,
        expected: &ExistingComment<'_>,
        mut authorize: impl FnMut() -> Result<(), VerificationError>,
    ) -> Result<Receipt, VerificationError> {
        if expected.number == 0
            || expected.number > i64::MAX as u64
            || expected.id == 0
            || expected.id > i64::MAX as u64
            || expected.body.is_empty()
            || expected.body.len() > 60_000
            || expected.app_slug.is_empty()
            || expected.app_slug.len() > 100
            || !expected
                .app_slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(VerificationError::Invalid);
        }
        authorize()?;
        let response = self
            .http
            .get_github_json(&format!("{}/issues/comments/{}", self.path, expected.id))
            .map_err(|_| VerificationError::Unavailable)?;
        if response.status != 200 {
            return Err(VerificationError::Unavailable);
        }
        let confirmed = receipt(
            &response.body,
            &self.repository,
            expected.number,
            expected.body,
        )
        .map_err(|_| VerificationError::Mismatch)?;
        let Value::Object(row) = json::parse(
            std::str::from_utf8(&response.body).map_err(|_| VerificationError::Mismatch)?,
        )
        .map_err(|_| VerificationError::Mismatch)?
        else {
            return Err(VerificationError::Mismatch);
        };
        let Some(Value::Object(user)) = row.get("user") else {
            return Err(VerificationError::Mismatch);
        };
        let Some(Value::String(login)) = user.get("login") else {
            return Err(VerificationError::Mismatch);
        };
        if confirmed.id != expected.id
            || user.get("type") != Some(&Value::String("Bot".into()))
            || !login.eq_ignore_ascii_case(&format!("{}[bot]", expected.app_slug))
        {
            return Err(VerificationError::Mismatch);
        }
        authorize()?;
        Ok(confirmed)
    }

    /// The caller's gate must check current authorization and token expiry.
    /// It runs immediately before sending. A confirmed write is not hidden by
    /// a later authorization change. There are no automatic retries.
    pub fn post_issue_comment(
        &self,
        number: u64,
        body: &str,
        authorize: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        if number == 0
            || number > i64::MAX as u64
            || body.trim().is_empty()
            || body.len() > 60_000
            || body.contains('\0')
        {
            return Err(Error::Invalid);
        }
        let payload = json::encode(&Value::Object(
            [("body".into(), Value::String(body.into()))].into(),
        ));
        authorize()?;
        let response = self
            .http
            .post_github_json(
                &format!("{}/issues/{number}/comments", self.path),
                payload.as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        match response.status {
            201 => receipt(&response.body, &self.repository, number, body),
            400 | 401 | 403 | 404 | 410 | 422 | 429 => Err(Error::Rejected(response.status)),
            _ => Err(Error::OutcomeUnknown),
        }
    }
}
fn receipt(bytes: &[u8], repo: &str, number: u64, body: &str) -> Result<Receipt, Error> {
    let value = json::parse(std::str::from_utf8(bytes).map_err(|_| Error::OutcomeUnknown)?)
        .map_err(|_| Error::OutcomeUnknown)?;
    let Value::Object(row) = value else {
        return Err(Error::OutcomeUnknown);
    };
    let Some(Value::Number(id)) = row.get("id") else {
        return Err(Error::OutcomeUnknown);
    };
    let id = id
        .as_str()
        .parse::<u64>()
        .map_err(|_| Error::OutcomeUnknown)?;
    if id == 0
        || id > i64::MAX as u64
        || row.get("body") != Some(&Value::String(body.into()))
        || row.get("issue_url")
            != Some(&Value::String(format!(
                "https://api.github.com/repos/{repo}/issues/{number}"
            )))
    {
        return Err(Error::OutcomeUnknown);
    }
    // PR discussion comments can use /pull/ rather than /issues/ in html_url.
    let issue_url = format!("https://github.com/{repo}/issues/{number}#issuecomment-{id}");
    let pr_url = format!("https://github.com/{repo}/pull/{number}#issuecomment-{id}");
    let Some(Value::String(url)) = row.get("html_url") else {
        return Err(Error::OutcomeUnknown);
    };
    if url != &issue_url && url != &pr_url {
        return Err(Error::OutcomeUnknown);
    }
    Ok(Receipt {
        id,
        url: url.clone(),
    })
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
    fn response(body: &str) -> String {
        json::encode(&Value::Object(
            [
                ("id".into(), json::parse("17").unwrap()),
                ("body".into(), Value::String(body.into())),
                (
                    "issue_url".into(),
                    Value::String("https://api.github.com/repos/owner/repo/issues/42".into()),
                ),
                (
                    "html_url".into(),
                    Value::String("https://github.com/owner/repo/issues/42#issuecomment-17".into()),
                ),
            ]
            .into(),
        ))
    }
    fn server(
        status: u16,
        response: String,
        expected: String,
    ) -> (SocketAddr, thread::JoinHandle<()>) {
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
            assert_eq!(
                line,
                "POST /repos/owner/repo/issues/42/comments HTTP/1.1\r\n"
            );
            let mut headers = String::new();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim().parse().unwrap()
                }
                headers.push_str(&line);
            }
            assert!(headers.contains("X-GitHub-Api-Version: 2026-03-10\r\n"));
            assert!(headers.contains("Authorization: Bearer synthetic-token\r\n"));
            assert!(headers.contains("Accept: application/vnd.github+json\r\n"));
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let payload = json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
            assert_eq!(
                payload,
                Value::Object([("body".into(), Value::String(expected))].into())
            );
            if status != 0 {
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            }
        });
        (address, handle)
    }
    #[test]
    fn sends_unicode_once_and_validates_receipt() {
        let body = "## Result\n\nFixed café 🛠️\n\"quoted\"";
        for pr in [false, true] {
            let result = response(body);
            let result = if pr {
                result.replace(
                    "github.com/owner/repo/issues/",
                    "github.com/owner/repo/pull/",
                )
            } else {
                result
            };
            let (address, server) = server(201, result, body.into());
            let client = Client::new(address, "synthetic-token", "owner/repo").unwrap();
            let mut checks = 0;
            let receipt = client
                .post_issue_comment(42, body, || {
                    checks += 1;
                    Ok(())
                })
                .unwrap();
            assert_eq!(checks, 1);
            assert_eq!(receipt.id, 17);
            server.join().unwrap();
        }
    }
    #[test]
    fn unknown_and_rejected_writes_are_not_retried() {
        for status in [0, 201, 302, 400, 401, 403, 404, 410, 422, 429, 500, 503] {
            let (address, server) = server(status, "{}".into(), "result".into());
            let client = Client::new(address, "synthetic-token", "owner/repo").unwrap();
            let expected = match status {
                400 | 401 | 403 | 404 | 410 | 422 | 429 => Error::Rejected(status),
                _ => Error::OutcomeUnknown,
            };
            assert_eq!(
                client.post_issue_comment(42, "result", || Ok(())),
                Err(expected)
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn malformed_receipts_cannot_confirm_publication() {
        let good = response("result");
        for bad in [
            good.replace("owner/repo", "other/repo"),
            good.replace("issuecomment-17", "issuecomment-18"),
            good.replace("result", "different"),
            good.replace("\"id\":17", "\"id\":0"),
            good.replace("https://github.com", "http://github.com"),
        ] {
            assert_eq!(
                receipt(bad.as_bytes(), "owner/repo", 42, "result"),
                Err(Error::OutcomeUnknown)
            );
        }
    }
    #[test]
    fn invalid_or_unauthorized_comments_never_connect() {
        let client = Client::new(
            "127.0.0.1:1".parse().unwrap(),
            "synthetic-token",
            "owner/repo",
        )
        .unwrap();
        for (number, body) in [
            (0, "text"),
            (u64::MAX, "text"),
            (42, " \n"),
            (42, "nul\0text"),
            (42, &"a".repeat(60_001)),
        ] {
            assert_eq!(
                client.post_issue_comment(number, body, || panic!("invalid request reached gate")),
                Err(Error::Invalid)
            );
        }
        assert_eq!(
            client.post_issue_comment(42, "text", || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
    }
}
