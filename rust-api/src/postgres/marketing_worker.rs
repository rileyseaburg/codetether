//! Runtime-owned autonomous marketing polling with durable admission.
use super::{
    conversation_runtime::Runtime, execution_claim::Error, loop_http::Services,
    marketing_automation, playbook_execution::authorize,
};
use crate::{
    ids::Uuid,
    json::{Object, Value},
    marketing::Executor,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
pub struct Options {
    pub interval: Duration,
    pub initial_delay: Duration,
    pub max_videos: u32,
}
impl Options {
    fn validate(&self) -> Result<(), Error> {
        if self.interval < Duration::from_millis(10)
            || self.interval > Duration::from_secs(86400)
            || self.initial_delay > Duration::from_secs(86400)
            || self.max_videos > 1000
        {
            Err(Error::Invalid)
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub rules_created: u64,
    pub cycles: u64,
    pub last_run: Option<String>,
    pub last_result: Option<Value>,
    pub halted: Option<Error>,
}
pub struct Worker {
    interval_seconds: u64,
    max_videos: u32,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<Status>>,
}
impl Worker {
    pub(super) fn start<
        I: IdentityVerifier + Send + Sync + 'static,
        E: Executor + Send + 'static,
    >(
        runtime: Runtime<()>,
        identity: Arc<I>,
        options: Options,
        mut executor: E,
    ) -> Result<Self, Error> {
        options.validate()?;
        let interval_seconds = options.interval.as_secs();
        let max_videos = options.max_videos;
        authorize(
            &Services {
                database: &runtime.database,
                opa: &runtime.opa,
                roles: &runtime.roles,
            },
            identity.as_ref(),
        )?;
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread=thread::Builder::new().name("marketing-automation".into()).spawn(move||{
            if !options.initial_delay.is_zero()&&!matches!(receiver.recv_timeout(options.initial_delay),Err(mpsc::RecvTimeoutError::Timeout)){return;}
            let mut event_cursor=super::marketing_rules::Cursor::default();
            loop{
                if !matches!(receiver.try_recv(),Err(mpsc::TryRecvError::Empty)){return;}
                let result=(||{
                    let id=Uuid::generate().map_err(|_|Error::Unavailable)?.hyphenated();
                    let now=Timestamp::now_naive_utc().map_err(|_|Error::Unavailable)?;
                    {let mut status=shared.lock().map_err(|_|Error::Unavailable)?;status.last_run=Some(id.clone());}
                    let before=super::marketing_rules::batch(&runtime,identity.as_ref(),&now,&mut event_cursor)?;
                    let value=marketing_automation::run(Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},identity.as_ref(),&id,options.max_videos,&now,&mut executor)?;
                    let after=super::marketing_rules::batch(&runtime,identity.as_ref(),&Timestamp::now_naive_utc().map_err(|_|Error::Unavailable)?,&mut event_cursor)?;
                    {let mut status=shared.lock().map_err(|_|Error::Unavailable)?;status.rules_created=status.rules_created.saturating_add(before.created).saturating_add(after.created);}
                    Ok(value)
                })();
                let Ok(mut status)=shared.lock()else{return;};status.cycles=status.cycles.saturating_add(1);
                match result{
                    Ok(value)=>{
                        let unknown=matches!(&value,Value::Object(o) if o.get("status")==Some(&Value::String("unknown".into())));
                        status.last_result=Some(value);
                        if unknown{status.halted=Some(Error::OutcomeUnknown);return;}
                    }
                    Err(error)=>{status.halted=Some(error);return;}
                }
                drop(status);
                if !matches!(receiver.recv_timeout(options.interval),Err(mpsc::RecvTimeoutError::Timeout)){return;}
            }
        }).map_err(|_|Error::Unavailable)?;
        Ok(Self {
            interval_seconds,
            max_videos,
            stop: Some(stop),
            thread: Some(thread),
            state,
        })
    }
    pub fn status(&self) -> Result<Status, Error> {
        self.state
            .lock()
            .map(|s| s.clone())
            .map_err(|_| Error::Unavailable)
    }
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
    pub fn health(&self) -> Object {
        Object::from([
            (
                "poll_interval_seconds".into(),
                Value::from(self.interval_seconds),
            ),
            (
                "max_videos_per_week".into(),
                Value::from(u64::from(self.max_videos)),
            ),
            ("running".into(), Value::Bool(self.is_running())),
            ("enabled".into(), Value::Bool(true)),
        ])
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
