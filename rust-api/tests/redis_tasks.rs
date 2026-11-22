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
