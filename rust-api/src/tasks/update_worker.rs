//! Owned broker receive loop with reconnect reconciliation and clean shutdown.
use super::{
    Repository, TaskService,
    updates::{Error, TaskUpdates},
};
use crate::broker::Broker;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Connected,
    Reconnecting,
    Stopped,
}
#[derive(Debug)]
pub enum StartError {
    Updates(Error),
    Thread,
}
struct Shared {
    stopping: AtomicBool,
    state: AtomicU8,
    rejected: AtomicU64,
}
pub struct UpdateWorker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}
impl UpdateWorker {
    /// Startup fails unless subscription and initial reconciliation succeed.
    pub fn start<R: Repository + 'static>(
        broker: Broker,
        tasks: Arc<TaskService<R>>,
    ) -> Result<Self, StartError> {
        let (updates, _) =
            TaskUpdates::subscribe_and_reconcile(&broker, &tasks).map_err(StartError::Updates)?;
        let shared = Arc::new(Shared {
            stopping: AtomicBool::new(false),
            state: AtomicU8::new(0),
            rejected: AtomicU64::new(0),
        });
        let runtime = shared.clone();
        let thread = thread::Builder::new()
            .name("task-updates".into())
            .spawn(move || run(broker, tasks, updates, runtime))
            .map_err(|_| StartError::Thread)?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }
    pub fn state(&self) -> State {
        match self.shared.state.load(Ordering::Acquire) {
            0 => State::Connected,
            1 => State::Reconnecting,
            _ => State::Stopped,
        }
    }
    pub fn rejected_notifications(&self) -> u64 {
        self.shared.rejected.load(Ordering::Relaxed)
    }
    /// Waits for any in-flight bounded Redis/policy operation before returning.
    pub fn shutdown(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}
impl Drop for UpdateWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
struct Finish(Arc<Shared>);
impl Drop for Finish {
    fn drop(&mut self) {
        self.0.state.store(2, Ordering::Release);
    }
}
fn run<R: Repository>(
    broker: Broker,
    tasks: Arc<TaskService<R>>,
    initial: TaskUpdates,
    shared: Arc<Shared>,
) {
    let _finish = Finish(shared.clone());
    let mut updates = Some(initial);
    let mut delay = Duration::from_millis(100);
    let mut reconciled = Instant::now();
    while !shared.stopping.load(Ordering::Acquire) {
        let Some(subscription) = updates.as_mut() else {
            thread::park_timeout(delay);
            if shared.stopping.load(Ordering::Acquire) {
                break;
            }
            match TaskUpdates::subscribe_and_reconcile(&broker, &tasks) {
                Ok((subscription, _)) => {
                    updates = Some(subscription);
                    reconciled = Instant::now();
                    delay = Duration::from_millis(100);
                    shared.state.store(0, Ordering::Release);
                }
                Err(_) => delay = (delay * 2).min(Duration::from_secs(5)),
            }
            continue;
        };
        let failed = match subscription.receive(&tasks, Duration::from_millis(500)) {
            Ok(_) => false,
            Err(Error::InvalidNotification | Error::Broker(crate::broker::Error::InvalidEvent)) => {
                shared.rejected.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(_) => true,
        };
        // Pub/sub is not durable. Periodic snapshots also repair a publisher
        // crash between its storage commit and notification publication.
        let failed = failed
            || (reconciled.elapsed() >= Duration::from_secs(30) && {
                reconciled = Instant::now();
                tasks.refresh_subscribers().is_err()
            });
        if failed {
            updates = None;
            shared.state.store(1, Ordering::Release);
        }
    }
}
