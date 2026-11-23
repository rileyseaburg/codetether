//! Check publication values derived from trusted admission metadata, never from
//! the worker-controlled metadata embedded in a task result.
use super::{
    check_output, check_redaction,
    check_run::{Check, Conclusion, State},
    checkout,
};
use crate::{
    json::{Object, Value},
    timestamp::{ProtoTimestamp, Timestamp},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    InProgress,
    Completed,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub name: String,
    pub external_id: String,
    pub head: String,
    pub state: State,
    pub details_url: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub output: check_output::Output,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    OutputLimit,
}
fn text<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s),
        _ => None,
    }
}
fn timestamp(task: &Object, meta: &Object, key: &str, now: &Timestamp) -> Result<String, Error> {
    let time = match meta.get(key).or_else(|| task.get(key)) {
        None | Some(Value::Null) => now.clone(),
        Some(Value::String(s)) if s.is_empty() => now.clone(),
        Some(v) => Timestamp::from_value(v).map_err(|_| Error::Invalid)?,
    };
    Ok(ProtoTimestamp::from_stored(&time)
        .map_err(|_| Error::Invalid)?
        .as_str()
        .into())
}
pub fn build(task: &Object, meta: &Object, phase: Phase, now: &Timestamp) -> Result<Plan, Error> {
    let repo = text(meta, "github_repo").ok_or(Error::Invalid)?;
    checkout::repository(repo).map_err(|_| Error::Invalid)?;
    let id = text(task, "id").ok_or(Error::Invalid)?;
    if id.len() > 255 || id.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let head = ["github_check_head_sha", "pr_head_sha", "head_sha"]
        .iter()
        .find_map(|key| text(meta, key))
        .ok_or(Error::Invalid)?;
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let stage = text(meta, "workflow_stage")
        .or_else(|| text(task, "agent_type"))
        .unwrap_or("task");
    let name = format!(
        "CodeTether / {}",
        check_redaction::markdown(stage, 60).map_err(|_| Error::OutputLimit)?
    );
    let state = match phase {
        Phase::Queued => State::Queued,
        Phase::InProgress => State::InProgress,
        Phase::Completed => State::Completed(
            match text(task, "status")
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "completed" | "success" => Conclusion::Success,
                "failed" | "failure" | "error" => Conclusion::Failure,
                "cancelled" | "canceled" => Conclusion::Cancelled,
                "timed_out" | "timeout" => Conclusion::TimedOut,
                "skipped" => Conclusion::Skipped,
                "action_required" => Conclusion::ActionRequired,
                _ => Conclusion::Neutral,
            },
        ),
    };
    let mut details_url = format!("https://github.com/{repo}");
    for (key, path) in [("pr_number", "pull"), ("issue_number", "issues")] {
        if let Some(value) = meta.get(key).filter(|v| !matches!(v, Value::Null)) {
            let number = match value {
                Value::Number(n) => n.as_str().parse::<u64>().ok(),
                Value::String(s) => s.parse::<u64>().ok(),
                _ => None,
            }
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
            details_url.push_str(&format!("/{path}/{number}"));
            break;
        }
    }
    let completed = phase == Phase::Completed;
    Ok(Plan {
        name,
        external_id: id.into(),
        head: head.to_ascii_lowercase(),
        state,
        details_url,
        started_at: if completed {
            None
        } else {
            Some(timestamp(task, meta, "started_at", now)?)
        },
        completed_at: if completed {
            Some(timestamp(task, meta, "completed_at", now)?)
        } else {
            None
        },
        output: check_output::render(task, meta).map_err(|_| Error::OutputLimit)?,
    })
}
impl Plan {
    pub fn check<'a>(&'a self, app_slug: &'a str) -> Check<'a> {
        Check {
            name: &self.name,
            external_id: &self.external_id,
            head: &self.head,
            app_slug,
            state: self.state,
            title: &self.output.title,
            summary: &self.output.summary,
            text: &self.output.text,
            details_url: Some(&self.details_url),
            started_at: self.started_at.as_deref(),
            completed_at: self.completed_at.as_deref(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn object(s: &str) -> Object {
        match crate::json::parse(s).unwrap() {
            Value::Object(o) => o,
            _ => panic!(),
        }
    }
    #[test]
    fn trusted_routing_state_and_normalized_times() {
        let task = object(
            r#"{"id":"task-1","status":"timeout","completed_at":"2026-11-23T04:05:06+02:00","metadata":{"github_repo":"attacker/repo"}}"#,
        );
        let meta = object(
            r#"{"github_repo":"owner/repo","pr_number":42,"issue_number":12,"head_sha":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","workflow_stage":"review","github_issue_url":"https://user:secret@attacker.test"}"#,
        );
        let now = Timestamp::from_epoch_seconds(0.0).unwrap();
        let plan = build(&task, &meta, Phase::Completed, &now).unwrap();
        assert_eq!(plan.state, State::Completed(Conclusion::TimedOut));
        assert_eq!(plan.completed_at.as_deref(), Some("2026-11-23T02:05:06Z"));
        assert_eq!(plan.details_url, "https://github.com/owner/repo/pull/42");
        assert_eq!(plan.head, "a".repeat(40));
        assert_eq!(plan.check("app").name, "CodeTether / review");
        for phase in [Phase::Queued, Phase::InProgress] {
            let plan = build(&task, &meta, phase, &now).unwrap();
            assert_eq!(plan.started_at.as_deref(), Some("1970-01-01T00:00:00Z"));
            assert_eq!(plan.completed_at, None);
        }
    }
    #[test]
    fn invalid_proofs_and_times_are_rejected() {
        let task = object(r#"{"id":"task-1","status":"completed"}"#);
        let meta = object(
            r#"{"github_repo":"owner/repo","head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
        );
        let now = Timestamp::from_epoch_seconds(0.0).unwrap();
        for (key, value) in [
            ("head_sha", "bad"),
            ("github_repo", "../repo"),
            ("completed_at", "tomorrow"),
            ("pr_number", "-1"),
        ] {
            let mut bad = meta.clone();
            bad.insert(key.into(), Value::String(value.into()));
            assert_eq!(
                build(&task, &bad, Phase::Completed, &now),
                Err(Error::Invalid)
            );
        }
    }
}
