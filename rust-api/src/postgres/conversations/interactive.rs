//! Crash-persistent exclusion between interactive execution and worker cleanup.
use super::Database;
use crate::{
    conversations::access::SessionBinding,
    postgres::{
        Transaction,
        execution_claim::{Error, command, one},
    },
};
impl Database {
    pub fn begin_interactive(&self, session: &SessionBinding<'_>) -> Result<String, Error> {
        if !session.may_write() {
            return Err(Error::Forbidden);
        }
        let id = crate::ids::Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        let mut slot = self
            .connection
            .try_borrow_mut()
            .map_err(|_| Error::Unavailable)?;
        let c = slot.as_mut().ok_or(Error::Unavailable)?;
        let result = (|| {
            command(c, "BEGIN", Transaction::InTransaction)?;
            one(c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR UPDATE",&[Some(session.workspace().id()),Some(session.workspace().tenant_id()),Some(session.workspace().path())])?.ok_or(Error::Forbidden)?;
            crate::postgres::knative_cleanup::check_new_work(
                c,
                session.workspace().tenant_id(),
                session.workspace().id(),
            )?;
            one(c,"SELECT jsonb_build_object('id',id) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) FOR SHARE",&[Some(session.id()),Some(session.workspace().id()),Some(session.workspace().tenant_id())])?.ok_or(Error::Forbidden)?;
            let r=c.query("INSERT INTO interactive_session_operations(id,tenant_id,workspace_id,session_id) VALUES($1,$2,$3,$4)",&[Some(&id),Some(session.workspace().tenant_id()),Some(session.workspace().id()),Some(session.id())]).map_err(|_|Error::Unavailable)?;
            if r.command != "INSERT 0 1" {
                return Err(Error::Unavailable);
            }
            command(c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
            Ok(id)
        })();
        if result.is_err() && command(c, "ROLLBACK", Transaction::Idle).is_err() {
            slot.take();
        }
        result
    }
    /// Only a successful endpoint response establishes completion. Errors retain
    /// uncertainty because the agent may still execute after a lost connection.
    pub fn finish_interactive(&self, id: &str, completed: bool) -> Result<(), Error> {
        let mut slot = self
            .connection
            .try_borrow_mut()
            .map_err(|_| Error::Unavailable)?;
        let c = slot.as_mut().ok_or(Error::Unavailable)?;
        let r=c.query("UPDATE interactive_session_operations SET status=$2,updated_at=NOW() WHERE id=$1 AND status='active'",&[Some(id),Some(if completed {"completed"}else{"uncertain"})]).map_err(|_|Error::OutcomeUnknown)?;
        if r.command != "UPDATE 1" || r.transaction != Transaction::Idle {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
