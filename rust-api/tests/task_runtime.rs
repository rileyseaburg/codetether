#![cfg(unix)]
#[path = "support/redis.rs"]
#[allow(dead_code)]
mod support;
use codetether_api::{
    task_state::TaskState,
    tasks::{runtime::TaskRuntime, update_worker::State},
    timestamp::Timestamp,
};
use std::{sync::mpsc, time::Duration};

#[test]
fn composed_runtimes_exchange_commits_and_deletions_and_own_shutdown() {
    let redis = support::Redis::start(Some("synthetic-runtime-password"));
    let client = redis.client().database(3);
    let mut writer_runtime = TaskRuntime::start(client.clone(), "writer".into()).unwrap();
    let mut reader_runtime = TaskRuntime::start(client, "reader".into()).unwrap();
    let writer = writer_runtime.tasks();
    let reader = reader_runtime.tasks();
    let (sender, receiver) = mpsc::channel();
    let snapshots = reader.clone();
    let subscription = reader
        .subscribe_changes("shared".into(), move |id| {
            sender
                .send(
                    snapshots
                        .get(id)
                        .unwrap()
                        .map(|task| task.status.canonical()),
                )
                .unwrap();
        })
        .unwrap();
    let now = Timestamp::now_naive_utc().unwrap();
    writer.create("shared".into(), None, None, &now).unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(3)).unwrap(),
        Some(TaskState::Submitted)
    );
    writer.cancel("shared", &now).unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(3)).unwrap(),
        Some(TaskState::Cancelled)
    );
    assert!(writer.delete("shared").unwrap());
    assert_eq!(receiver.recv_timeout(Duration::from_secs(3)).unwrap(), None);
    assert_eq!(writer_runtime.health().publication.attempted, 3);
    assert_eq!(writer_runtime.health().publication.failed, 0);
    assert_eq!(
        reader_runtime.health().publication.attempted,
        0,
        "invalidation must not republish"
    );
    assert_eq!(reader_runtime.health().receiver, State::Connected);
    // The configured DB is honored by both runtimes; default DB stays empty.
    assert!(matches!(
        redis.client().command(&[b"DBSIZE"]).unwrap(),
        codetether_api::redis::Reply::Integer(0)
    ));
    drop(subscription);
    reader_runtime.shutdown();
    writer_runtime.shutdown();
    assert_eq!(reader_runtime.health().receiver, State::Stopped);
    assert_eq!(writer_runtime.health().receiver, State::Stopped);
    assert_eq!(std::sync::Arc::strong_count(&reader), 2);
    drop(reader_runtime);
    assert_eq!(std::sync::Arc::strong_count(&reader), 1);
}
#[test]
fn runtime_refuses_unavailable_store() {
    let mut redis = support::Redis::start(None);
    let client = redis.client();
    redis.stop();
    assert!(TaskRuntime::start(client, "api".into()).is_err());
}
