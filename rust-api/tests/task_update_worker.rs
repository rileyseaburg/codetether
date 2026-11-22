#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    broker::Broker,
    json,
    task_state::TaskState,
    tasks::{
        RedisTaskStore, StatusEvent, TaskService,
        update_worker::{State, UpdateWorker},
    },
    timestamp::Timestamp,
};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !predicate() {
        assert!(Instant::now() < deadline, "worker condition timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn worker_receives_updates_recovers_after_redis_restart_and_stops() {
    let mut redis = support::Redis::start(None);
    let writer = TaskService::new(RedisTaskStore::new(redis.client()));
    let reader = Arc::new(TaskService::new(RedisTaskStore::new(redis.client())));
    let now = Timestamp::now_naive_utc().unwrap();
    let (sent, received) = mpsc::channel();
    let mut guards = Vec::new();
    for id in ["published", "missed"] {
        writer.create(id.into(), None, None, &now).unwrap();
        let sender = sent.clone();
        guards.push(
            reader
                .subscribe(id.into(), move |event| {
                    sender.send(event.clone()).unwrap();
                })
                .unwrap(),
        );
    }
    let publisher = Broker::new(redis.client());
    let mut worker = UpdateWorker::start(Broker::new(redis.client()), reader.clone()).unwrap();
    assert_eq!(worker.state(), State::Connected);
    for _ in 0..2 {
        assert_eq!(
            received.recv_timeout(Duration::from_secs(3)).unwrap().state,
            TaskState::Submitted
        );
    }
    writer.cancel("published", &now).unwrap();
    publisher
        .publish_task_update(
            "worker",
            &StatusEvent {
                id: "published".into(),
                state: TaskState::Submitted,
                final_event: false,
            },
            &now,
        )
        .unwrap();
    let event = received.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(event.id, "published");
    assert_eq!(event.state, TaskState::Cancelled);
    publisher
        .publish("task.updated", json::parse("{}").unwrap(), &now)
        .unwrap();
    wait_until(|| worker.rejected_notifications() == 1);
    assert_eq!(worker.state(), State::Connected);

    // Commit without publishing; then force a real transport disconnection.
    writer.cancel("missed", &now).unwrap();
    redis.stop();
    wait_until(|| worker.state() == State::Reconnecting);
    redis.restart();
    wait_until(|| worker.state() == State::Connected);
    let recovered = (0..2)
        .map(|_| received.recv_timeout(Duration::from_secs(3)).unwrap())
        .collect::<Vec<_>>();
    assert!(recovered.iter().any(|event| event.id == "missed"
        && event.state == TaskState::Cancelled
        && event.final_event));
    worker.shutdown();
    assert_eq!(worker.state(), State::Stopped);
    assert_eq!(Arc::strong_count(&reader), 1);
    worker.shutdown(); // Shutdown is idempotent.
    drop(guards);
}
#[test]
fn worker_startup_fails_when_subscription_cannot_be_established() {
    let mut redis = support::Redis::start(None);
    let client = redis.client();
    redis.stop();
    let tasks = Arc::new(TaskService::new(RedisTaskStore::new(client.clone())));
    assert!(UpdateWorker::start(Broker::new(client), tasks.clone()).is_err());
    assert_eq!(Arc::strong_count(&tasks), 1);
}

#[test]
fn periodic_reconciliation_recovers_a_commit_without_publication() {
    let redis = support::Redis::start(None);
    let writer = TaskService::new(RedisTaskStore::new(redis.client()));
    let reader = Arc::new(TaskService::new(RedisTaskStore::new(redis.client())));
    let now = Timestamp::now_naive_utc().unwrap();
    writer
        .create("unpublished".into(), None, None, &now)
        .unwrap();
    let (sender, receiver) = mpsc::channel();
    let _guard = reader
        .subscribe("unpublished".into(), move |event| {
            sender.send(event.clone()).unwrap();
        })
        .unwrap();
    let mut worker = UpdateWorker::start(Broker::new(redis.client()), reader).unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(3)).unwrap().state,
        TaskState::Submitted
    );
    writer.cancel("unpublished", &now).unwrap();
    let recovered = receiver.recv_timeout(Duration::from_secs(40)).unwrap();
    assert_eq!(recovered.state, TaskState::Cancelled);
    assert!(recovered.final_event);
    assert_eq!(worker.state(), State::Connected);
    worker.shutdown();
}
