//! Authenticated legacy cancellation, with pending worker acknowledgment explicit.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, text},
    execution_rest::{failure, no_store},
    forgejo_legacy_cancel::{self, Outcome, Scope},
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/agent/forgejo/legacy-task/cancel";
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
fn field<'a>(f: &'a Object, key: &str) -> Result<&'a str, ()> {
    match f.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 8192 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(()),
    }
}
pub fn route<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    handle(request, |scope| {
        let user = super::forgejo_runtime::verified(runtime, request, scope.tenant)
            .map_err(|_| Error::Forbidden)?;
        let subject = user.get("user_id").cloned().ok_or(Error::Forbidden)?;
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        forgejo_legacy_cancel::cancel(&runtime.database, scope, &now, |workspace, task| {
            let user = super::forgejo_runtime::verified(runtime, request, scope.tenant)
                .map_err(|_| Error::Forbidden)?;
            if user.get("user_id") != Some(&subject) {
                return Err(Error::Forbidden);
            }
            let mut resource = task.clone();
            resource.insert("type".into(), Value::String("task".into()));
            let input = build_input(&user, "tasks:write", &resource, &runtime.roles)
                .map_err(|_| Error::Forbidden)?;
            match runtime.opa.evaluate(Rule::Access, &input) {
                Ok(true) => (),
                Ok(false) => return Err(Error::Forbidden),
                Err(_) => return Err(Error::Unavailable),
            }
            let bound = runtime.authorize_rule_workspace(&Verified(user), scope.workspace)?;
            if !bound.may_write()
                || bound.tenant_id() != scope.tenant
                || Some(bound.path()) != text(workspace, "path")?
            {
                return Err(Error::Forbidden);
            }
            Ok(())
        })
    })
}
pub fn handle(
    request: &Request,
    mut cancel: impl FnMut(&Scope<'_>) -> Result<Outcome, Error>,
) -> Response {
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH || request.body.len() > 16384 {
        return failure(400, "invalid_cancellation");
    }
    let parsed = (|| {
        let Value::Object(fields) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
        else {
            return Err(());
        };
        if fields.len() != 6 {
            return Err(());
        }
        let issue = match fields.get("issue_number") {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| ())?,
            _ => return Err(()),
        };
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(());
        }
        for key in [
            "tenant_id",
            "workspace_id",
            "repository",
            "task_id",
            "api_base",
        ] {
            field(&fields, key)?;
        }
        Ok((fields, issue))
    })();
    let Ok((f, issue)) = parsed else {
        return failure(400, "invalid_cancellation");
    };
    let scope = Scope {
        tenant: field(&f, "tenant_id").unwrap(),
        workspace: field(&f, "workspace_id").unwrap(),
        repository: field(&f, "repository").unwrap(),
        task: field(&f, "task_id").unwrap(),
        api_base: field(&f, "api_base").unwrap(),
        issue,
    };
    match cancel(&scope) {
        Ok(result) => no_store(Response::json(
            if result == Outcome::Requested {
                202
            } else {
                200
            },
            &Value::Object(Object::from([
                ("cancellation_committed".into(), Value::Bool(true)),
                (
                    "cancellation_complete".into(),
                    Value::Bool(result != Outcome::Requested),
                ),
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
                Error::Invalid => "invalid_cancellation",
                Error::Forbidden => "forbidden",
                Error::Conflict => "cancellation_conflict",
                Error::Unavailable => "cancellation_unavailable",
                Error::OutcomeUnknown => "cancellation_outcome_unknown",
            },
        ),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request{method:"POST".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:br#"{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","task_id":"task","api_base":"https://forge.example/api/v1","issue_number":7}"#.to_vec()}
    }
    #[test]
    fn stop_request_is_not_completion() {
        for (outcome, status, stopped) in [
            (Outcome::Requested, 202, false),
            (Outcome::Cancelled, 200, true),
            (Outcome::AlreadyTerminal, 200, true),
        ] {
            let r = handle(&request(), |s| {
                assert_eq!(s.task, "task");
                Ok(match outcome {
                    Outcome::Requested => Outcome::Requested,
                    Outcome::Cancelled => Outcome::Cancelled,
                    Outcome::AlreadyTerminal => Outcome::AlreadyTerminal,
                })
            });
            assert_eq!(r.status, status);
            assert!(
                std::str::from_utf8(&r.body)
                    .unwrap()
                    .contains(&format!("\"cancellation_complete\":{stopped}"))
            );
        }
    }
    #[test]
    fn invalid_requests_do_not_cancel() {
        let mut r = request();
        r.body = br#"{"task_id":"task"}"#.to_vec();
        assert_eq!(handle(&r, |_| panic!()).status, 400);
        let mut r = request();
        r.target.push_str("?force=1");
        assert_eq!(handle(&r, |_| panic!()).status, 400);
        assert_eq!(handle(&request(), |_| Err(Error::Forbidden)).status, 403);
    }
}
