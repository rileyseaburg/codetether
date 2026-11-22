#![cfg(unix)]
#[path = "support/redis.rs"]
mod support;
use codetether_api::{
    broker::Broker,
    task_state::TaskState,
    tasks::{
        RedisTaskStore, TaskService, publishing::PublishingRepository, update_worker::UpdateWorker,
    },
    timestamp::Timestamp,
};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

#[test]
fn committed_changes_automatically_reach_another_task_service() {
    let redis = support::Redis::start(None);
    let repository = PublishingRepository::new(
        RedisTaskStore::new(redis.client()),
        Broker::new(redis.client()),
        "api".into(),
    );
    let monitor = repository.monitor();
    let writer = TaskService::new(repository);
    let reader = Arc::new(TaskService::new(RedisTaskStore::new(redis.client())));
    let now = Timestamp::now_naive_utc().unwrap();
    writer.create("published".into(), None, None, &now).unwrap();
    let (sender, receiver) = mpsc::channel();
    let _subscription = reader
        .subscribe("published".into(), move |event| {
            sender.send(event.clone()).unwrap();
        })
        .unwrap();
    let mut worker = UpdateWorker::start(Broker::new(redis.client()), reader).unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(3)).unwrap().state,
        TaskState::Submitted
    );
    writer.cancel("published", &now).unwrap();
    let event = receiver.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(event.state, TaskState::Cancelled);
    assert!(event.final_event);
    assert_eq!(monitor.snapshot().attempted, 2);
    assert_eq!(monitor.snapshot().failed, 0);
    assert!(monitor.snapshot().last_error.is_none());
    worker.shutdown();
}

#[test]
fn failed_publication_does_not_reclassify_or_retry_a_committed_mutation() {
    let storage = support::Redis::start(None);
    let mut notifications = support::Redis::start(None);
    let repository = PublishingRepository::new(
        RedisTaskStore::new(storage.client()),
        Broker::new(notifications.client()),
        "api".into(),
    );
    let monitor = repository.monitor();
    let writer = TaskService::new(repository);
    let now = Timestamp::now_naive_utc().unwrap();
    notifications.stop();
    writer.create("committed".into(), None, None, &now).unwrap();
    assert_eq!(
        writer.get("committed").unwrap().unwrap().status.canonical(),
        TaskState::Submitted
    );
    assert_eq!(monitor.snapshot().attempted, 1);
    assert_eq!(monitor.snapshot().failed, 1);
    assert!(monitor.snapshot().last_error.is_some());
    assert!(writer.create("committed".into(), None, None, &now).is_err());
    assert_eq!(
        monitor.snapshot().attempted,
        1,
        "failed commits publish nothing"
    );
    writer.cancel("committed", &now).unwrap();
    assert_eq!(
        writer.get("committed").unwrap().unwrap().status.canonical(),
        TaskState::Cancelled
    );
    assert_eq!(monitor.snapshot().attempted, 2);
    assert_eq!(monitor.snapshot().failed, 2);
    assert!(writer.cancel("committed", &now).is_err());
    assert!(writer.cancel("missing", &now).unwrap().is_none());
    assert_eq!(
        monitor.snapshot().attempted,
        2,
        "rejected and absent changes publish nothing"
    );
    notifications.restart();
    let broker = Broker::new(notifications.client());
    let mut updates = broker.subscribe("task.updated").unwrap();
    writer.create("next".into(), None, None, &now).unwrap();
    assert!(updates.receive(Duration::from_secs(3)).unwrap().is_some());
    assert_eq!(monitor.snapshot().attempted, 3);
    assert_eq!(
        monitor.snapshot().failed,
        2,
        "historical failures remain visible"
    );
    assert!(monitor.snapshot().last_error.is_none());
}

#[test]
fn deletion_invalidates_remote_readers_without_fabricating_status() {
    use codetether_api::tasks::Repository;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let redis = support::Redis::start(None);
    let writer = TaskService::new(PublishingRepository::new(
        RedisTaskStore::new(redis.client()),
        Broker::new(redis.client()),
        "api".into(),
    ));
    let reader = Arc::new(TaskService::new(RedisTaskStore::new(redis.client())));
    let now = Timestamp::now_naive_utc().unwrap();
    writer.create("deleted".into(), None, None, &now).unwrap();
    let (sender, receiver) = mpsc::channel();
    let snapshots = RedisTaskStore::new(redis.client());
    let _changes = reader
        .subscribe_changes("deleted".into(), move |id| {
            sender.send(snapshots.get(id).unwrap().is_none()).unwrap();
        })
        .unwrap();
    let statuses = Arc::new(AtomicUsize::new(0));
    let status_count = statuses.clone();
    let _status = reader
        .subscribe("deleted".into(), move |_| {
            status_count.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    let mut worker = UpdateWorker::start(Broker::new(redis.client()), reader.clone()).unwrap();
    assert!(!receiver.recv_timeout(Duration::from_secs(3)).unwrap());
    assert_eq!(statuses.load(Ordering::SeqCst), 1);
    assert!(writer.delete("deleted").unwrap());
    assert!(receiver.recv_timeout(Duration::from_secs(3)).unwrap());
    assert_eq!(
        statuses.load(Ordering::SeqCst),
        1,
        "deletion must not fabricate canceled/failed status"
    );
    assert!(!writer.delete("deleted").unwrap());
    worker.shutdown();
    let reconciled = reader.refresh_subscribers().unwrap();
    assert_eq!(reconciled.missing, 1);
    assert!(
        receiver.recv_timeout(Duration::from_secs(3)).unwrap(),
        "reconciliation also invalidates a missing task"
    );
}
