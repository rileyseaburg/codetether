//! Authorized durable transcript publication to an explicitly bound Forgejo task.
use super::{
    Transaction,
    execution_claim::{self, one, rows, text},
    usage::Config,
};
use crate::{
    forgejo::{
        events,
        publisher::{self, Transport},
    },
    json::{Object, Value},
};

/// Supply from trusted integration configuration, never request/task metadata.
pub struct Binding<'a> {
    pub tenant: &'a str,
    pub task: &'a str,
    pub repository: &'a str,
    pub remote_task: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Remote(publisher::Error),
}
impl From<execution_claim::Error> for Error {
    fn from(_: execution_claim::Error) -> Self {
        Self::Unavailable
    }
}

/// Publish a consistent snapshot in bounded pages. The callback must freshly
/// verify credentials and authorize both resources on every invocation.
/// Snapshot reads do not lock out workers. Current ownership is rechecked
/// outside the snapshot before each remote operation.
pub fn publish(
    config: &Config,
    binding: &Binding<'_>,
    transport: &mut impl Transport,
    authorize: impl FnMut(&str, &Object) -> Result<(), Error>,
) -> Result<usize, Error> {
    publish_snapshot(config, binding, transport, authorize).map(|(count, _)| count)
}
fn publish_snapshot(
    config: &Config,
    binding: &Binding<'_>,
    transport: &mut impl Transport,
    mut authorize: impl FnMut(&str, &Object) -> Result<(), Error>,
) -> Result<(usize, String), Error> {
    if binding.tenant.is_empty()
        || binding.task.is_empty()
        || binding.remote_task == 0
        || binding.repository.is_empty()
    {
        return Err(Error::Invalid);
    }
    let started = std::time::Instant::now();
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    let begun = conn
        .query("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .map_err(|_| Error::Unavailable)?;
    if begun.command != "BEGIN" || begun.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    let task=one(&mut conn,"SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'workspace_id',workspace_id,'metadata',metadata,'type','task') FROM tasks WHERE id=$1 AND tenant_id=$2",&[Some(binding.task),Some(binding.tenant)])?.ok_or(Error::Forbidden)?;
    authorize("tasks:read", &task)?;
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    let remote = match metadata.get("forgejo_agent_task_id") {
        Some(Value::Number(n)) => n.as_str().parse().ok(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    };
    if text(metadata, "source")? != Some("forgejo-webhook")
        || text(metadata, "repo")? != Some(binding.repository)
        || remote != Some(binding.remote_task)
    {
        return Err(Error::Forbidden);
    }
    let session_id = text(metadata, "session_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid)?;
    let session=one(&mut conn,"SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'workspace_id',workspace_id,'type','session') FROM sessions WHERE id=$1 AND tenant_id=$2",&[Some(session_id),Some(binding.tenant)])?.ok_or(Error::Forbidden)?;
    if session.get("workspace_id") != task.get("workspace_id") {
        return Err(Error::Forbidden);
    }
    if let Some(workspace) = text(&task, "workspace_id")?
        && one(
            &mut conn,
            "SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2",
            &[Some(workspace), Some(binding.tenant)],
        )?
        .is_none()
    {
        return Err(Error::Forbidden);
    }
    authorize("sessions:read", &session)?;
    let mut cursor: Option<(String, String)> = None;
    let mut published = 0;
    // The snapshot prevents a busy producer from extending this scan.
    loop {
        if started.elapsed() >= std::time::Duration::from_secs(30) {
            return Err(Error::Unavailable);
        }
        let mut page = rows(
            &mut conn,
            include_str!("../../sql/read_forgejo_transcript.sql"),
            &[
                Some(session_id),
                cursor.as_ref().map(|c| c.0.as_str()),
                cursor.as_ref().map(|c| c.1.as_str()),
            ],
        )?;
        if let Some(index) = page
            .iter()
            .position(|row| row.get("_too_large") == Some(&Value::Bool(true)))
        {
            if index == 0 {
                return Err(Error::Invalid);
            }
            page.truncate(index);
        }
        if page.is_empty() {
            break;
        }
        let last = page.last().ok_or(Error::Unavailable)?;
        let next = (
            text(last, "created_at")?
                .ok_or(Error::Unavailable)?
                .to_owned(),
            text(last, "id")?.ok_or(Error::Unavailable)?.to_owned(),
        );
        if cursor.as_ref() == Some(&next) {
            return Err(Error::Unavailable);
        }
        let events = events::normalize(binding.task, &page).map_err(|_| Error::Invalid)?;
        let mut check = || {
            if started.elapsed() >= std::time::Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            check_current(config, binding, session_id, &mut authorize)
        };
        let mut guarded = Guarded {
            transport,
            check: &mut check,
            denied: None,
        };
        let result = publisher::publish(&mut guarded, &events);
        if let Some(error) = guarded.denied {
            return Err(error);
        }
        published += result.map_err(Error::Remote)?;
        cursor = Some(next);
    }
    execution_claim::command(&mut conn, "ROLLBACK", Transaction::Idle)?;
    Ok((published, session_id.to_owned()))
}
struct Guarded<'a, T, F> {
    transport: &'a mut T,
    check: &'a mut F,
    denied: Option<Error>,
}
impl<T: Transport, F: FnMut() -> Result<(), Error>> Guarded<'_, T, F> {
    fn check(&mut self) -> Result<(), publisher::Error> {
        if let Err(e) = (self.check)() {
            self.denied = Some(e);
            return Err(publisher::Error::Unavailable);
        }
        Ok(())
    }
}
impl<T: Transport, F: FnMut() -> Result<(), Error>> Transport for Guarded<'_, T, F> {
    fn list(&mut self) -> Result<Vec<publisher::Existing>, publisher::Error> {
        self.check()?;
        self.transport.list()
    }
    fn append(&mut self, n: u64, e: &events::Event) -> Result<(), publisher::Error> {
        self.check()?;
        self.transport.append(n, e)
    }
}

