use crate::task_state::TaskState;

/// Retains the legacy pending storage value while projecting it as submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationalStatus {
    Pending,
    State(TaskState),
}
impl OperationalStatus {
    /// Parse the exact enum spellings accepted by the Python Task model.
    pub fn parse(value: &str) -> Option<Self> {
        if value == "pending" {
            return Some(Self::Pending);
        }
        TaskState::from_internal(value)
            .filter(|state| state.as_str() == value)
            .map(Self::State)
    }
    /// State to expose to A2A clients.
    pub fn canonical(self) -> TaskState {
        match self {
            Self::Pending => TaskState::Submitted,
            Self::State(state) => state,
        }
    }
    /// Original operational storage value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::State(state) => state.as_str(),
        }
    }
}
