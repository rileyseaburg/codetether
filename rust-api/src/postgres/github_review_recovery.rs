//! Recover review publications using the persisted payload, never task metadata.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    github_inbox::Binding,
    github_publish::Gateway,
    github_review_publish::Message,
    usage::Config,
};
use crate::{
    github::review::{Event, Review},
    http::Request,
    json::Object,
    policy::access::IdentityVerifier,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Pending {
    pub operation: String,
    pub number: u64,
    pub commit: String,
    pub body: String,
    pub event: Event,
}
impl Pending {
    pub fn message(&self) -> Message<'_> {
        Message {
            operation: &self.operation,
            review: Review {
                number: self.number,
                commit: &self.commit,
                body: &self.body,
                event: self.event,
            },
        }
    }
}
pub fn pending(
    config: &Config,
    binding: &Binding<'_>,
    limit: u32,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Vec<Pending>, Error> {
    if !(1..=32).contains(&limit) {
        return Err(Error::Invalid);
    }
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
    let records = rows(
        &mut c,
        "SELECT to_jsonb(p) FROM github_review_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND workspace_id=$4 AND worker=$5 AND model=$6 AND state IN ('reserved','unknown') ORDER BY COALESCE(last_recovery_at,created_at),operation LIMIT $7::integer FOR UPDATE SKIP LOCKED",
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&limit.to_string()),
        ],
    )?;
    let result = records
        .iter()
        .map(|r| {
            let required = |key| {
                text(r, key)?
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .ok_or(Error::Invalid)
            };
            let number = match r.get("pr_number") {
                Some(crate::json::Value::Number(n)) => n
                    .as_str()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                    .ok_or(Error::Invalid)?,
                _ => return Err(Error::Invalid),
            };
            let event = match text(r, "event")? {
                Some("APPROVE") => Event::Approve,
                Some("REQUEST_CHANGES") => Event::RequestChanges,
                Some("COMMENT") => Event::Comment,
                _ => return Err(Error::Invalid),
            };
            Ok(Pending {
                operation: required("operation")?,
                number,
                commit: required("commit_sha")?,
                body: required("body")?,
                event,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    for record in &result {
        one(&mut c,"WITH updated AS (UPDATE github_review_publications SET last_recovery_at=clock_timestamp() WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 RETURNING operation) SELECT to_jsonb(updated) FROM updated",&[Some(binding.tenant),Some(&binding.installation.to_string()),Some(binding.repository),Some(&record.operation)])?.ok_or(Error::Unavailable)?;
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
#[derive(Debug)]
pub struct Recovery {
    pub operation: String,
    pub result: Result<Option<u64>, Error>,
}
impl<A: Authenticate> Runtime<A> {
    pub fn recover_github_reviews(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        app_slug: &str,
        credential: &Request,
        limit: u32,
    ) -> Result<Vec<Recovery>, Error> {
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
        let records = pending(&self.database, binding, limit, |w| {
            self.authorize_github_workspace(binding, credential, subject, w)
        })?;
        Ok(records
            .into_iter()
            .map(|record| {
                let result = self
                    .discover_github_review(
                        binding,
                        gateway,
                        &record.message(),
                        app_slug,
                        credential,
                    )
                    .map(|r| r.map(|r| r.id));
                Recovery {
                    operation: record.operation,
                    result,
                }
            })
            .collect())
    }
}
