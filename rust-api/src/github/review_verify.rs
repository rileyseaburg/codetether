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
        let confirmed = receipt(&response.body, &self.repository, r)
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
}
