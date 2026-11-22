//! Keyset pagination over authorized tasks. Tokens are traversal positions,
//! never authorization; every page must reapply access checks.
use super::{ListTasksRequest, ListTasksResponse, Task, WireModel, dispatch::Error};
use crate::{
    json::{self, Object, Value},
    timestamp::ProtoTimestamp,
};
pub(super) fn page(
    mut tasks: Vec<Task>,
    request: &ListTasksRequest,
) -> Result<ListTasksResponse, Error> {
    if !(1..=100).contains(&request.page_size) || request.history_length.is_some_and(|n| n < 0) {
        return Err(Error::InvalidParams);
    }
    let query = query(request);
    let cursor = cursor(request.page_token.as_deref(), &query)?;
    if tasks.iter().any(|t| t.status.timestamp.is_none()) {
        return Err(Error::InvalidResponse);
    }
    tasks.retain(|task| {
        request
            .context_id
            .as_ref()
            .is_none_or(|id| task.context_id.as_ref() == Some(id))
            && request
                .status
                .is_none_or(|state| task.status.state == state)
            && request
                .status_timestamp_after
                .as_ref()
                .is_none_or(|after| task.status.timestamp.as_ref().unwrap() >= after)
    });
    tasks.sort_by(|a, b| {
        b.status
            .timestamp
            .cmp(&a.status.timestamp)
            .then_with(|| a.id.cmp(&b.id))
    });
    let total_size = i32::try_from(tasks.len()).map_err(|_| Error::Unavailable)?;
    if let Some((time, id)) = cursor {
        tasks.retain(|task| {
            let timestamp = task.status.timestamp.as_ref().unwrap();
            timestamp < &time || (timestamp == &time && task.id > id)
        });
    }
    let more = tasks.len() > request.page_size as usize;
    tasks.truncate(request.page_size as usize);
    let next_page_token = if more {
        let last = tasks.last().ok_or(Error::InvalidResponse)?;
        format!(
            "v1:{}",
            json::encode(&Value::Object(Object::from([
                ("query".into(), query),
                ("id".into(), Value::String(last.id.clone())),
                (
                    "time".into(),
                    Value::String(last.status.timestamp.as_ref().unwrap().as_str().into())
                ),
            ])))
        )
    } else {
        String::new()
    };
    for task in &mut tasks {
        if !request.include_artifacts {
            task.artifacts.clear();
        }
        if let Some(limit) = request.history_length {
            task.history
                .drain(..task.history.len().saturating_sub(limit as usize));
        }
    }
    Ok(ListTasksResponse {
        tasks,
        next_page_token,
        page_size: request.page_size,
        total_size,
    })
}
fn query(request: &ListTasksRequest) -> Value {
    let Value::Object(mut row) = request.to_value() else {
        unreachable!()
    };
    for key in ["pageToken", "pageSize", "historyLength", "includeArtifacts"] {
        row.remove(key);
    }
    Value::Object(row)
}
fn cursor(token: Option<&str>, query: &Value) -> Result<Option<(ProtoTimestamp, String)>, Error> {
    let Some(token) = token.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if token.len() > 16384 {
        return Err(Error::InvalidParams);
    }
    let Value::Object(row) = json::parse(token.strip_prefix("v1:").ok_or(Error::InvalidParams)?)
        .map_err(|_| Error::InvalidParams)?
    else {
        return Err(Error::InvalidParams);
    };
    if row.len() != 3 || row.get("query") != Some(query) {
        return Err(Error::InvalidParams);
    }
    let Some(Value::String(id)) = row.get("id") else {
        return Err(Error::InvalidParams);
    };
    let Some(Value::String(time)) = row.get("time") else {
        return Err(Error::InvalidParams);
    };
    if id.is_empty() {
        return Err(Error::InvalidParams);
    }
    Ok(Some((
        ProtoTimestamp::parse(time).map_err(|_| Error::InvalidParams)?,
        id.clone(),
    )))
}
