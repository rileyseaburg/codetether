//! One authorized GitHub inbox step. Network reads are outside DB transactions.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_admission::{self, Admitted},
    github_inbox::Binding,
    github_pending,
};
use crate::{
    github::{
        client::{Client, Error as ClientError},
        installation_token::Token,
    },
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::net::SocketAddr;
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    NeedsGuidance { digest: String, number: u64 },
    ExistingPullRequest { digest: String, number: u64 },
    Admitted(Admitted),
}
impl<A: Authenticate> Runtime<A> {
    /// Gateway, token and binding are supplied by trusted integration configuration.
    /// Guidance/existing-PR outcomes remain pending until their notices are handled.
    pub fn process_github_task(
        &self,
        binding: &Binding<'_>,
        address: SocketAddr,
        token: &Token,
        credential: &Request,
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
        };
        let pending = github_pending::list(&self.database, binding, 1, |w| {
            self.authorize_github_workspace(binding, credential, subject, w)
        })?;
        let Some(event) = pending.into_iter().next() else {
            return Ok(Outcome::Idle);
        };
        if !event.fix_requested {
            return Ok(Outcome::NeedsGuidance {
                digest: event.digest,
                number: event.number,
            });
        };
        let current = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        let client = Client::new(
            address,
            token.bearer(&current()?).map_err(|_| Error::Unavailable)?,
            binding.repository,
        )
        .map_err(|_| Error::Invalid)?;
        let mut authorization_error = None;
        let mut authorize = || {
            let check = || {
                token.bearer(&current()?).map_err(|_| Error::Unavailable)?;
                let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
                command(&mut c, "BEGIN", Transaction::InTransaction)?;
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
                authorization_error = Some(e);
                ClientError::Forbidden
            })
        };
        let fetched = if event.pull_request {
            client.pull_request(event.number, &mut authorize)
        } else {
            client.issue(event.number, &mut authorize)
        };
        if let Some(error) = authorization_error {
            return Err(error);
        };
        let checkout = match fetched {
            Ok(checkout) => checkout,
            Err(ClientError::OpenPullRequest(number)) => {
                return Ok(Outcome::ExistingPullRequest {
                    digest: event.digest,
                    number,
                });
            }
            Err(ClientError::Invalid) => return Err(Error::Invalid),
            Err(ClientError::Forbidden) => return Err(Error::Forbidden),
            Err(ClientError::Snapshot(_)) => return Err(Error::Conflict),
            Err(ClientError::Unavailable) => return Err(Error::Unavailable),
        };
        let admitted = github_admission::admit(
            &self.database,
            binding,
            &event.digest,
            &checkout,
            &current()?,
            |workspace| self.authorize_github_workspace(binding, credential, subject, workspace),
        )?;
        Ok(Outcome::Admitted(admitted))
    }
}
