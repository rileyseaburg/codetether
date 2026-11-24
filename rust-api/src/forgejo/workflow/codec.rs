//! Version-one event representation for the private durable workflow journal.
use super::{Error, Event, Status, Verdict};
use crate::json::Value;
fn s(value: &str) -> Value {
    Value::String(value.into())
}
fn status(value: Status) -> &'static str {
    match value {
        Status::Completed => "completed",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
    }
}
fn verdict(value: Verdict) -> &'static str {
    match value {
        Verdict::Approved => "approved",
        Verdict::ChangesRequested => "changes_requested",
        Verdict::Blocked => "blocked",
        Verdict::Unknown => "unknown",
    }
}
impl Event {
    pub fn to_value(&self) -> Value {
        Value::Array(match self {
            Self::Dispatched(id) => vec![s("dispatched"), s(id)],
            Self::Terminal {
                task,
                status: st,
                verdict: v,
                review_owner,
            } => vec![
                s("terminal"),
                s(task),
                s(status(*st)),
                s(verdict(*v)),
                Value::Bool(*review_owner),
            ],
            Self::Triaged(v) => vec![s("triaged"), s(v)],
            Self::Published(v) => vec![s("published"), s(verdict(*v))],
            Self::ActivityFailed(v) => vec![s("activity_failed"), s(v)],
            Self::Cancel => vec![s("cancel")],
            Self::Retry => vec![s("retry")],
            Self::StageTimedOut => vec![s("stage_timed_out")],
            Self::Cancelled => vec![s("cancelled")],
            Self::Finalized => vec![s("finalized")],
            Self::RetryWindowElapsed => vec![s("retry_window_elapsed")],
        })
    }
    pub fn from_value(value: &Value) -> Result<Self, Error> {
        let Value::Array(values) = value else {
            return Err(Error::InvalidInput);
        };
        let result = match values.as_slice() {
            [Value::String(kind)] => match kind.as_str() {
                "cancel" => Self::Cancel,
                "retry" => Self::Retry,
                "stage_timed_out" => Self::StageTimedOut,
                "cancelled" => Self::Cancelled,
                "finalized" => Self::Finalized,
                "retry_window_elapsed" => Self::RetryWindowElapsed,
                _ => return Err(Error::InvalidInput),
            },
            [Value::String(kind), Value::String(v)] => {
                super::valid(v)?;
                match kind.as_str() {
                    "dispatched" => Self::Dispatched(v.clone()),
                    "triaged" => Self::Triaged(v.clone()),
                    "activity_failed" => Self::ActivityFailed(v.clone()),
                    "published" => Self::Published(parse_verdict(v)?),
                    _ => return Err(Error::InvalidInput),
                }
            }
            [
                Value::String(kind),
                Value::String(task),
                Value::String(st),
                Value::String(v),
                Value::Bool(owner),
            ] if kind == "terminal" => {
                super::valid(task)?;
                Self::Terminal {
                    task: task.clone(),
                    status: match st.as_str() {
                        "completed" => Status::Completed,
                        "failed" => Status::Failed,
                        "cancelled" => Status::Cancelled,
                        _ => return Err(Error::InvalidInput),
                    },
                    verdict: parse_verdict(v)?,
                    review_owner: *owner,
                }
            }
            _ => return Err(Error::InvalidInput),
        };
        Ok(result)
    }
}
fn parse_verdict(value: &str) -> Result<Verdict, Error> {
    match value {
        "approved" => Ok(Verdict::Approved),
        "changes_requested" => Ok(Verdict::ChangesRequested),
        "blocked" => Ok(Verdict::Blocked),
        "unknown" => Ok(Verdict::Unknown),
        _ => Err(Error::InvalidInput),
    }
}
