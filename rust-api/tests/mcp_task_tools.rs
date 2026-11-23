use codetether_api::{
    execution::{
        AgentTask, Status,
        repository::{Error, Repository},
    },
    json::{self, Value},
    mcp::{Request, dispatch::HandlerError, task_tools::TaskTools},
    protocol::rpc::tasks::{AccessError, TaskAccess},
    timestamp::Timestamp,
};
use std::cell::{Cell, RefCell};

// Contract test double only. Production must supply durable execution storage.
struct Store {
    task: RefCell<Option<AgentTask>>,
    reads: Cell<usize>,
    writes: Cell<usize>,
}
impl Repository for Store {
    fn get(&self, _: &str) -> Result<Option<AgentTask>, Error> {
        self.reads.set(self.reads.get() + 1);
        Ok(self.task.borrow().clone())
    }
    fn list(&self) -> Result<Vec<AgentTask>, Error> {
        panic!("unexpected scan")
    }
    fn cancel_pending(&self, _: &str, now: &Timestamp) -> Result<Option<AgentTask>, Error> {
        self.writes.set(self.writes.get() + 1);
        let mut task = self.task.borrow_mut();
        if let Some(task) = &mut *task
            && !task.cancel_pending(now)
        {
            return Err(Error::NotCancelable);
        }
        Ok(task.clone())
    }
}
struct Access {
    denied: Cell<bool>,
    calls: RefCell<Vec<(String, String)>>,
}
impl TaskAccess for Access {
    fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
        self.calls.borrow_mut().push((permission.into(), id.into()));
        if self.denied.get() {
            Err(AccessError::Forbidden)
        } else {
            Ok(())
        }
    }
}
fn call(name: &str, arguments: &str) -> Request {
    Request::parse(&format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{arguments},"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}}}}}}}}"#)).unwrap()
}
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
fn store(status: &str) -> Store {
    let Value::Object(row) = json::parse(&format!(r#"{{"id":"task","status":"{status}","title":"Execution","prompt":"Do work","workspace_id":"ws","priority":5}}"#)).unwrap() else { panic!() };
    Store {
        task: RefCell::new(Some(AgentTask::from_row(&row, &now()).unwrap())),
        reads: Cell::new(0),
        writes: Cell::new(0),
    }
}
fn access(denied: bool) -> Access {
    Access {
        denied: Cell::new(denied),
        calls: RefCell::new(vec![]),
    }
}

#[test]
fn task_tools_preserve_execution_data_and_enforce_bridge_cancellation_states() {
    for status in [
        "pending",
        "assigned",
        "running",
        "queued",
        "completed",
        "failed",
        "cancelled",
    ] {
        let storage = store(status);
        let access = access(false);
        let now = now();
        let tools = TaskTools {
            tasks: &storage,
            access: &access,
            now: &now,
        };
        let result = tools
            .invoke(&call("get_task", r#"{"task_id":"task"}"#))
            .unwrap();
        let Value::Object(content) = &result["structuredContent"] else {
            panic!()
        };
        let Value::Object(task) = &content["task"] else {
            panic!()
        };
        assert_eq!(task["prompt"], Value::String("Do work".into()));
        assert_eq!(task["codebase_id"], Value::String("ws".into()));
        assert_eq!(task["priority"], Value::from(5_i64));
        let Value::Array(text) = &result["content"] else {
            panic!()
        };
        let Value::Object(text) = &text[0] else {
            panic!()
        };
        let Value::String(text) = &text["text"] else {
            panic!()
        };
        assert_eq!(json::parse(text).unwrap(), result["structuredContent"]);
        let result = tools
            .invoke(&call("cancel_task", r#"{"task_id":"task"}"#))
            .unwrap();
        let cancellable = matches!(status, "pending" | "assigned");
        assert_eq!(result["isError"], Value::Bool(!cancellable));
        assert_eq!(
            storage.task.borrow().as_ref().unwrap().status(),
            if cancellable {
                Status::Cancelled
            } else {
                Status::parse(status).unwrap()
            }
        );
        assert_eq!(
            *access.calls.borrow(),
            vec![
                ("tasks:read".into(), "task".into()),
                ("tasks:write".into(), "task".into())
            ]
        );
    }
}
#[test]
fn denied_or_malformed_calls_never_reach_execution_storage() {
    let storage = store("pending");
    let access = access(true);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    for name in ["get_task", "cancel_task"] {
        assert_eq!(
            tools.invoke(&call(name, r#"{"task_id":"task"}"#)),
            Err(HandlerError::Forbidden)
        );
    }
    access.calls.borrow_mut().clear();
    for args in [
        "{}",
        "null",
        "[]",
        r#"{"task_id":4}"#,
        r#"{"task_id":""}"#,
        r#"{"task_id":"task","tenant_id":"other"}"#,
    ] {
        assert_eq!(
            tools.invoke(&call("cancel_task", args)),
            Err(HandlerError::InvalidParams)
        );
    }
    assert_eq!(storage.reads.get(), 0);
    assert_eq!(storage.writes.get(), 0);
    assert!(access.calls.borrow().is_empty());
}
#[test]
fn missing_or_mismatched_execution_results_are_not_success() {
    let storage = store("pending");
    let access = access(false);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    assert_eq!(
        tools.invoke(&call("get_task", r#"{"task_id":"different"}"#)),
        Err(HandlerError::Unavailable)
    );
    storage.task.replace(None);
    for name in ["get_task", "cancel_task"] {
        let result = tools.invoke(&call(name, r#"{"task_id":"task"}"#)).unwrap();
        assert_eq!(result["isError"], Value::Bool(true));
    }
}
#[test]
fn catalog_contains_only_implemented_tools_in_stable_order() {
    let storage = store("pending");
    let access = access(true);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    let mut request = call("get_task", "{}");
    request.method = "tools/list".into();
    request.params.remove("name");
    request.params.remove("arguments");
    let result = tools.invoke(&request).unwrap();
    let Value::Array(definitions) = &result["tools"] else {
        panic!()
    };
    let names: Vec<_> = definitions
        .iter()
        .map(|v| {
            let Value::Object(o) = v else { panic!() };
            o["name"].clone()
        })
        .collect();
    assert_eq!(
        names,
        vec![
            Value::String("cancel_task".into()),
            Value::String("get_task".into()),
            Value::String("list_tasks".into()),
            Value::String("get_task_updates".into())
        ]
    );
    request
        .params
        .insert("cursor".into(), Value::String("invented".into()));
    assert_eq!(tools.invoke(&request), Err(HandlerError::InvalidParams));
}

struct Listing(Vec<AgentTask>, Cell<usize>);
impl Repository for Listing {
    fn get(&self, _: &str) -> Result<Option<AgentTask>, Error> {
        panic!("unexpected get")
    }
    fn cancel_pending(&self, _: &str, _: &Timestamp) -> Result<Option<AgentTask>, Error> {
        panic!("unexpected mutation")
    }
    fn list(&self) -> Result<Vec<AgentTask>, Error> {
        self.1.set(self.1.get() + 1);
        Ok(self.0.clone())
    }
}
struct ListAccess(Option<AccessError>);
impl TaskAccess for ListAccess {
    fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
        assert_eq!(permission, "tasks:read");
        if id == "foreign" {
            Err(self.0.unwrap_or(AccessError::Forbidden))
        } else {
            Ok(())
        }
    }
}
fn execution(id: &str, priority: i64, time: &str, workspace: &str, status: &str) -> AgentTask {
    let Value::Object(row) = json::parse(&format!(r#"{{"id":"{id}","priority":{priority},"created_at":"{time}","workspace_id":"{workspace}","status":"{status}"}}"#)).unwrap() else { panic!() };
    AgentTask::from_row(&row, &now()).unwrap()
}
fn list_ids(result: &codetether_api::json::Object) -> Vec<String> {
    let Value::Object(content) = &result["structuredContent"] else {
        panic!()
    };
    let Value::Array(tasks) = &content["tasks"] else {
        panic!()
    };
    assert_eq!(content["count"], Value::from(tasks.len() as u64));
    tasks
        .iter()
        .map(|t| {
            let Value::Object(t) = t else { panic!() };
            let Value::String(id) = &t["id"] else {
                panic!()
            };
            id.clone()
        })
        .collect()
}
#[test]
fn execution_listing_filters_orders_and_excludes_forbidden_records() {
    let storage = Listing(
        vec![
            execution("later", 2, "2026-11-22T13:00:00", "one", "running"),
            execution("low", 1, "2026-11-22T10:00:00", "one", "pending"),
            execution("early", 2, "2026-11-22T12:00:00", "one", "running"),
            execution("foreign", 999, "2026-11-22T10:00:00", "one", "running"),
            execution("other", 3, "2026-11-22T10:00:00", "two", "pending"),
        ],
        Cell::new(0),
    );
    let access = ListAccess(None);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    assert_eq!(
        list_ids(&tools.invoke(&call("list_tasks", "{}")).unwrap()),
        ["other", "early", "later", "low"]
    );
    assert_eq!(
        list_ids(
            &tools
                .invoke(&call(
                    "list_tasks",
                    r#"{"status":"working","codebase_id":"one"}"#
                ))
                .unwrap()
        ),
        ["early", "later"]
    );
    assert_eq!(
        list_ids(
            &tools
                .invoke(&call(
                    "list_tasks",
                    r#"{"status":"pending","codebase_id":"one"}"#
                ))
                .unwrap()
        ),
        ["low"]
    );
    assert!(
        list_ids(
            &tools
                .invoke(&call("list_tasks", r#"{"codebase_id":"missing"}"#))
                .unwrap()
        )
        .is_empty()
    );
    for failure in [AccessError::Unauthenticated, AccessError::Unavailable] {
        let failing = ListAccess(Some(failure));
        let tools = TaskTools {
            tasks: &storage,
            access: &failing,
            now: &now,
        };
        let expected = if failure == AccessError::Unauthenticated {
            HandlerError::Unauthorized
        } else {
            HandlerError::Unavailable
        };
        assert_eq!(tools.invoke(&call("list_tasks", "{}")), Err(expected));
    }
}
#[test]
fn listing_rejects_bad_filters_before_querying_and_marks_authorized_truncation() {
    let storage = Listing(
        (0..1001)
            .map(|i| {
                execution(
                    &format!("task-{i:04}"),
                    1,
                    "2026-11-22T12:00:00",
                    "one",
                    "pending",
                )
            })
            .collect(),
        Cell::new(0),
    );
    let access = ListAccess(None);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    for args in [
        r#"{"status":"typo"}"#,
        r#"{"status":null}"#,
        r#"{"codebase_id":0}"#,
        r#"{"codebase_id":""}"#,
        r#"{"tenant_id":"forged"}"#,
    ] {
        assert_eq!(
            tools.invoke(&call("list_tasks", args)),
            Err(HandlerError::InvalidParams)
        );
    }
    assert_eq!(storage.1.get(), 0);
    let result = tools.invoke(&call("list_tasks", "{}")).unwrap();
    let ids = list_ids(&result);
    assert_eq!(ids.len(), 1000);
    assert_eq!(ids[0], "task-0000");
    assert_eq!(ids[999], "task-0999");
    let Value::Object(content) = &result["structuredContent"] else {
        panic!()
    };
    assert_eq!(content["truncated"], Value::Bool(true));
}

#[test]
fn updates_use_durable_time_normalize_offsets_and_filter_authorized_ids() {
    let task = |id: &str, updated: &str| {
        let Value::Object(row) = json::parse(&format!(r#"{{"id":"{id}","status":"running","created_at":"2025-01-01T00:00:00","updated_at":"{updated}"}}"#)).unwrap() else {panic!()};
        AgentTask::from_row(&row, &now()).unwrap()
    };
    let storage = Listing(
        vec![
            task("old", "2026-01-01T12:00:00Z"),
            task("recent", "2026-01-01T14:00:00+01:00"),
            task("foreign", "2026-01-01T15:00:00Z"),
        ],
        Cell::new(0),
    );
    let access = ListAccess(None);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    let result = tools
        .invoke(&call(
            "get_task_updates",
            r#"{"since_timestamp":"2026-01-01T13:00:00+01:00"}"#,
        ))
        .unwrap();
    let Value::Object(content) = &result["structuredContent"] else {
        panic!()
    };
    let Value::Array(updates) = &content["updates"] else {
        panic!()
    };
    assert_eq!(updates.len(), 1);
    assert_eq!(content["total"], Value::from(1_u64));
    let Value::Object(recent) = &updates[0] else {
        panic!()
    };
    assert_eq!(recent["task_id"], Value::String("recent".into()));
    assert_eq!(recent["status"], Value::String("working".into()));
    assert_eq!(
        recent["updated_at"],
        Value::String("2026-01-01T14:00:00+01:00".into())
    );
    let result = tools
        .invoke(&call(
            "get_task_updates",
            r#"{"task_ids":["old","foreign"]}"#,
        ))
        .unwrap();
    let Value::Object(content) = &result["structuredContent"] else {
        panic!()
    };
    let Value::Array(updates) = &content["updates"] else {
        panic!()
    };
    assert_eq!(updates.len(), 1);
    let broken = ListAccess(Some(AccessError::Unavailable));
    let tools = TaskTools {
        tasks: &storage,
        access: &broken,
        now: &now,
    };
    assert_eq!(
        tools.invoke(&call("get_task_updates", "{}")),
        Err(HandlerError::Unavailable)
    );
}
#[test]
fn updates_validate_before_storage_and_bound_results() {
    let storage = Listing(vec![], Cell::new(0));
    let access = ListAccess(None);
    let now = now();
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    for args in [
        r#"{"since_timestamp":"bad"}"#,
        r#"{"since_timestamp":42}"#,
        r#"{"task_ids":["a","a"]}"#,
        r#"{"task_ids":[""]}"#,
        r#"{"task_ids":"a"}"#,
        r#"{"tenant_id":"other"}"#,
    ] {
        assert_eq!(
            tools.invoke(&call("get_task_updates", args)),
            Err(HandlerError::InvalidParams)
        );
    }
    assert_eq!(storage.1.get(), 0);
    let storage = Listing(
        (0..1001)
            .map(|i| {
                execution(
                    &format!("task-{i:04}"),
                    0,
                    "2026-01-01T00:00:00",
                    "space",
                    "pending",
                )
            })
            .collect(),
        Cell::new(0),
    );
    let tools = TaskTools {
        tasks: &storage,
        access: &access,
        now: &now,
    };
    let result = tools.invoke(&call("get_task_updates", "{}")).unwrap();
    let Value::Object(content) = &result["structuredContent"] else {
        panic!()
    };
    assert_eq!(content["total"], Value::from(1000_u64));
    assert_eq!(content["truncated"], Value::Bool(true));
    let Value::Array(updates) = &content["updates"] else {
        panic!()
    };
    let Value::Object(first) = &updates[0] else {
        panic!()
    };
    assert_eq!(first["task_id"], Value::String("task-0000".into()));
}
