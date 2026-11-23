//! Authorized single-attempt publication. This is an internal integration API;
//! operation keys and messages must be derived by the workflow, not HTTP callers.
use super::github_publish::Gateway;
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_reviews::{self, Admission},
};
use crate::{
    github::{client::Client, review},
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub struct Message<'a> {
    pub operation: &'a str,
    pub review: review::Review<'a>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent(review::Receipt),
    Existing(String),
    Rejected(u16),
}
impl<A: Authenticate> Runtime<A> {
    pub fn publish_github_review(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        self.publish_github_review_checked(binding, gateway, message, credential, || Ok(()))
    }
    pub(super) fn publish_github_review_checked(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        credential: &Request,
        mut check_current: impl FnMut() -> Result<(), Error>,
    ) -> Result<Outcome, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?;
        if text(&user, "tenant_id")? != Some(binding.tenant) {
            return Err(Error::Forbidden);
        }
        let current = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        let client = Client::new(
            gateway.address,
            gateway
                .token
                .bearer(&current()?)
                .map_err(|_| Error::Unavailable)?,
            binding.repository,
        )
        .map_err(|_| Error::Invalid)?;
        let admission = github_reviews::reserve(
            &self.database,
            binding,
            message.operation,
            &message.review,
            |workspace| {
                gateway
                    .token
                    .bearer(&current()?)
                    .map_err(|_| Error::Unavailable)?;
                self.authorize_github_workspace(binding, credential, subject, workspace)
            },
        )?;
        let ticket = match admission {
            Admission::Existing(state) => return Ok(Outcome::Existing(state)),
            Admission::Send(ticket) => ticket,
        };
        let mut gate_error = None;
        let response = client.post_review(&message.review, || {
            let mut check = || {
                check_current()?;
                gateway
                    .token
                    .bearer(&current()?)
                    .map_err(|_| Error::Unavailable)?;
                let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
                command(&mut c, "BEGIN", Transaction::InTransaction)?;
                c.query("SET LOCAL lock_timeout='5s'", &[])
                    .map_err(|_| Error::Unavailable)?;
                let workspace = one(
                    &mut c,
                    "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
                    &[Some(binding.workspace), Some(binding.tenant)],
                )?
                .ok_or(Error::Forbidden)?;
                self.authorize_github_workspace(binding, credential, subject, &workspace)?;
                command(&mut c, "COMMIT", Transaction::Idle)
            };
            check().map_err(|e| {
                gate_error = Some(e);
                review::Error::Forbidden
            })
        });
        // A denied pre-send gate leaves the reservation in place. No automatic
        // retry is allowed to infer that a crashed process never sent anything.
        if let Some(error) = gate_error {
            return Err(error);
        }
        let (record, result) = match response {
            Ok(receipt) => (
                github_reviews::Outcome::Sent(receipt.id),
                Ok(Outcome::Sent(receipt)),
            ),
            Err(review::Error::Rejected(status)) => (
                github_reviews::Outcome::Rejected(status),
                Ok(Outcome::Rejected(status)),
            ),
            Err(review::Error::OutcomeUnknown) => {
                (github_reviews::Outcome::Unknown, Err(Error::OutcomeUnknown))
            }
            Err(review::Error::Invalid) => return Err(Error::Invalid),
            Err(review::Error::Forbidden) => return Err(Error::Forbidden),
        };
        // Recording a known remote result uses the private reservation capability;
        // revoking the sender cannot erase evidence of an already performed POST.
        github_reviews::finish(&self.database, &ticket, record)
            .map_err(|_| Error::OutcomeUnknown)?;
        result
    }
}
