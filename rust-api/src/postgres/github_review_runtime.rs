//! Publish completed native reviews only against their admitted commit.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, text},
    github_inbox::Binding,
    github_publish::Gateway,
    github_review_completed,
    github_review_publish::{Message, Outcome as Publication},
};
use crate::{
    github::{
        client::{Client, Error as Remote},
        review::Review,
    },
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    Stale(String),
    Unverified(String),
    Published(String),
    Pending { task: String, state: String },
}
impl<A: Authenticate> Runtime<A> {
    pub fn report_github_review(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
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
        let read = || {
            github_review_completed::next(&self.database, binding, |w| {
                self.authorize_github_workspace(binding, credential, subject, w)
            })
        };
        let Some(candidate) = read()? else {
            return Ok(Outcome::Idle);
        };
        let now = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        let check = || {
            gateway
                .token
                .bearer(&now()?)
                .map_err(|_| Error::Unavailable)?;
            if read()?.as_ref() != Some(&candidate) {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let client = Client::new(
            gateway.address,
            gateway
                .token
                .bearer(&now()?)
                .map_err(|_| Error::Unavailable)?,
            binding.repository,
        )
        .map_err(|_| Error::Invalid)?;
        let mut denied = None;
        let remote = client.pull_request(candidate.number, || {
            check().map_err(|e| {
                denied = Some(e);
                Remote::Forbidden
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        let pr = match remote {
            Ok(pr) => pr,
            Err(Remote::Snapshot(_)) => return Ok(Outcome::Unverified(candidate.task)),
            Err(Remote::Forbidden) => return Err(Error::Forbidden),
            Err(_) => return Err(Error::Unavailable),
        };
        if pr.head_sha != candidate.head || pr.work_branch != candidate.branch {
            return Ok(Outcome::Stale(candidate.task));
        }
        check()?;
        let operation = format!("review:{}", candidate.task);
        let message = Message {
            operation: &operation,
            review: Review {
                number: candidate.number,
                commit: &candidate.head,
                body: &candidate.publication.body,
                event: candidate.publication.event,
            },
        };
        let outcome =
            self.publish_github_review_checked(binding, gateway, &message, credential, check)?;
        Ok(match outcome {
            Publication::Sent(_) => Outcome::Published(candidate.task),
            Publication::Existing(state) if state == "sent" => Outcome::Published(candidate.task),
            Publication::Existing(state) => Outcome::Pending {
                task: candidate.task,
                state,
            },
            Publication::Rejected(status) => Outcome::Pending {
                task: candidate.task,
                state: format!("rejected:{status}"),
            },
        })
    }
}
