//! Authenticated native review-owner activity entry points.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    forgejo_chunk_admission, forgejo_review_prepare,
    forgejo_review_snapshot::{self as snapshots, Scope},
    forgejo_runtime::verified,
};
use crate::{
    execution::Status,
    forgejo::client::Client,
    http::Request,
    json::{Object, Value},
    policy::{Rule, input::build_input},
    timestamp::Timestamp,
};
pub struct Dispatched {
    pub task_id: String,
    pub run_id: String,
    pub created: bool,
    pub notified: bool,
}
pub struct Observation<'a> {
    pub workspace: &'a str,
    pub attempt: u64,
    pub task: &'a str,
}
pub struct StartOptions<'a> {
    pub tenant: &'a str,
    pub workspace: &'a str,
    pub number: u64,
    pub head: &'a str,
}
pub struct StepOptions<'a> {
    pub job_execution: bool,
    pub workspace: &'a str,
    pub worker: &'a str,
    pub model: &'a str,
    pub attempt: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    WaitingForWriter,
    Reviewing {
        completed: usize,
        total: usize,
        active: usize,
    },
    Finished {
        verdict: String,
    },
    Cancelled,
}
struct Authorization<'a, A> {
    runtime: &'a Runtime<A>,
    scope: &'a Scope<'a>,
    workspace: &'a str,
    request: &'a Request,
    subject: String,
}
impl<A: Authenticate> Authorization<'_, A> {
    fn check(&self, owner: &Object, workspace: &Object) -> Result<(), Error> {
        self.check_operation(owner, workspace, false)
    }
    fn check_operation(
        &self,
        owner: &Object,
        workspace: &Object,
        cancelling: bool,
    ) -> Result<(), Error> {
        let holds = std::env::var("FORGEJO_AUTOMATION_PAUSED_PRS").unwrap_or_default();
        if !cancelling && paused(&holds, self.scope.repository, self.scope.number) {
            return Err(Error::Forbidden);
        }
        let user = verified(self.runtime, self.request, self.scope.tenant)
            .map_err(|_| Error::Forbidden)?;
        if text(&user, "user_id")? != Some(self.subject.as_str())
            || text(workspace, "id")? != Some(self.workspace)
            || text(workspace, "tenant_id")? != Some(self.scope.tenant)
        {
            return Err(Error::Forbidden);
        }
        let mut resource = owner.clone();
        resource.insert("type".into(), Value::String("task".into()));
        let input = build_input(&user, "tasks:write", &resource, &self.runtime.roles)
            .map_err(|_| Error::Forbidden)?;
        match self.runtime.opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return Err(Error::Forbidden),
            Err(_) => return Err(Error::Unavailable),
        }
        let identity = self
            .runtime
            .authentication
            .authenticate(self.request)
            .map_err(|_| Error::Forbidden)?;
        let bound = self
            .runtime
            .authorize_rule_workspace(&identity, self.workspace)?;
        if !bound.may_write()
            || bound.tenant_id() != self.scope.tenant
            || Some(bound.path()) != text(workspace, "path")?
        {
            return Err(Error::Forbidden);
        }
        Ok(())
    }
    fn workspace(&self) -> Result<Object, Error> {
        let mut c = self
            .runtime
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let workspace = one(
            &mut c,
            "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2",
            &[Some(self.workspace), Some(self.scope.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok(workspace)
    }
    fn retry_head(&self, client: &Client) -> Result<(), Error> {
        if client.repository() != self.scope.repository {
            return Err(Error::Invalid);
        }
        let mut denied = None;
        let result = client.bound_review_head(self.scope.number, self.scope.head, || {
            let checked = (|| {
                let mut c = self
                    .runtime
                    .database
                    .connect()
                    .map_err(|_| Error::Unavailable)?;
                command(&mut c, "BEGIN", Transaction::InTransaction)?;
                let owner = snapshots::owner(&mut c, self.scope)?;
                self.check(&owner, &self.workspace()?)?;
                command(&mut c, "ROLLBACK", Transaction::Idle)
            })();
            checked.map_err(|e| {
                denied = Some(e);
                crate::forgejo::publisher::Error::Unavailable
            })
        });
        if let Some(e) = denied {
            return Err(e);
        }
        result.map(|_| ()).map_err(|_| Error::Unavailable)
    }
    fn recheck(&self, attempt: u64) -> Result<(), Error> {
        let mut c = self
            .runtime
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let owner = snapshots::owner(&mut c, self.scope)?;
        self.check(&owner, &self.workspace()?)?;
        if text(&owner, "status")? != Some("working") {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(meta)) = owner.get("metadata") else {
            return Err(Error::Invalid);
        };
        if meta.get("review_attempt") != Some(&attempt.into()) {
            return Err(Error::Conflict);
        }
        command(&mut c, "ROLLBACK", Transaction::Idle)
    }
}
impl<A: Authenticate> Runtime<A> {
    pub fn queue_forgejo_ci_retry(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        required: &[String],
        credential: &Request,
    ) -> Result<bool, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        super::forgejo_owner_ci::queue(&self.database, scope, client, required, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn request_forgejo_retry(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        epoch: u64,
        credential: &Request,
    ) -> Result<u64, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        auth.retry_head(client)?;
        super::forgejo_owner_retry::request(&self.database, scope, epoch, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn activate_forgejo_retry(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        credential: &Request,
    ) -> Result<Option<u64>, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        auth.retry_head(client)?;
        super::forgejo_owner_retry::activate(&self.database, scope, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn consume_forgejo_review_events(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        credential: &Request,
    ) -> Result<usize, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        auth.retry_head(client)?;
        super::forgejo_review_consume::consume(&self.database, scope, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn publish_forgejo_pending(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        attempt: u64,
        credential: &Request,
    ) -> Result<u64, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        super::forgejo_owner_pending::publish(&self.database, scope, attempt, client, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn publish_forgejo_cancelled(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        attempt: u64,
        credential: &Request,
    ) -> Result<u64, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        super::forgejo_owner_pending::publish_cancelled(
            &self.database,
            scope,
            attempt,
            client,
            |owner| auth.check(owner, &auth.workspace()?),
        )
    }
    /// Establish the current PR-head owner without starting a process-local workflow.
    pub fn ensure_forgejo_owner(
        &self,
        client: &Client,
        options: &StartOptions<'_>,
        credential: &Request,
    ) -> Result<super::forgejo_owner_create::Created, Error> {
        let (id, _) = crate::forgejo::owner_identity::identities(
            client.repository(),
            options.number,
            options.head,
        )
        .map_err(|_| Error::Invalid)?;
        let scope = Scope {
            tenant: options.tenant,
            owner: &id,
            repository: client.repository(),
            number: options.number,
            head: options.head,
        };
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope: &scope,
            workspace: options.workspace,
            request: credential,
            subject,
        };
        let candidate = Object::from([
            ("id".into(), Value::String(id.clone())),
            ("tenant_id".into(), Value::String(scope.tenant.into())),
            (
                "workspace_id".into(),
                Value::String(options.workspace.into()),
            ),
        ]);
        let mut denied = None;
        let pr = client.bound_review_head(scope.number, scope.head, || {
            auth.workspace()
                .and_then(|workspace| auth.check(&candidate, &workspace))
                .map_err(|e| {
                    denied = Some(e);
                    crate::forgejo::publisher::Error::Unavailable
                })
        });
        if let Some(e) = denied {
            return Err(e);
        }
        let (pr, _) = pr.map_err(|_| Error::Unavailable)?;
        super::forgejo_owner_create::ensure(
            &self.database,
            &super::forgejo_owner_create::Input {
                tenant: scope.tenant,
                workspace: options.workspace,
                repository: scope.repository,
                pr: &pr,
            },
            |owner, workspace| auth.check(owner, workspace),
        )
    }
    /// One restartable progression tick; the caller schedules subsequent ticks.
    pub fn advance_forgejo_owner(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        options: &StepOptions<'_>,
        credential: &Request,
    ) -> Result<Step, Error> {
        use super::{
            forgejo_chunk_result::State,
            forgejo_owner_progress::{self, Progress},
        };
        if client.repository() != scope.repository {
            return Err(Error::Invalid);
        }
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace: options.workspace,
            request: credential,
            subject,
        };
        let load = || {
            forgejo_owner_progress::load(&self.database, scope, options.attempt, |owner| {
                auth.check(owner, &auth.workspace()?)
            })
        };
        let mut progress = load()?;
        let deadline = |ready| {
            super::forgejo_owner_deadlines::touch(
                &self.database,
                scope,
                options.attempt,
                ready,
                &Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?,
                |owner| auth.check(owner, &auth.workspace()?),
            )
        };
        if matches!(progress, Progress::Prepare)
            && deadline(false)? == super::forgejo_owner_deadlines::Deadline::DrainExpired
        {
            super::forgejo_review_aggregate::stage_preparation_timeout(
                &self.database,
                scope,
                options.attempt,
                |owner| auth.check(owner, &auth.workspace()?),
            )?;
            progress = load()?;
        }
        if matches!(progress, Progress::Prepare) {
            let prepared = self.prepare_forgejo_owner(
                scope,
                options.workspace,
                client,
                &forgejo_review_prepare::Options {
                    worker: options.worker,
                    attempt: options.attempt,
                },
                credential,
            )?;
            if prepared == forgejo_review_prepare::Outcome::WaitingForWriter {
                return Ok(Step::WaitingForWriter);
            }
            progress = load()?;
        }
        if matches!(progress, Progress::Cancelling | Progress::CancellingChunks) {
            let keep_owner = matches!(progress, Progress::CancellingChunks);
            self.cancel_forgejo_owner(
                scope,
                options.workspace,
                options.attempt,
                keep_owner,
                credential,
            )?;
            progress = load()?;
        }
        match progress {
            Progress::Cancelling | Progress::CancellingChunks => return Err(Error::Conflict),
            Progress::Cancelled => {
                self.publish_forgejo_cancelled(
                    scope,
                    client,
                    options.workspace,
                    options.attempt,
                    credential,
                )?;
                return Ok(Step::Cancelled);
            }
            Progress::Published(verdict) => return Ok(Step::Finished { verdict }),
            Progress::Staged(_) => (),
            Progress::Ready {
                total,
                admitted,
                cancelled_chunks,
            } => {
                match deadline(true)? {
                    super::forgejo_owner_deadlines::Deadline::Open => (),
                    super::forgejo_owner_deadlines::Deadline::ExecutionExpired => {
                        self.cancel_forgejo_owner(
                            scope,
                            options.workspace,
                            options.attempt,
                            false,
                            credential,
                        )?;
                        self.publish_forgejo_cancelled(
                            scope,
                            client,
                            options.workspace,
                            options.attempt,
                            credential,
                        )?;
                        return Ok(Step::Cancelled);
                    }
                    super::forgejo_owner_deadlines::Deadline::DrainExpired => {
                        super::forgejo_review_aggregate::stage_preparation_timeout(
                            &self.database,
                            scope,
                            options.attempt,
                            |owner| auth.check(owner, &auth.workspace()?),
                        )?;
                        let Progress::Staged(verdict) = load()? else {
                            return Err(Error::Conflict);
                        };
                        self.publish_forgejo_owner_review(
                            scope,
                            client,
                            options.workspace,
                            options.attempt,
                            credential,
                        )?;
                        self.finish_forgejo_owner(
                            scope,
                            client,
                            options.workspace,
                            options.attempt,
                            credential,
                        )?;
                        return Ok(Step::Finished { verdict });
                    }
                }
                let mut completed = 0;
                let mut pending = Vec::new();
                let mut blocked = cancelled_chunks;
                if !blocked {
                    self.publish_forgejo_pending(
                        scope,
                        client,
                        options.workspace,
                        options.attempt,
                        credential,
                    )?;
                    for (index, id) in &admitted {
                        match self.observe_forgejo_chunk(
                            scope,
                            client,
                            &Observation {
                                workspace: options.workspace,
                                attempt: options.attempt,
                                task: id,
                            },
                            credential,
                        )? {
                            State::Pending => pending.push(*index),
                            State::Approved | State::ChangesRequested => completed += 1,
                            State::Blocked => {
                                blocked = true;
                                break;
                            }
                        }
                    }
                }
                if blocked {
                    self.cancel_forgejo_owner(
                        scope,
                        options.workspace,
                        options.attempt,
                        true,
                        credential,
                    )?;
                } else if completed != total {
                    // Drain the current batch before admitting the next two chunks.
                    let indices = if pending.is_empty() {
                        ((admitted.len() + 1)..=(admitted.len() + 2).min(total)).collect::<Vec<_>>()
                    } else {
                        pending
                    };
                    for index in &indices {
                        self.dispatch_forgejo_chunk(
                            scope,
                            client,
                            &forgejo_chunk_admission::Options {
                                user: &auth.subject,
                                workspace: options.workspace,
                                model: options.model,
                                attempt: options.attempt,
                                index: *index,
                                job_execution: options.job_execution,
                            },
                            credential,
                        )?;
                    }
                    return Ok(Step::Reviewing {
                        completed,
                        total,
                        active: indices.len(),
                    });
                }
                self.stage_forgejo_review(
                    scope,
                    client,
                    options.workspace,
                    options.attempt,
                    credential,
                )?;
            }
            Progress::Prepare => return Err(Error::Conflict),
        }
        let Progress::Staged(verdict) = load()? else {
            return Err(Error::Conflict);
        };
        self.publish_forgejo_owner_review(
            scope,
            client,
            options.workspace,
            options.attempt,
            credential,
        )?;
        self.finish_forgejo_owner(
            scope,
            client,
            options.workspace,
            options.attempt,
            credential,
        )?;
        Ok(Step::Finished { verdict })
    }
    /// Returns only after chunk termination is confirmed. Conflict may mean a
    /// durable cancellation request is waiting for worker ACK; callers retry.
    /// Pausing automation never prevents an authorized cancellation.
    pub fn cancel_forgejo_owner(
        &self,
        scope: &Scope<'_>,
        workspace: &str,
        attempt: u64,
        keep_owner: bool,
        credential: &Request,
    ) -> Result<(usize, bool), Error> {
        let (count, notified, pending) = self.request_forgejo_owner_cancellation(
            scope, workspace, attempt, keep_owner, credential,
        )?;
        if pending {
            return Err(Error::Conflict);
        }
        Ok((count, notified))
    }
    /// Returns affected count, notification delivery and whether worker ACKs remain pending.
    pub fn request_forgejo_owner_cancellation(
        &self,
        scope: &Scope<'_>,
        workspace: &str,
        attempt: u64,
        keep_owner: bool,
        credential: &Request,
    ) -> Result<(usize, bool, bool), Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let tasks = super::forgejo_owner_cancel::cancel(
            &self.database,
            scope,
            attempt,
            keep_owner,
            &now,
            |task| {
                if text(task, "id")? != Some(scope.owner)
                    && text(task, "workspace_id")? != Some(workspace)
                {
                    return Err(Error::Forbidden);
                }
                auth.check_operation(task, &auth.workspace()?, true)
            },
        )?;
        let mut notified = true;
        for task in &tasks {
            if self.execution_publisher.publish(task).is_err() {
                notified = false;
            }
        }
        let pending = tasks
            .iter()
            .any(|task| task.status() == crate::execution::Status::Running);
        Ok((tasks.len(), notified, pending))
    }
    pub fn finish_forgejo_owner(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        attempt: u64,
        credential: &Request,
    ) -> Result<u64, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        super::forgejo_owner_finish::finish(&self.database, scope, attempt, client, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn publish_forgejo_owner_review(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        attempt: u64,
        credential: &Request,
    ) -> Result<u64, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        super::forgejo_owner_delivery::deliver(&self.database, scope, attempt, client, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    /// Record the evaluated verdict; publication and terminal state follow separately.
    pub fn stage_forgejo_review(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        workspace: &str,
        attempt: u64,
        credential: &Request,
    ) -> Result<super::forgejo_review_aggregate::Report, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        if client.repository() != scope.repository {
            return Err(Error::Invalid);
        }
        let mut denied = None;
        let head = client.bound_review_head(scope.number, scope.head, || {
            auth.recheck(attempt).map_err(|e| {
                denied = Some(e);
                crate::forgejo::publisher::Error::Unavailable
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        head.map_err(|_| Error::Unavailable)?;
        super::forgejo_review_aggregate::stage_decision(&self.database, scope, attempt, |task| {
            if text(task, "id")? != Some(scope.owner)
                && text(task, "workspace_id")? != Some(workspace)
            {
                return Err(Error::Forbidden);
            }
            auth.check(task, &auth.workspace()?)
        })
    }
    pub fn observe_forgejo_chunk(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        observation: &Observation<'_>,
        credential: &Request,
    ) -> Result<super::forgejo_chunk_result::State, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace: observation.workspace,
            request: credential,
            subject,
        };
        if client.repository() != scope.repository {
            return Err(Error::Invalid);
        }
        let mut denied = None;
        let head = client.bound_review_head(scope.number, scope.head, || {
            auth.recheck(observation.attempt).map_err(|e| {
                denied = Some(e);
                crate::forgejo::publisher::Error::Unavailable
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        head.map_err(|_| Error::Unavailable)?;
        super::forgejo_chunk_result::observe(
            &self.database,
            scope,
            observation.attempt,
            observation.task,
            |owner, task| {
                let workspace = auth.workspace()?;
                if text(task, "workspace_id")? != Some(observation.workspace) {
                    return Err(Error::Forbidden);
                }
                auth.check(owner, &workspace)?;
                auth.check(task, &workspace)
            },
        )
    }
    pub fn prepare_forgejo_owner(
        &self,
        scope: &Scope<'_>,
        workspace: &str,
        client: &Client,
        options: &forgejo_review_prepare::Options<'_>,
        credential: &Request,
    ) -> Result<forgejo_review_prepare::Outcome, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let auth = Authorization {
            runtime: self,
            scope,
            workspace,
            request: credential,
            subject,
        };
        forgejo_review_prepare::prepare(&self.database, scope, client, options, |owner| {
            auth.check(owner, &auth.workspace()?)
        })
    }
    pub fn dispatch_forgejo_chunk(
        &self,
        scope: &Scope<'_>,
        client: &Client,
        options: &forgejo_chunk_admission::Options<'_>,
        credential: &Request,
    ) -> Result<Dispatched, Error> {
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        if subject != options.user {
            return Err(Error::Forbidden);
        }
        let auth = Authorization {
            runtime: self,
            scope,
            workspace: options.workspace,
            request: credential,
            subject,
        };
        if client.repository() != scope.repository {
            return Err(Error::Invalid);
        }
        let mut denied = None;
        let head = client.bound_review_head(scope.number, scope.head, || {
            auth.recheck(options.attempt).map_err(|e| {
                denied = Some(e);
                crate::forgejo::publisher::Error::Unavailable
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        head.map_err(|_| Error::Unavailable)?;
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let admitted = forgejo_chunk_admission::admit(
            &self.database,
            scope,
            options,
            &now,
            |owner, workspace| auth.check(owner, workspace),
        )?;
        let notified = if admitted.task.status() == Status::Pending {
            auth.recheck(options.attempt)?;
            let published = self.execution_publisher.publish(&admitted.task).is_ok();
            let notified =
                super::dispatch_create::notify(self, scope.tenant, &admitted.task).is_ok();
            published && notified
        } else {
            true
        };
        Ok(Dispatched {
            task_id: admitted.task.id().into(),
            run_id: admitted.run_id,
            created: admitted.created,
            notified,
        })
    }
}
fn paused(holds: &str, repository: &str, number: u64) -> bool {
    let key = format!("{repository}#{number}").to_lowercase();
    holds.split(',').any(|s| s.trim().to_lowercase() == key)
}
#[cfg(test)]
mod tests {
    use super::paused;
    #[test]
    fn pause_matches_only_the_named_pr() {
        assert!(paused(" other/repo#1, OWNER/REPO#9 ", "owner/repo", 9));
        assert!(!paused("owner/repo#90", "owner/repo", 9));
        assert!(!paused("owner/repo#9", "owner/other", 9));
        assert!(!paused("", "owner/repo", 9));
    }
}

#[derive(Debug, PartialEq)]
pub enum RecoveryStep {
    Waiting,
    Recorded { created: bool, outcome: Object },
}
impl<A: Authenticate> Runtime<A> {
    /// Reconcile a terminal repair against native request, commit and CI evidence.
    /// Operator configuration supplies the transport; persisted task metadata only
    /// selects the native request within the already-bound repository.
    pub fn reconcile_forgejo_recovery(
        &self,
        scope: &Scope<'_>,
        task_id: &str,
        target: &super::forgejo_recovery_runtime::Target<'_>,
        token: &str,
        required: &[String],
        credential: &Request,
    ) -> Result<RecoveryStep, Error> {
        use crate::forgejo::recovery_progress::Progress;
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let read = |id: &str| -> Result<Object, Error> {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let row = one(
                &mut c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
                &[Some(id), Some(scope.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            Ok(row)
        };
        let owner = read(scope.owner)?;
        let task = read(task_id)?;
        let meta = recovery_metadata(&task)?;
        let owner_meta = recovery_metadata(&owner)?;
        let attempt = recovery_number(meta, "recovery_review_attempt")?;
        if text(owner_meta, "source")? != Some("forgejo-review-owner")
            || owner_meta.get("review_owner") != Some(&Value::Bool(true))
            || text(owner_meta, "repo")? != Some(scope.repository)
            || text(owner_meta, "pr_head_sha")? != Some(scope.head)
            || recovery_number(owner_meta, "pr_number")? != scope.number
            || text(meta, "source")? != Some("forgejo-webhook")
            || text(meta, "workflow_stage")? != Some("review_recovery")
            || text(meta, "review_owner_id")? != Some(scope.owner)
            || text(meta, "repo")? != Some(scope.repository)
            || text(meta, "pr_head_sha")? != Some(scope.head)
            || recovery_number(meta, "pr_number")? != scope.number
        {
            return Err(Error::Conflict);
        }
        let authorize = |row: &Object, cancelling: bool| -> Result<(), Error> {
            let workspace = text(row, "workspace_id")?.ok_or(Error::Forbidden)?;
            let auth = Authorization {
                runtime: self,
                scope,
                workspace,
                request: credential,
                subject: subject.clone(),
            };
            auth.check_operation(row, &auth.workspace()?, cancelling)
        };
        // Receipt replay still requires current identity and access to both tasks,
        // but does not depend on a PR that may have moved on since the commit.
        authorize(&owner, true)?;
        authorize(&task, true)?;
        let receipt = || -> Result<Option<Object>, Error> {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let row = one(
                &mut c,
                "SELECT to_jsonb(o) FROM forgejo_recovery_outcomes o WHERE tenant_id=$1 AND task_id=$2",
                &[Some(scope.tenant), Some(task_id)],
            )?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            row.map(|row| {
                if text(&row, "owner_task_id")? != Some(scope.owner)
                    || recovery_number(&row, "attempt")? != attempt
                {
                    return Err(Error::Conflict);
                }
                match row.get("outcome") {
                    Some(Value::Object(o)) => Ok(o.clone()),
                    _ => Err(Error::Invalid),
                }
            })
            .transpose()
        };
        if let Some(outcome) = receipt()? {
            return Ok(RecoveryStep::Recorded {
                created: false,
                outcome,
            });
        }
        let status = text(&task, "status")?.ok_or(Error::Invalid)?;
        if !matches!(status, "completed" | "failed" | "cancelled") {
            return Ok(RecoveryStep::Waiting);
        }
        let failed = status != "completed";
        if recovery_number(owner_meta, "review_attempt")? != attempt
            || text(owner_meta, "recovery_task_id")? != Some(task_id)
            || !matches!(
                text(&owner, "status")?,
                Some("completed" | "failed" | "cancelled")
            )
            || (!failed && text(&owner, "status")? == Some("cancelled"))
        {
            return Err(Error::Conflict);
        }
        let issue = recovery_number(meta, "issue_number")?;
        let native = recovery_number(meta, "recovery_native_request")?;
        let branch = text(meta, "branch_name")?.ok_or(Error::Invalid)?;
        if text(owner_meta, "branch_name")? != Some(branch) {
            return Err(Error::Conflict);
        }
        let client = Client::new(target.address, token, scope.repository, native)
            .map_err(|_| Error::Invalid)?;
        let check = |row: &Object| -> Result<(), Error> {
            authorize(row, failed)?;
            if !failed
                && paused(
                    &std::env::var("FORGEJO_AUTOMATION_PAUSED_PRS").unwrap_or_default(),
                    scope.repository,
                    issue,
                )
            {
                return Err(Error::Forbidden);
            }
            let original = match text(row, "id")? {
                Some(id) if id == scope.owner => Some(&owner),
                Some(id) if id == task_id => Some(&task),
                _ => None,
            };
            if let Some(original) = original {
                for key in ["status", "workspace_id", "metadata", "result", "error"] {
                    if row.get(key) != original.get(key) {
                        return Err(Error::Conflict);
                    }
                }
            }
            Ok(())
        };
        let local = || -> Result<(), Error> {
            check(&read(scope.owner)?)?;
            check(&read(task_id)?)
        };
        let observe = || -> Result<Progress, Error> {
            local()?;
            if failed {
                return Ok(Progress::Unverified {
                    reason: "recovery_task_failed",
                });
            }
            let mut denied = None;
            let mut auth = || {
                local().map_err(|e| {
                    denied = Some(e);
                    crate::forgejo::publisher::Error::Unavailable
                })
            };
            let result = (|| {
                let request = client.read_recovery_request(issue, branch, &mut auth)?;
                if request.get("status") == Some(&Value::String("cancelled".into())) {
                    return Ok(Progress::Unverified {
                        reason: "native_request_cancelled",
                    });
                }
                client.observe_recovery_progress(
                    scope.number,
                    scope.head,
                    branch,
                    owner_meta,
                    required,
                    &mut auth,
                )
            })();
            if let Some(e) = denied {
                return Err(e);
            }
            result.map_err(|_| Error::Unavailable)
        };
        let progress = observe()?;
        if progress == Progress::Closed {
            return Ok(RecoveryStep::Waiting);
        }
        if let Progress::NewHead { head } = &progress {
            // Use the review workspace, which may differ from the writer's.
            self.ensure_forgejo_owner(
                &client,
                &StartOptions {
                    tenant: scope.tenant,
                    workspace: text(&owner, "workspace_id")?.ok_or(Error::Forbidden)?,
                    number: scope.number,
                    head,
                },
                credential,
            )?;
        }
        let created = super::forgejo_recovery_outcome::record(
            &self.database,
            scope,
            task_id,
            attempt,
            &progress,
            |row| {
                check(row)?;
                // Plain reads avoid taking a second connection's row lock while
                // record holds the owner and repair locks through its commit.
                if observe()? != progress {
                    return Err(Error::Conflict);
                }
                Ok(())
            },
        )?;
        let outcome = receipt()?.ok_or(Error::OutcomeUnknown)?;
        Ok(RecoveryStep::Recorded { created, outcome })
    }
}
fn recovery_metadata(row: &Object) -> Result<&Object, Error> {
    match row.get("metadata") {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(Error::Invalid),
    }
}
fn recovery_number(row: &Object, key: &str) -> Result<u64, Error> {
    let value = match row.get(key) {
        Some(Value::Number(n)) => n.as_str(),
        Some(Value::String(s)) => s,
        _ => return Err(Error::Invalid),
    };
    value
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n < i64::MAX as u64)
        .ok_or(Error::Invalid)
}

impl<A: Authenticate> Runtime<A> {
    /// Observe stop controls for a managed repair and notify only after its task
    /// and lease cancellation commits. None means no stop condition was found;
    /// Some(false) means cancellation committed but notification needs retrying.
    pub fn watch_forgejo_recovery(
        &self,
        scope: &Scope<'_>,
        task_id: &str,
        target: &super::forgejo_recovery_runtime::Target<'_>,
        token: &str,
        credential: &Request,
    ) -> Result<Option<bool>, Error> {
        use super::forgejo_recovery_cancel::{self as cancellation, Reason};
        let user = verified(self, credential, scope.tenant).map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?.ok_or(Error::Forbidden)?.to_owned();
        let read = |id: &str| -> Result<Object, Error> {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let row = one(
                &mut c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
                &[Some(id), Some(scope.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            Ok(row)
        };
        let owner = read(scope.owner)?;
        let task = read(task_id)?;
        let meta = recovery_metadata(&task)?;
        let owner_meta = recovery_metadata(&owner)?;
        let attempt = recovery_number(meta, "recovery_review_attempt")?;
        if text(owner_meta, "source")? != Some("forgejo-review-owner")
            || owner_meta.get("review_owner") != Some(&Value::Bool(true))
            || text(owner_meta, "repo")? != Some(scope.repository)
            || text(owner_meta, "pr_head_sha")? != Some(scope.head)
            || recovery_number(owner_meta, "pr_number")? != scope.number
            || text(meta, "source")? != Some("forgejo-webhook")
            || text(meta, "workflow_stage")? != Some("review_recovery")
            || text(meta, "review_owner_id")? != Some(scope.owner)
            || text(meta, "repo")? != Some(scope.repository)
            || text(meta, "pr_head_sha")? != Some(scope.head)
            || recovery_number(meta, "pr_number")? != scope.number
        {
            return Err(Error::Conflict);
        }
        let issue = recovery_number(meta, "issue_number")?;
        let native = recovery_number(meta, "recovery_native_request")?;
        let branch = text(meta, "branch_name")?.ok_or(Error::Invalid)?;
        if text(owner_meta, "branch_name")? != Some(branch) {
            return Err(Error::Conflict);
        }
        let client = Client::new(target.address, token, scope.repository, native)
            .map_err(|_| Error::Invalid)?;
        let check = |row: &Object| -> Result<(), Error> {
            let original = match text(row, "id")? {
                Some(id) if id == scope.owner => &owner,
                Some(id) if id == task_id => &task,
                _ => return Err(Error::Conflict),
            };
            if row.get("workspace_id") != original.get("workspace_id") {
                return Err(Error::Conflict);
            }
            let m = recovery_metadata(row)?;
            let old = recovery_metadata(original)?;
            // Cancellation changes status and diagnostic metadata; the authority
            // to stop the original native request must remain unchanged.
            for key in [
                "source",
                "workflow_stage",
                "review_owner",
                "review_owner_id",
                "repo",
                "pr_number",
                "pr_head_sha",
                "branch_name",
                "issue_number",
                "recovery_native_request",
                "recovery_review_attempt",
            ] {
                if m.get(key) != old.get(key) {
                    return Err(Error::Conflict);
                }
            }
            let workspace = text(row, "workspace_id")?.ok_or(Error::Forbidden)?;
            let auth = Authorization {
                runtime: self,
                scope,
                workspace,
                request: credential,
                subject: subject.clone(),
            };
            auth.check_operation(row, &auth.workspace()?, true)
        };
        let local = || -> Result<(), Error> {
            check(&read(scope.owner)?)?;
            check(&read(task_id)?)
        };
        let observe = || -> Result<Option<Reason>, Error> {
            local()?;
            // A committed cancellation is sticky, even if the remote service is
            // unavailable or the operator subsequently removes a pause.
            if text(&task, "status")? == Some("cancelled") {
                return Ok(Some(Reason::NativeRequestCancelled));
            }
            let holds = std::env::var("FORGEJO_AUTOMATION_PAUSED_PRS").unwrap_or_default();
            if paused(&holds, scope.repository, scope.number)
                || paused(&holds, scope.repository, issue)
            {
                return Ok(Some(Reason::AutomationPaused));
            }
            let mut denied = None;
            let mut auth = || {
                local().map_err(|e| {
                    denied = Some(e);
                    crate::forgejo::publisher::Error::Unavailable
                })
            };
            let result: Result<Option<Reason>, crate::forgejo::publisher::Error> = (|| {
                let pr = client.pull_request(scope.number, &mut auth)?;
                if !pr.open {
                    return Ok(Some(Reason::PullRequestClosed));
                }
                let request = client.read_recovery_request(issue, branch, &mut auth)?;
                Ok(
                    (request.get("status") == Some(&Value::String("cancelled".into())))
                        .then_some(Reason::NativeRequestCancelled),
                )
            })();
            if let Some(e) = denied {
                return Err(e);
            }
            result.map_err(|_| Error::Unavailable)
        };
        let Some(reason) = observe()? else {
            return Ok(None);
        };
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let notification = cancellation::cancel(
            &self.database,
            scope,
            task_id,
            attempt,
            reason,
            &now,
            |row| {
                check(row)?;
                if observe()? != Some(reason) {
                    return Err(Error::Conflict);
                }
                Ok(())
            },
        )?;
        if let Some(task) = notification {
            local()?;
            Ok(Some(self.execution_publisher.publish(&task).is_ok()))
        } else {
            Ok(None)
        }
    }
}
