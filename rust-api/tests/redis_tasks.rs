#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    json::{self, Value},
    protocol::models::{Message, OperationalStatus, Task, WireModel},
    redis::{Client, Endpoint, Reply},
    task_state::TaskState,
    tasks::{Change, Error, RedisTaskStore, Repository},
    timestamp::Timestamp,
};
use std::sync::{Arc, Barrier};

fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
fn task(id: &str) -> Task {
    Task::from_value_at(&json::parse(&format!(r#"{{"id":"{id}","status":"pending","metadata":{{"wide":9007199254740993}},"artifacts":[{{"artifactId":"a","parts":[{{"text":"artifact"}}]}}]}}"#)).unwrap(),&now()).unwrap()
}

#[test]
fn stores_complete_tasks_and_survives_redis_process_restart() {
    let mut server = support::Redis::start(None);
    let client = server.client();
    let store = RedisTaskStore::new(client.clone());
    let original = task("restart");
    store.insert(&original).unwrap();
    assert!(matches!(store.insert(&original), Err(Error::Conflict)));
    let before = store.get("restart").unwrap().unwrap();
    assert_eq!(before.artifacts, original.artifacts);
    assert_eq!(before.metadata, original.metadata);
    assert_eq!(before.progress.unwrap().get(), 0.0);
    server.restart();
    let reconnected = RedisTaskStore::new(server.client());
    assert_eq!(reconnected.get("restart").unwrap().unwrap(), before);
    assert_eq!(reconnected.list(None).unwrap().len(), 1);
    assert!(reconnected.delete("restart").unwrap());
    assert!(!reconnected.delete("restart").unwrap());
    assert!(reconnected.list(None).unwrap().is_empty());
}

#[test]
fn competing_workers_claim_once_and_only_owner_can_release() {
    let server = support::Redis::start(None);
    let store = Arc::new(RedisTaskStore::new(server.client()));
    store.insert(&task("claim")).unwrap();
    let barrier = Arc::new(Barrier::new(16));
    let mut workers = Vec::new();
    for index in 0..16 {
        let store = store.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            store
                .change(
                    "claim",
                    &Change::Claim {
                        worker: format!("worker-{index}"),
                    },
                    &now(),
                )
                .unwrap()
        }));
    }
    let winners: Vec<_> = workers
        .into_iter()
        .filter_map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(winners.len(), 1);
    let owner = winners[0].worker_id.clone().unwrap();
    assert!(
        store
            .list(Some(OperationalStatus::Pending))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .list(Some(OperationalStatus::State(TaskState::Working)))
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .change(
                "claim",
                &Change::Release {
                    worker: "wrong".into()
                },
                &now()
            )
            .unwrap()
            .is_none()
    );
    let released = store
        .change("claim", &Change::Release { worker: owner }, &now())
        .unwrap()
        .unwrap();
    assert_eq!(released.status, OperationalStatus::Pending);
    assert!(released.worker_id.is_none());
    assert!(released.claimed_at.is_none());
    let message =
        Message::from_value(&json::parse(r#"{"parts":[{"text":"finished"}]}"#).unwrap()).unwrap();
    let updated = store
        .change(
            "claim",
            &Change::Status {
                status: OperationalStatus::State(TaskState::Completed),
                message: Some(message.clone()),
                progress: None,
            },
            &now(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(updated.messages, Some(vec![message]));
    assert_eq!(updated.artifacts, task("claim").artifacts);
    assert!(
        store
            .change(
                "claim",
                &Change::Release {
                    worker: "wrong".into()
                },
                &now()
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn type_errors_do_not_partially_commit_and_unknown_fields_are_preserved() {
    let server = support::Redis::start(None);
    let client = server.client();
    let store = RedisTaskStore::new(client.clone());
    client
        .command(&[b"SET", b"tasks:status:pending", b"wrong-type"])
        .unwrap();
    assert!(store.insert(&task("typed")).is_err());
    assert!(store.get("typed").unwrap().is_none());
    client.command(&[b"DEL", b"tasks:status:pending"]).unwrap();
    store.insert(&task("typed")).unwrap();
    client
        .command(&[b"HSET", b"task:typed", b"future_field", b"retained"])
        .unwrap();
    store
        .change(
            "typed",
            &Change::Claim {
                worker: "worker".into(),
            },
            &now(),
        )
        .unwrap()
        .unwrap();
    assert!(
        client
            .command(&[b"HGET", b"task:typed", b"future_field"])
            .unwrap()
            == Reply::Bulk(Some(b"retained".to_vec()))
    );
}

#[test]
fn reads_legacy_hashes_and_tolerates_invalid_legacy_messages() {
    let server = support::Redis::start(None);
    let client = server.client();
    let store = RedisTaskStore::new(client.clone());
    // The field layout written by RedisTaskManager._serialize_task.
    client
        .command(&[
            b"HSET",
            b"task:legacy",
            b"id",
            b"legacy",
            b"status",
            b"pending",
            b"title",
            b"",
            b"description",
            b"existing task",
            b"created_at",
            b"2026-11-22T12:00:00",
            b"updated_at",
            b"2026-11-22T12:00:00",
            b"progress",
            b"0.0",
            b"worker_id",
            b"",
            b"claimed_at",
            b"",
            b"messages",
            br#"[{"role":"user","parts":[{"type":"text","content":"hello"}]}]"#,
        ])
        .unwrap();
    let task = store.get("legacy").unwrap().unwrap();
    assert!(task.title.is_none());
    assert!(task.worker_id.is_none());
    assert_eq!(task.description.as_deref(), Some("existing task"));
    assert_eq!(task.messages.unwrap().len(), 1);
    client
        .command(&[b"HSET", b"task:legacy", b"messages", b"invalid JSON"])
        .unwrap();
    assert!(store.get("legacy").unwrap().unwrap().messages.is_none());
}

#[test]
fn explicit_credentials_and_database_selection_are_honored() {
    let server = support::Redis::start(Some("synthetic-test-password"));
    let unauthenticated = Client::new(Endpoint::Unix(server.directory.join("redis.sock"))).unwrap();
    assert!(unauthenticated.ping().is_err());
    let one = RedisTaskStore::new(server.client().database(1));
    let zero = RedisTaskStore::new(server.client());
    one.insert(&task("scoped")).unwrap();
    assert!(zero.get("scoped").unwrap().is_none());
    assert!(one.get("scoped").unwrap().is_some());
}

#[test]
fn lifecycle_notifications_follow_commits_and_subscription_lifetime() {
    use codetether_api::tasks::TaskService;
    use std::sync::Mutex;
    let server = support::Redis::start(None);
    let service = Arc::new(TaskService::new(RedisTaskStore::new(server.client())));
    service
        .create("events".into(), Some("title".into()), None, &now())
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = events.clone();
    let weak = Arc::downgrade(&service);
    let subscription = service
        .subscribe("events".into(), move |event| {
            // Reentrant read proves storage has committed before delivery.
            let task = weak.upgrade().unwrap().get(&event.id).unwrap().unwrap();
            observed.lock().unwrap().push((event.clone(), task.status));
        })
        .unwrap();
    let other_events = Arc::new(Mutex::new(0));
    let other_observed = other_events.clone();
    let _other = service
        .subscribe("different-task".into(), move |_| {
            *other_observed.lock().unwrap() += 1;
        })
        .unwrap();
    assert!(service.cancel("missing", &now()).unwrap().is_none());
    assert!(events.lock().unwrap().is_empty());
    service
        .change(
            "events",
            &Change::Claim {
                worker: "one".into(),
            },
            false,
            &now(),
        )
        .unwrap()
        .unwrap();
    assert!(
        service
            .change(
                "events",
                &Change::Claim {
                    worker: "two".into()
                },
                false,
                &now()
            )
            .unwrap()
            .is_none()
    );
    service.cancel("events", &now()).unwrap().unwrap();
    let received = events.lock().unwrap();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].1, OperationalStatus::State(TaskState::Working));
    assert_eq!(
        received[1].0.to_value(),
        json::parse(r#"{"id":"events","status":{"state":"cancelled"},"final":true,"metadata":{}}"#)
            .unwrap()
    );
    drop(received);
    assert_eq!(*other_events.lock().unwrap(), 0);
    drop(subscription);
    assert!(matches!(
        service.cancel("events", &now()),
        Err(Error::NotCancelable)
    ));
    assert_eq!(events.lock().unwrap().len(), 2);
}

#[test]
fn subscriber_panics_do_not_hide_commits_or_skip_other_subscribers() {
    use codetether_api::tasks::TaskService;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let server = support::Redis::start(None);
    let service = TaskService::new(RedisTaskStore::new(server.client()));
    service.create("panic".into(), None, None, &now()).unwrap();
    let _bad = service
        .subscribe("panic".into(), |_| panic!("synthetic subscriber failure"))
        .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let _good = service
        .subscribe("panic".into(), move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    service.cancel("panic", &now()).unwrap().unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        service.get("panic").unwrap().unwrap().status,
        OperationalStatus::State(TaskState::Cancelled)
    );
}

#[test]
fn rejected_storage_update_emits_no_lifecycle_event() {
    use codetether_api::tasks::TaskService;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let server = support::Redis::start(None);
    let client = server.client();
    let service = TaskService::new(RedisTaskStore::new(client.clone()));
    service
        .create("failure".into(), None, None, &now())
        .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let _subscription = service
        .subscribe("failure".into(), move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    client
        .command(&[b"SET", b"tasks:status:cancelled", b"wrong-type"])
        .unwrap();
    assert!(service.cancel("failure", &now()).is_err());
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(
        service.get("failure").unwrap().unwrap().status,
        OperationalStatus::Pending
    );
}

#[test]
fn rpc_task_dispatch_requires_access_and_preserves_response_shape() {
    use codetether_api::{
        protocol::rpc::{
            Request,
            tasks::{AccessError, TaskAccess, dispatch},
        },
        tasks::TaskService,
    };
    struct Gate(bool);
    impl TaskAccess for Gate {
        fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
            assert!(matches!(permission, "tasks:read" | "tasks:write"));
            assert_eq!(id, "rpc");
            if self.0 {
                Ok(())
            } else {
                Err(AccessError::Forbidden)
            }
        }
    }
    let server = support::Redis::start(None);
    let service = TaskService::new(RedisTaskStore::new(server.client()));
    service.create("rpc".into(), None, None, &now()).unwrap();
    let get = Request::parse(
        r#"{"id":7,"method":"tasks/get","params":{"id":"rpc","historyLength":"2.0"}}"#,
    )
    .unwrap();
    let response = dispatch(&get, &Gate(true), &service, &now());
    assert_eq!(response.status, 200);
    let Value::Object(envelope) = response.body else {
        panic!()
    };
    let Value::Object(result) = &envelope["result"] else {
        panic!()
    };
    assert_eq!(
        result["task"],
        service.get("rpc").unwrap().unwrap().rpc_value()
    );
    let cancel =
        Request::parse(r#"{"id":8,"method":"tasks/cancel","params":{"task_id":"rpc"}}"#).unwrap();
    assert_eq!(
        dispatch(&cancel, &Gate(false), &service, &now()).status,
        400
    );
    assert_eq!(
        service.get("rpc").unwrap().unwrap().status,
        OperationalStatus::Pending
    );
    assert_eq!(dispatch(&cancel, &Gate(true), &service, &now()).status, 200);
    assert_eq!(
        service.get("rpc").unwrap().unwrap().status,
        OperationalStatus::State(TaskState::Cancelled)
    );
    let invalid = Request::parse(
        r#"{"id":9,"method":"tasks/get","params":{"id":"rpc","historyLength":"not an integer"}}"#,
    )
    .unwrap();
    assert_eq!(
        dispatch(&invalid, &Gate(true), &service, &now()).status,
        500
    );
}

#[test]
fn terminal_results_survive_cancellation_and_late_status_updates() {
    use codetether_api::tasks::TaskService;
    let server = support::Redis::start(None);
    let store = RedisTaskStore::new(server.client());
    for (index, state) in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Cancelled,
        TaskState::Rejected,
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = task(&format!("terminal-{index}"));
        row.status = OperationalStatus::State(state);
        store.insert(&row).unwrap();
    }
    let service = TaskService::new(store);
    for index in 0..4 {
        let id = format!("terminal-{index}");
        let before = service.get(&id).unwrap().unwrap();
        assert!(matches!(
            service.cancel(&id, &now()),
            Err(Error::NotCancelable)
        ));
        assert!(
            service
                .change(
                    &id,
                    &Change::Status {
                        status: OperationalStatus::State(TaskState::Working),
                        message: None,
                        progress: None
                    },
                    false,
                    &now()
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(service.get(&id).unwrap().unwrap(), before);
    }
    assert!(service.cancel("absent", &now()).unwrap().is_none());
}

#[test]
fn completion_and_cancellation_cannot_overwrite_each_others_terminal_commit() {
    let server = support::Redis::start(None);
    let store = Arc::new(RedisTaskStore::new(server.client()));
    for index in 0..8 {
        let id = format!("finish-race-{index}");
        store.insert(&task(&id)).unwrap();
        let gate = Arc::new(Barrier::new(2));
        let cancel_store = store.clone();
        let cancel_gate = gate.clone();
        let cancel_id = id.clone();
        let cancel = std::thread::spawn(move || {
            cancel_gate.wait();
            cancel_store.change(&cancel_id, &Change::Cancel, &now())
        });
        gate.wait();
        let complete = store.change(
            &id,
            &Change::Status {
                status: OperationalStatus::State(TaskState::Completed),
                message: None,
                progress: None,
            },
            &now(),
        );
        let cancel = cancel.join().unwrap();
        match (complete, cancel) {
            (Ok(Some(_)), Err(Error::NotCancelable)) => assert_eq!(
                store.get(&id).unwrap().unwrap().status.canonical(),
                TaskState::Completed
            ),
            (Ok(None), Ok(Some(_))) => assert_eq!(
                store.get(&id).unwrap().unwrap().status.canonical(),
                TaskState::Cancelled
            ),
            other => panic!("unexpected race outcome: {other:?}"),
        }
    }
}

#[test]
fn current_a2a_dispatch_reads_and_cancels_real_redis_tasks_after_access_checks() {
    use codetether_api::{
        http::{Header, Request},
        protocol::{
            rpc::tasks::{AccessError, TaskAccess},
            v1::{self, dispatch, stored_services::StoredServices},
        },
        tasks::TaskService,
    };
    use std::cell::Cell;
    struct Access(Cell<bool>);
    impl TaskAccess for Access {
        fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
            assert!(matches!(permission, "tasks:read" | "tasks:write"));
            assert_eq!(id, "current-rpc");
            if self.0.get() {
                Ok(())
            } else {
                Err(AccessError::Forbidden)
            }
        }
    }
    let server = support::Redis::start(None);
    let store = RedisTaskStore::new(server.client());
    store.insert(&task("current-rpc")).unwrap();
    let tasks = TaskService::new(store);
    let access = Access(Cell::new(false));
    let now = now();
    let mut authorize = |_: &Request, _: &str, tenant: Option<&str>| {
        if tenant == Some("verified-tenant") {
            Ok(())
        } else {
            Err(dispatch::Error::Forbidden)
        }
    };
    let mut submit = |_: &v1::SendMessageRequest| -> Result<dispatch::Sent, dispatch::Error> {
        panic!("not a submission")
    };
    let mut services = StoredServices {
        tasks: &tasks,
        access: &access,
        now: &now,
        authorize_request: &mut authorize,
        submit: &mut submit,
    };
    let request = |method: &str, tenant: &str| {
        Request {
        method: "POST".into(), target: "/a2a/jsonrpc".into(),
        headers: vec![Header { name: "content-type".into(), value: b"application/json".to_vec() }, Header { name: "a2a-version".into(), value: b"1.0".to_vec() }],
        trailers: vec![], body: format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{"id":"current-rpc","tenant":"{tenant}"}}}}"#).into_bytes(),
    }
    };
    assert_eq!(
        dispatch::handle(&request("CancelTask", "verified-tenant"), &mut services).status,
        403
    );
    assert_eq!(
        tasks.get("current-rpc").unwrap().unwrap().status,
        OperationalStatus::Pending
    );
    access.0.set(true);
    assert_eq!(
        dispatch::handle(&request("CancelTask", "foreign"), &mut services).status,
        403
    );
    let response = dispatch::handle(&request("GetTask", "verified-tenant"), &mut services);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        v1::Task::from_value(&body["result"]).unwrap().status.state,
        v1::TaskState::Submitted
    );
    let response = dispatch::handle(&request("CancelTask", "verified-tenant"), &mut services);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        v1::Task::from_value(&body["result"]).unwrap().status.state,
        v1::TaskState::Canceled
    );
    assert_eq!(
        tasks
            .get("current-rpc")
            .unwrap()
            .unwrap()
            .status
            .canonical(),
        TaskState::Cancelled
    );
    let response = dispatch::handle(&request("CancelTask", "verified-tenant"), &mut services);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Value::Object(error) = &body["error"] else {
        panic!()
    };
    assert_eq!(error["code"], Value::from(-32002_i64));
}

#[test]
fn a2a_list_excludes_denied_tasks_from_count_and_pagination() {
    use codetether_api::{
        http::{Header, Request},
        protocol::{
            rpc::tasks::{AccessError, TaskAccess},
            v1::{self, dispatch, stored_services::StoredServices},
        },
        tasks::TaskService,
    };
    struct Access;
    impl TaskAccess for Access {
        fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
            assert_eq!(permission, "tasks:read");
            if id == "foreign" {
                Err(AccessError::Forbidden)
            } else {
                Ok(())
            }
        }
    }
    let redis = support::Redis::start(None);
    let store = RedisTaskStore::new(redis.client());
    for id in ["a", "b", "foreign"] {
        store.insert(&task(id)).unwrap();
    }
    let tasks = TaskService::new(store);
    let now = now();
    let mut authorize = |_: &Request, method: &str, _: Option<&str>| {
        assert_eq!(method, "ListTasks");
        Ok(())
    };
    let mut submit =
        |_: &v1::SendMessageRequest| -> Result<dispatch::Sent, dispatch::Error> { panic!() };
    let mut services = StoredServices {
        tasks: &tasks,
        access: &Access,
        now: &now,
        authorize_request: &mut authorize,
        submit: &mut submit,
    };
    let mut request = Request {
        method: "POST".into(),
        target: "/a2a/jsonrpc".into(),
        headers: vec![
            Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            },
            Header {
                name: "a2a-version".into(),
                value: b"1.0".to_vec(),
            },
        ],
        trailers: vec![],
        body: br#"{"jsonrpc":"2.0","id":1,"method":"ListTasks","params":{"pageSize":1}}"#.to_vec(),
    };
    let response = dispatch::handle(&request, &mut services);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Value::Object(result) = &body["result"] else {
        panic!()
    };
    assert_eq!(result["totalSize"], Value::from(2_i64));
    let Value::Array(rows) = &result["tasks"] else {
        panic!()
    };
    let first = v1::Task::from_value(&rows[0]).unwrap();
    assert_eq!(first.id, "a");
    assert!(first.artifacts.is_empty());
    request.body = format!(r#"{{"jsonrpc":"2.0","id":2,"method":"ListTasks","params":{{"pageSize":1,"pageToken":{}}}}}"#, json::encode(&result["nextPageToken"])).into_bytes();
    let response = dispatch::handle(&request, &mut services);
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Value::Object(result) = &body["result"] else {
        panic!()
    };
    assert_eq!(result["nextPageToken"], Value::String(String::new()));
    let Value::Array(rows) = &result["tasks"] else {
        panic!()
    };
    assert_eq!(v1::Task::from_value(&rows[0]).unwrap().id, "b");
}
