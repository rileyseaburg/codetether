//! User-authorized task listing. This is not worker queue polling.
use super::execution_rest::{access_failure, failure, no_store};
use crate::{
    conversations::session_listing_http::decode,
    execution::{Status, repository::Repository},
    http::{Request, Response},
    json::Value,
    protocol::rpc::tasks::{AccessError, TaskAccess},
};
use std::collections::BTreeSet;
struct Query {
    filters: Vec<(String, String)>,
    offset: usize,
    limit: usize,
}
impl Query {
    fn parse(target: &str) -> Option<Self> {
        let mut result = Self {
            filters: vec![],
            offset: 0,
            limit: 100,
        };
        let mut seen = BTreeSet::new();
        if let Some((_, raw)) = target.split_once('?') {
            for pair in raw.split('&').filter(|part| !part.is_empty()) {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                let mut key = decode(key)?;
                let mut value = decode(value)?;
                if target.starts_with("/mcp/v1/tasks?") && key == "status" && value == "working" {
                    value = "running".into();
                }
                if key == "workspace_id" {
                    key = "codebase_id".into();
                }
                if !seen.insert(key.clone()) {
                    return None;
                }
                match key.as_str() {
                    "limit" => {
                        result.limit = value.parse().ok()?;
                        if !(1..=200).contains(&result.limit) {
                            return None;
                        }
                    }
                    "offset" => {
                        result.offset = value.parse().ok()?;
                        if result.offset > 4096 {
                            return None;
                        }
                    }
                    "status" => {
                        Status::parse(&value)?;
                        result.filters.push((key, value));
                    }
                    "codebase_id" | "worker_id" => {
                        if value.is_empty() || value.len() > 1024 {
                            return None;
                        }
                        result.filters.push((key, value));
                    }
                    _ => return None,
                }
            }
        }
        Some(result)
    }
}
pub(super) fn handle(
    request: &Request,
    repository: &impl Repository,
    access: &impl TaskAccess,
) -> Response {
    handle_scoped(request, repository, access, None)
}
pub(super) fn handle_scoped(
    request: &Request,
    repository: &impl Repository,
    access: &impl TaskAccess,
    workspace: Option<&str>,
) -> Response {
    if !request.body.is_empty() {
        return failure(422, "invalid_task_query");
    }
    let Some(mut query) = Query::parse(&request.target) else {
        return failure(422, "invalid_task_query");
    };
    if let Some(workspace) = workspace {
        if query.filters.iter().any(|(key, _)| key == "codebase_id") {
            return failure(422, "workspace_filter_is_fixed_by_path");
        }
        query.filters.push(("codebase_id".into(), workspace.into()));
    }
    let tasks = match repository.list() {
        Ok(tasks) if tasks.len() <= 4096 => tasks,
        Ok(_) => return failure(503, "task_listing_limit_exceeded"),
        Err(_) => return failure(503, "execution_unavailable"),
    };
    let mut visible = vec![];
    for task in tasks {
        let value = task.to_value();
        let Value::Object(fields) = &value else {
            return failure(503, "invalid_task_record");
        };
        if !query
            .filters
            .iter()
            .all(|(key, expected)| fields.get(key) == Some(&Value::String(expected.clone())))
        {
            continue;
        }
        match access.check("tasks:read", task.id()) {
            Ok(()) => visible.push(if request.path() == "/mcp/v1/tasks" {
                super::execution_rest::legacy_task(&task, false)
            } else {
                value
            }),
            Err(AccessError::Forbidden) => (),
            Err(error) => return access_failure(error),
        }
        if visible.len() >= query.offset + query.limit {
            break;
        }
    }
    let page: Vec<Value> = visible
        .into_iter()
        .skip(query.offset)
        .take(query.limit)
        .collect();
    let body = if request.path() == "/mcp/v1/tasks" {
        Value::Object(crate::json::Object::from([
            ("count".into(), Value::from(page.len() as u64)),
            ("tasks".into(), Value::Array(page)),
        ]))
    } else {
        Value::Array(page)
    };
    no_store(Response::json(200, &body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        execution::{AgentTask, repository::Error},
        json::{self, Object},
        timestamp::Timestamp,
    };
    struct Rows(Vec<AgentTask>);
    impl Repository for Rows {
        fn get(&self, _: &str) -> Result<Option<AgentTask>, Error> {
            unreachable!()
        }
        fn list(&self) -> Result<Vec<AgentTask>, Error> {
            Ok(self.0.clone())
        }
        fn cancel_pending(&self, _: &str, _: &Timestamp) -> Result<Option<AgentTask>, Error> {
            unreachable!()
        }
    }
    struct Access(bool);
    impl TaskAccess for Access {
        fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
            assert_eq!(permission, "tasks:read");
            if self.0 {
                return Err(AccessError::Unavailable);
            }
            if id == "hidden" {
                Err(AccessError::Forbidden)
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn pages_count_authorized_rows_and_authorization_outages_fail_closed() {
        let now = Timestamp::now_naive_utc().unwrap();
        let rows = Rows(
            ["hidden", "first", "second"]
                .into_iter()
                .map(|id| {
                    AgentTask::from_row(
                        &Object::from([
                            ("id".into(), Value::String(id.into())),
                            ("status".into(), Value::String("pending".into())),
                        ]),
                        &now,
                    )
                    .unwrap()
                })
                .collect(),
        );
        let request = Request {
            method: "GET".into(),
            target: "/v1/agent/tasks?offset=1&limit=1".into(),
            trailers: vec![],
            headers: vec![],
            body: vec![],
        };
        let response = handle(&request, &rows, &Access(false));
        assert_eq!(response.status, 200);
        let Value::Array(page) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!();
        };
        assert_eq!(page.len(), 1);
        let Value::Object(task) = &page[0] else {
            panic!();
        };
        assert_eq!(task["id"], Value::String("second".into()));
        assert_eq!(handle(&request, &rows, &Access(true)).status, 503);
    }
}
