//! Lifecycle-aware Check creation/update using trusted admission snapshots and
//! previously confirmed native creation receipts. Never reads worker-supplied IDs.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_check_publish::{Message, Outcome},
    github_inbox::Binding,
    github_publish::Gateway,
    github_status_task::prepare_plan,
    usage::Config,
};
use crate::{
    github::check_run::Check,
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
enum Target {
    Send(Option<u64>),
    Existing(String),
}
fn number(row: &Object, key: &str) -> Result<Option<u64>, Error> {
    match row.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|v| *v > 0 && *v <= i64::MAX as u64)
            .map(Some)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn matches_identity(row: &Object, binding: &Binding<'_>, check: &Check<'_>) -> Result<(), Error> {
    for (key, value) in [
        ("workspace_id", binding.workspace),
        ("worker", binding.worker),
        ("model", binding.model),
        ("external_id", check.external_id),
        ("app_slug", check.app_slug),
        ("commit_sha", check.head),
    ] {
        if text(row, key)? != Some(value) {
            return Err(Error::Conflict);
        }
    }
    let Some(Value::Object(payload)) = row.get("payload") else {
        return Err(Error::Invalid);
    };
    if text(payload, "name")? != Some(check.name) {
        return Err(Error::Conflict);
    }
    Ok(())
}
fn target(
    config: &Config,
    binding: &Binding<'_>,
    operation: &str,
    check: &Check<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Target, Error> {
    check
        .payload(binding.repository, None)
        .map_err(|_| Error::Invalid)?;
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
    let installation = binding.installation.to_string();
    let previous = one(
        &mut c,
        "SELECT to_jsonb(p) FROM github_check_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR SHARE",
        &[
            Some(binding.tenant),
            Some(&installation),
            Some(binding.repository),
            Some(operation),
        ],
    )?;
    let selected = if let Some(row) = previous {
        matches_identity(&row, binding, check)?;
        let mut expected = check
            .payload(binding.repository, number(&row, "existing_id")?)
            .map_err(|_| Error::Invalid)?;
        let Some(Value::Object(mut recorded)) = row.get("payload").cloned() else {
            return Err(Error::Invalid);
        };
        // Only fallback clock values may differ on a later poll. The recorded
        // request remains authoritative and is never reissued by this branch.
        for key in ["started_at", "completed_at"] {
            expected.remove(key);
            recorded.remove(key);
        }
        if expected != recorded {
            return Err(Error::Conflict);
        }
        Target::Existing(text(&row, "state")?.ok_or(Error::Invalid)?.into())
    } else {
        let creation = one(
            &mut c,
            "SELECT to_jsonb(p) FROM github_check_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND external_id=$4 AND existing_id IS NULL FOR SHARE",
            &[
                Some(binding.tenant),
                Some(&installation),
                Some(binding.repository),
                Some(check.external_id),
            ],
        )?;
        match creation {
            None => Target::Send(None),
            Some(row) => {
                matches_identity(&row, binding, check)?;
                if text(&row, "state")? != Some("sent") {
                    return Err(Error::Conflict);
                }
                Target::Send(Some(number(&row, "check_id")?.ok_or(Error::Invalid)?))
            }
        }
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(selected)
}
impl<A: Authenticate> Runtime<A> {
    pub fn report_github_task_check(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        task_id: &str,
        app_slug: &str,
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
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let load = || {
            prepare_plan(&self.database, binding, task_id, &now, |w| {
                self.authorize_github_workspace(binding, credential, subject, w)
            })
        };
        let snapshot = load()?;
        let operation = format!("check:{}", snapshot.suffix);
        let check = snapshot.plan.check(app_slug);
        let existing = match target(&self.database, binding, &operation, &check, |w| {
            self.authorize_github_workspace(binding, credential, subject, w)
        })? {
            Target::Existing(state) => return Ok(Outcome::Existing(state)),
            Target::Send(existing) => existing,
        };
        let message = Message {
            operation: &operation,
            publication: check,
            existing,
        };
        self.publish_github_check_checked(binding, gateway, &message, credential, || {
            let current = load()?;
            if current.suffix != snapshot.suffix || current.plan != snapshot.plan {
                return Err(Error::Conflict);
            }
            Ok(())
        })
    }
}
