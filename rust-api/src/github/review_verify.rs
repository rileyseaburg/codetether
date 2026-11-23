//! Read-only reconciliation against an exact review publication and bot identity.
use super::{
    client::Client,
    review::{Receipt, Review, receipt},
};
use crate::json::{self, Value};
#[derive(Debug, PartialEq, Eq)]
pub enum VerificationError {
    Invalid,
    Forbidden,
    Unavailable,
    Mismatch,
}
pub struct ExistingReview<'a> {
    pub review: &'a Review<'a>,
    pub id: u64,
    pub app_slug: &'a str,
}
impl Client {
    pub fn verify_review(
        &self,
        expected: &ExistingReview<'_>,
        mut authorize: impl FnMut() -> Result<(), VerificationError>,
    ) -> Result<Receipt, VerificationError> {
        let r = expected.review;
        if r.number == 0
            || r.number > i64::MAX as u64
            || expected.id == 0
            || expected.id > i64::MAX as u64
            || r.commit.len() != 40
            || !r.commit.bytes().all(|b| b.is_ascii_hexdigit())
            || r.body.trim().is_empty()
            || r.body.len() > 60_000
            || r.body.contains('\0')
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
            .get_github_json(&format!(
                "{}/pulls/{}/reviews/{}",
                self.path, r.number, expected.id
            ))
            .map_err(|_| VerificationError::Unavailable)?;
        if response.status != 200 {
            return Err(VerificationError::Unavailable);
        }
        let confirmed = matching(&response.body, &self.repository, r, expected.app_slug)?;
        if confirmed.id != expected.id {
            return Err(VerificationError::Mismatch);
        }
        authorize()?;
        Ok(confirmed)
    }
}

fn matching(
    bytes: &[u8],
    repository: &str,
    review: &Review<'_>,
    app_slug: &str,
) -> Result<Receipt, VerificationError> {
    let confirmed = receipt(bytes, repository, review).map_err(|_| VerificationError::Mismatch)?;
    let Value::Object(row) =
        json::parse(std::str::from_utf8(bytes).map_err(|_| VerificationError::Mismatch)?)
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
    if user.get("type") != Some(&Value::String("Bot".into()))
        || !login.eq_ignore_ascii_case(&format!("{app_slug}[bot]"))
    {
        return Err(VerificationError::Mismatch);
    }
    Ok(confirmed)
}
impl Client {
    /// Bounded discovery, never evidence that a missing review is safe to repost.
    /// A unique match is read again through its canonical endpoint before return.
    pub fn find_review(
        &self,
        review: &Review<'_>,
        app_slug: &str,
        mut authorize: impl FnMut() -> Result<(), VerificationError>,
    ) -> Result<Option<Receipt>, VerificationError> {
        if review.number == 0
            || review.number > i64::MAX as u64
            || review.commit.len() != 40
            || !review.commit.bytes().all(|b| b.is_ascii_hexdigit())
            || review.body.trim().is_empty()
            || review.body.len() > 60_000
            || review.body.contains('\0')
            || app_slug.is_empty()
            || app_slug.len() > 100
            || !app_slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(VerificationError::Invalid);
        }
        let mut found = None;
        for page in 1..=10 {
            authorize()?;
            let response = self
                .http
                .get_github_json(&format!(
                    "{}/pulls/{}/reviews?per_page=100&page={page}",
                    self.path, review.number
                ))
                .map_err(|_| VerificationError::Unavailable)?;
            if response.status != 200 {
                return Err(VerificationError::Unavailable);
            }
            let Value::Array(rows) = json::parse(
                std::str::from_utf8(&response.body).map_err(|_| VerificationError::Unavailable)?,
            )
            .map_err(|_| VerificationError::Unavailable)?
            else {
                return Err(VerificationError::Unavailable);
            };
            if rows.len() > 100 {
                return Err(VerificationError::Unavailable);
            }
            for row in &rows {
                let Value::Object(object) = row else {
                    return Err(VerificationError::Unavailable);
                };
                if object.get("body") != Some(&Value::String(review.body.into())) {
                    continue;
                }
                if let Ok(candidate) = matching(
                    json::encode(row).as_bytes(),
                    &self.repository,
                    review,
                    app_slug,
                ) {
                    if found.is_some_and(|id| id != candidate.id) {
                        return Err(VerificationError::Mismatch);
                    }
                    found = Some(candidate.id);
                }
            }
            authorize()?;
            if rows.len() < 100 {
                return match found {
                    Some(id) => self
                        .verify_review(
                            &ExistingReview {
                                review,
                                id,
                                app_slug,
                            },
                            authorize,
                        )
                        .map(Some),
                    None => Ok(None),
                };
            }
        }
        Err(VerificationError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::super::review::Event;
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    fn run(pages: Vec<String>, expected: Result<Option<u64>, VerificationError>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for (index, body) in pages.into_iter().enumerate() {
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
                        "GET /repos/owner/repo/pulls/55/reviews?per_page=100&page={} HTTP/1.1\r\n",
                        index + 1
                    )
                );
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let review = Review {
            number: 55,
            commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            body: "result",
            event: Event::Approve,
        };
        let result = Client::new(addr, "synthetic-token", "owner/repo")
            .unwrap()
            .find_review(&review, "codetether", || Ok(()))
            .map(|r| r.map(|r| r.id));
        server.join().unwrap();
        assert_eq!(result, expected);
    }
    #[test]
    fn pagination_and_search_limit_do_not_authorize_resending() {
        let page = format!("[{}]", vec!["{}"; 100].join(","));
        run(vec![page.clone(), "[]".into()], Ok(None));
        run(vec![page; 10], Err(VerificationError::Unavailable));
        run(vec!["{}".into()], Err(VerificationError::Unavailable));
    }
    #[test]
    fn duplicate_matching_receipts_are_ambiguous() {
        let row = |id| {
            format!(
                r#"{{"id":{id},"body":"result","commit_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"APPROVED","pull_request_url":"https://api.github.com/repos/owner/repo/pulls/55","html_url":"https://github.com/owner/repo/pull/55#pullrequestreview-{id}","user":{{"type":"Bot","login":"codetether[bot]"}}}}"#
            )
        };
        run(
            vec![format!("[{},{}]", row(20), row(21))],
            Err(VerificationError::Mismatch),
        );
    }
}
