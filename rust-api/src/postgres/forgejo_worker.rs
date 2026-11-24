//! Runtime-owned, serial publication jobs with reloadable credential files.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    forgejo_runtime::verified,
    forgejo_transcript::{Binding, Error},
};
use crate::{
    forgejo::config::{self, Config},
    http::{Header, Request},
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
        let host = runtime.upgrade().ok_or("Forgejo runtime unavailable")?;
        let request = credential(&config).map_err(|_| "Forgejo service credential unavailable")?;
        let mut subjects = Vec::new();
        for binding in &config.bindings {
            let user = verified(&host, &request, &binding.tenant)
                .map_err(|_| "Forgejo service credential verification failed")?;
            subjects.push(
                user.get("user_id")
                    .cloned()
                    .ok_or("Forgejo service identity missing")?,
            );
        }
        let mut legacy_cursors=vec![None::<u64>;config.issues.len()];
        let mut issue_cursors=vec![None::<String>;config.issues.len()];
        let mut remediation_subjects=Vec::new();
        let mut remediation_cursors=vec![None::<String>;config.remediations.len()];
        for job in &config.remediations {
            let user=verified(&host,&request,&job.tenant).map_err(|_|"Forgejo remediation credential rejected")?;
            remediation_subjects.push(user.get("user_id").cloned().ok_or("Forgejo remediation identity missing")?);
            let secret=config::read(&job.secret_file,65536).map_err(|_|"Forgejo remediation key unavailable")?;
            if secret.is_empty() {return Err("Forgejo remediation key is empty".into());}
        }
        let mut status_subjects=Vec::new();
        let mut status_cursors=vec![None::<String>;config.statuses.len()];
        for job in &config.statuses {
            let user=verified(&host,&request,&job.tenant).map_err(|_|"Forgejo status credential rejected")?;
            status_subjects.push(user.get("user_id").cloned().ok_or("Forgejo status identity missing")?);
        }
        let mut issue_subjects=Vec::new();
        for job in &config.issues {
            let user=verified(&host,&request,&job.tenant).map_err(|_|"Forgejo issue service credential rejected")?;
            issue_subjects.push(user.get("user_id").cloned().ok_or("Forgejo issue service identity missing")?);
        }
        let mut owner_subjects=Vec::new();
        for job in &config.owners {
            let user=verified(&host,&request,&job.tenant).map_err(|_|"Forgejo owner service credential verification failed")?;
            owner_subjects.push(user.get("user_id").cloned().ok_or("Forgejo owner service identity missing")?);
        }
        let mut repository_subjects=Vec::new();
        for binding in &config.repositories {
            let user=verified(&host,&request,&binding.tenant).map_err(|_|"Forgejo enrollment service credential rejected")?;
            repository_subjects.push(user.get("user_id").cloned().ok_or("Forgejo enrollment service identity missing")?);
        }
        let mut merge_subjects=Vec::new();
        for job in &config.merges {
            let user=verified(&host,&request,&job.tenant).map_err(|_|"Forgejo merge service credential rejected")?;
            merge_subjects.push(user.get("user_id").cloned().ok_or("Forgejo merge service identity missing")?);
        }
        let mut job_subjects=Vec::new();
        for job in &config.task_jobs {
            let user=verified(&host,&request,&job.tenant).map_err(|_|"Job scheduler credential rejected")?;
            job_subjects.push(user.get("user_id").cloned().ok_or("Job scheduler identity missing")?);
        }
        let mut job_cursors=vec![[String::new(),String::new(),String::new(),String::new()];config.task_jobs.len()];
        let mut merge_cursors=vec![String::new();config.merges.len()];
        let mut cursors=vec![0_u64;config.repositories.len()];
        token(&config).map_err(|_| "Forgejo token unavailable")?;
        drop(host);
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = stop.clone();
        let thread = thread::Builder::new()
            .name("forgejo-publication".into())
            .spawn(move || {
                loop {
                    for (job, subject) in config.bindings.iter().zip(&subjects) {
                        if stopped(&signal) {
                            return;
                        }
                        let Some(host) = runtime.upgrade() else {
                            return;
                        };
                        let Ok(request) = credential(&config) else {
                            eprintln!("Forgejo publisher halted: service credential unavailable");
                            return;
                        };
                        let Ok(user) = verified(&host, &request, &job.tenant) else {
                            eprintln!("Forgejo publisher halted: service credential rejected");
                            return;
                        };
                        if user.get("user_id") != Some(subject) {
                            eprintln!("Forgejo publisher halted: service identity changed");
                            return;
                        }
                        let Ok(token) = token(&config) else {
                            eprintln!("Forgejo publisher halted: token unavailable");
                            return;
                        };
                        let binding = Binding {
                            tenant: &job.tenant,
                            task: &job.task,
                            repository: &job.repository,
                            remote_task: job.remote_task,
                        };
                        let active = {
                            match host.active_forgejo_task(&binding,config.address,&token,&request) {
                                Ok(Some(task))=>task,
                                Ok(None)=>continue,
                                Err(super::execution_claim::Error::Forbidden)=>{eprintln!("Forgejo publisher halted: handoff authorization rejected");return;}
                                Err(error)=>{eprintln!("Forgejo handoff deferred: {error:?}");continue;}
                            }
                        };
                        let binding=Binding{task:&active,..binding};
                        match host.publish_forgejo_task(
                            &binding,
                            config.address,
                            &token,
                            &request,
                            job.terminal_lifecycle,
                        ) {
                            Ok(count) => {
                                if let Some(review) = &job.review {
                                    if stopped(&signal) {return;}
                                    let job_workspaces: Vec<String> = config.task_jobs.iter()
                                        .filter(|j| j.tenant == binding.tenant && j.repository == binding.repository)
                                        .map(|j| j.workspace.clone()).collect();
                                    let target=super::forgejo_review_runtime::Target{
                                        address:config.address,number:review.number,
                                        options:super::forgejo_review_admission::Options{model:&review.model,priority:review.priority,timeout:review.timeout,job_workspaces:&job_workspaces},
                                    };
                                    match host.start_forgejo_followup(&binding,&target,&token,&request){
                                        Ok(Some(result)) if !result.notified=>eprintln!("Forgejo followup committed; worker notification deferred"),
                                        Ok(_)=>(),
                                        Err(super::execution_claim::Error::Forbidden)=>{eprintln!("Forgejo publisher halted: followup authorization rejected");return;}
                                        Err(error)=>eprintln!("Forgejo followup deferred: {error:?}"),
                                    }
                                }
                                if let Some(settings) = &job.temporal {
                                    if stopped(&signal) {return;}
                                    let Ok(secret)=config::read(&settings.token_file,4096) else {
                                        eprintln!("Temporal signal deferred: credential unavailable");
                                        continue;
                                    };
                                    let destination=super::temporal_signals::Destination{
                                        tenant:&job.tenant,repository:&job.repository,remote_task:job.remote_task,
                                        address:settings.address,namespace:&settings.namespace,run_id:&settings.run_id,
                                    };
                                    match host.publish_temporal_terminal(&destination,&active,secret.trim(),&request) {
                                        Ok(_)=>(),
                                        Err(super::execution_claim::Error::Forbidden)=>{
                                            eprintln!("Forgejo publisher halted: Temporal signal authorization rejected");return;
                                        }
                                        Err(error)=>eprintln!("Temporal signal deferred: {error:?}"),
                                    }
                                }
                                if let Some(issue) = job.terminal_issue {
                                    if stopped(&signal) { return; }
                                    let destination = super::forgejo_terminal::Destination {
                                        binding, address: config.address, issue,
                                    };
                                    match host.publish_forgejo_terminal(&destination, &token, &request) {
                                        Ok(_) => (),
                                        Err(super::execution_claim::Error::Forbidden) => {
                                            eprintln!("Forgejo publisher halted: terminal comment authorization rejected");
                                            return;
                                        }
                                        Err(error) => eprintln!("Forgejo terminal comment deferred: {error:?}"),
                                    }
                                }
                                if count > 0 {
                                    eprintln!("Published {count} Forgejo transcript events");
                                }
                            }
                            Err(Error::Forbidden) => {
                                eprintln!("Forgejo publisher halted: authorization rejected");
                                return;
                            }
                            Err(error) => eprintln!("Forgejo publication deferred: {error:?}"),
                        }
                    }
                    for (((job,subject),cursor),legacy_cursor) in config.issues.iter().zip(&issue_subjects).zip(&mut issue_cursors).zip(&mut legacy_cursors) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else {return;};
                        let Ok(request)=credential(&config) else {eprintln!("Forgejo issue consumer halted: credential unavailable");return;};
                        let Ok(user)=verified(&host,&request,&job.tenant) else {eprintln!("Forgejo issue consumer halted: credential rejected");return;};
                        if user.get("user_id")!=Some(subject) {eprintln!("Forgejo issue consumer halted: identity changed");return;}
                        let Ok(token)=token(&config) else {eprintln!("Forgejo issue consumer halted: token unavailable");return;};
                        let binding=super::forgejo_issue_inbox::Binding{tenant:&job.tenant,repository:&job.repository,workspace:&job.workspace,worker:&job.worker,model:&job.model};
                        let target=super::forgejo_issue_plans::Target{address:config.address,clone_url:&job.clone_url,token:&token};
                        use super::{forgejo_issue_consumer::Outcome,execution_claim::Error as IssueError};
                        if let Some(base)=config.legacy_inbox_api_base.as_deref() {
                            let bot=std::env::var("FORGEJO_BOT_USERNAME").unwrap_or_else(|_|"codetether".into());
                            let aliases=std::env::var("CODETETHER_BOT_ALIASES").unwrap_or_default();
                            let mentions=crate::github::mention::Mentions::new(&bot,&aliases);
                            let source=super::forgejo_legacy_transfer::Source{api_base:base,mentions:&mentions,bot:&bot};
                            match host.tick_forgejo_legacy_groups(&binding,&source,*legacy_cursor,&request) {
                                Ok(report)=>{
                                    *legacy_cursor=report.next;
                                    if report.transferred>0 {eprintln!("Forgejo legacy inbox: {} receipts transferred",report.transferred);}
                                    for issue in report.reconciliation {eprintln!("Forgejo legacy inbox: issue {issue} requires reconciliation");}
                                    for (issue,error) in report.deferred {eprintln!("Forgejo legacy inbox: issue {issue} deferred: {error:?}");}
                                }
                                Err(IssueError::Forbidden)=>{eprintln!("Forgejo legacy transfer halted: authorization rejected");return;}
                                Err(error)=>eprintln!("Forgejo legacy inbox scan deferred: {error:?}"),
                            }
                        }
                        match host.consume_forgejo_issue(&binding,&target,&request) {
                            Ok(Outcome::Created{..})=>eprintln!("Forgejo issue task creation confirmed"),
                            Ok(Outcome::Idle|Outcome::Busy)=>(),
                            Ok(Outcome::Failed{error:IssueError::Forbidden,..})|Err(IssueError::Forbidden)=>{
                                eprintln!("Forgejo issue consumer halted: authorization rejected");return;
                            }
                            Ok(Outcome::Failed{error,..})|Err(error)=>eprintln!("Forgejo issue dispatch deferred: {error:?}"),
                        }
                        if stopped(&signal) {return;}
                        let Ok(now)=crate::timestamp::Timestamp::now_naive_utc() else {eprintln!("Forgejo workflow tick deferred: clock unavailable");continue;};
                        use super::forgejo_workflow_scheduler::ReviewOwner;
                        let owners:Vec<_>=config.repositories.iter()
                            .filter(|review|review.tenant==job.tenant && review.repository==job.repository)
                            .map(|review|ReviewOwner{number:None,workspace:&review.workspace})
                            .chain(config.owners.iter()
                                .filter(|review|review.tenant==job.tenant && review.repository==job.repository)
                                .map(|review|ReviewOwner{number:Some(review.number),workspace:&review.workspace}))
                            .collect();
                        match host.tick_forgejo_issue_workflows_with_owners(&binding,&target,cursor.as_deref(),&now,&owners,&request) {
                            Ok(report)=>{
                                *cursor=report.next;
                                if report.prepared>0 || report.coded>0 || report.advanced>0 {eprintln!("Forgejo workflows: {} preparations and {} code tasks admitted, {} stages completed",report.prepared,report.coded,report.advanced);}
                                for (_,error) in report.deferred {eprintln!("Forgejo workflow tick deferred: {error:?}");}
                            }
                            Err(IssueError::Forbidden)=>{eprintln!("Forgejo workflow worker halted: authorization rejected");return;}
                            Err(error)=>eprintln!("Forgejo workflow scan deferred: {error:?}"),
                        }
                    }
                    for ((job,subject),cursor) in config.statuses.iter().zip(&status_subjects).zip(&mut status_cursors) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else {return;};
                        let Ok(request)=credential(&config) else {eprintln!("Forgejo status worker halted: credential unavailable");return;};
                        let Ok(user)=verified(&host,&request,&job.tenant) else {eprintln!("Forgejo status worker halted: credential rejected");return;};
                        if user.get("user_id")!=Some(subject) {eprintln!("Forgejo status worker halted: identity changed");return;}
                        let Ok(token)=token(&config) else {eprintln!("Forgejo status worker halted: token unavailable");return;};
                        let Ok(status)=crate::forgejo::status_target::Client::new(config.address,&job.repository,&token) else {return;};
                        let Ok(checkout)=crate::forgejo::issue_plan::Client::new(config.address,&job.repository,&job.clone_url,&token) else {return;};
                        let Ok(now)=crate::timestamp::Timestamp::now_naive_utc() else {continue;};
                        let binding=super::forgejo_issue_inbox::Binding{tenant:&job.tenant,repository:&job.repository,workspace:&job.workspace,worker:&job.worker,model:&job.model};
                        let sources=super::forgejo_status_admission::Sources{enabled:true,status:&status,checkout:&checkout};
                        match host.tick_forgejo_status(&binding,&sources,cursor.as_deref(),&now,&request) {
                            Ok(report)=>{
                                *cursor=report.next;
                                if report.admitted>0 {eprintln!("Forgejo statuses: {} repairs admitted",report.admitted);}
                                for (_,error) in report.deferred {eprintln!("Forgejo status deferred: {error:?}");}
                            }
                            Err(super::execution_claim::Error::Forbidden)=>{eprintln!("Forgejo status worker halted: authorization rejected");return;}
                            Err(error)=>eprintln!("Forgejo status scan deferred: {error:?}"),
                        }
                    }
                    for ((job,subject),cursor) in config.remediations.iter().zip(&remediation_subjects).zip(&mut remediation_cursors) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else {return;};
                        let Ok(request)=credential(&config) else {eprintln!("Forgejo remediation halted: credential unavailable");return;};
                        let Ok(user)=verified(&host,&request,&job.tenant) else {eprintln!("Forgejo remediation halted: credential rejected");return;};
                        if user.get("user_id")!=Some(subject) {eprintln!("Forgejo remediation halted: identity changed");return;}
                        let Ok(token)=token(&config) else {eprintln!("Forgejo remediation halted: token unavailable");return;};
                        let Ok(secret)=config::read(&job.secret_file,65536) else {eprintln!("Forgejo remediation halted: key unavailable");return;};
                        if secret.is_empty() {eprintln!("Forgejo remediation halted: key empty");return;}
                        let Ok(now)=crate::timestamp::Timestamp::now_naive_utc() else {eprintln!("Forgejo remediation deferred: clock unavailable");continue;};
                        let binding=super::forgejo_issue_inbox::Binding{tenant:&job.tenant,workspace:&job.workspace,repository:&job.repository,worker:&job.worker,model:&job.model};
                        let target=super::forgejo_remediation_creation::Target{address:config.address,token:&token,key:crate::forgejo::remediation_provenance::Key{id:&job.key_id,secret:secret.as_bytes(),tenant:&job.tenant,agent:&job.worker}};
                        match host.tick_forgejo_remediation(&binding,&target,cursor.as_deref(),&now,&request) {
                            Ok(report)=>{
                                *cursor=report.next;
                                if report.created+report.admitted+report.advanced>0 {eprintln!("Forgejo remediation: {} created, {} admitted, {} transitions",report.created,report.admitted,report.advanced);}
                                for (_,error) in report.deferred {
                                    if error==super::execution_claim::Error::Forbidden {eprintln!("Forgejo remediation halted: authorization rejected");return;}
                                    eprintln!("Forgejo remediation deferred: {error:?}");
                                }
                            }
                            Err(super::execution_claim::Error::Forbidden)=>{eprintln!("Forgejo remediation halted: authorization rejected");return;}
                            Err(error)=>eprintln!("Forgejo remediation scan deferred: {error:?}"),
                        }
                    }
                    for (job,subject) in config.owners.iter().zip(&owner_subjects) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else {return;};
                        let Ok(request)=credential(&config) else {eprintln!("Forgejo owner worker halted: credential unavailable");return;};
                        let Ok(user)=verified(&host,&request,&job.tenant) else {eprintln!("Forgejo owner worker halted: credential rejected");return;};
                        if user.get("user_id")!=Some(subject) {eprintln!("Forgejo owner worker halted: identity changed");return;}
                        let Ok(token)=token(&config) else {eprintln!("Forgejo owner worker halted: token unavailable");return;};
                        let Ok(client)=crate::forgejo::client::Client::new(config.address,&token,&job.repository,1) else {return;};
                        if let Err(error)=host.tick_forgejo_owner(job,config.task_jobs.iter().any(|j| j.tenant == job.tenant && j.repository == job.repository && j.workspace == job.workspace),&client,&request) {
                            eprintln!("Forgejo owner tick deferred: {error:?}");
                        }
                        if let Some(base)=&config.recovery_api_base {
                            if stopped(&signal) {return;}
                            if let Err(error)=host.tick_forgejo_recoveries(job,&client,base,&token,&request) {
                                eprintln!("Forgejo recovery tick deferred: {error:?}");
                            }
                        }
                    }
                    for ((binding,subject),cursor) in config.repositories.iter().zip(&repository_subjects).zip(&mut cursors) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else {return;};
                        let Ok(request)=credential(&config) else {eprintln!("Forgejo enrollment worker halted: credential unavailable");return;};
                        let Ok(user)=verified(&host,&request,&binding.tenant) else {eprintln!("Forgejo enrollment worker halted: credential rejected");return;};
                        if user.get("user_id")!=Some(subject) {eprintln!("Forgejo enrollment worker halted: identity changed");return;}
                        let Ok(token)=token(&config) else {eprintln!("Forgejo enrollment worker halted: token unavailable");return;};
                        let Ok(client)=crate::forgejo::client::Client::new(config.address,&token,&binding.repository,1) else {return;};
                        let jobs=match host.forgejo_enrollments(binding,*cursor,&request) {
                            Ok(jobs)=>jobs,
                            Err(error)=>{eprintln!("Forgejo enrollment scan deferred: {error:?}");continue;}
                        };
                        if jobs.is_empty() {*cursor=0;}
                        for job in jobs {
                            if stopped(&signal) {return;}
                            *cursor=job.number;
                            if let Err(error)=host.tick_forgejo_owner(&job,config.task_jobs.iter().any(|j| j.tenant == job.tenant && j.repository == job.repository && j.workspace == job.workspace),&client,&request) {
                                eprintln!("Forgejo enrolled review deferred: {error:?}");
                            }
                            if let Some(base)=&config.recovery_api_base {
                                if stopped(&signal) {return;}
                                if let Err(error)=host.tick_forgejo_recoveries(&job,&client,base,&token,&request) {
                                    eprintln!("Forgejo enrolled recovery deferred: {error:?}");
                                }
                            }
                        }
                    }
                    for ((job,subject),cursor) in config.merges.iter().zip(&merge_subjects).zip(&mut merge_cursors) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else {return;};
                        let Ok(request)=credential(&config) else {eprintln!("Forgejo merge worker halted: credential unavailable");return;};
                        let Ok(user)=verified(&host,&request,&job.tenant) else {eprintln!("Forgejo merge worker halted: credential rejected");return;};
                        if user.get("user_id")!=Some(subject) {eprintln!("Forgejo merge worker halted: identity changed");return;}
                        let Ok(token)=token(&config) else {eprintln!("Forgejo merge worker halted: token unavailable");return;};
                        let sources=match host.forgejo_merge_sources(job,cursor,&request) {
                            Ok(sources)=>sources,
                            Err(error)=>{eprintln!("Forgejo merge scan deferred: {error:?}");continue;}
                        };
                        if sources.is_empty() {cursor.clear();}
                        for id in sources {
                            if stopped(&signal) {return;}
                            *cursor=id.clone();
                            if let Err(error)=host.tick_forgejo_merge(job,&id,config.address,&token,&request) {
                                eprintln!("Forgejo merge deferred: {error:?}");
                            }
                        }
                    }
                    for ((job,subject),cursors) in config.task_jobs.iter().zip(&job_subjects).zip(&mut job_cursors) {
                        if stopped(&signal) {return;}
                        let Some(host)=runtime.upgrade() else{return};
                        let Ok(request)=credential(&config) else {eprintln!("Job scheduler halted: service credential unavailable");return};
                        let Ok(user)=verified(&host,&request,&job.tenant) else {eprintln!("Job scheduler halted: service credential rejected");return};
                        if user.get("user_id")!=Some(subject){eprintln!("Job scheduler halted: identity changed");return;}
                        let Ok(forgejo_token)=token(&config) else {eprintln!("Job scheduler halted: Forgejo token unavailable");return};
                        let Ok(kube_token)=config::read(&job.token,16384) else {eprintln!("Job scheduler halted: Kubernetes token unavailable");return};
                        for (lane,cursor) in cursors.iter_mut().enumerate() {
                            let sources=match host.task_job_sources(job,lane,cursor,&request){Ok(rows)=>rows,Err(error)=>{eprintln!("Job discovery deferred: {error:?}");continue;}};
                            if sources.is_empty(){cursor.clear();}
                            for source in sources {
                                if stopped(&signal){return;}
                                if let Some(crate::json::Value::String(id))=source.get("id"){*cursor=id.clone();}
                                let result=if lane==3 {host.notify_task_job_failure(job,&source,config.address,&forgejo_token,&request)}else{host.tick_task_job(job,&source,config.address,(kube_token.trim(),&forgejo_token),&request)};
                                if let Err(error)=result{eprintln!("Job reconciliation deferred: {error:?}");}
                            }
                        }
                    }
                    let (lock, wake) = &*signal;
                    let Ok(guard) = lock.lock() else { return };
                    let Ok((guard, _)) =
                        wake.wait_timeout_while(guard, config.interval, |stop| !*stop)
                    else {
                        return;
                    };
                    if *guard {
                        return;
                    }
                }
            })
            .map_err(|_| "cannot start Forgejo publication worker")?;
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
fn credential(config: &Config) -> Result<Request, ()> {
    let token = config::read(&config.service_token, 16384)?;
    let token = token.trim();
    if token.is_empty() || token.bytes().any(|b| b <= 32 || b >= 127) {
        return Err(());
    }
    Ok(Request {
        method: "POST".into(),
        target: "/internal/forgejo-publication".into(),
        headers: vec![Header {
            name: "authorization".into(),
            value: format!("Bearer {token}").into_bytes(),
        }],
        trailers: vec![],
        body: vec![],
    })
}
fn token(config: &Config) -> Result<String, ()> {
    let token = config::read(&config.forgejo_token, 4096)?.trim().to_owned();
    crate::http::client::LocalClient::new(config.address, std::time::Duration::from_secs(30))
        .map_err(|_| ())?
        .with_token(&token)
        .map_err(|_| ())?;
    Ok(token)
}
