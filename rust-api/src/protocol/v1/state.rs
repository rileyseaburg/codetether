//! A2A 1.0 task states; interrupted work is distinct from terminal work.
use super::{ModelError, error};
use crate::json::Value;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Submitted,
    Working,
    Completed,
    Failed,
    Canceled,
    InputRequired,
    Rejected,
    AuthRequired,
}
impl TaskState {
    pub fn from_value(value: &Value) -> Result<Self, ModelError> {
        let states = [
            Self::Submitted,
            Self::Working,
            Self::Completed,
            Self::Failed,
            Self::Canceled,
            Self::InputRequired,
            Self::Rejected,
            Self::AuthRequired,
        ];
        states
            .into_iter()
            .enumerate()
            .find_map(|(index, state)| {
                let matches = match value {
                    Value::String(name) => name == state.name(),
                    Value::Number(number) => number.as_str() == (index + 1).to_string(),
                    _ => false,
                };
                matches.then_some(state)
            })
            .ok_or_else(|| error("state", "recognized task state required"))
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Submitted => "TASK_STATE_SUBMITTED",
            Self::Working => "TASK_STATE_WORKING",
            Self::Completed => "TASK_STATE_COMPLETED",
            Self::Failed => "TASK_STATE_FAILED",
            Self::Canceled => "TASK_STATE_CANCELED",
            Self::InputRequired => "TASK_STATE_INPUT_REQUIRED",
            Self::Rejected => "TASK_STATE_REJECTED",
            Self::AuthRequired => "TASK_STATE_AUTH_REQUIRED",
        }
    }
    pub fn to_value(self) -> Value {
        Value::String(self.name().into())
    }
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }
    pub fn is_interrupted(self) -> bool {
        matches!(self, Self::InputRequired | Self::AuthRequired)
    }
}
