//! Fresh remote proof and authenticated admission for a specific completed review.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_admission::Admitted,
    github_fix_admission,
    github_inbox::Binding,
    github_publish::Gateway,
    github_review_completed::{self, Completed},
    usage::Config,
};
use crate::{
    github::{
        client::{Client, Error as Remote},
        completion::Error as ProofError,
    },
    http::Request,
    json::Object,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
fn read(
    config: &Config,
    binding: &Binding<'_>,
    task: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Completed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let row=one(&mut c,"SELECT jsonb_build_object('task',t.id,'run',r.id,'result',t.result,'error',t.error,'metadata',j.metadata) FROM github_review_admissions j JOIN tasks t ON t.id=j.task_id AND t.tenant_id=j.tenant_id AND t.workspace_id=j.workspace_id JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=j.tenant_id WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4 AND t.id=$5 AND t.status='completed' AND r.status='completed'",&[Some(binding.tenant),Some(&binding.installation.to_string()),Some(binding.repository),Some(binding.workspace),Some(task)])?.ok_or(Error::Conflict)?;
    let result = github_review_completed::completed(&row, binding)?;
    if !matches!(
        result.publication.verdict,
        Some("CHANGES_REQUESTED" | "BLOCKED")
    ) {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Admitted(Admitted),
    Stale,
    Unverified,
}
impl<A: Authenticate> Runtime<A> {
    pub fn admit_github_fix(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        review_task: &str,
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
            read(&self.database, binding, review_task, |w| {
                self.authorize_github_workspace(binding, credential, subject, w)
            })
        };
        let candidate = read()?;
        let now = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        let check = || {
            gateway
                .token
                .bearer(&now()?)
                .map_err(|_| Error::Unavailable)?;
            if read()? != candidate {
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
        let proof = client.pull_request_proof(candidate.number, || {
            check().map_err(|e| {
                denied = Some(e);
                Remote::Forbidden
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        let proof = match proof {
            Ok(proof) => proof,
            Err(ProofError::Remote(Remote::Forbidden)) => return Err(Error::Forbidden),
            Err(ProofError::Remote(Remote::Unavailable)) => return Err(Error::Unavailable),
            Err(_) => return Ok(Outcome::Unverified),
        };
        if proof.head != candidate.head || proof.branch != candidate.branch {
            return Ok(Outcome::Stale);
        }
        check()?;
        let admitted = github_fix_admission::admit(
            &self.database,
            binding,
            review_task,
            &proof,
            &now()?,
            |w| {
                gateway
                    .token
                    .bearer(&now()?)
                    .map_err(|_| Error::Unavailable)?;
                self.authorize_github_workspace(binding, credential, subject, w)
            },
        )?;
        Ok(Outcome::Admitted(admitted))
    }
}
