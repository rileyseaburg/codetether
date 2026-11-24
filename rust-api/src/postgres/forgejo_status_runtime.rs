//! Status operations share pinned service identity and workspace authorization.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    forgejo_issue_inbox::Binding,
    forgejo_status_admission::Sources,
    forgejo_status_scheduler::{self, Report},
};
use crate::{forgejo::status_event::Event, http::Request, timestamp::Timestamp};
impl<A: Authenticate> Runtime<A> {
    pub fn accept_forgejo_status(
        &self,
        b: &Binding<'_>,
        event: &Event,
        enabled: bool,
        credential: &Request,
    ) -> Result<bool, Error> {
        let subject = self.issue_subject(b, credential)?;
        super::forgejo_status_inbox::accept(&self.database, b, event, enabled, |row| {
            self.authorize_issue_workspace(b, credential, &subject, row)
        })
    }
    pub fn tick_forgejo_status(
        &self,
        b: &Binding<'_>,
        sources: &Sources<'_>,
        after: Option<&str>,
        now: &Timestamp,
        credential: &Request,
    ) -> Result<Report, Error> {
        let subject = self.issue_subject(b, credential)?;
        forgejo_status_scheduler::tick(&self.database, b, sources, after, now, |row| {
            self.authorize_issue_workspace(b, credential, &subject, row)
        })
    }
}
