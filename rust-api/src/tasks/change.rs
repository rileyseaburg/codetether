use crate::{
    protocol::models::{Message, OperationalStatus, Progress, Task},
    task_state::TaskState,
    timestamp::Timestamp,
};

/// Domain changes evaluated in Rust and committed by a repository transaction.
#[derive(Clone)]
pub enum Change {
    Cancel,
    Status {
        status: OperationalStatus,
        message: Option<Message>,
        progress: Option<Progress>,
    },
    Claim {
        worker: String,
    },
    Release {
        worker: String,
    },
}
impl Change {
    /// Apply the existing manager's lifecycle rules to a transaction snapshot.
    /// False means an ownership/state precondition was not satisfied.
    pub fn apply(&self, task: &mut Task, now: &Timestamp) -> bool {
        match self {
            Self::Cancel => {
                if task.status.canonical().is_terminal() {
                    return false;
                }
                task.status = OperationalStatus::State(TaskState::Cancelled);
            }
            Self::Status {
                status,
                message,
                progress,
            } => {
                let current = task.status.canonical();
                let next = status.canonical();
                if current != next && !current.can_transition_to(next) {
                    return false;
                }
                task.status = *status;
                if let Some(progress) = progress {
                    task.progress = Some(*progress);
                }
                if let Some(message) = message {
                    task.messages.get_or_insert_default().push(message.clone());
                }
            }
            Self::Claim { worker } => {
                if task.status != OperationalStatus::Pending {
                    return false;
                }
                task.status = OperationalStatus::State(TaskState::Working);
                task.worker_id = Some(worker.clone());
                task.claimed_at = Some(now.clone());
            }
            Self::Release { worker } => {
                if task.status != OperationalStatus::State(TaskState::Working)
                    || task.worker_id.as_ref() != Some(worker)
                {
                    return false;
                }
                task.status = OperationalStatus::Pending;
                task.worker_id = None;
                task.claimed_at = None;
            }
        }
        task.updated_at = now.clone();
        true
    }
}