/// Construct the remote client from the same trusted binding used for authorization.
pub fn publish_http(
    config: &Config,
    binding: &Binding<'_>,
    address: std::net::SocketAddr,
    token: &str,
    authorize: impl FnMut(&str, &Object) -> Result<(), Error>,
) -> Result<usize, Error> {
    publish_http_with_lifecycle(config, binding, address, token, false, authorize)
}
/// Terminal lifecycle publication is opt-in from trusted binding configuration.
/// Temporal-owned tasks always retain their workflow-owned lifecycle.
pub fn publish_http_with_lifecycle(
    config: &Config,
    binding: &Binding<'_>,
    address: std::net::SocketAddr,
    token: &str,
    terminal_lifecycle: bool,
    mut authorize: impl FnMut(&str, &Object) -> Result<(), Error>,
) -> Result<usize, Error> {
    let mut client = crate::forgejo::client::Client::new(
        address,
        token,
        binding.repository,
        binding.remote_task,
    )
    .map_err(Error::Remote)?;
    let (count, session) = publish_snapshot(config, binding, &mut client, &mut authorize)?;
    let task = current_task(config, binding, &session, &mut authorize)?;
    let state = if terminal_lifecycle {
        terminal_state(&task)?
    } else {
        None
    };
    if let Some(state) = state {
        authorize("tasks:write", &task)?;
        client
            .set_workflow_state(
                binding.task,
                &session,
                state,
                text(&task, "result")?,
                text(&task, "error")?,
            )
            .map_err(Error::Remote)?;
    } else {
        client
            .link_session(binding.task, &session)
            .map_err(Error::Remote)?;
    }
    Ok(count)
}

fn check_current(
    config: &Config,
    binding: &Binding<'_>,
    session_id: &str,
    authorize: &mut impl FnMut(&str, &Object) -> Result<(), Error>,
) -> Result<(), Error> {
    current_task(config, binding, session_id, authorize).map(|_| ())
}
fn current_task(
    config: &Config,
    binding: &Binding<'_>,
    session_id: &str,
    authorize: &mut impl FnMut(&str, &Object) -> Result<(), Error>,
) -> Result<Object, Error> {
    let mut current = config.connect().map_err(|_| Error::Unavailable)?;
    execution_claim::command(&mut current, "BEGIN", Transaction::InTransaction)?;
    let authority = one(
        &mut current,
        include_str!("../../sql/authorize_forgejo_publication.sql"),
        &[
            Some(binding.task),
            Some(binding.tenant),
            Some(session_id),
            Some(binding.repository),
            Some(&binding.remote_task.to_string()),
        ],
    )?
    .ok_or(Error::Forbidden)?;
    let (Some(Value::Object(current_task)), Some(Value::Object(current_session))) =
        (authority.get("task"), authority.get("session"))
    else {
        return Err(Error::Unavailable);
    };
    authorize("tasks:read", current_task)?;
    authorize("sessions:read", current_session)?;
    execution_claim::command(&mut current, "ROLLBACK", Transaction::Idle)?;
    Ok(current_task.clone())
}

fn terminal_state(task: &Object) -> Result<Option<crate::forgejo::lifecycle::State>, Error> {
    use crate::forgejo::lifecycle::State;
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    // Refuse ambiguous legacy values as well as true: only explicit false or
    // absence permits standalone ownership.
    if !matches!(
        metadata.get("temporal_orchestrated"),
        None | Some(Value::Bool(false))
    ) {
        return Ok(None);
    }
    Ok(match text(task, "status")? {
        Some("completed") => Some(State::Completed),
        Some("failed") => Some(State::Failed),
        Some("cancelled") => Some(State::Cancelled),
        _ => None,
    })
}
