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
    fn notification_identity(&self, credential: &Request, tenant: &str) -> Result<Object, Error> {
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
