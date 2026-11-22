//! Native authoritative conversation ownership and history reads.
use super::{Session, Transaction};
use crate::{
    conversations::{
        access::{self, SessionBinding, SessionResolver, WorkspaceBinding, WorkspaceResolver},
        message_read, session_details, session_read,
    },
    json::{self, Object, Value},
};
use std::{cell::RefCell, path::Path, time::Duration};

pub struct Database {
    connection: RefCell<Option<Session>>,
}
impl Database {
    pub fn connect(
        path: &Path,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, super::Error> {
        Ok(Self {
            connection: RefCell::new(Some(Session::connect(path, user, database, timeout)?)),
        })
    }
    fn rows(
        &self,
        sql: &str,
        parameters: &[Option<&str>],
    ) -> Result<Vec<Vec<Option<String>>>, access::Error> {
        let mut slot = self
            .connection
            .try_borrow_mut()
            .map_err(|_| access::Error::Unavailable)?;
        let result = slot
            .as_mut()
            .ok_or(access::Error::Unavailable)?
            .query(sql, parameters);
        match result {
            Ok(result)
                if result.transaction == Transaction::Idle
                    && result.command.starts_with("SELECT ") =>
            {
                Ok(result.rows)
            }
            _ => {
                slot.take();
                Err(access::Error::Unavailable)
            }
        }
    }
    fn envelope(&self, sql: &str, values: &[Value]) -> Result<Value, access::Error> {
        let parameters: Result<Vec<_>, _> = values
            .iter()
            .map(|value| match value {
                Value::String(s) => Ok(Some(s.as_str())),
                Value::Number(n) => Ok(Some(n.as_str())),
                _ => Err(access::Error::Unavailable),
            })
            .collect();
        let rows = self.rows(sql, &parameters?)?;
        let [row] = rows.as_slice() else {
            return Err(access::Error::Unavailable);
        };
        let [Some(value)] = row.as_slice() else {
            return Err(access::Error::Unavailable);
        };
        json::parse(value).map_err(|_| access::Error::Unavailable)
    }
    pub fn history(
        &self,
        session: &SessionBinding<'_>,
        limit: usize,
    ) -> Result<Vec<Object>, access::Error> {
        let values =
            message_read::parameters(session, limit).map_err(|_| access::Error::Forbidden)?;
        let response = self.envelope(message_read::READ_SQL, &values)?;
        message_read::decode(session, response).map_err(|error| match error {
            message_read::Error::Denied | message_read::Error::Forbidden => {
                access::Error::Forbidden
            }
            _ => access::Error::Unavailable,
        })
    }
    /// Returns the validated envelope expected by the session-list fallback.
    pub fn sessions(
        &self,
        workspace: &WorkspaceBinding,
        limit: usize,
    ) -> Result<Value, access::Error> {
        let values =
            session_read::parameters(workspace, limit).map_err(|_| access::Error::Forbidden)?;
        let response = self.envelope(session_read::SQL, &values)?;
        session_read::decode(workspace, response.clone()).map_err(|error| match error {
            session_read::Error::Denied | session_read::Error::Forbidden => {
                access::Error::Forbidden
            }
            _ => access::Error::Unavailable,
        })?;
        Ok(response)
    }
    pub fn details(&self, session: &SessionBinding<'_>) -> Result<Value, access::Error> {
        let values = session_details::parameters(session).map_err(|_| access::Error::Forbidden)?;
        let response = self.envelope(session_details::SQL, &values)?;
        session_details::decode(session, response.clone()).map_err(|error| match error {
            session_details::Error::Forbidden
            | session_details::Error::Database(session_read::Error::Denied) => {
                access::Error::Forbidden
            }
            _ => access::Error::Unavailable,
        })?;
        Ok(response)
    }
}
impl WorkspaceResolver for Database {
    fn resolve(&self, id: &str) -> Result<Option<access::Workspace>, access::Error> {
        let rows = self.rows(
            "SELECT id, tenant_id, path FROM workspaces WHERE id = $1",
            &[Some(id)],
        )?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => match row.as_slice() {
                [Some(found), tenant, path] if found == id => Ok(Some(access::Workspace {
                    id: found.clone(),
                    tenant_id: tenant.clone(),
                    path: path.clone(),
                })),
                _ => Err(access::Error::Unavailable),
            },
            _ => Err(access::Error::Unavailable),
        }
    }
}
impl SessionResolver for Database {
    fn resolve_session(
        &self,
        tenant: &str,
        workspace: &str,
        session: &str,
    ) -> Result<Option<access::SessionResource>, access::Error> {
        if tenant.is_empty() || workspace.is_empty() || session.is_empty() {
            return Err(access::Error::Forbidden);
        }
        let rows = self.rows("SELECT s.id, s.workspace_id, s.tenant_id FROM sessions s JOIN workspaces w ON w.id = s.workspace_id WHERE s.id = $1 AND w.id = $2 AND w.tenant_id = $3 AND (s.tenant_id IS NULL OR s.tenant_id = $3)", &[Some(session), Some(workspace), Some(tenant)])?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => match row.as_slice() {
                [Some(id), Some(found_workspace), found_tenant]
                    if id == session
                        && found_workspace == workspace
                        && found_tenant.as_deref().is_none_or(|found| found == tenant) =>
                {
                    Ok(Some(access::SessionResource {
                        id: id.clone(),
                        workspace_id: found_workspace.clone(),
                        tenant_id: found_tenant.clone(),
                    }))
                }
                _ => Err(access::Error::Unavailable),
            },
            _ => Err(access::Error::Unavailable),
        }
    }
}
