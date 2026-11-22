//! Task state and transitions ported from `a2a_server/a2a_types.py`.
//!
//! Terminal tasks cannot be restarted by a state transition. A retry must be
//! represented by another attempt rather than overwriting a terminal state.

/// The eight task states currently exposed by the Python API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Submitted,
    Working,
    Completed,
    Failed,
    Cancelled,
    InputRequired,
    Rejected,
    AuthRequired,
}

impl TaskState {
    /// Parse internal string state, preserving Python's lowercase normalization
    /// and the existing `pending` storage alias.
    pub fn from_internal(value: &str) -> Option<Self> {
        Some(match value.to_lowercase().as_str() {
            "submitted" | "pending" => Self::Submitted,
            "working" => Self::Working,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "input-required" => Self::InputRequired,
            "rejected" => Self::Rejected,
            "auth-required" => Self::AuthRequired,
            _ => return None,
        })
    }

    /// Return the stable protocol spelling, without storage aliases.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Submitted => "submitted",
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::InputRequired => "input-required",
            Self::Rejected => "rejected",
            Self::AuthRequired => "auth-required",
        }
    }

    /// Whether no further transition is allowed by the existing API contract.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Rejected
        )
    }

    /// All legal next states, preserving the Python transition table.
    pub fn next_states(self) -> &'static [Self] {
        use TaskState::*;
        match self {
            Submitted => &[
                Working,
                Completed,
                Failed,
                Cancelled,
                Rejected,
                InputRequired,
                AuthRequired,
            ],
            Working => &[Completed, Failed, Cancelled, InputRequired, AuthRequired],
            InputRequired | AuthRequired => &[Working, Completed, Failed, Cancelled],
            Completed | Failed | Cancelled | Rejected => &[],
        }
    }

    /// Check a proposed state change without mutating task storage.
    pub fn can_transition_to(self, next: Self) -> bool {
        self.next_states().contains(&next)
    }
}
