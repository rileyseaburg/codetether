//! Native conversation ownership, reads, and commit-confirmed persistence.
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
    pub fn from_config(config: &super::usage::Config) -> Result<Self, super::Error> {
        Ok(Self { connection: RefCell::new(Some(config.connect()?)) })
    }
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
    /// Resolve the current session only while the workspace still belongs to
    /// the authorized tenant. A missing workspace is not an empty history.
    pub fn active_session(&self, workspace: &WorkspaceBinding) -> Result<Option<String>, access::Error> {
        if !workspace.may_read() { return Err(access::Error::Forbidden); }
        let rows = self.rows(
            "SELECT session_id FROM workspaces WHERE id=$1 AND tenant_id=$2 AND status IS DISTINCT FROM 'pending_registration'",
            &[Some(workspace.id()), Some(workspace.tenant_id())],
        )?;
        match rows.as_slice() {
            [row] => match row.as_slice() {
                [id] => Ok(id.clone().filter(|id| !id.is_empty())),
                _ => Err(access::Error::Unavailable),
            },
            [] => Err(access::Error::NotFound),
            _ => Err(access::Error::Unavailable),
        }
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
            "SELECT id, tenant_id, path FROM workspaces WHERE id = $1 AND status IS DISTINCT FROM 'pending_registration'",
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

impl Database {
    fn commit_ids(
        &mut self,
        sql: &str,
        values: &[Value],
        count: usize,
        returned_parameter: usize,
        command: &str,
    ) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        use crate::conversations::message_write::CommitError as Error;
        if values.len() != count {
            return Err(Error::InvalidResult);
        }
        let parameters: Result<Vec<_>, _> = values
            .iter()
            .map(|value| match value {
                Value::Null => Ok(None),
                Value::String(s) if s.len() <= 1024 * 1024 && !s.contains('\0') => {
                    Ok(Some(s.as_str()))
                }
                Value::Number(n) => Ok(Some(n.as_str())),
                _ => Err(Error::InvalidResult),
            })
            .collect();
        let parameters = parameters?;
        let Some(Value::String(expected)) = values.get(returned_parameter) else {
            return Err(Error::InvalidResult);
        };
        let slot = self.connection.get_mut();
        let connection = slot.as_mut().ok_or(Error::Unavailable)?;
        let result = (|| {
            let begin = connection
                .query("BEGIN", &[])
                .map_err(|_| Error::Unavailable)?;
            if begin.command != "BEGIN" || begin.transaction != Transaction::InTransaction {
                return Err(Error::InvalidResult);
            }
            let written = connection
                .query(sql, &parameters)
                .map_err(|_| Error::Unavailable)?;
            if written.transaction != Transaction::InTransaction
                || written.columns.len() != 1
                || !written.command.starts_with(command)
                || written.rows.len() > 1
            {
                return Err(Error::InvalidResult);
            }
            let mut ids = Vec::new();
            for row in written.rows {
                match row.as_slice() {
                    [Some(id)] if id == expected => ids.push(id.clone()),
                    _ => return Err(Error::InvalidResult),
                }
            }
            let commit = connection
                .query("COMMIT", &[])
                .map_err(|_| Error::OutcomeUnknown)?;
            if commit.command != "COMMIT" || commit.transaction != Transaction::Idle {
                return Err(Error::OutcomeUnknown);
            }
            Ok(ids)
        })();
        if result.is_err() {
            // Close to roll back uncommitted changes. Never retry uncertain commits.
            slot.take();
        }
        result
    }
}
impl crate::conversations::message_write::Database for Database {
    fn commit_message(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        use crate::conversations::message_write::{CommitError, UPSERT_SQL, WORKER_UPSERT_SQL};
        let count = if sql == UPSERT_SQL {
            11
        } else if sql == WORKER_UPSERT_SQL {
            12
        } else {
            return Err(CommitError::InvalidResult);
        };
        self.commit_ids(sql, parameters, count, 0, "INSERT ")
    }
}
impl crate::conversations::session_write::Database for Database {
    fn commit_session(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        use crate::conversations::{
            message_write::CommitError,
            session_write::{SQL, WORKER_SQL},
        };
        let count = if sql == SQL {
            10
        } else if sql == WORKER_SQL {
            11
        } else {
            return Err(CommitError::InvalidResult);
        };
        self.commit_ids(sql, parameters, count, 0, "INSERT ")
    }
}

impl crate::conversations::resume_task::Database for Database {
    fn commit_resume_task(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        if sql != crate::conversations::resume_task::SQL {
            return Err(crate::conversations::message_write::CommitError::InvalidResult);
        }
        self.commit_ids(sql, parameters, 10, 0, "INSERT ")
    }
}
impl crate::conversations::active_session::Database for Database {
    fn commit_active_session(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        if sql != crate::conversations::active_session::SQL {
            return Err(crate::conversations::message_write::CommitError::InvalidResult);
        }
        self.commit_ids(sql, parameters, 3, 1, "UPDATE ")
    }
}

