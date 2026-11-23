//! Authenticated notification dispatch. Transports must return Ok only after an
//! explicit provider acceptance; network errors and ambiguous outcomes are Err.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    notifications::{self, Channel, Claim, Outcome},
};
use crate::{
    http::Request,
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    NoWork,
    Sent,
    Failed,
}

impl<A: Authenticate> Runtime<A> {
    /// Trusted integration code supplies a transport and scope. There is no
    /// unauthenticated HTTP route to invoke arbitrary notification destinations.
    /// Revalidates credential/subject and queue write + task read grants before
    /// claiming, sending, and recording the provider outcome.
    pub fn deliver_notification(
        &self,
        tenant: &str,
        run: &str,
        channel: Channel,
        credential: &Request,
        send: impl FnOnce(&Claim) -> Result<(), ()>,
    ) -> Result<Delivery, Error> {
        let initial = self.notification_identity(credential, tenant)?;
        let subject = initial.get("user_id").ok_or(Error::Forbidden)?;
        let authorize = || {
            let user = self.notification_identity(credential, tenant)?;
            if user.get("user_id") != Some(subject) {
                return Err(Error::Forbidden);
            }
            let resource = Object::from([
                ("type".into(), Value::String("task_run".into())),
                ("id".into(), Value::String(run.into())),
                ("tenant_id".into(), Value::String(tenant.into())),
            ]);
            for action in ["queue:write", "tasks:read"] {
                let input = build_input(&user, action, &resource, &self.roles)
                    .map_err(|_| Error::Forbidden)?;
                match self.opa.evaluate(Rule::Access, &input) {
                    Ok(true) => (),
                    Ok(false) => return Err(Error::Forbidden),
                    Err(_) => return Err(Error::Unavailable),
                }
            }
            Ok(())
        };
        let now = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
        authorize()?;
        let Some(claim) = notifications::claim(&self.database, tenant, run, channel, &now()?)?
        else {
            return Ok(Delivery::NoWork);
        };
        authorize()?;
        notifications::validate(&self.database, &claim, &now()?)?;
        let accepted = send(&claim).is_ok();
        authorize()?;
        notifications::finish(
            &self.database,
            &claim,
            if accepted {
                Outcome::Sent
            } else {
                Outcome::Failed
            },
            &now()?,
        )?;
        Ok(if accepted {
            Delivery::Sent
        } else {
            Delivery::Failed
        })
    }
    pub(super) fn notification_identity(
        &self,
        credential: &Request,
        tenant: &str,
    ) -> Result<Object, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        if tenant.is_empty()
            || user.get("tenant_id") != Some(&Value::String(tenant.into()))
            || !matches!(user.get("user_id"),Some(Value::String(id)) if !id.is_empty())
        {
            return Err(Error::Forbidden);
        }
        Ok(user)
    }
}

impl<A: Authenticate> Runtime<A> {
    /// Apply the standard credential, policy, claim and receipt handling to a
    /// configured signed webhook sender. No task URL is used to choose a host.
    pub fn deliver_webhook(
        &self,
        tenant: &str,
        run: &str,
        credential: &Request,
        webhook: &super::notification_webhook::Webhook,
    ) -> Result<Delivery, Error> {
        self.deliver_notification(tenant, run, Channel::Webhook, credential, |claim| {
            webhook.send(claim).map_err(|_| ())
        })
    }
}

impl<A: Authenticate> Runtime<A> {
    /// Read a bounded candidate page for one operator-configured destination.
    /// Every delivery still performs its own fresh credential, policy and claim checks.
    pub fn pending_webhooks(
        &self,
        tenant: &str,
        destination: &str,
        limit: u32,
        credential: &Request,
    ) -> Result<Vec<String>, Error> {
        self.pending_notifications(
            tenant,
            Some(destination),
            Channel::Webhook,
            limit,
            credential,
        )
    }

    pub fn pending_emails(
        &self,
        tenant: &str,
        limit: u32,
        credential: &Request,
    ) -> Result<Vec<String>, Error> {
        self.pending_notifications(tenant, None, Channel::Email, limit, credential)
    }

    fn pending_notifications(
        &self,
        tenant: &str,
        destination: Option<&str>,
        channel: Channel,
        limit: u32,
        credential: &Request,
    ) -> Result<Vec<String>, Error> {
        use super::{
            Transaction,
            execution_claim::{command, rows},
        };
        if !(1..=100).contains(&limit)
            || destination.is_some_and(|d| d.is_empty() || d.len() > 4096)
        {
            return Err(Error::Invalid);
        }
        let user = self.notification_identity(credential, tenant)?;
        let resource = Object::from([
            ("type".into(), Value::String("task_run".into())),
            ("tenant_id".into(), Value::String(tenant.into())),
        ]);
        for action in ["queue:write", "tasks:read"] {
            let input =
                build_input(&user, action, &resource, &self.roles).map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
        }
        let mut conn = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = rows(
            &mut conn,
            &channel.sql(include_str!("../../sql/pending_notifications.sql")),
            &[Some(tenant), destination, Some(&limit.to_string())],
        )?;
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        result
            .into_iter()
            .map(|row| match row.get("id") {
                Some(Value::String(id)) => Ok(id.clone()),
                _ => Err(Error::Unavailable),
            })
            .collect()
    }
}

impl<A: Authenticate> Runtime<A> {
    pub fn deliver_email(
        &self,
        tenant: &str,
        run: &str,
        credential: &Request,
        sender: &super::notification_email::Sender,
    ) -> Result<Delivery, Error> {
        self.deliver_notification(tenant, run, Channel::Email, credential, |claim| {
            sender.send_claim(claim).map_err(|_| ())
        })
    }
}
