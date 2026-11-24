//! Authorized, read-only discovery of recoverable legacy delivery records.
//! A candidate is only a snapshot: admission must repeat these checks atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::legacy_recovery::Delivery,
    json::{Object, Value},
};

#[derive(Debug, PartialEq)]
pub struct Candidate {
    pub delivery: Delivery,
    // Retain the exact observed row for subsequent revalidation, not just its key.
    record: Object,
}
#[derive(Debug, PartialEq)]
pub enum Assessment {
    Missing,
    Blocked(&'static str),
    Candidate(Candidate),
}
/// No schema creation, receipt mutation or provider access occurs in discovery.
pub fn inspect(
    config: &Config,
    binding: &Binding<'_>,
    key: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Assessment, Error> {
    if [
        binding.tenant,
        binding.workspace,
        binding.worker,
        binding.model,
    ]
    .iter()
    .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
        || matches!(binding.workspace, "global" | "__pending__")
        || key.len() > 2048
        || key.chars().any(char::is_control)
        || !key.starts_with(&format!("{}#", binding.repository))
    {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .map_err(|_| Error::Unavailable)?;
    c.query("SET LOCAL statement_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let exists = one(
        &mut c,
        "SELECT jsonb_build_object('exists',to_regclass('forgejo_webhook_deliveries') IS NOT NULL)",
        &[],
    )?
    .ok_or(Error::Unavailable)?;
    let mut inspect_row = || -> Result<Assessment, Error> {
        if exists.get("exists") != Some(&Value::Bool(true)) {
            return Ok(Assessment::Missing);
        }
        let Some(record) = one(
            &mut c,
            "SELECT to_jsonb(d) FROM forgejo_webhook_deliveries d WHERE delivery_key=$1",
            &[Some(key)],
        )?
        else {
            return Ok(Assessment::Missing);
        };
        let repository = text(&record, "repo")?.ok_or(Error::Invalid)?;
        if repository != binding.repository {
            return Err(Error::Forbidden);
        }
        let number = match record.get("issue_number") {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        let event = text(&record, "event")?.ok_or(Error::Invalid)?;
        let delivery =
            Delivery::from_record(repository, number, event, key).map_err(|_| Error::Invalid)?;
        if super::forgejo_recovery_runtime::paused(repository, number) {
            return Err(Error::Conflict);
        }
        // The old table has no tenant column. Only the explicitly enrolled
        // repository may be inspected; return no task IDs or foreign metadata.
        let local=one(&mut c,"SELECT jsonb_build_object('exists',EXISTS(SELECT 1 FROM tasks WHERE (tenant_id=$1 OR tenant_id IS NULL) AND metadata->>'source'='forgejo-webhook' AND metadata->>'repo'=$2 AND metadata->>'issue_number'=$3))",&[Some(binding.tenant),Some(repository),Some(&number.to_string())])?.ok_or(Error::Unavailable)?;
        if local.get("exists") == Some(&Value::Bool(true)) {
            return Ok(Assessment::Blocked("existing-work"));
        }
        let legacy=one(&mut c,"SELECT jsonb_build_object('exists',EXISTS(SELECT 1 FROM forgejo_webhook_inbox WHERE context->>'repo'=$1 AND context->>'number'=$2))",&[Some(repository),Some(&number.to_string())])?.ok_or(Error::Unavailable)?;
        if legacy.get("exists") == Some(&Value::Bool(true)) {
            return Ok(Assessment::Blocked("existing-legacy-receipt"));
        }
        if let Some(native) = one(
            &mut c,
            "SELECT to_jsonb(r) FROM forgejo_issue_inbox r WHERE tenant_id=$1 AND repository=$2 AND context->>'number'=$3 ORDER BY delivery_key LIMIT 1",
            &[
                Some(binding.tenant),
                Some(repository),
                Some(&number.to_string()),
            ],
        )? {
            if text(&native, "workspace_id")? != Some(binding.workspace)
                || text(&native, "worker")? != Some(binding.worker)
                || text(&native, "model")? != Some(binding.model)
            {
                return Err(Error::Conflict);
            }
            return Ok(Assessment::Blocked("existing-native-receipt"));
        }
        Ok(Assessment::Candidate(Candidate { delivery, record }))
    };
    let result = inspect_row()?;
    authorize(&workspace)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(result)
}

impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    /// Discover a legacy delivery under the same service and OPA grants as intake.
    pub fn inspect_forgejo_legacy_delivery(
        &self,
        binding: &Binding<'_>,
        key: &str,
        credential: &crate::http::Request,
    ) -> Result<Assessment, Error> {
        let subject = self.issue_subject(binding, credential)?;
        inspect(&self.database, binding, key, |workspace| {
            self.authorize_issue_workspace(binding, credential, &subject, workspace)
        })
    }
}

pub struct Source<'a> {
    pub client: &'a crate::forgejo::legacy_recovery::Client,
    pub mentions: &'a crate::github::mention::Mentions,
    pub bot: &'a str,
}
pub enum Verification {
    Local(Assessment),
    ProviderRejected(&'static str),
    Eligible {
        candidate: Candidate,
        event: crate::forgejo::issue_event::Event,
    },
}
/// Dry-run verification releases database transactions before provider I/O.
/// Every provider boundary rechecks the exact legacy row and absence of work.
pub fn verify(
    config: &Config,
    binding: &Binding<'_>,
    key: &str,
    source: &Source<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Verification, Error> {
    use crate::forgejo::legacy_recovery::{Error as ProviderError, Outcome};
    let original = inspect(config, binding, key, &mut authorize)?;
    let Assessment::Candidate(candidate) = &original else {
        return Ok(Verification::Local(original));
    };
    let mut local_error = None;
    let result = source
        .client
        .inspect(&candidate.delivery, source.mentions, source.bot, || {
            let checked = inspect(config, binding, key, &mut authorize).and_then(|current| {
                if current == original {
                    Ok(())
                } else {
                    Err(Error::Conflict)
                }
            });
            checked.map_err(|error| {
                local_error = Some(error);
                ProviderError::Forbidden
            })
        });
    if let Some(error) = local_error {
        return Err(error);
    }
    match result.map_err(|error| match error {
        ProviderError::Invalid => Error::Invalid,
        ProviderError::Forbidden => Error::Forbidden,
        ProviderError::Unavailable => Error::Unavailable,
    })? {
        Outcome::Ineligible(reason) => Ok(Verification::ProviderRejected(reason)),
        Outcome::Eligible(event) => {
            let Assessment::Candidate(candidate) = original else {
                unreachable!()
            };
            Ok(Verification::Eligible { candidate, event })
        }
    }
}
impl<A: super::conversation_runtime::Authenticate> super::conversation_runtime::Runtime<A> {
    /// Authorize each local snapshot against the original verified service subject.
    pub fn verify_forgejo_legacy_delivery(
        &self,
        binding: &Binding<'_>,
        key: &str,
        source: &Source<'_>,
        credential: &crate::http::Request,
    ) -> Result<Verification, Error> {
        let subject = self.issue_subject(binding, credential)?;
        verify(&self.database, binding, key, source, |workspace| {
            self.authorize_issue_workspace(binding, credential, &subject, workspace)
        })
    }
}
