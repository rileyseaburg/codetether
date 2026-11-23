//! Operator-configured delivery channels for the shared notification worker.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    email_config,
    execution_claim::Error,
    notification_email,
    notification_runtime::Delivery,
    notification_webhook, webhook_config,
};
use crate::http::Request;
use std::{path::Path, time::Duration};
pub enum Config {
    Webhook(webhook_config::Config),
    Email(email_config::Config),
}
impl From<webhook_config::Config> for Config {
    fn from(c: webhook_config::Config) -> Self {
        Self::Webhook(c)
    }
}
impl From<email_config::Config> for Config {
    fn from(c: email_config::Config) -> Self {
        Self::Email(c)
    }
}
pub(super) enum Sender {
    Webhook(notification_webhook::Webhook),
    Email(notification_email::Sender),
}
impl Config {
    pub(super) fn tenant(&self) -> &str {
        match self {
            Self::Webhook(c) => &c.tenant,
            Self::Email(c) => &c.tenant,
        }
    }
    pub(super) fn service_token(&self) -> &Path {
        match self {
            Self::Webhook(c) => &c.service_token,
            Self::Email(c) => &c.service_token,
        }
    }
    pub(super) fn interval(&self) -> Duration {
        match self {
            Self::Webhook(c) => c.interval,
            Self::Email(c) => c.interval,
        }
    }
    pub(super) fn candidates<A: Authenticate>(
        &self,
        host: &Runtime<A>,
        request: &Request,
    ) -> Result<Vec<String>, Error> {
        match self {
            Self::Webhook(c) => host.pending_webhooks(&c.tenant, &c.destination, c.batch, request),
            Self::Email(c) => host.pending_emails(&c.tenant, c.batch, request),
        }
    }
    pub(super) fn sender(&self) -> Result<Sender, ()> {
        match self {
            Self::Webhook(c) => {
                let secret = crate::forgejo::config::read(&c.signing_secret, 4096)?;
                notification_webhook::Webhook::new(
                    &c.destination,
                    secret.trim_end_matches(['\r', '\n']).as_bytes(),
                )
                .map(Sender::Webhook)
                .map_err(|_| ())
            }
            Self::Email(c) => {
                let key = crate::forgejo::config::read(&c.api_key, 4096)?;
                let content =
                    crate::notifications::email::Config::new(&c.from, &c.worker, None, "task")
                        .map_err(|_| ())?;
                notification_email::Sender::new(c.address, key.trim(), content)
                    .map(Sender::Email)
                    .map_err(|_| ())
            }
        }
    }
}
impl Sender {
    pub(super) fn deliver<A: Authenticate>(
        &self,
        host: &Runtime<A>,
        tenant: &str,
        run: &str,
        request: &Request,
    ) -> Result<Delivery, Error> {
        match self {
            Self::Webhook(sender) => host.deliver_webhook(tenant, run, request, sender),
            Self::Email(sender) => host.deliver_email(tenant, run, request, sender),
        }
    }
}
