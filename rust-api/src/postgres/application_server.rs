//! HTTP hosting for the shared application runtime. Credential verification is
//! supplied by the owner of the runtime, never inferred from request headers.
use super::conversation_runtime::{Authenticate, Runtime};
use crate::{
    http::{self, Outgoing, Request, Response, ServerConfig},
    timestamp::Timestamp,
};
use std::{
    io,
    net::TcpListener,
    sync::{Arc, atomic::AtomicBool},
};

impl<A: Authenticate> Runtime<A> {
    /// Dispatch both streaming and buffered APIs, with the same probe and
    /// not-found responses as the executable. The timestamp must come from a
    /// trusted server clock; it must not come from a request field.
    pub fn respond(&self, request: Request, now: &Timestamp) -> Outgoing {
        self.handle_outgoing(&request, now).unwrap_or_else(|| {
            let readiness = matches!(request.path(), "/health" | "/health/ready");
            let response = crate::app::handle(request);
            if readiness && response.status == 503 {
                use crate::json::{Object, Value};
                Response::json(
                    503,
                    &Value::Object(Object::from([
                        ("status".into(), Value::String("not_ready".into())),
                        (
                            "reason".into(),
                            Value::String("application_cutover_incomplete".into()),
                        ),
                    ])),
                )
                .into()
            } else {
                response.into()
            }
        })
    }
}

impl<A: Authenticate + Send + Sync + 'static> Runtime<A> {
    /// Own the application and serve until shutdown, draining HTTP and SSE
    /// workers before dropping background services. Migrations and credential
    /// provider initialization must complete before this method is called.
    /// This is an internal cleartext listener; external TLS is not provided.
    pub fn serve(
        self,
        listener: TcpListener,
        config: ServerConfig,
        shutdown: Arc<AtomicBool>,
    ) -> io::Result<()> {
        self.serve_with_publication(listener, config, shutdown, None)
    }

    /// Serve with an optional owned Forgejo publisher, drained on shutdown.
    pub fn serve_with_publication(
        self,
        listener: TcpListener,
        config: ServerConfig,
        shutdown: Arc<AtomicBool>,
        publication: Option<crate::forgejo::config::Config>,
    ) -> io::Result<()> {
        self.serve_with_workers(listener, config, shutdown, publication, None, None)
    }

    /// Serve with optional owned publication and notification workers.
    pub fn serve_with_workers(
        mut self,
        listener: TcpListener,
        config: ServerConfig,
        shutdown: Arc<AtomicBool>,
        publication: Option<crate::forgejo::config::Config>,
        webhooks: Option<super::webhook_config::Config>,
        emails: Option<super::email_config::Config>,
    ) -> io::Result<()> {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "application listener requires a loopback address",
            ));
        }
        let discovery =
            crate::protocol::v1::discovery::Discovery::from_environment(listener.local_addr()?)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        if let Some(mcp) = &mut self.mcp {
            mcp.agent_card = Some(discovery.card().clone());
        }
        self.routing.post_clone_jobs = publication.as_ref().map_or_else(Vec::new, |config| {
            config.task_jobs.iter().map(|job| crate::task_jobs::Scope {
                tenant: job.tenant.clone(), repository: job.repository.clone(), workspace: job.workspace.clone(),
            }).collect()
        });
        let github = super::github_host::Config::from_env()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let runtime = Arc::new(self);
        let mut github_workers = match github {
            Some(config) => config.start(runtime.clone())
                .map_err(|_| io::Error::other("GitHub worker startup failed"))?,
            None => Vec::new(),
        };
        let mut worker = publication
            .map(|config| super::forgejo_worker::Worker::start(Arc::downgrade(&runtime), config))
            .transpose()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mut notifications = Vec::new();
        for config in webhooks
            .map(super::notification_job::Config::from)
            .into_iter()
            .chain(emails.map(super::notification_job::Config::from))
        {
            notifications.push(
                super::notification_worker::Worker::start(Arc::downgrade(&runtime), config)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
            );
        }
        let result = http::serve(listener, config, shutdown, move |request| {
            if let Some(response) = discovery.handle(&request) {
                return response.into();
            }
            match Timestamp::now_naive_utc() {
                Ok(now) => runtime.respond_shared(request, &now),
                Err(_) => {
                    let mut response = Response::json(
                        503,
                        &crate::json::Value::String("server_clock_unavailable".into()),
                    );
                    response
                        .headers
                        .push(("Cache-Control".into(), "no-store".into()));
                    response.into()
                }
            }
        });
        for worker in &notifications {
            worker.request_stop();
        }
        for worker in &github_workers {
            worker.request_stop();
        }
        if let Some(worker) = &mut worker {
            worker.shutdown();
        }
        for worker in &mut notifications {
            worker.shutdown();
        }
        for worker in &mut github_workers {
            worker.shutdown().map_err(|_| io::Error::other("GitHub worker shutdown failed"))?;
        }
        result
    }
}
