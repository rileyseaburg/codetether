//! Authenticated user submission of a normalized email reply. Provider webhooks
//! need a separate verified sender-to-user adapter; a From header is not identity.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    conversations::Database,
};
use crate::{
    conversations::{access, message_write::CommitError, resume_task::Created},
    http::Request,
    json::{Object, Value},
    notifications::{continuation, reply::Routing},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::collections::BTreeMap;

pub struct Message<'a> {
    pub delivery_id: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub text: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Identity(AccessError),
    Access(access::Error),
    Invalid,
    Forbidden,
    Unavailable,
    Commit(CommitError),
}
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
impl<A: Authenticate> Runtime<A> {
    pub fn receive_email_reply(
        &self,
        credential: &Request,
        message: Message<'_>,
        routing: &Routing,
        aliases: &BTreeMap<String, String>,
        now: &Timestamp,
    ) -> Result<Created<()>, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(Error::Identity)?;
        let context = identity.verify().map_err(Error::Identity)?;
        // Signed boolean true is required; strings and missing claims do not count.
        if !sender_matches(&context, message.from) {
            return Err(Error::Forbidden);
        }
        let verified = Verified(context);
        let reply = routing
            .prepare(message.to, message.subject, message.text, aliases)
            .map_err(|_| Error::Invalid)?;
        let mut database = Database::from_config(&self.database).map_err(|_| Error::Unavailable)?;
        let resolved;
        let workspace = if let Some(workspace) = reply.target.workspace.as_deref() {
            workspace
        } else {
            let Some(Value::String(tenant)) = verified.0.get("tenant_id") else {
                return Err(Error::Forbidden);
            };
            if tenant.is_empty() {
                return Err(Error::Forbidden);
            }
            let resource = Object::from([
                ("tenant_id".into(), Value::String(tenant.clone())),
                ("type".into(), Value::String("session".into())),
            ]);
            let input = build_input(&verified.0, "sessions:write", &resource, &self.roles)
                .map_err(|_| Error::Forbidden)?;
            match self.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
            resolved = database
                .email_session_workspace(tenant, &reply.target.session)
                .map_err(Error::Access)?;
            &resolved
        };
        let binding =
            access::authorize_workspace(workspace, &verified, &database, &self.opa, &self.roles)
                .map_err(Error::Access)?;
        let session = binding
            .bind_session(&reply.target.session, &database)
            .map_err(Error::Access)?;
        let resource = Object::from([
            ("type".into(), Value::String("task".into())),
            (
                "tenant_id".into(),
                Value::String(binding.tenant_id().into()),
            ),
            ("workspace_id".into(), Value::String(workspace.into())),
        ]);
        let input = build_input(&verified.0, "tasks:write", &resource, &self.roles)
            .map_err(|_| Error::Forbidden)?;
        match self.opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return Err(Error::Forbidden),
            Err(_) => return Err(Error::Unavailable),
        }
        let write = continuation::prepare(
            &session,
            continuation::Delivery {
                id: message.delivery_id,
                from: message.from,
                to: message.to,
                reply: &reply,
            },
            &self.routing,
            now,
        )
        .map_err(|_| Error::Invalid)?;
        write
            .commit(&mut database, |task| self.execution_publisher.publish(task))
            .map_err(Error::Commit)
    }
}
pub(super) fn sender_matches(context: &Object, supplied: &str) -> bool {
    context.get("email_verified") == Some(&Value::Bool(true))
        && matches!(context.get("email"),Some(Value::String(email)) if same_mailbox(email,supplied))
}
fn same_mailbox(verified: &str, supplied: &str) -> bool {
    match (verified.split_once('@'), supplied.split_once('@')) {
        (Some((a, ad)), Some((b, bd))) => a == b && ad.eq_ignore_ascii_case(bd),
        _ => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mailbox_match_preserves_local_part() {
        assert!(same_mailbox("User@example.test", "User@EXAMPLE.TEST"));
        assert!(!same_mailbox("User@example.test", "user@example.test"));
        assert!(!same_mailbox("User@example.test", "Other@example.test"));
        assert!(!same_mailbox("bad", "bad"));
    }

    #[test]
    fn sender_requires_a_verified_boolean_claim() {
        for verified in [
            Value::Null,
            Value::Bool(false),
            Value::String("true".into()),
        ] {
            let context = Object::from([
                ("email".into(), Value::String("user@example.test".into())),
                ("email_verified".into(), verified),
            ]);
            assert!(!sender_matches(&context, "user@example.test"));
        }
        let context = Object::from([
            ("email".into(), Value::String("user@example.test".into())),
            ("email_verified".into(), Value::Bool(true)),
        ]);
        assert!(sender_matches(&context, "user@example.test"));
        assert!(!sender_matches(&context, "other@example.test"));
        assert!(!sender_matches(&Object::new(), "user@example.test"));
    }
}
