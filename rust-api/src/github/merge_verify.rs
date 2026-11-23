//! Read-only recovery evidence for an uncertain merge. This confirms the final
//! PR state, not which HTTP attempt caused it or which merge method was used.
use super::{client::Client, merge::Receipt};
use crate::json::{self, Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Mismatch,
}
impl Client {
    /// No negative result permits resubmission. Missing, changed, or unmerged
    /// PRs leave the caller's durable intent fenced for further reconciliation.
    pub fn verify_merge(
        &self,
        number: u64,
        head: &str,
        app_slug: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Receipt>, Error> {
        if number == 0
            || number > i64::MAX as u64
            || !sha(head)
            || app_slug.is_empty()
            || app_slug.len() > 100
            || !app_slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::Invalid);
        }
        authorize()?;
        let response = self
            .http
            .get_github_json(&format!("{}/pulls/{number}", self.path))
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let result = matching(&response.body, &self.repository, number, head, app_slug)?;
        authorize()?;
        Ok(result)
    }
}
fn sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Mismatch),
    }
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::Mismatch),
    }
}
fn matching(
    bytes: &[u8],
    repo: &str,
    number: u64,
    head: &str,
    app_slug: &str,
) -> Result<Option<Receipt>, Error> {
    let Value::Object(row) = json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Mismatch)?)
        .map_err(|_| Error::Mismatch)?
    else {
        return Err(Error::Mismatch);
    };
    if row.get("number") != Some(&Value::from(number))
        || text(&row, "url")? != format!("https://api.github.com/repos/{repo}/pulls/{number}")
        || text(&row, "html_url")? != format!("https://github.com/{repo}/pull/{number}")
        || !text(object(&row, "head")?, "sha")?.eq_ignore_ascii_case(head)
        || text(object(object(&row, "head")?, "repo")?, "full_name")? != repo
        || text(object(object(&row, "base")?, "repo")?, "full_name")? != repo
    {
        return Err(Error::Mismatch);
    }
    match row.get("merged") {
        Some(Value::Bool(false)) => {
            if !matches!(text(&row, "state")?, "open" | "closed") {
                return Err(Error::Mismatch);
            }
            Ok(None)
        }
        Some(Value::Bool(true)) => {
            let commit = text(&row, "merge_commit_sha")?;
            let actor = object(&row, "merged_by")?;
            if text(&row, "state")? != "closed"
                || !sha(commit)
                || text(actor, "type")? != "Bot"
                || !text(actor, "login")?.eq_ignore_ascii_case(&format!("{app_slug}[bot]"))
            {
                return Err(Error::Mismatch);
            }
            Ok(Some(Receipt {
                commit: commit.to_ascii_lowercase(),
            }))
        }
        _ => Err(Error::Mismatch),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fn snapshot() -> String {
        format!(
            r#"{{"number":55,"url":"https://api.github.com/repos/owner/repo/pulls/55","html_url":"https://github.com/owner/repo/pull/55","state":"closed","merged":true,"merge_commit_sha":"{}","head":{{"sha":"{HEAD}","repo":{{"full_name":"owner/repo"}}}},"base":{{"repo":{{"full_name":"owner/repo"}}}},"merged_by":{{"type":"Bot","login":"codetether[bot]"}}}}"#,
            "b".repeat(40)
        )
    }
    fn fetch(status: u16, body: String, revoke: bool) -> Result<Option<Receipt>, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "GET /repos/owner/repo/pulls/55 HTTP/1.1\r\n");
            let mut headers = String::new();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(headers.contains("X-GitHub-Api-Version: 2026-03-10\r\n"));
            assert!(headers.contains("Authorization: Bearer synthetic-token\r\n"));
            if status != 0 {
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let mut calls = 0;
        let result = Client::new(address, "synthetic-token", "owner/repo")
            .unwrap()
            .verify_merge(55, HEAD, "codetether", || {
                calls += 1;
                if revoke && calls == 2 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
        server.join().unwrap();
        result
    }
    #[test]
    fn verifies_final_state_and_app_without_writing() {
        assert_eq!(
            fetch(200, snapshot(), false),
            Ok(Some(Receipt {
                commit: "b".repeat(40)
            }))
        );
        let pending = snapshot().replace("\"merged\":true", "\"merged\":false");
        assert_eq!(fetch(200, pending.clone(), false), Ok(None));
        assert_eq!(
            fetch(200, pending.replace("\"closed\"", "\"open\""), false),
            Ok(None)
        );
        assert_eq!(fetch(200, snapshot(), true), Err(Error::Forbidden));
    }
    #[test]
    fn refuses_wrong_head_actor_identity_and_incomplete_evidence() {
        for body in [
            snapshot().replace(HEAD, &"c".repeat(40)),
            snapshot().replace("owner/repo", "other/repo"),
            snapshot().replace("codetether[bot]", "other[bot]"),
            snapshot().replace("\"Bot\"", "\"User\""),
            snapshot().replace("\"closed\"", "\"open\""),
            snapshot().replace(&"b".repeat(40), "bad"),
            snapshot().replace("\"number\":55", "\"number\":56"),
            "{}".into(),
            "[]".into(),
        ] {
            assert_eq!(fetch(200, body, false), Err(Error::Mismatch));
        }
        for status in [0, 302, 404, 500] {
            assert_eq!(fetch(status, snapshot(), false), Err(Error::Unavailable));
        }
    }
    #[test]
    fn invalid_or_revoked_inputs_do_not_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = Client::new(
            listener.local_addr().unwrap(),
            "synthetic-token",
            "owner/repo",
        )
        .unwrap();
        for (number, head, slug) in [
            (0, HEAD, "codetether"),
            (55, "bad", "codetether"),
            (55, HEAD, "bad\r\nslug"),
        ] {
            assert_eq!(
                client.verify_merge(number, head, slug, || panic!("invalid input reached gate")),
                Err(Error::Invalid)
            );
        }
        assert_eq!(
            client.verify_merge(55, HEAD, "codetether", || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    }
}
