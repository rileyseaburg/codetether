//! Explicit execution-stop acknowledgment, distinct from a request to cancel.
use super::{
    execution_claim::Error,
    execution_finish::{self, CancellationAck},
    execution_rest::{failure, no_store},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier},
    execution::store::Publisher,
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/worker/tasks/cancellation-ack";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
    publisher: &impl Publisher,
) -> Response {
    let worker = match identity.verify_worker() {
        Ok(w) if !w.id.is_empty() && !w.tenant.is_empty() => w,
        Ok(_) | Err(worker_sync::Error::Unauthenticated) => return failure(401, "unauthenticated"),
        Err(worker_sync::Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    let fields = match parse(request) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let ack = CancellationAck {
        task: field(&fields, "task_id").unwrap(),
        run: field(&fields, "run_id").unwrap(),
        cancellation_id: field(&fields, "cancellation_id").unwrap(),
    };
    match execution_finish::acknowledge_cancellation_and_publish(
        config, &worker, &ack, now, publisher,
    ) {
        Ok(result) => {
            let mut response = no_store(Response::json(200, &Value::Object(result.receipt)));
            if result.publication.is_err() {
                response
                    .headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            if result.loop_feedback_failed {
                response
                    .headers
                    .push(("X-CodeTether-Loop-Feedback-Error".into(), "true".into()));
            }
            response
        }
        Err(e) => failure(
            match e {
                Error::Invalid => 422,
                Error::Forbidden => 403,
                Error::Conflict => 409,
                _ => 503,
            },
            match e {
                Error::Invalid => "invalid_cancellation_ack",
                Error::Forbidden => "forbidden",
                Error::Conflict => "cancellation_ack_conflict",
                Error::OutcomeUnknown => "cancellation_ack_outcome_unknown",
                Error::Unavailable => "cancellation_ack_unavailable",
            },
        ),
    }
}
fn field<'a>(fields: &'a Object, name: &str) -> Option<&'a str> {
    match fields.get(name) {
        Some(Value::String(v))
            if !v.is_empty() && v.len() <= if name == "cancellation_id" {128} else {1024} && !v.chars().any(char::is_control) =>
        {
            Some(v)
        }
        _ => None,
    }
}
fn parse(request: &Request) -> Result<Object, Response> {
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return Err(r);
    }
    if request.target != PATH || !request.trailers.is_empty() {
        return Err(failure(422, "invalid_cancellation_ack_target"));
    }
    if request.body.len() > 4096 {
        return Err(failure(413, "cancellation_ack_too_large"));
    }
    let kinds: Vec<_> = request.header_values("content-type").collect();
    if kinds.len() != 1
        || !std::str::from_utf8(kinds[0]).ok().is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return Err(failure(415, "json_required"));
    }
    let fields = match std::str::from_utf8(&request.body)
        .ok()
        .and_then(|v| json::parse(v).ok())
    {
        Some(Value::Object(v)) => v,
        _ => return Err(failure(422, "invalid_cancellation_ack")),
    };
    if fields.len() != 3
        || ["task_id", "run_id", "cancellation_id"]
            .iter()
            .any(|name| field(&fields, name).is_none())
    {
        return Err(failure(422, "invalid_cancellation_ack"));
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: vec![crate::http::Header {
                name: "Content-Type".into(),
                value: b"application/json".to_vec(),
            }],
            trailers: vec![],
            body: br#"{"task_id":"task","run_id":"run","cancellation_id":"request"}"#.to_vec(),
        }
    }
    #[test]
    fn acknowledgment_has_an_exact_bounded_body() {
        assert!(parse(&request()).is_ok());
        for (body, status) in [
            ("{}", 422),
            ("[]", 422),
            ("{", 422),
            (
                r#"{"task_id":"task","run_id":"run","cancellation_id":"request","worker_id":"other"}"#,
                422,
            ),
        ] {
            let mut r = request();
            r.body = body.as_bytes().to_vec();
            assert_eq!(parse(&r).err().unwrap().status, status);
        }
        let mut r = request();
        r.method = "GET".into();
        assert_eq!(parse(&r).err().unwrap().status, 405);
        let mut r = request();
        r.target.push_str("?tenant=other");
        assert_eq!(parse(&r).err().unwrap().status, 422);
        let mut r = request();
        r.body = vec![b'a'; 4097];
        assert_eq!(parse(&r).err().unwrap().status, 413);
        let mut r = request();
        r.headers.clear();
        assert_eq!(parse(&r).err().unwrap().status, 415);
        let mut r = request();
        r.headers.push(r.headers[0].clone());
        assert_eq!(parse(&r).err().unwrap().status, 415);
    }
}
