//! Owned serial webhook scheduler. No transport retry bypasses the durable claim.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    notification_webhook::Webhook,
    webhook_config::Config,
};
use crate::{
    http::{Header, Request},
    json::Value,
};
use std::{
    sync::{Arc, Condvar, Mutex, Weak},
    thread::{self, JoinHandle},
};
pub struct Worker {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}
impl Worker {
    pub fn start<A: Authenticate + Send + Sync + 'static>(
        runtime: Weak<Runtime<A>>,
        config: Config,
    ) -> Result<Self, String> {
        let host = runtime.upgrade().ok_or("webhook runtime unavailable")?;
        let request = credential(&config).map_err(|_| "webhook service credential unavailable")?;
        let subject =
            subject(&host, &request, &config).map_err(|_| "webhook service credential rejected")?;
        sender(&config).map_err(|_| "webhook signing configuration unavailable")?;
        // A bad policy configuration must fail before the application accepts traffic.
        host.pending_webhooks(&config.tenant, &config.destination, config.batch, &request)
            .map_err(|_| "webhook authorization or storage unavailable")?;
        drop(host);
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = stop.clone();
        let thread=thread::Builder::new().name("webhook-delivery".into()).spawn(move || {
            loop {
                if stopped(&signal) { return; }
                let Some(host)=runtime.upgrade() else { return; };
                let Ok(request)=credential(&config) else { eprintln!("Webhook worker halted: credential unavailable");return; };
                if subject_matches(&host,&request,&config,&subject).is_err() { eprintln!("Webhook worker halted: identity changed or revoked");return; }
                match host.pending_webhooks(&config.tenant,&config.destination,config.batch,&request) {
                    Ok(runs)=>for run in runs {
                        if stopped(&signal) { return; }
                        let Ok(request)=credential(&config) else { return; };
                        if subject_matches(&host,&request,&config,&subject).is_err() { eprintln!("Webhook worker halted: identity changed or revoked");return; }
                        let Ok(sender)=sender(&config) else { eprintln!("Webhook worker halted: signing secret unavailable");return; };
                        match host.deliver_webhook(&config.tenant,&run,&request,&sender) {
                            Err(Error::Forbidden|Error::OutcomeUnknown)=> { eprintln!("Webhook worker halted: authorization rejected or commit uncertain");return; }
                            Err(error)=>eprintln!("Webhook delivery deferred: {error:?}"),
                            Ok(_)=>(),
                        }
                    },
                    Err(Error::Forbidden)=> {eprintln!("Webhook worker halted: authorization rejected");return;}
                    Err(error)=>eprintln!("Webhook discovery deferred: {error:?}"),
                }
                drop(host);
                let (lock,wake)=&*signal;
                let Ok(guard)=lock.lock() else { return; };
                let Ok((guard,_))=wake.wait_timeout_while(guard,config.interval,|stop|!*stop) else { return; };
                if *guard {return;}
            }
        }).map_err(|_|"cannot start webhook worker")?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn shutdown(&mut self) {
        if let Ok(mut stop) = self.stop.0.lock() {
            *stop = true;
            self.stop.1.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn stopped(stop: &(Mutex<bool>, Condvar)) -> bool {
    stop.0.lock().map_or(true, |v| *v)
}
fn subject<A: Authenticate>(
    host: &Runtime<A>,
    request: &Request,
    config: &Config,
) -> Result<Value, Error> {
    host.notification_identity(request, &config.tenant)?
        .get("user_id")
        .cloned()
        .ok_or(Error::Forbidden)
}
fn subject_matches<A: Authenticate>(
    host: &Runtime<A>,
    request: &Request,
    config: &Config,
    expected: &Value,
) -> Result<(), Error> {
    if &subject(host, request, config)? == expected {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}
fn credential(config: &Config) -> Result<Request, ()> {
    let token = crate::forgejo::config::read(&config.service_token, 16384)?;
    let token = token.trim();
    if token.is_empty() || token.bytes().any(|b| b <= 32 || b >= 127) {
        return Err(());
    }
    Ok(Request {
        method: "POST".into(),
        target: "/internal/webhook-delivery".into(),
        headers: vec![Header {
            name: "authorization".into(),
            value: format!("Bearer {token}").into_bytes(),
        }],
        trailers: vec![],
        body: vec![],
    })
}
fn sender(config: &Config) -> Result<Webhook, ()> {
    let secret = crate::forgejo::config::read(&config.signing_secret, 4096)?;
    Webhook::new(
        &config.destination,
        secret.trim_end_matches(['\r', '\n']).as_bytes(),
    )
    .map_err(|_| ())
}
