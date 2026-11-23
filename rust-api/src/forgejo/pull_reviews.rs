//! PR-review transport. A caller must serialize delivery and persist an
//! intent before POST: a missing read after an uncertain write is not retry proof.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{self, Object, Value};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct PullReview {
    marker: String,
    body: String,
    head: String,
    event: &'static str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Posted {
    Review(u64),
    OwnPullRejected,
}
impl PullReview {
    pub fn new(task: &str, head: &str, result: &str, error: &str) -> Result<Self, Error> {
        if task.is_empty()
            || task.len() > 256
            || !task
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || !matches!(head.len(), 40 | 64)
            || !head.bytes().all(|b| b.is_ascii_hexdigit())
            || result.contains("<!-- codetether-forgejo-review-task:")
            || error.contains("<!-- codetether-forgejo-review-task:")
        {
            return Err(Error::Invalid);
        }
        let verdict = super::review::verdict(result).unwrap_or("COMMENT");
        let event = match verdict {
            "APPROVED" => "APPROVED",
            "CHANGES_REQUESTED" | "BLOCKED" => "REQUEST_CHANGES",
            _ => "COMMENT",
        };
        let marker = format!("<!-- codetether-forgejo-review-task:{task} -->");
        let prefix = format!("## CodeTether Review\n\n**Verdict:** `{verdict}`\n\n");
        let detail = if !result.is_empty() {
            result
        } else if !error.is_empty() {
            error
        } else {
            "CodeTether reviewer task completed without a textual summary."
        };
        let available = 60_000 - prefix.chars().count() - marker.chars().count() - 2;
        let detail: String = detail.trim().chars().take(available).collect();
        let body = format!("{prefix}{detail}\n\n{marker}");
        Ok(Self {
            marker,
            body,
            head: head.to_ascii_lowercase(),
            event,
        })
    }
    /// Aggregate owner reviews use COMMENT and a stable attempt-specific marker.
    pub fn owner(
        task: &str,
        attempt: u64,
        head: &str,
        verdict: &str,
        detail: &str,
    ) -> Result<Self, Error> {
        // Reuse identifier/head validation; owner text must never impersonate a receipt.
        Self::new(task, head, "", "")?;
        if attempt == 0
            || attempt > i64::MAX as u64
            || !matches!(verdict, "APPROVED" | "CHANGES_REQUESTED" | "BLOCKED")
            || detail.contains("<!-- codetether-review-owner:")
        {
            return Err(Error::Invalid);
        }
        let marker = format!("<!-- codetether-review-owner:{task}:{attempt} -->");
        let body = format!("{verdict}\n\n{detail}\n\n{marker}");
        // Preserve complete evidence rather than silently truncating it.
        if body.chars().count() > 60000 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            marker,
            body,
            head: head.to_ascii_lowercase(),
            event: "COMMENT",
        })
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn event(&self) -> &str {
        self.event
    }
    pub fn head(&self) -> &str {
        &self.head
    }
    /// Only select this after a confirmed own-PR rejection or explicit policy.
    pub fn as_comment(&self) -> Self {
        Self {
            event: "COMMENT",
            ..self.clone()
        }
    }
    fn matches(&self, row: &Object) -> bool {
        row.get("body") == Some(&Value::String(self.body.clone()))
            && row.get("commit_id") == Some(&Value::String(self.head.clone()))
            && row.get("state") == Some(&Value::String(self.event.into()))
    }
}
impl Client {
    fn review_path(&self, issue: u64) -> Result<String, Error> {
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let (repo, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        Ok(format!("{repo}/pulls/{issue}/reviews"))
    }
    /// Scan every page, including a terminating empty page. Never infer the
    /// server's page-size cap from the requested limit or follow remote URLs.
    /// Authorization is refreshed before every request. This is read-only.
    pub fn find_pull_review(
        &self,
        issue: u64,
        review: &PullReview,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<u64>, Error> {
        let path = self.review_path(issue)?;
        let started = Instant::now();
        let mut seen = BTreeSet::new();
        let mut found = None;
        for page in 1..=100 {
            if started.elapsed() >= Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            authorize()?;
            let response = self
                .http
                .get_json(&format!("{path}?page={page}&limit=50"))
                .map_err(|_| Error::Unavailable)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let Value::Array(rows) =
                json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
                    .map_err(|_| Error::Unavailable)?
            else {
                return Err(Error::Unavailable);
            };
            if rows.is_empty() {
                return Ok(found);
            }
            if rows.len() > 50 {
                return Err(Error::Unavailable);
            }
            for row in rows {
                let Value::Object(row) = row else {
                    return Err(Error::Unavailable);
                };
                let id = row
                    .get("id")
                    .and_then(number)
                    .filter(|id| *id > 0)
                    .ok_or(Error::Unavailable)?;
                if !seen.insert(id) {
                    return Err(Error::Unavailable);
                }
                let Some(Value::String(body)) = row.get("body") else {
                    return Err(Error::Unavailable);
                };
                if body.lines().any(|line| line == review.marker) {
                    // Multiple matching reviews require reconciliation, not another POST.
                    if !review.matches(&row) || found.replace(id).is_some() {
                        return Err(Error::Unavailable);
                    }
                }
            }
        }
        Err(Error::Unavailable)
    }
    /// Exactly one POST attempt, with an exact body receipt. Any ambiguous
    /// response is OutcomeUnknown and must be reconciled without blindly retrying.
    pub fn create_pull_review(
        &self,
        issue: u64,
        review: &PullReview,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Posted, Error> {
        let path = self.review_path(issue)?;
        let payload = json::encode(&Value::Object(Object::from([
            ("body".into(), Value::String(review.body.clone())),
            ("event".into(), Value::String(review.event.into())),
            ("commit_id".into(), Value::String(review.head.clone())),
        ])));
        authorize()?;
        let response = self
            .http
            .post_json(&path, payload.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status == 422
            && review.event != "COMMENT"
            && let Ok(Value::Object(body)) = std::str::from_utf8(&response.body)
                .map_err(|_| ())
                .and_then(|s| json::parse(s).map_err(|_| ()))
            && matches!(body.get("message"),Some(Value::String(message)) if message=="approve your own pull is not allowed" || message=="reject your own pull is not allowed")
        {
            return Ok(Posted::OwnPullRejected);
        }
        if response.status != 200 {
            return Err(Error::OutcomeUnknown);
        }
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if !review.matches(&receipt) {
            return Err(Error::OutcomeUnknown);
        }
        receipt
            .get("id")
            .and_then(number)
            .filter(|id| *id > 0)
            .map(Posted::Review)
            .ok_or(Error::OutcomeUnknown)
    }
}
