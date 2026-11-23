//! Transport-independent decisions for the one-task Job supervisor.
//!
//! A successful child exit is not proof of task completion. Only a timely,
//! authenticated API observation may establish that outcome. The caller must
//! still confirm process-group shutdown before publishing success.

#[cfg(target_os = "linux")]
pub mod audit;

#[cfg(target_os = "linux")]
pub mod config;

#[cfg(target_os = "linux")]
pub mod polling;

#[cfg(target_os = "linux")]
pub mod process;

#[cfg(target_os = "linux")]
pub mod signals;

#[cfg(target_os = "linux")]
pub mod files;

#[cfg(target_os = "linux")]
pub mod runtime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    Queued,
    Assigned,
    Running,
    Working,
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Assigned => "assigned",
            Self::Running => "running",
            Self::Working => "working",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "queued" => Self::Queued,
            "assigned" => Self::Assigned,
            "running" => Self::Running,
            "working" => Self::Working,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    fn outcome(self) -> Option<Outcome> {
        match self {
            Self::Completed => Some(Outcome::Completed),
            Self::Failed => Some(Outcome::Failed),
            Self::Cancelled => Some(Outcome::Cancelled),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Failed,
    Cancelled,
    Terminated,
    DeadlineExceeded,
    WorkerExited,
    ShutdownUnconfirmed,
}

impl Outcome {
    pub fn diagnostic(self) -> &'static str {
        match self {
            Self::Completed => "task_completed",
            Self::Failed => "task_failed",
            Self::Cancelled => "task_cancelled",
            Self::Terminated => "job_terminated",
            Self::DeadlineExceeded => "job_deadline_exceeded",
            Self::WorkerExited => "worker_exited_before_terminal_task",
            Self::ShutdownUnconfirmed => "worker_shutdown_unconfirmed",
        }
    }

    /// Apply events that may have occurred while shutting down the worker.
    pub fn after_shutdown(self, confirmed: bool, terminated: bool) -> Self {
        if terminated {
            Self::Terminated
        } else if !confirmed {
            Self::ShutdownUnconfirmed
        } else {
            self
        }
    }
}

/// Evaluate an observation after the poll returns, using the current deadline
/// and signal state. An API response arriving at the deadline is too late.
pub fn decide(
    status: Option<TaskStatus>,
    terminated: bool,
    deadline_reached: bool,
    worker_exited: bool,
) -> Option<Outcome> {
    if terminated {
        return Some(Outcome::Terminated);
    }
    if deadline_reached {
        return Some(Outcome::DeadlineExceeded);
    }
    if let Some(outcome) = status.and_then(TaskStatus::outcome) {
        return Some(outcome);
    }
    worker_exited.then_some(Outcome::WorkerExited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_api_terminal_status_can_complete_a_job() {
        for value in [
            "pending",
            "queued",
            "assigned",
            "running",
            "working",
            "in_progress",
        ] {
            let status = TaskStatus::parse(value);
            assert!(status.is_some());
            assert_eq!(decide(status, false, false, false), None);
            assert_eq!(
                decide(status, false, false, true),
                Some(Outcome::WorkerExited)
            );
        }
        assert_eq!(
            decide(None, false, false, true),
            Some(Outcome::WorkerExited)
        );
        for (value, outcome) in [
            ("completed", Outcome::Completed),
            ("failed", Outcome::Failed),
            ("cancelled", Outcome::Cancelled),
        ] {
            for exited in [false, true] {
                assert_eq!(
                    decide(TaskStatus::parse(value), false, false, exited),
                    Some(outcome)
                );
            }
        }
        for value in ["", "Completed", "success", "completed\n", "canceled"] {
            assert_eq!(TaskStatus::parse(value), None);
        }
    }

    #[test]
    fn late_or_interrupted_completion_is_not_success() {
        let completed = Some(TaskStatus::Completed);
        for exited in [false, true] {
            assert_eq!(
                decide(completed, false, true, exited),
                Some(Outcome::DeadlineExceeded)
            );
            assert_eq!(
                decide(completed, true, true, exited),
                Some(Outcome::Terminated)
            );
            assert_eq!(
                decide(completed, true, false, exited),
                Some(Outcome::Terminated)
            );
        }
    }

    #[test]
    fn shutdown_must_be_confirmed_before_success() {
        assert_eq!(
            Outcome::Completed.after_shutdown(false, false),
            Outcome::ShutdownUnconfirmed
        );
        assert_eq!(
            Outcome::Completed.after_shutdown(true, false),
            Outcome::Completed
        );
        for confirmed in [false, true] {
            assert_eq!(
                Outcome::Completed.after_shutdown(confirmed, true),
                Outcome::Terminated
            );
        }
    }
}
