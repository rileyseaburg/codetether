//! Session provenance for release reports, within the task's locked transaction.
use super::{
    Session,
    execution_claim::{Error, one, text},
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    json::{Object, Value},
    workers::release,
};

pub(super) fn metadata(
    connection: &mut Session,
    task: &Object,
    worker: &WorkerIdentity,
    session: &str,
) -> Result<Object, Error> {
    if session.is_empty() || session.len() > 1024 || session.contains('\0') {
        return Err(Error::Invalid);
    }
    let workspace = text(task, "workspace_id")?.ok_or(Error::Forbidden)?;
    // Verify workspace ownership before registering a newly created worker session.
    let owns = one(
        connection,
        "SELECT jsonb_build_object('id',w.id) FROM workspaces w WHERE w.id=$1 AND w.tenant_id=$2 AND w.worker_id=$3 FOR SHARE OF w",
        &[Some(workspace), Some(&worker.tenant), Some(&worker.id)],
    )?;
    if owns.is_none() {
        return Err(Error::Forbidden);
    }
    let _ = connection
        .query(
            "INSERT INTO sessions(id,workspace_id,tenant_id,worker_status,last_activity_at) VALUES($1,$2,$3,'completed',NOW()) ON CONFLICT(id) DO NOTHING",
            &[Some(session), Some(workspace), Some(&worker.tenant)],
        )
        .map_err(|_| Error::Unavailable)?;
    let authorized = one(
        connection,
        "SELECT jsonb_build_object('id',s.id) FROM sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE s.id=$1 AND w.id=$2 AND w.tenant_id=$3 AND (s.tenant_id=$3 OR s.tenant_id IS NULL) AND w.worker_id=$4 FOR SHARE OF s,w",
        &[
            Some(session),
            Some(workspace),
            Some(&worker.tenant),
            Some(&worker.id),
        ],
    )?;
    if authorized.is_none() {
        return Err(Error::Forbidden);
    }
    let metadata = match task.get("metadata") {
        Some(Value::Object(row)) => row.clone(),
        None | Some(Value::Null) => Object::new(),
        _ => return Err(Error::Invalid),
    };
    release::session_metadata(&metadata,Some(session),|existing| {
        let found=one(connection,
            "SELECT jsonb_build_object('has_transcript',EXISTS(SELECT 1 FROM session_messages m WHERE m.session_id=s.id)) FROM sessions s WHERE s.id=$1 AND s.workspace_id=$2 AND (s.tenant_id=$3 OR s.tenant_id IS NULL) FOR UPDATE OF s",
            &[Some(existing),Some(workspace),Some(&worker.tenant)]).map_err(|_| ())?;
        Ok(found.is_some_and(|row| row.get("has_transcript")==Some(&Value::Bool(true))))
    }).map_err(|error| match error {
        release::ReleaseError::TranscriptUnavailable=>Error::Unavailable,
        _=>Error::Invalid,
    })
}
