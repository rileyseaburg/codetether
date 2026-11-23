//! Bounded discovery for workspace streams. Discovery cursors are task IDs;
//! output replay retains its separate task-local integer cursors.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::json::{self, Object, Value};

pub struct Page {
    pub workspace: Object,
    pub tasks: Vec<Object>,
    /// Continue this scan after this ID. None means start a fresh scan later.
    pub next_after: Option<String>,
}

pub fn page(
    config: &Config,
    tenant: &str,
    workspace: &str,
    after: Option<&str>,
    limit: usize,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Page>, Error> {
    if !(1..=100).contains(&limit)
        || [Some(tenant), Some(workspace), after]
            .into_iter()
            .flatten()
            .any(|v| v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let Some(owner) = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'type','workspace','worker_id',worker_id,'status',status) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND status IS DISTINCT FROM 'pending_registration' FOR SHARE",
        &[Some(workspace), Some(tenant)],
    )?
    else {
        return Ok(None);
    };
    authorize(&owner)?;
    let candidates = rows(
        &mut conn,
        "SELECT jsonb_build_object('id',id) FROM tasks WHERE tenant_id=$1 AND workspace_id=$2 AND ($3::text IS NULL OR id COLLATE \"C\">$3 COLLATE \"C\") ORDER BY id COLLATE \"C\" LIMIT $4::integer",
        &[
            Some(tenant),
            Some(workspace),
            after,
            Some(&(limit + 1).to_string()),
        ],
    )?;
    let more = candidates.len() > limit;
    let mut tasks = Vec::new();
    let mut next_after = None;
    let mut bytes = 0;
    for candidate in candidates.into_iter().take(limit) {
        let id = text(&candidate, "id")?.ok_or(Error::Unavailable)?;
        // Advance over denied or concurrently moved tasks too, so a denied
        // first page cannot hide later authorized tasks indefinitely.
        next_after = Some(id.to_owned());
        let Some(resource) = one(
            &mut conn,
            "SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'workspace_id',workspace_id,'type','task','status',status) FROM tasks WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR SHARE",
            &[Some(id), Some(tenant), Some(workspace)],
        )?
        else {
            continue;
        };
        match authorize(&resource) {
            Ok(()) => (),
            Err(Error::Forbidden) => continue,
            Err(error) => return Err(error),
        }
        let payload = one(&mut conn,
            "WITH payload AS (SELECT jsonb_build_object('id',id,'title',title,'status',status,'worker_id',worker_id,'session_id',COALESCE(to_jsonb(tasks)->>'session_id',metadata->>'resume_session_id'),'result',result,'error',to_jsonb(tasks)->'error','output_cursor',COALESCE((SELECT MAX(cursor) FROM task_output_chunks WHERE task_id=tasks.id),0)) AS body FROM tasks WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3) SELECT CASE WHEN octet_length(body::text)>2097152 THEN jsonb_build_object('__oversized',true) ELSE body END FROM payload",
            &[Some(id),Some(tenant),Some(workspace)])?.ok_or(Error::Unavailable)?;
        if payload.get("__oversized") == Some(&Value::Bool(true)) {
            return Err(Error::Unavailable);
        }
        bytes += json::encode(&Value::Object(payload.clone())).len();
        if bytes > 2 * 1024 * 1024 {
            return Err(Error::Unavailable);
        }
        // No payload escapes if policy changes while it is being fetched.
        authorize(&resource)?;
        tasks.push(payload);
    }
    authorize(&owner)?;
    command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    Ok(Some(Page {
        workspace: owner,
        tasks,
        next_after: if more { next_after } else { None },
    }))
}
