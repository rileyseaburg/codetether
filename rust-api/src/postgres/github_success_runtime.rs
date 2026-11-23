//! Verify and report a native GitHub build; worker text is not completion proof.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, text},
    github_inbox::Binding,
    github_publish::{Gateway, Message, Outcome as Publication},
    github_success,
};
use crate::{
    github::{
        client::{Client, Error as RemoteError},
        completion::{Error as ProofError, Proof},
    },
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    Rejected { task: String, reason: &'static str },
    Unverified { task: String, reason: &'static str },
    Reported { task: String, proof: Proof },
    Pending { task: String, state: String },
}
impl<A: Authenticate> Runtime<A> {
    pub fn report_github_success(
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
            github_success::next(&self.database, binding, |w| {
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
        let mut gate_error = None;
        let verified = client.verify_completion(&candidate.expected(), || {
            check().map_err(|e| {
                gate_error = Some(e);
                RemoteError::Forbidden
            })
        });
        if let Some(error) = gate_error {
            return Err(error);
        }
        let proof = match verified {
            Ok(proof) => proof,
            Err(error @ (ProofError::NoChanges | ProofError::MissingPullRequest)) => {
                use super::github_reject_completion::{Reason, reject};
                let reason = if matches!(error, ProofError::NoChanges) {
                    Reason::UnchangedHead
                } else {
                    Reason::MissingPullRequest
                };
                let label = reason.label();
                reject(&self.database, binding, &candidate, reason, |w| {
                    self.authorize_github_workspace(binding, credential, subject, w)
                })?;
                return Ok(Outcome::Rejected {
                    task: candidate.task,
                    reason: label,
                });
            }
            Err(ProofError::Invalid) => return Err(Error::Invalid),
            Err(ProofError::Remote(RemoteError::Unavailable)) => return Err(Error::Unavailable),
            Err(ProofError::Remote(RemoteError::Forbidden)) => return Err(Error::Forbidden),
            Err(error) => {
                return Ok(Outcome::Unverified {
                    task: candidate.task,
                    reason: match error {
                        ProofError::NoChanges => "unchanged-head",
                        ProofError::MissingPullRequest => "missing-pull-request",
                        ProofError::Mismatch => "inconsistent-branch",
                        _ => "invalid-pull-request",
                    },
                });
            }
        };
        check()?;
        super::github_review_admission::admit(
            &self.database,
            binding,
            &candidate,
            &proof,
            &now()?,
            |w| self.authorize_github_workspace(binding, credential, subject, w),
        )?;
        let mut end = candidate.result.len().min(40_000);
        while !candidate.result.is_char_boundary(end) {
            end -= 1
        }
        let result = &candidate.result[..end];
        let suffix = if end < candidate.result.len() {
            "\n\n[Output truncated]"
        } else {
            ""
        };
        let body = format!(
            "## CodeTether\n\nVerified task `{}` pushed commit `{}` to `{}`.\n\nPR #{}: {}\n\n{result}{suffix}",
            candidate.task, proof.head, proof.branch, proof.number, proof.url
        );
        let operation = format!("terminal:{}", candidate.task);
        match self.publish_github_comment_checked(
            binding,
            gateway,
            &Message {
                operation: &operation,
                number: candidate.number,
                body: &body,
            },
            credential,
            Some("completed"),
        )? {
            Publication::Sent(_) => Ok(Outcome::Reported {
                task: candidate.task,
                proof,
            }),
            Publication::Existing(state) if state == "sent" => Ok(Outcome::Reported {
                task: candidate.task,
                proof,
            }),
            Publication::Existing(state) => Ok(Outcome::Pending {
                task: candidate.task,
                state,
            }),
            Publication::Rejected(code) => Ok(Outcome::Pending {
                task: candidate.task,
                state: format!("rejected:{code}"),
            }),
        }
    }
}
