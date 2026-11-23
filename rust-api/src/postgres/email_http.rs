//! JSON and text-form ingress for authenticated email continuations. Provider
//! webhooks require a separate verified identity adapter, not a trust bypass.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    email_inbound::{Error, Message},
    execution_rest::{failure, no_store},
};
use crate::{
    conversations::{access, message_write::CommitError},
    http::{Request, Response},
    json::{self, Object, Value},
    notifications::reply::Routing,
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::collections::BTreeMap;
pub const PATH: &str = "/v1/email/inbound";

pub fn handle<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    now: &Timestamp,
) -> Response {
    let Ok(domain) = std::env::var("EMAIL_INBOUND_DOMAIN") else {
        return failure(503, "email_ingress_not_configured");
    };
    let prefix = match std::env::var("EMAIL_REPLY_PREFIX") {
        Ok(prefix) => prefix,
        Err(std::env::VarError::NotPresent) => "task".into(),
        Err(_) => return failure(503, "email_ingress_configuration_invalid"),
    };
    let Ok(routing) = Routing::new(&domain, &prefix) else {
        return failure(503, "email_ingress_configuration_invalid");
    };
    handle_with(runtime, request, now, &routing, &BTreeMap::new())
}

pub fn handle_with<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    now: &Timestamp,
    routing: &Routing,
    aliases: &BTreeMap<String, String>,
) -> Response {
    if request.path() != PATH {
        return failure(404, "not_found");
    }
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    if request.target.contains('?') {
        return failure(422, "unexpected_query");
    }
    let fields = match parse(request) {
        Ok(fields) => fields,
        Err((status, code)) => return failure(status, code),
    };
    let message = Message {
        delivery_id: field(&fields, "delivery_id"),
        from: field(&fields, "from"),
        to: field(&fields, "to"),
        subject: field(&fields, "subject"),
        text: field(&fields, "text"),
    };
    match runtime.receive_email_reply(request, message, routing, aliases, now) {
        Ok(created) => no_store(Response::json(
            202,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("task_id".into(), Value::String(created.task.id().into())),
                ("status".into(), Value::String("queued".into())),
                ("published".into(), Value::Bool(created.publication.is_ok())),
            ])),
        )),
        Err(error) => rejected(error),
    }
}
fn field<'a>(fields: &'a Object, key: &str) -> &'a str {
    match &fields[key] {
        Value::String(value) => value,
        _ => unreachable!(),
    }
}
fn parse(request: &Request) -> Result<Object, (u16, &'static str)> {
    if request.body.len() > 1_048_576 {
        return Err((413, "email_too_large"));
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1 {
        return Err((415, "unsupported_email_media_type"));
    }
    let content_type =
        std::str::from_utf8(types[0]).map_err(|_| (415, "unsupported_email_media_type"))?;
    let media = content_type.split(';').next().unwrap_or("").trim();
    let fields = if media.eq_ignore_ascii_case("application/json") {
        let Value::Object(fields) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| (422, "invalid_email"))?)
                .map_err(|_| (422, "invalid_email"))?
        else {
            return Err((422, "invalid_email"));
        };
        fields
    } else if media.eq_ignore_ascii_case("multipart/form-data") {
        let fields =
            crate::http::form::decode(content_type, &request.body).map_err(
                |error| match error {
                    crate::http::form::Error::TooLarge => (413, "email_too_large"),
                    crate::http::form::Error::Unsupported => (415, "unsupported_email_form"),
                    crate::http::form::Error::Malformed => (422, "invalid_email_form"),
                },
            )?;
        fields
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect::<Object>()
    } else {
        return Err((415, "unsupported_email_media_type"));
    };
    let expected = ["delivery_id", "from", "to", "subject", "text"];
    if fields.len() != expected.len()
        || expected
            .iter()
            .any(|key| !matches!(fields.get(*key), Some(Value::String(_))))
    {
        return Err((422, "invalid_email"));
    }
    Ok(fields)
}
fn rejected(error: Error) -> Response {
    match error {
        Error::Identity(AccessError::Unauthenticated)
        | Error::Access(access::Error::Unauthenticated) => failure(401, "unauthenticated"),
        Error::Forbidden
        | Error::Identity(AccessError::Forbidden)
        | Error::Access(access::Error::Forbidden) => failure(403, "forbidden"),
        Error::Access(access::Error::NotFound) => failure(404, "session_not_found"),
        Error::Invalid => failure(422, "invalid_email"),
        Error::Commit(CommitError::Denied) => {
            failure(409, "delivery_already_recorded_or_scope_changed")
        }
        Error::Commit(CommitError::OutcomeUnknown) => failure(503, "email_commit_unknown"),
        _ => failure(503, "email_ingress_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    #[test]
    fn input_is_strict_and_bounded() {
        let mut request = Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: vec![Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            trailers: vec![],
            body: br#"{"delivery_id":"id","from":"from","to":"to","subject":"s","text":"t"}"#
                .to_vec(),
        };
        assert!(parse(&request).is_ok());
        for body in [
            "[]",
            "null",
            r#"{"text":"x"}"#,
            r#"{"delivery_id":"id","from":"f","to":"t","subject":"s","text":null}"#,
            r#"{"delivery_id":"id","from":"f","to":"t","subject":"s","text":"t","tenant_id":"spoofed"}"#,
        ] {
            request.body = body.as_bytes().to_vec();
            assert!(parse(&request).is_err());
        }
        request.body = vec![b' '; 1_048_577];
        assert_eq!(parse(&request).unwrap_err().0, 413);
        request.body = vec![];
        request.headers.clear();
        assert_eq!(parse(&request).unwrap_err().0, 415);
    }
    #[test]
    fn uncertain_or_duplicate_writes_are_not_reported_as_success() {
        assert_eq!(rejected(Error::Commit(CommitError::Denied)).status, 409);
        assert_eq!(
            rejected(Error::Commit(CommitError::OutcomeUnknown)).status,
            503
        );
        assert_eq!(
            rejected(Error::Identity(AccessError::Unauthenticated)).status,
            401
        );
        assert_eq!(rejected(Error::Forbidden).status, 403);
    }
}
