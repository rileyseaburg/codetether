//! Authenticated review-owner cancellation; ownership and attempt are checked in storage.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    forgejo_review_snapshot::Scope,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
};
pub const PATH: &str = "/v1/agent/forgejo/review-owner/cancel";
pub struct Cancellation {
    pub tenant: String,
    pub owner: String,
    pub workspace: String,
    pub repository: String,
    pub number: u64,
    pub head: String,
    pub attempt: u64,
}
pub fn route<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    handle(request, |c| {
        runtime.request_forgejo_owner_cancellation(
            &Scope {
                tenant: &c.tenant,
                owner: &c.owner,
                repository: &c.repository,
                number: c.number,
                head: &c.head,
            },
            &c.workspace,
            c.attempt,
            false,
            request,
        )
    })
}
fn string(fields: &mut Object, key: &str) -> Result<String, ()> {
    match fields.remove(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(()),
    }
}
fn number(fields: &mut Object, key: &str) -> Result<u64, ()> {
    fields
        .remove(key)
        .as_ref()
        .and_then(|v| match v {
            Value::Number(n) => n.as_str().parse::<u64>().ok(),
            _ => None,
        })
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(())
}
fn parse(request: &Request) -> Result<Cancellation, ()> {
    let Value::Object(mut f) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    let c = Cancellation {
        tenant: string(&mut f, "tenant_id")?,
        owner: string(&mut f, "owner_task_id")?,
        workspace: string(&mut f, "workspace_id")?,
        repository: string(&mut f, "repository")?,
        number: number(&mut f, "pr_number")?,
        head: string(&mut f, "head_sha")?,
        attempt: number(&mut f, "attempt")?,
    };
    if !f.is_empty() {
        return Err(());
    }
    crate::forgejo::owner_identity::identities(&c.repository, c.number, &c.head).map_err(|_| ())?;
    Ok(c)
}
pub fn handle(
    request: &Request,
    mut cancel: impl FnMut(&Cancellation) -> Result<(usize, bool, bool), Error>,
) -> Response {
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH || request.body.len() > 8192 {
        return failure(400, "invalid_owner_cancellation");
    }
    let Ok(c) = parse(request) else {
        return failure(400, "invalid_owner_cancellation");
    };
    match cancel(&c) {
        Ok((count, notified, pending)) => no_store(Response::json(
            if pending { 202 } else { 200 },
            &Value::Object(Object::from([
                ("cancellation_committed".into(), Value::Bool(!pending)),
                ("affected_tasks".into(), (count as u64).into()),
                ("notifications_delivered".into(), Value::Bool(notified)),
            ])),
        )),
        Err(error) => failure(
            match error {
                Error::Invalid => 400,
                Error::Forbidden => 403,
                Error::Conflict => 409,
                _ => 503,
            },
            match error {
                Error::Invalid => "invalid_owner_cancellation",
                Error::Forbidden => "forbidden",
                Error::Conflict => "owner_attempt_conflict",
                Error::OutcomeUnknown => "cancellation_outcome_unknown",
                Error::Unavailable => "cancellation_unavailable",
            },
        ),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        let head = "a".repeat(40);
        let (owner, _) =
            crate::forgejo::owner_identity::identities("owner/repo", 7, &head).unwrap();
        Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: vec![],
            trailers: vec![],
            body: json::encode(&Value::Object(Object::from([
                ("tenant_id".into(), Value::String("tenant".into())),
                ("workspace_id".into(), Value::String("workspace".into())),
                ("owner_task_id".into(), Value::String(owner)),
                ("repository".into(), Value::String("owner/repo".into())),
                ("head_sha".into(), Value::String(head)),
                ("pr_number".into(), 7_u64.into()),
                ("attempt".into(), 2_u64.into()),
            ])))
            .into_bytes(),
        }
    }
    #[test]
    fn cancellation_reports_commit_separately_from_notifications() {
        let response = handle(&request(), |c| {
            assert_eq!(c.attempt, 2);
            assert_eq!(c.tenant, "tenant");
            Ok((3, false, false))
        });
        assert_eq!(response.status, 200);
        let body = std::str::from_utf8(&response.body).unwrap();
        assert!(body.contains("\"cancellation_committed\":true"));
        assert!(body.contains("\"notifications_delivered\":false"));
        let pending = handle(&request(), |_| Ok((2, true, true)));
        assert_eq!(pending.status, 202);
        assert!(
            std::str::from_utf8(&pending.body)
                .unwrap()
                .contains("\"cancellation_committed\":false")
        );
        for (error, status) in [
            (Error::Forbidden, 403),
            (Error::Conflict, 409),
            (Error::OutcomeUnknown, 503),
        ] {
            assert_eq!(handle(&request(), |_| Err(error)).status, status);
        }
    }
    #[test]
    fn malformed_requests_never_dispatch() {
        let original = request();
        for body in [
            b"{}".to_vec(),
            original
                .body
                .iter()
                .copied()
                .chain(b" ".repeat(8192))
                .collect(),
            String::from_utf8(original.body.clone())
                .unwrap()
                .replace("owner/repo", "../repo")
                .into_bytes(),
        ] {
            let mut r = request();
            r.body = body;
            assert_eq!(handle(&r, |_| panic!("must not dispatch")).status, 400);
        }
        let mut r = request();
        r.target.push_str("?force=true");
        assert_eq!(handle(&r, |_| panic!()).status, 400);
    }
}
