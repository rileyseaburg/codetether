//! Internal merge execution primitive, not an HTTP API. The trusted workflow
//! supplies an operation, immutable merge intent, and a mandatory gate which
//! verifies current review, provenance, and GitHub evidence. Workspace permission
//! alone does not authorize a merge.
use super::github_publish::Gateway;
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_merges::{self, Admission},
};
use crate::{
    github::{client::Client, merge},
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub struct Message<'a> {
    pub operation: &'a str,
    pub merge: merge::Merge<'a>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Merged(merge::Receipt),
    Existing(String),
    Rejected(u16),
}
impl<A: Authenticate> Runtime<A> {
    pub fn execute_github_merge_checked(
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
        check_current()?;
        let admission = github_merges::reserve(
            &self.database,
            binding,
            message.operation,
            &message.merge,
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
        let response = client.merge_pull_request(&message.merge, || {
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
                merge::Error::Forbidden
            })
        });
        // A denied pre-send gate leaves the reservation in place. No automatic
        // retry is allowed to infer that a crashed process never sent anything.
        if let Some(error) = gate_error {
            return Err(error);
        }
        let (record, result) = match response {
            Ok(receipt) => (
                github_merges::Outcome::Merged(receipt.commit.clone()),
                Ok(Outcome::Merged(receipt)),
            ),
            Err(merge::Error::Rejected(status)) => (
                github_merges::Outcome::Rejected(status),
                Ok(Outcome::Rejected(status)),
            ),
            Err(merge::Error::OutcomeUnknown) => {
                (github_merges::Outcome::Unknown, Err(Error::OutcomeUnknown))
            }
            Err(merge::Error::Invalid) => return Err(Error::Invalid),
            Err(merge::Error::Forbidden) => return Err(Error::Forbidden),
        };
        // Recording a known remote result uses the private reservation capability;
        // revoking the sender cannot erase evidence of an already performed PUT.
        github_merges::finish(&self.database, &ticket, record)
            .map_err(|_| Error::OutcomeUnknown)?;
        result
    }
}
