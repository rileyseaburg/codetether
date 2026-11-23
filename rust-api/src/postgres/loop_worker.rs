//! Owned, bounded polling of loops in one authorized workspace.
use super::{
    Transaction,
    execution_claim::{Error, command, rows, text},
    loop_dispatch::{self, Iteration},
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding, execution::store::Publisher, ids::Uuid, routing,
    timestamp::Timestamp,
};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct Attempt {
    pub loop_id: String,
    pub iteration_id: String,
    pub task_id: String,
}
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub dispatched: u64,
    pub skipped: u64,
    pub failed: u64,
    pub publication_failed: u64,
    pub uncertain: Option<Attempt>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Copy)]
pub struct Options {
    pub interval: Duration,
    pub limit: u32,
    pub downgrade_threshold: f64,
}
impl Options {
    fn valid(self) -> bool {
        (Duration::from_millis(10)..=Duration::from_secs(3600)).contains(&self.interval)
            && (1..=100).contains(&self.limit)
            && self.downgrade_threshold.is_finite()
            && (0.0..=1.0).contains(&self.downgrade_threshold)
    }
}
/// Caller retains next_cursor between polls. Wrapping at the end prevents a
/// permanently denied loop from starving later IDs. Each dispatch rechecks
/// due time, limits, and workspace ownership while holding its loop lock.
pub fn poll<P: Publisher>(
    config: &Config,
    routing: &routing::Config,
    workspace: &WorkspaceBinding,
    options: Options,
    after: Option<&str>,
    now: &Timestamp,
    publisher: &P,
) -> Result<Report, Error> {
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if !options.valid() || after.is_some_and(|v| v.len() > 1024 || v.contains('\0')) {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect()
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let candidates = rows(
        &mut connection,
        "SELECT jsonb_build_object('id',l.id) FROM perpetual_loops l JOIN workspaces w ON w.id=l.workspace_id AND w.tenant_id=l.tenant_id WHERE l.tenant_id=$1 AND l.workspace_id=$2 AND w.path=$3 AND l.status='running' AND l.iterations_today < l.max_iterations_per_day AND ($4::text IS NULL OR l.id>$4) AND (l.last_iteration_at IS NULL OR l.last_iteration_at + l.iteration_interval_seconds * interval '1 second' <= $5::timestamptz) ORDER BY l.id LIMIT $6::integer",
        &[
            Some(workspace.tenant_id()),
            Some(workspace.id()),
            Some(workspace.path()),
            after,
            Some(&now.isoformat()),
            Some(&options.limit.to_string()),
        ],
    )?;
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    drop(connection);
    let mut report = Report::default();
    if candidates.len() == options.limit as usize {
        report.next_cursor = candidates
            .last()
            .and_then(|row| text(row, "id").ok().flatten())
            .map(str::to_owned);
    }
    for row in candidates {
        let loop_id = text(&row, "id")?.ok_or(Error::Unavailable)?.to_owned();
        let attempt = Attempt {
            loop_id,
            iteration_id: Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
            task_id: Uuid::generate()
                .map_err(|_| Error::Unavailable)?
                .hyphenated(),
        };
        match loop_dispatch::dispatch(
            config,
            routing,
            Iteration {
                workspace,
                loop_id: &attempt.loop_id,
                iteration_id: &attempt.iteration_id,
                task_id: &attempt.task_id,
                now,
                downgrade_threshold: options.downgrade_threshold,
            },
            publisher,
        ) {
            Ok(Some(created)) => {
                report.dispatched += 1;
                report.publication_failed += u64::from(created.publication.is_err());
            }
            Ok(None) => report.skipped += 1,
            Err(Error::OutcomeUnknown) => {
                report.uncertain = Some(attempt);
                break;
            }
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub polls: u64,
    pub dispatched: u64,
    pub skipped: u64,
    pub failed: u64,
    pub publication_failed: u64,
    pub uncertain: Option<Attempt>,
    pub halted: Option<Error>,
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
}
impl Worker {
    /// The verified workspace is an upper bound; durable ownership is rechecked
    /// for every dispatch. Publisher must finish promptly for timely shutdown.
    pub fn start<P: Publisher + Send + 'static>(
        config: Config,
        routing: routing::Config,
        workspace: Arc<WorkspaceBinding>,
        options: Options,
        publisher: P,
    ) -> Result<Self, Error> {
        Self::start_authorized(config, routing, workspace, options, publisher, || Ok(()))
    }
    /// Recheck the live scheduling grant before every bounded page.
    pub fn start_authorized<P, F>(
        config: Config,
        routing: routing::Config,
        workspace: Arc<WorkspaceBinding>,
        options: Options,
        publisher: P,
        authorize: F,
    ) -> Result<Self, Error>
    where
        P: Publisher + Send + 'static,
        F: Fn() -> Result<(), Error> + Send + 'static,
    {
        if !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        if !options.valid()
            || !config.endpoint.is_valid()
            || config.timeout.is_zero()
            || config.timeout > Duration::from_secs(60)
            || config.user.is_empty()
            || config.database.is_empty()
        {
            return Err(Error::Invalid);
        }
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = status.clone();
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("loop-dispatch".into())
            .spawn(move || {
                let mut cursor = None;
                loop {
                    match receiver.try_recv() {
                        Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    if let Err(error) = authorize() {
                        if let Ok(mut status) = shared.lock() {
                            status.halted = Some(error);
                        }
                        eprintln!("Loop background worker halted: {error:?}");
                        return;
                    }
                    let result = Timestamp::now_naive_utc()
                        .map_err(|_| Error::Unavailable)
                        .and_then(|now| {
                            poll(
                                &config,
                                &routing,
                                &workspace,
                                options,
                                cursor.as_deref(),
                                &now,
                                &publisher,
                            )
                        });
                    let Ok(mut status) = shared.lock() else {
                        return;
                    };
                    status.polls = status.polls.saturating_add(1);
                    match result {
                        Ok(report) => {
                            cursor = report.next_cursor;
                            status.dispatched = status.dispatched.saturating_add(report.dispatched);
                            status.skipped = status.skipped.saturating_add(report.skipped);
                            status.failed = status.failed.saturating_add(report.failed);
                            status.publication_failed = status
                                .publication_failed
                                .saturating_add(report.publication_failed);
                            if report.uncertain.is_some() {
                                status.uncertain = report.uncertain;
                                return;
                            }
                        }
                        Err(_) => status.failed = status.failed.saturating_add(1),
                    }
                    drop(status);
                    match receiver.recv_timeout(options.interval) {
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        _ => return,
                    }
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            status,
        })
    }
    pub(super) fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.status
            .lock()
            .map(|s| s.clone())
            .map_err(|_| Error::Unavailable)
    }
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn shutdown(&mut self) -> Result<(), Error> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| Error::Unavailable)?;
        }
        Ok(())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