impl crate::conversations::resume_target::Database for Database {
    fn read_resume_target(
        &self,
        sql: &str,
        values: &[Value],
    ) -> Result<Vec<Object>, crate::conversations::resume_target::Error> {
        use crate::conversations::resume_target::{Error, SQL};
        if sql != SQL || values.len() != 3 {
            return Err(Error::InvalidResponse);
        }
        let parameters: Result<Vec<_>, _> = values
            .iter()
            .map(|value| match value {
                Value::String(value) if !value.is_empty() => Ok(Some(value.as_str())),
                _ => Err(Error::InvalidResponse),
            })
            .collect();
        self.rows(SQL, &parameters?)
            .map_err(|_| Error::Unavailable)?
            .into_iter()
            .map(|row| {
                let [workspace, tenant, path, worker, port, worker_tenant] = row.as_slice() else {
                    return Err(Error::InvalidResponse);
                };
                let text = |value: &Option<String>| {
                    value.clone().map(Value::String).unwrap_or(Value::Null)
                };
                let port = match port {
                    None => Value::Null,
                    Some(value) => match json::parse(value) {
                        Ok(Value::Number(number)) => Value::Number(number),
                        _ => return Err(Error::InvalidResponse),
                    },
                };
                Ok(Object::from([
                    ("workspace_id".into(), text(workspace)),
                    ("tenant_id".into(), text(tenant)),
                    ("path".into(), text(path)),
                    ("worker_id".into(), text(worker)),
                    ("agent_port".into(), port),
                    ("worker_tenant_id".into(), text(worker_tenant)),
                ]))
            })
            .collect()
    }
}
impl crate::conversations::worker_sync::AssignmentResolver for Database {
    fn resolve(
        &self,
        tenant: &str,
        workspace: &str,
    ) -> Result<
        Option<crate::conversations::worker_sync::Assignment>,
        crate::conversations::worker_sync::Error,
    > {
        use crate::conversations::worker_sync::{Assignment, Error};
        if tenant.is_empty() || workspace.is_empty() {
            return Err(Error::Forbidden);
        }
        let rows = self.rows("SELECT w.id, w.tenant_id, worker.worker_id FROM workspaces w JOIN workers worker ON worker.worker_id = w.worker_id AND worker.tenant_id = w.tenant_id WHERE w.id = $1 AND w.tenant_id = $2", &[Some(workspace), Some(tenant)]).map_err(|_| Error::Unavailable)?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => match row.as_slice() {
                [Some(id), Some(owner), Some(worker)]
                    if id == workspace && owner == tenant && !worker.is_empty() =>
                {
                    Ok(Some(Assignment {
                        workspace: id.clone(),
                        tenant: owner.clone(),
                        worker: worker.clone(),
                    }))
                }
                _ => Err(Error::Unavailable),
            },
            _ => Err(Error::Unavailable),
        }
    }
}

impl Database {
    /// Resolve a personality slug within the verified tenant or shared builtins.
    /// User-only profiles without tenant ownership cannot be granted by this API.
    pub fn worker_profile(
        &self,
        tenant: &str,
        slug: &str,
    ) -> Result<Option<crate::workers::Profile>, crate::workers::ScopeError> {
        use crate::workers::{Profile, ScopeError};
        if tenant.is_empty() {
            return Err(ScopeError::MissingTenant);
        }
        if slug.is_empty() {
            return Err(ScopeError::MissingProfile);
        }
        let rows = self.rows("SELECT allowed_tools::text, allowed_paths::text, allowed_namespaces::text FROM worker_profiles WHERE slug=$2 AND (tenant_id=$1 OR (is_builtin=TRUE AND tenant_id IS NULL))", &[Some(tenant), Some(slug)]).map_err(|_| ScopeError::Unavailable)?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] if row.len() == 3 => {
                let fields = ["allowed_tools", "allowed_paths", "allowed_namespaces"]
                    .into_iter()
                    .zip(row.iter())
                    .map(|(key, value)| {
                        (
                            key.into(),
                            value.clone().map(Value::String).unwrap_or(Value::Null),
                        )
                    })
                    .collect();
                Profile::from_row(&fields).map(Some)
            }
            _ => Err(ScopeError::InvalidProfile),
        }
    }
    /// Re-read worker ownership when dispatching a tenant's workspace task.
    pub fn worker_owns(
        &self,
        tenant: &str,
        worker: &str,
        workspace: &str,
    ) -> Result<bool, crate::conversations::worker_sync::Error> {
        use crate::conversations::worker_sync::AssignmentResolver;
        Ok(AssignmentResolver::resolve(self, tenant, workspace)?
            .is_some_and(|assignment| assignment.worker == worker))
    }
}

impl crate::notifications::continuation::Database for Database {
    fn commit_email_task(&mut self, parameters: &[Value]) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        self.commit_ids(crate::notifications::continuation::SQL, parameters, 11, 0, "INSERT ")
    }
}

impl Database {
    pub fn email_session_workspace(&self, tenant: &str, session: &str) -> Result<String, access::Error> {
        if tenant.is_empty() || session.is_empty() || tenant.len()>1024 || session.len()>1024 {
            return Err(access::Error::Forbidden);
        }
        let rows=self.rows(include_str!("../../sql/email_session_workspace.sql"), &[Some(session),Some(tenant)])?;
        match rows.as_slice() {
            []=>Err(access::Error::NotFound),
            [row]=>match row.as_slice() {
                [Some(id)] if !id.is_empty()=>Ok(id.clone()),
                _=>Err(access::Error::Unavailable),
            },
            _=>Err(access::Error::Unavailable),
        }
    }
}

impl crate::protocol::v1::submission::Database for Database {
    fn commit_a2a_task(&mut self, parameters: &[Value]) -> Result<Vec<String>, crate::conversations::message_write::CommitError> {
        self.commit_ids(crate::protocol::v1::submission::SQL, parameters, 11, 0, "SELECT ")
    }
}

mod interactive;
