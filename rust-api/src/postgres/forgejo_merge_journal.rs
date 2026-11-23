//! One merge intent per tenant/repository/PR under the legacy global merge lock.
//! Keep this object alive through observation, intent commit, POST and receipt
//! commit. Drop closes its dedicated connection and releases the session lock.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_merge_context::Scope,
    usage::Config,
};
use crate::{
    forgejo::merge_transport::Receipt,
    json::{self, Object, Value},
};
pub struct Journal {
    connection: Session,
    tenant: String,
    repository: String,
    number: String,
    binding: Value,
    uncertain: bool,
}
impl Journal {
    pub fn open(
        config: &Config,
        scope: &Scope<'_>,
        api_base: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Self, Error> {
        crate::forgejo::owner_identity::identities(scope.repository, scope.number, scope.head)
            .map_err(|_| Error::Invalid)?;
        let base = api_base.trim_end_matches('/');
        if scope.tenant.is_empty()
            || scope.issue == 0
            || scope.native_task == 0
            || scope.issue > i64::MAX as u64
            || scope.native_task > i64::MAX as u64
            || base.len() > 8192
            || !(base.starts_with("https://") || base.starts_with("http://"))
            || base.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Invalid);
        }
        authorize()?;
        let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let key = format!(
            "forgejo-automerge:{base}:{}:{}",
            scope.repository, scope.number
        );
        let locked = one(
            &mut connection,
            "SELECT jsonb_build_object('locked',pg_try_advisory_lock(hashtextextended($1,0)))",
            &[Some(&key)],
        )?
        .ok_or(Error::Unavailable)?;
        if locked.get("locked") != Some(&Value::Bool(true)) {
            return Err(Error::Conflict);
        }
        authorize()?;
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        let binding = Value::Object(Object::from([
            ("api_base".into(), Value::String(base.into())),
            ("gateway".into(), Value::String(scope.gateway.into())),
            (
                "head".into(),
                Value::String(scope.head.to_ascii_lowercase()),
            ),
            ("issue".into(), scope.issue.into()),
            ("native_task".into(), scope.native_task.into()),
            (
                "review_workspace".into(),
                scope
                    .review_workspace
                    .map_or(Value::Null, |v| Value::String(v.into())),
            ),
        ]));
        Ok(Self {
            connection,
            tenant: scope.tenant.into(),
            repository: scope.repository.into(),
            number: scope.number.to_string(),
            binding,
            uncertain: false,
        })
    }
    fn row(&mut self) -> Result<Option<Object>, Error> {
        one(
            &mut self.connection,
            "SELECT to_jsonb(m) FROM forgejo_merge_intents m WHERE tenant_id=$1 AND repository=$2 AND pr_number=$3::bigint FOR UPDATE",
            &[
                Some(&self.tenant),
                Some(&self.repository),
                Some(&self.number),
            ],
        )
    }
    fn check(&self, row: &Object) -> Result<(), Error> {
        if row.get("binding") != Some(&self.binding) {
            Err(Error::Conflict)
        } else {
            Ok(())
        }
    }
    /// Only true permits a first submission, and only after this commit is
    /// confirmed. False requires read-only reconciliation, never another POST.
    /// Request freezes the caller's policy, source and approval proof.
    pub fn prepare(
        &mut self,
        request: &Object,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        if self.uncertain {
            return Err(Error::OutcomeUnknown);
        }
        authorize()?;
        let request = Value::Object(request.clone());
        let encoded = json::encode(&request);
        if encoded.len() > 1_000_000 {
            return Err(Error::Invalid);
        }
        command(&mut self.connection, "BEGIN", Transaction::InTransaction)?;
        let outcome = (|| {
            if let Some(row) = self.row()? {
                self.check(&row)?;
                if row.get("request") != Some(&request) {
                    return Err(Error::Conflict);
                }
                authorize()?;
                command(&mut self.connection, "ROLLBACK", Transaction::Idle)?;
                return Ok(false);
            }
            self.connection.query("INSERT INTO forgejo_merge_intents(tenant_id,repository,pr_number,binding,request,state) VALUES($1,$2,$3::bigint,$4::jsonb,$5::jsonb,'posting')",
                &[Some(&self.tenant),Some(&self.repository),Some(&self.number),Some(&json::encode(&self.binding)),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
            authorize()?;
            command(&mut self.connection, "COMMIT", Transaction::Idle)
                .map_err(|_| Error::OutcomeUnknown)?;
            Ok(true)
        })();
        if outcome == Err(Error::OutcomeUnknown) {
            self.uncertain = true;
        }
        if outcome.is_err() {
            let _ = command(&mut self.connection, "ROLLBACK", Transaction::Idle);
        }
        outcome
    }
    pub fn read(
        &mut self,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Object>, Error> {
        if self.uncertain {
            return Err(Error::OutcomeUnknown);
        }
        authorize()?;
        command(&mut self.connection, "BEGIN", Transaction::InTransaction)?;
        let outcome = (|| {
            let row = self.row()?;
            if let Some(row) = &row {
                self.check(row)?;
            }
            authorize()?;
            Ok(row)
        })();
        command(&mut self.connection, "ROLLBACK", Transaction::Idle)?;
        outcome
    }
    /// Caller has independently observed the exact-head remote merge. Receipt
    /// replays must be identical; conflicting results cannot replace history.
    pub fn confirm(
        &mut self,
        receipt: &Receipt,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.confirm_with(receipt, &mut authorize, |_| Ok(()))
    }
    /// Finalize the managed source in the same transaction as the receipt.
    pub(crate) fn confirm_with(
        &mut self,
        receipt: &Receipt,
        mut authorize: impl FnMut() -> Result<(), Error>,
        mut finalize: impl FnMut(&mut Session) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        if self.uncertain {
            return Err(Error::OutcomeUnknown);
        }
        let Value::Object(binding) = &self.binding else {
            return Err(Error::Invalid);
        };
        if !text(binding, "head")?.is_some_and(|head| head.eq_ignore_ascii_case(&receipt.head))
            || !matches!(receipt.merge_commit.len(), 40 | 64)
            || !receipt.merge_commit.bytes().all(|b| b.is_ascii_hexdigit())
            || receipt.url.is_empty()
            || receipt.url.len() > 8192
            || receipt.url.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        authorize()?;
        let receipt = Value::Object(Object::from([
            (
                "head".into(),
                Value::String(receipt.head.to_ascii_lowercase()),
            ),
            (
                "merge_commit".into(),
                Value::String(receipt.merge_commit.to_ascii_lowercase()),
            ),
            ("url".into(), Value::String(receipt.url.clone())),
        ]));
        command(&mut self.connection, "BEGIN", Transaction::InTransaction)?;
        let outcome = (|| {
            let row = self.row()?.ok_or(Error::Conflict)?;
            self.check(&row)?;
            if text(&row, "state")? == Some("merged") {
                if row.get("receipt") != Some(&receipt) {
                    return Err(Error::Conflict);
                }
                finalize(&mut self.connection)?;
                authorize()?;
                command(&mut self.connection, "COMMIT", Transaction::Idle)
                    .map_err(|_| Error::OutcomeUnknown)?;
                return Ok(false);
            }
            self.connection.query("UPDATE forgejo_merge_intents SET state='merged',receipt=$4::jsonb,updated_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND pr_number=$3::bigint AND state='posting'",
                &[Some(&self.tenant),Some(&self.repository),Some(&self.number),Some(&json::encode(&receipt))]).map_err(|_|Error::Unavailable)?;
            finalize(&mut self.connection)?;
            authorize()?;
            command(&mut self.connection, "COMMIT", Transaction::Idle)
                .map_err(|_| Error::OutcomeUnknown)?;
            Ok(true)
        })();
        if outcome == Err(Error::OutcomeUnknown) {
            self.uncertain = true;
        }
        if outcome.is_err() {
            let _ = command(&mut self.connection, "ROLLBACK", Transaction::Idle);
        }
        outcome
    }
}
