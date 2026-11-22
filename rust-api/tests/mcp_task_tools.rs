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
        if let Some(task) = &mut *task {
            if !task.cancel_pending(now) {
                return Err(Error::NotCancelable);
            }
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
            Value::String("get_task".into())
        ]
    );
    request
        .params
        .insert("cursor".into(), Value::String("invented".into()));
    assert_eq!(tools.invoke(&request), Err(HandlerError::InvalidParams));
}
