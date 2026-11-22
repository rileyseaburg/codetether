#![cfg(unix)]
#[path = "support/redis.rs"]
#[allow(dead_code)]
mod support;
use codetether_api::{
    json::{self, Value},
    mcp::{Request, dispatch::HandlerError, task_tools::TaskTools},
    protocol::rpc::tasks::{AccessError, TaskAccess},
    tasks::{RedisTaskStore, TaskService},
    timestamp::Timestamp,
};
use std::cell::{Cell, RefCell};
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

#[test]
fn task_read_and_cancellation_use_durable_storage_and_explicit_permissions() {
    let redis = support::Redis::start(None);
    let tasks = TaskService::new(RedisTaskStore::new(redis.client()));
    let timestamp = now();
    tasks
        .create("task".into(), Some("context".into()), None, &timestamp)
        .unwrap();
    let access = Access {
        denied: Cell::new(false),
        calls: RefCell::new(vec![]),
    };
    let tools = TaskTools {
        tasks: &tasks,
        access: &access,
        now: &timestamp,
    };
    for name in ["get_task", "cancel_task"] {
        let result = tools.invoke(&call(name, r#"{"task_id":"task"}"#)).unwrap();
        assert_eq!(result["isError"], Value::Bool(false));
        assert_eq!(result["resultType"], Value::String("complete".into()));
        let Value::Array(content) = &result["content"] else {
            panic!()
        };
        let Value::Object(text) = &content[0] else {
            panic!()
        };
        let Value::String(text) = &text["text"] else {
            panic!()
        };
        assert_eq!(json::parse(text).unwrap(), result["structuredContent"]);
    }
    assert_eq!(
        tasks.get("task").unwrap().unwrap().status.as_str(),
        "cancelled"
    );
    assert_eq!(
        *access.calls.borrow(),
        vec![
            ("tasks:read".into(), "task".into()),
            ("tasks:write".into(), "task".into())
        ]
    );
    let cancelled = tasks.get("task").unwrap();
    let repeated = tools
        .invoke(&call("cancel_task", r#"{"task_id":"task"}"#))
        .unwrap();
    assert_eq!(repeated["isError"], Value::Bool(true));
    assert_eq!(tasks.get("task").unwrap(), cancelled);
    let result = tools
        .invoke(&call("get_task", r#"{"task_id":"missing"}"#))
        .unwrap();
    assert_eq!(result["isError"], Value::Bool(true));
}

#[test]
fn denied_resource_cannot_be_read_or_mutated_and_bad_arguments_never_check_access() {
    let redis = support::Redis::start(None);
    let tasks = TaskService::new(RedisTaskStore::new(redis.client()));
    let timestamp = now();
    tasks
        .create("foreign".into(), None, None, &timestamp)
        .unwrap();
    let original = tasks.get("foreign").unwrap();
    let access = Access {
        denied: Cell::new(true),
        calls: RefCell::new(vec![]),
    };
    let tools = TaskTools {
        tasks: &tasks,
        access: &access,
        now: &timestamp,
    };
    for name in ["get_task", "cancel_task"] {
        assert_eq!(
            tools.invoke(&call(name, r#"{"task_id":"foreign"}"#)),
            Err(HandlerError::Forbidden)
        );
    }
    assert_eq!(tasks.get("foreign").unwrap(), original);
    access.calls.borrow_mut().clear();
    for args in [
        "{}",
        "null",
        "[]",
        r#"{"task_id":4}"#,
        r#"{"task_id":""}"#,
        r#"{"task_id":"foreign","tenant_id":"other"}"#,
    ] {
        assert_eq!(
            tools.invoke(&call("cancel_task", args)),
            Err(HandlerError::InvalidParams)
        );
    }
    assert_eq!(
        tools.invoke(&call("unknown", r#"{"task_id":"foreign"}"#)),
        Err(HandlerError::InvalidParams)
    );
    assert!(access.calls.borrow().is_empty());
}

#[test]
fn catalog_contains_only_implemented_tools_in_stable_order() {
    let redis = support::Redis::start(None);
    let tasks = TaskService::new(RedisTaskStore::new(redis.client()));
    let timestamp = now();
    let access = Access {
        denied: Cell::new(true),
        calls: RefCell::new(vec![]),
    };
    let tools = TaskTools {
        tasks: &tasks,
        access: &access,
        now: &timestamp,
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
