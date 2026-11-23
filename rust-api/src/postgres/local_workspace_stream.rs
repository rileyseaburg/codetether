//! Authorized proxy for the existing directory-scoped local-agent SSE endpoint.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{command, one},
    execution_rest::failure,
    task_output_stream, workspace_stream,
};
use crate::{
    http::{
        Outgoing, Request, Response,
        client::{LocalClient, event_stream::Poll},
        events::{Event, EventStream},
    },
    json::{self, Object, Value},
    policy::{Rule, input::build_input},
    workspace_events,
};
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
#[derive(PartialEq, Eq)]
struct Binding {
    path: String,
    port: u16,
    generation: Option<String>,
}
fn read<A: Authenticate>(
    runtime: &Runtime<A>,
    user: &Object,
    workspace: &str,
) -> Result<Option<Binding>, Response> {
    let (_, tenant) = task_output_stream::binding(user)
        .ok_or_else(|| failure(403, "tenant_identity_required"))?;
    let unavailable = || failure(503, "local_event_binding_unavailable");
    let mut c = runtime.database.connect().map_err(|_| unavailable())?;
    command(&mut c, "BEGIN", Transaction::InTransaction).map_err(|_| unavailable())?;
    let row=one(&mut c,"SELECT jsonb_build_object('id',id,'tenant_id',tenant_id,'type','workspace','path',path,'worker_id',worker_id,'agent_port',agent_port,'generation',to_jsonb(workspaces)->'agent_generation') FROM workspaces WHERE id=$1 AND tenant_id=$2 AND status IS DISTINCT FROM 'pending_registration' FOR SHARE",&[Some(workspace),Some(&tenant)]).map_err(|_|unavailable())?.ok_or_else(||failure(404,"workspace_not_found"))?;
    workspace_stream::authorize(runtime, user, &row)
        .map_err(|_| failure(403, "workspace_read_denied"))?;
    if matches!(row.get("worker_id"),Some(Value::String(s)) if !s.is_empty())
        || matches!(row.get("agent_port"), None | Some(Value::Null))
        || row.get("agent_port") == Some(&Value::from(0_i64))
    {
        return Ok(None);
    }
    let input = build_input(user, "sessions:read", &row, &runtime.roles)
        .map_err(|_| failure(403, "session_read_denied"))?;
    match runtime.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(failure(403, "session_read_denied")),
        Err(_) => return Err(unavailable()),
    };
    let port = match row.get("agent_port") {
        Some(Value::Number(n)) => n.as_str().parse::<u16>().ok().filter(|p| *p != 0),
        _ => None,
    }
    .ok_or_else(unavailable)?;
    let path = match row.get("path") {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
        {
            s.clone()
        }
        _ => return Err(unavailable()),
    };
    let generation = match row.get("generation") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(unavailable()),
    };
    if one(&mut c,"SELECT jsonb_build_object('shared',true) FROM workspaces WHERE agent_port=$1::integer AND id<>$2 LIMIT 1",&[Some(&port.to_string()),Some(workspace)]).map_err(|_|unavailable())?.is_some(){return Err(failure(409,"local_agent_port_shared"));}
    command(&mut c, "ROLLBACK", Transaction::Idle).map_err(|_| unavailable())?;
    Ok(Some(Binding {
        path,
        port,
        generation,
    }))
}
fn check<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    workspace: &str,
    user_binding: &(String, String),
    expected: &Binding,
) -> bool {
    let Ok(user) = workspace_stream::user(runtime, request) else {
        return false;
    };
    task_output_stream::binding(&user).as_ref() == Some(user_binding)
        && matches!(read(runtime,&user,workspace),Ok(Some(binding)) if &binding==expected)
}
pub fn handle<A: Authenticate + Send + Sync + 'static>(
    runtime: &Arc<Runtime<A>>,
    request: &Request,
    user: &Object,
    workspace: &str,
) -> Result<Option<Outgoing>, Response> {
    let Some(binding) = read(runtime, user, workspace)? else {
        return Ok(None);
    };
    // This endpoint is the compatibility local-agent contract. A native process
    // runtime has its own protocol and is not silently treated as that endpoint.
    if runtime.local_runtime.is_some() {
        return Err(failure(503, "native_local_events_not_configured"));
    }
    let bearer = runtime
        .local_bearer
        .as_deref()
        .ok_or_else(|| failure(503, "local_agent_credentials_unavailable"))?;
    let client = LocalClient::new(
        ([127, 0, 0, 1], binding.port).into(),
        Duration::from_secs(5),
    )
    .and_then(|c| c.with_bearer(bearer))
    .map_err(|_| failure(503, "local_agent_credentials_unavailable"))?;
    let directory = binding
        .path
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect::<String>();
    let user_binding = task_output_stream::binding(user)
        .ok_or_else(|| failure(403, "tenant_identity_required"))?;
    if !check(runtime, request, workspace, &user_binding, &binding) {
        return Err(failure(403, "local_event_binding_changed"));
    }
    let connection = client
        .open_events(
            &format!("/event?directory={directory}"),
            Duration::from_secs(900),
        )
        .map_err(|_| failure(503, "local_agent_stream_unavailable"))?;
    if !check(runtime, request, workspace, &user_binding, &binding) {
        return Err(failure(403, "local_event_binding_changed"));
    }
    let connection = Mutex::new(connection);
    let binding = Arc::new(binding);
    let source_binding = binding.clone();
    let check_binding = binding;
    let source_user = user_binding.clone();
    let check_user = user_binding;
    let source_runtime = runtime.clone();
    let check_runtime = runtime.clone();
    let request = Arc::new(Request {
        method: request.method.clone(),
        target: request.target.clone(),
        headers: request.headers.clone(),
        trailers: request.trailers.clone(),
        body: request.body.clone(),
    });
    let source_request = request.clone();
    let check_request = request;
    let source_workspace = workspace.to_owned();
    let check_workspace = workspace.to_owned();
    let prefix = Event::json(
        Some("connected"),
        None,
        &Value::Object(Object::from([
            ("workspace_id".into(), Value::String(workspace.into())),
            ("status".into(), Value::String("connected".into())),
        ])),
    )
    .map_err(|_| failure(503, "local_stream_unavailable"))?;
    let (guard, stream) = EventStream::channel(1).expect("fixed capacity");
    let stream = stream
        .with_guard(guard)
        .with_source(move || {
            if !check(
                &source_runtime,
                &source_request,
                &source_workspace,
                &source_user,
                &source_binding,
            ) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let mut connection = connection.lock().map_err(|_| io::ErrorKind::Other)?;
            match connection
                .poll()
                .map_err(|_| io::ErrorKind::ConnectionAborted)?
            {
                Poll::Pending => Ok(None),
                Poll::Closed => Err(io::ErrorKind::UnexpectedEof.into()),
                Poll::Message(message) => {
                    let Value::Object(event) =
                        json::parse(&message.data).map_err(|_| io::ErrorKind::InvalidData)?
                    else {
                        return Err(io::ErrorKind::InvalidData.into());
                    };
                    workspace_events::agent(&event, &source_workspace)
                        .map(Some)
                        .map_err(|_| io::ErrorKind::InvalidData.into())
                }
            }
        })
        .with_delivery_check(move || {
            check(
                &check_runtime,
                &check_request,
                &check_workspace,
                &check_user,
                &check_binding,
            )
        });
    let stream = stream
        .with_prefix(vec![prefix])
        .and_then(|s| s.with_deadline(SystemTime::now() + Duration::from_secs(900)))
        .map_err(|_| failure(503, "local_stream_unavailable"))?;
    Ok(Some(Outgoing::Events(stream)))
}
