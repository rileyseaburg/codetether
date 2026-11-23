//! Authorized single-attempt publication. This is an internal integration API;
//! operation keys and messages must be derived by the workflow, not HTTP callers.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_comments::{self, Admission},
    github_inbox::Binding,
};
use crate::{
    github::{client::Client, comment, installation_token::Token},
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::net::SocketAddr;
pub struct Gateway<'a> {
    pub address: SocketAddr,
    pub token: &'a Token,
}
pub struct Message<'a> {
    pub operation: &'a str,
    pub number: u64,
    pub body: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent(comment::Receipt),
    Existing(String),
    Rejected(u16),
}
impl<A: Authenticate> Runtime<A> {
    pub fn publish_github_comment(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        credential: &Request,
    ) -> Result<Outcome, Error> {
        self.publish_github_comment_checked(binding, gateway, message, credential, None)
    }
    pub(super) fn publish_github_comment_checked(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        credential: &Request,
        expected_status: Option<&str>,
    ) -> Result<Outcome, Error> {
        self.publish_github_comment_guarded(
            binding,
            gateway,
            message,
            credential,
            expected_status,
            || Ok(()),
        )
    }
    pub(super) fn publish_github_comment_guarded(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        message: &Message<'_>,
        credential: &Request,
        expected_status: Option<&str>,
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
        let admission = github_comments::reserve_checked(
            &self.database,
            binding,
            message.operation,
            message.number,
            message.body,
            expected_status,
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
        let response = client.post_issue_comment(message.number, message.body, || {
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
                comment::Error::Forbidden
            })
        });
        // A denied pre-send gate leaves the reservation in place. No automatic
        // retry is allowed to infer that a crashed process never sent anything.
        if let Some(error) = gate_error {
            return Err(error);
        }
        let (record, result) = match response {
            Ok(receipt) => (
                github_comments::Outcome::Sent(receipt.id),
                Ok(Outcome::Sent(receipt)),
            ),
            Err(comment::Error::Rejected(status)) => (
                github_comments::Outcome::Rejected(status),
                Ok(Outcome::Rejected(status)),
            ),
            Err(comment::Error::OutcomeUnknown) => (
                github_comments::Outcome::Unknown,
                Err(Error::OutcomeUnknown),
            ),
            Err(comment::Error::Invalid) => return Err(Error::Invalid),
            Err(comment::Error::Forbidden) => return Err(Error::Forbidden),
        };
        // Recording a known remote result uses the private reservation capability;
        // revoking the sender cannot erase evidence of an already performed POST.
        github_comments::finish(&self.database, &ticket, record)
            .map_err(|_| Error::OutcomeUnknown)?;
        result
    }
}
