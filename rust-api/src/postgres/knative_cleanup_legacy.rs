//! Imports an existing owned Service/Trigger pair into the cleanup journal.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    knative_cleanup::{self as journal, Plan, Scope},
    knative_cleanup_execute::eligible,
    usage::Config,
};
use crate::{
    http::client::LocalClient,
    json::Object,
    knative_worker::{
        self,
        delete::{self, Resource},
    },
    timestamp::Timestamp,
};
pub struct Candidate<'a> {
    pub orphan: bool,
    pub scope: Scope<'a>,
    pub namespace: &'a str,
    pub service_uid: Option<&'a str>,
    pub idle_before: &'a Timestamp,
}
/// An optional inventory UID must match. Otherwise observe and pin the current
/// Service identity (or verified absence) from a database candidate.
/// No Kubernetes mutation occurs. An absent Trigger is recorded explicitly.
pub fn admit(
    config: &Config,
    gateway: &LocalClient,
    c: Candidate<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Object, Error> {
    let s = c.scope;
    let mut db = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut db, "BEGIN", Transaction::InTransaction)?;
    let mut check = || {
        authorize()
            && (c.orphan || one(
                &mut db,
                "SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2",
                &[Some(s.workspace), Some(s.tenant)],
            )
            .ok()
            .flatten()
            .is_some())
            && eligible(&mut db, s, c.idle_before, c.orphan).unwrap_or(false)
    };
    if !check() {
        return Err(Error::Forbidden);
    }
    let scope = knative_worker::Scope {
        namespace: c.namespace,
        tenant: s.tenant,
        workspace: s.workspace,
        session: s.session,
    };
    let service = delete::discover(gateway, &scope, Resource::Service, &mut check).map_err(map)?;
    if c.service_uid.is_some() && service.as_ref().map(|s| s.uid.as_str()) != c.service_uid {
        return Err(Error::Conflict);
    }
    let trigger = delete::discover(gateway, &scope, Resource::Trigger, &mut check).map_err(map)?;
    command(&mut db, "ROLLBACK", Transaction::Idle)?;
    journal::admit(
        config,
        Plan {
            orphan: c.orphan,
            kube_address: &gateway.address().to_string(),
            scope: s,
            namespace: c.namespace,
            service_uid: service.as_ref().map(|s| s.uid.as_str()),
            trigger_uid: trigger.as_ref().map(|t| t.uid.as_str()),
            idle_before: c.idle_before,
        },
        authorize,
    )
}
fn map(e: delete::Error) -> Error {
    match e {
        delete::Error::Forbidden => Error::Forbidden,
        delete::Error::Conflict => Error::Conflict,
        delete::Error::Invalid => Error::Invalid,
        _ => Error::Unavailable,
    }
}
