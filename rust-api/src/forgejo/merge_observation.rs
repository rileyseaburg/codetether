//! Read-only merge evidence collection against the configured Forgejo destination.
use super::{
    client::{Client, number, object},
    merge_gate::{self, Evidence, Plan},
    publisher::Error,
};
use crate::json::{self, Object, Value};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
#[derive(Debug, PartialEq)]
pub enum Observation {
    Ineligible(&'static str),
    Eligible(Plan),
}
impl Client {
    /// This does not authorize a merge. The runtime must also verify its local
    /// managed source and native review receipt, serialize execution, and repeat
    /// observation before writing. Every HTTP read rechecks authorization.
    pub fn observe_merge(
        &self,
        number: u64,
        issue: u64,
        required: &[String],
        native_owner: bool,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Observation, Error> {
        if number == 0 || issue == 0 || number > i64::MAX as u64 || issue > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        if required.is_empty() {
            return Ok(Observation::Ineligible("disabled-or-paused"));
        }
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let pr = self.pull_request_record(number, &mut authorize)?;
        if pr.get("state") != Some(&Value::String("open".into()))
            || pr.get("merged") != Some(&Value::Bool(false))
        {
            return Ok(Observation::Ineligible("not-open"));
        }
        let Some(Value::Object(head)) = pr.get("head") else {
            return Err(Error::Unavailable);
        };
        let Some(Value::String(sha)) = head.get("sha") else {
            return Err(Error::Unavailable);
        };
        authorize()?;
        let repository = object(self.http.get_json(root).map_err(|_| Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?;
        let checks = self.commit_checks(sha, &mut authorize)?;
        let native_path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        authorize()?;
        let native = object(
            self.http
                .get_json(native_path)
                .map_err(|_| Error::Unavailable)?,
        )
        .map_err(|_| Error::Unavailable)?;
        let reviews = self.merge_reviews(number, &mut authorize)?;
        let evidence = |pr: &Object| {
            merge_gate::evaluate(
                &Evidence {
                    repository: self.repository(),
                    number,
                    issue,
                    native_task: self.task,
                    pr,
                    repository_settings: &repository,
                    native_request: &native,
                    checks: &checks,
                    reviews: &reviews,
                    native_owner,
                },
                required,
            )
        };
        let plan = match evidence(&pr) {
            Ok(plan) => plan,
            Err(reason) => return Ok(Observation::Ineligible(reason)),
        };
        let latest = self.pull_request_record(number, &mut authorize)?;
        let latest_plan = match evidence(&latest) {
            Ok(plan) => plan,
            Err(_) => return Ok(Observation::Ineligible("pr-changed")),
        };
        if plan != latest_plan || pr.get("base") != latest.get("base") {
            return Ok(Observation::Ineligible("pr-changed"));
        }
        Ok(Observation::Eligible(plan))
    }
    fn merge_reviews(
        &self,
        number: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Vec<Object>, Error> {
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let started = Instant::now();
        let mut ids = BTreeSet::new();
        let mut result = Vec::new();
        // Twenty full pages plus an explicit empty terminator. A short page is
        // not enough to prove completion if the provider caps its page size.
        for page in 1..=21 {
            if started.elapsed() >= Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            authorize()?;
            let response = self
                .http
                .get_json(&format!(
                    "{root}/pulls/{number}/reviews?page={page}&limit=50"
                ))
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
                return Ok(result);
            }
            if rows.len() > 50 || page == 21 {
                return Err(Error::Unavailable);
            }
            for row in rows {
                let Value::Object(row) = row else {
                    return Err(Error::Unavailable);
                };
                let id = row
                    .get("id")
                    .and_then(number_value)
                    .ok_or(Error::Unavailable)?;
                if !ids.insert(id) {
                    return Err(Error::Unavailable);
                }
                result.push(row);
            }
        }
        Err(Error::Unavailable)
    }
}
fn number_value(value: &Value) -> Option<u64> {
    number(value).filter(|n| *n > 0 && *n <= i64::MAX as u64)
}
