//! Approved-review merge orchestration. Live evidence and the immutable local
//! review are rechecked before reservation and immediately before submission.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_merge_execute::{Message, Outcome},
    github_merge_review,
    github_publish::Gateway,
};
use crate::{
    github::{
        client::{Client, Error as Remote},
        completion,
        merge::Merge,
    },
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};

// Preserve local authorization/database errors across the transport's gate.
fn read<T>(
    mut check: impl FnMut() -> Result<(), Error>,
    call: impl FnOnce(&mut dyn FnMut() -> Result<(), Remote>) -> Result<T, Remote>,
) -> Result<T, Error> {
    let mut denied = None;
    let result = call(&mut || {
        check().map_err(|e| {
            denied = Some(e);
            Remote::Forbidden
        })
    });
    if let Some(error) = denied {
        return Err(error);
    }
    result.map_err(|e| match e {
        Remote::Forbidden => Error::Forbidden,
        Remote::Unavailable => Error::Unavailable,
        _ => Error::Conflict,
    })
}
fn proof(
    client: &Client,
    number: u64,
    check: impl FnMut() -> Result<(), Error>,
) -> Result<completion::Proof, Error> {
    read(check, |gate| {
        client
            .pull_request_proof(number, gate)
            .map_err(|e| match e {
                completion::Error::Remote(error) => error,
                _ => Remote::Invalid,
            })
    })
}
impl<A: Authenticate> Runtime<A> {
    /// Internal automation entrypoint. `number` is checked against the immutable
    /// admission; neither worker metadata nor a supplied merge method is trusted.
    pub fn merge_github_review(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        review_task: &str,
        number: u64,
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
        }
        let now = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        let authorize = || {
            gateway
                .token
                .bearer(&now()?)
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
        authorize()?;
        let client = Client::new(
            gateway.address,
            gateway
                .token
                .bearer(&now()?)
                .map_err(|_| Error::Unavailable)?,
            binding.repository,
        )
        .map_err(|_| Error::Invalid)?;
        let initial = proof(&client, number, authorize)?;
        let prepare = |p: &completion::Proof| {
            github_merge_review::prepare(&self.database, binding, review_task, p, |w| {
                self.authorize_github_workspace(binding, credential, subject, w)
            })
        };
        let approved = prepare(&initial)?;
        let local = || {
            authorize()?;
            let current = prepare(&initial)?;
            if current.review_task != approved.review_task
                || current.review_run != approved.review_run
                || current.review_id != approved.review_id
                || current.plan.metadata != approved.plan.metadata
            {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let evidence = read(local, |gate| {
            client.merge_evidence(number, &initial.head, None, gate)
        })?;
        if !evidence.blockers.is_empty() {
            return Err(Error::Conflict);
        }
        let method = evidence.method.ok_or(Error::Conflict)?;
        let selected = method.as_str();
        let message = Message {
            operation: &format!("merge:{review_task}"),
            merge: Merge {
                number,
                head: &initial.head,
                method,
                title: &format!("Merge PR #{number}: CodeTether automated fix"),
                message: &format!("Approved by CodeTether reviewer task {review_task}."),
            },
        };
        self.execute_github_merge_checked(binding, gateway, &message, credential, || {
            let current = proof(&client, number, local)?;
            if current != initial {
                return Err(Error::Conflict);
            }
            let evidence = read(local, |gate| {
                client.merge_evidence(number, &initial.head, Some(selected), gate)
            })?;
            if !evidence.blockers.is_empty()
                || evidence.method.as_ref().map(|m| m.as_str()) != Some(selected)
            {
                return Err(Error::Conflict);
            }
            local()
        })
    }
}
