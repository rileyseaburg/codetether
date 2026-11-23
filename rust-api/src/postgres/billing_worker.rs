//! Runtime-owned, live-authorized polling of the durable Stripe inbox.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, rows, text},
    loop_http::Services,
    stripe_dispatch::{self, Outcome},
    stripe_instance, user_checkout,
};
use crate::{http::client::LocalClient, policy::access::IdentityVerifier, timestamp::Timestamp};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
pub struct Options {
    pub interval: Duration,
    pub initial_delay: Duration,
    pub batch_size: u32,
    pub scaling_enabled: bool,
}
impl Options {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if self.interval < Duration::from_millis(10)
            || self.interval > Duration::from_secs(86400)
            || self.initial_delay > Duration::from_secs(86400)
            || !(1..=100).contains(&self.batch_size)
        {
            Err(Error::Invalid)
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ticks: u64,
    pub inspected: u64,
    pub completed: u64,
    pub errors: u64,
    pub conversions_delivered: u64,
    pub conversion_rules_created: u64,
    pub conversion_halted: Option<String>,
    pub last_event: Option<String>,
    pub halted: Option<Error>,
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<Status>>,
}
impl Worker {
    pub(super) fn start<I: IdentityVerifier + Send + Sync + 'static>(
        runtime: Runtime<()>,
        identity: Arc<I>,
        options: Options,
        stripe: LocalClient,
        cluster: Option<LocalClient>,
        marketing: Option<LocalClient>,
    ) -> Result<Self, Error> {
        options.validate()?;
        if options.scaling_enabled && cluster.is_none() {
            return Err(Error::Invalid);
        }
        let services = Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        };
        stripe_instance::authorize(&services, identity.as_ref())?;
        let state = Arc::new(Mutex::new(Status::default()));
        let shared = state.clone();
        let (stop, receiver) = mpsc::channel();
        let thread=thread::Builder::new().name("billing-inbox".into()).spawn(move||{
            let services=Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
            let mut cursor:Option<(String,String)>=None;
            let mut conversion_cursor=super::conversion_rules::Cursor::default();
            if !options.initial_delay.is_zero() && !matches!(receiver.recv_timeout(options.initial_delay),Err(mpsc::RecvTimeoutError::Timeout)){return;}
            loop {
                if !matches!(receiver.try_recv(),Err(mpsc::TryRecvError::Empty)){return;}
                let halt=|error|{if let Ok(mut state)=shared.lock(){state.halted=Some(error);}eprintln!("Billing inbox worker halted: {error:?}");};
                if let Err(e)=stripe_instance::authorize(&services,identity.as_ref()){halt(e);return;}
                let page=(||{
                    let mut conn=runtime.database.connect().map_err(|_|Error::Unavailable)?;command(&mut conn,"BEGIN",Transaction::InTransaction)?;
                    rows(&mut conn,"SELECT jsonb_build_object('id',event_id,'received_at',received_at::text) FROM stripe_webhook_inbox WHERE status='pending' AND ($1::timestamptz IS NULL OR (received_at,event_id)>($1::timestamptz,$2::text)) ORDER BY received_at,event_id LIMIT $3::int",&[cursor.as_ref().map(|c|c.0.as_str()),cursor.as_ref().map(|c|c.1.as_str()),Some(&options.batch_size.to_string())])
                })();
                if let Ok(mut s)=shared.lock(){s.ticks=s.ticks.saturating_add(1);}else{return;}
                match page {
                    Err(_)=>{if let Ok(mut s)=shared.lock(){s.errors=s.errors.saturating_add(1);}},
                    Ok(page)=>{
                        if page.is_empty(){cursor=None;}
                        for row in page {
                            if !matches!(receiver.try_recv(),Err(mpsc::TryRecvError::Empty)){return;}
                            let (Ok(Some(id)),Ok(Some(received)))=(text(&row,"id"),text(&row,"received_at"))else{halt(Error::Invalid);return;};
                            cursor=Some((received.into(),id.into()));
                            let now=match Timestamp::now_naive_utc(){Ok(t)=>t,Err(_)=>{halt(Error::Unavailable);return;}};
                            let auth_failed=std::cell::Cell::new(None);
                            let guard=||stripe_instance::authorize(&services,identity.as_ref()).inspect_err(|e|auth_failed.set(Some(*e)));
                            let result=(||{
                                let result=stripe_dispatch::process_checked(&runtime.database,id,&now,options.scaling_enabled,|subscription|{guard()?;let value=user_checkout::fetch(&stripe,subscription)?;guard()?;Ok(value)},guard)?;
                                if result==Outcome::PendingActions {
                                    let Some(cluster)=&cluster else{return Ok(result)};
                                    stripe_instance::run(&services,identity.as_ref(),id,&now,cluster)?;
                                    return stripe_dispatch::process_checked(&runtime.database,id,&now,options.scaling_enabled,|subscription|{guard()?;let value=user_checkout::fetch(&stripe,subscription)?;guard()?;Ok(value)},guard);
                                }
                                Ok(result)
                            })();
                            if let Ok(mut s)=shared.lock(){s.inspected=s.inspected.saturating_add(1);s.last_event=Some(id.into());match &result{Ok(Outcome::Completed|Outcome::Ignored|Outcome::Duplicate)=>s.completed=s.completed.saturating_add(1),Err(_)=>s.errors=s.errors.saturating_add(1),_=>()}}else{return;}
                            if let Some(e)=auth_failed.get(){halt(e);return;}
                            if matches!(result,Err(Error::Forbidden|Error::OutcomeUnknown)){halt(result.unwrap_err());return;}
                        }
                    }
                }
                if let Some(marketing)=&marketing {
                    let now=match Timestamp::now_naive_utc(){Ok(t)=>t,Err(_)=>{halt(Error::Unavailable);return;}};
                    match super::conversion_rules::batch(&runtime,identity.as_ref(),&now,&mut conversion_cursor) {
                        Ok(report)=>{if let Ok(mut state)=shared.lock(){state.conversion_rules_created=state.conversion_rules_created.saturating_add(report.created);state.errors=state.errors.saturating_add(report.failed+report.publication_failed);}},
                        Err(e)=>{halt(e);return;}
                    }
                    let mut sender=super::conversion_delivery::LocalMarketing(marketing.clone());
                    match super::conversion_forward::batch(&runtime.database,&now,&mut sender,||stripe_instance::authorize(&services,identity.as_ref())) {
                        Ok(report)=>{
                            if let Ok(mut state)=shared.lock(){state.conversions_delivered=state.conversions_delivered.saturating_add(report.delivered);state.conversion_halted=report.halted.clone();}else{return;}
                            if report.halted.is_some(){halt(Error::OutcomeUnknown);return;}
                        },
                        Err(Error::Forbidden)=>{halt(Error::Forbidden);return;},
                        Err(e)=>{if let Ok(mut state)=shared.lock(){state.errors=state.errors.saturating_add(1);}
                            if e==Error::OutcomeUnknown{halt(e);return;}}
                    }
                }
                if !matches!(receiver.recv_timeout(options.interval),Err(mpsc::RecvTimeoutError::Timeout)){return;}
            }
        }).map_err(|_|Error::Unavailable)?;
        Ok(Self {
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
