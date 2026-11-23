//! Complete, commit-bound CI status evidence from Forgejo's combined-status API.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{Object, Value};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
impl Client {
    pub fn review_checks(
        &self,
        head: &str,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Vec<Object>, Error> {
        Ok(self.commit_checks(head, authorize)?.into_iter()
            .filter(|row| matches!(row.get("context"), Some(Value::String(context)) if !context.to_lowercase().contains("codetether")))
            .map(|row| ["context", "status", "description"].into_iter()
                .map(|key| (key.to_owned(),row.get(key).unwrap().clone())).collect())
            .collect())
    }
    pub(super) fn commit_checks(
        &self,
        head: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Vec<Object>, Error> {
        if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid);
        }
        let (repo, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let mut total = None;
        let mut ids = BTreeSet::new();
        let mut contexts = BTreeSet::new();
        let mut checks = Vec::new();
        let started = Instant::now();
        for page in 1..=100 {
            if started.elapsed() >= Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            authorize()?;
            let response = self
                .http
                .get_json(&format!(
                    "{repo}/commits/{head}/status?page={page}&limit=50"
                ))
                .map_err(|_| Error::Unavailable)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let row = object(response).map_err(|_| Error::Unavailable)?;
            let count = row
                .get("total_count")
                .and_then(number)
                .ok_or(Error::Unavailable)?;
            if count > 5000 || total.is_some_and(|old| old != count) {
                return Err(Error::Unavailable);
            }
            total = Some(count);
            let Some(Value::Array(statuses)) = row.get("statuses") else {
                return Err(Error::Unavailable);
            };
            let sha = match row.get("sha") {
                Some(Value::String(sha)) => sha.as_str(),
                None if count == 0 => "",
                _ => return Err(Error::Unavailable),
            };
            if (count > 0 || !sha.is_empty()) && !sha.eq_ignore_ascii_case(head) {
                return Err(Error::Unavailable);
            }
            if statuses.is_empty() {
                return if ids.len() as u64 == count {
                    Ok(checks)
                } else {
                    Err(Error::Unavailable)
                };
            }
            if statuses.len() > 50 {
                return Err(Error::Unavailable);
            }
            for status in statuses {
                let Value::Object(status) = status else {
                    return Err(Error::Unavailable);
                };
                let id = status
                    .get("id")
                    .and_then(number)
                    .filter(|id| *id > 0)
                    .ok_or(Error::Unavailable)?;
                let Some(Value::String(context)) = status.get("context") else {
                    return Err(Error::Unavailable);
                };
                let Some(Value::String(state)) = status.get("status") else {
                    return Err(Error::Unavailable);
                };
                let Some(Value::String(description)) = status.get("description") else {
                    return Err(Error::Unavailable);
                };
                if !ids.insert(id)
                    || !contexts.insert(context.clone())
                    || context.len() > 4096
                    || description.len() > 65536
                    || !matches!(
                        state.as_str(),
                        "pending" | "success" | "error" | "failure" | "warning" | "skipped"
                    )
                {
                    return Err(Error::Unavailable);
                }
                checks.push(status.clone());
            }
            if ids.len() as u64 > count {
                return Err(Error::Unavailable);
            }
        }
        Err(Error::Unavailable)
    }
}
