//! Workflow completion comments rendered from the durable state, not raw output.
use super::{Client, Error, TerminalComment};
use crate::forgejo::workflow::{Phase, Stage, State, Status};
pub struct WorkflowComment(TerminalComment);
impl WorkflowComment {
    pub fn new(remote: u64, state: &State) -> Result<Self, Error> {
        let Phase::Finalize { status, error } = state.phase() else {
            return Err(Error::Invalid);
        };
        let label = match status {
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        };
        let mut message =
            format!("## CodeTether Agent\n\nWorkflow finished with status `{label}`.");
        if *status == Status::Failed {
            if let Some(explanation) = explanation(error) {
                message.push_str(&format!("\n\n**Why:** {explanation}"));
            } else if !error.is_empty() {
                // Unknown runtime exception text must not become public output.
                if error
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                {
                    message.push_str(&format!("\n\n**Why:** stage error `{error}`."));
                } else {
                    message.push_str("\n\n**Why:** The workflow did not complete.");
                }
            }
            if !state.completed_stages().is_empty() {
                let stages = state
                    .completed_stages()
                    .iter()
                    .map(|stage| match stage {
                        Stage::Prepare => "prepare",
                        Stage::Code => "code",
                        Stage::Review => "review",
                        Stage::Fix => "fix",
                        Stage::Remediate => "review_remediation",
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                message.push_str(&format!("\n\nCompleted stages: {stages}."));
            }
            let task = state.active_task();
            if !task.is_empty() {
                if !task
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
                {
                    return Err(Error::Invalid);
                }
                message.push_str(&format!("\n\nLast CodeTether task: `{task}`."));
            }
        }
        Self::from_message(remote, state.attempt(), &message)
    }
    fn from_message(remote: u64, attempt: u32, message: &str) -> Result<Self, Error> {
        if remote == 0
            || remote > i64::MAX as u64
            || attempt == 0
            || message.is_empty()
            || message.len() > 60_000
            || message.contains("<!-- codetether-")
        {
            return Err(Error::Invalid);
        }
        // Keep the deployed marker even though the native runner is no longer Temporal.
        let marker = format!("<!-- codetether-temporal:{remote}:{attempt} -->");
        Ok(Self(TerminalComment {
            body: format!("{message}\n\n{marker}"),
            marker,
        }))
    }
    pub fn from_recorded(remote: u64, attempt: u32, body: &str) -> Result<Self, Error> {
        let suffix = format!("\n\n<!-- codetether-temporal:{remote}:{attempt} -->");
        Self::from_message(
            remote,
            attempt,
            body.strip_suffix(&suffix).ok_or(Error::Invalid)?,
        )
    }
    pub fn body(&self) -> &str {
        &self.0.body
    }
}
impl Client {
    pub fn find_workflow_comment(
        &self,
        issue: u64,
        comment: &WorkflowComment,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<u64>, Error> {
        self.find_comment(issue, &comment.0, true, authorize)
    }
    pub fn create_workflow_comment(
        &self,
        issue: u64,
        comment: &WorkflowComment,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<u64, Error> {
        self.create_terminal_comment(issue, &comment.0, authorize)
    }
}
fn explanation(error: &str) -> Option<&'static str> {
    Some(match error {
        "prepare_failed" => "The workspace preparation task did not complete.",
        "code_failed" => "The implementation task did not complete.",
        "forgejo_dispatch_review_failed" => {
            "CodeTether could not dispatch the review. This does not establish that the pull request is missing."
        }
        "review_blocked" => {
            "The reviewer could not complete the review because required access, tools, or evidence were unavailable. No coding remediation was scheduled."
        }
        "review_fix_no_progress" => {
            "The remediation task returned without advancing the PR head. The existing PR remains available; another review of the same commit was not scheduled."
        }
        "review_recovery_no_progress" => {
            "The coding harvester could not establish a new commit or newly successful exact-head validation. The existing review remains blocked; inspect the recovery task for the required operator action."
        }
        "review_already_exists" => {
            "A review task already exists for this PR head. No duplicate review was scheduled."
        }
        "review_pr_closed" => "The pull request is closed; no further review was scheduled.",
        "review_pr_missing" => "No pull request was found for the requested branch.",
        "review_failed" => "The pull-request review task did not complete.",
        "review_unresolved" => "The review finished without an approve or request-changes verdict.",
        "fix_failed" => "The review remediation task did not complete.",
        "fix_attempts_exhausted" => {
            "The review still requested changes after the maximum number of remediation attempts."
        }
        "workflow_exhausted" => "The workflow ran out of review/fix attempts.",
        "review_remediation_failed" => "The author remediation task did not complete.",
        _ => return None,
    })
}
