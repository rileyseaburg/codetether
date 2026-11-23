//! Side-effect-free rendering through the same envelope builder as delivery.
use super::execution_rest::{failure, no_store};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    notifications::email::{Config, Message, Status},
};
pub fn render(request: &Request, config: &Config) -> Response {
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != "/v1/email/preview" {
        return failure(422, "unexpected_query");
    }
    if request.body.len() > 1_048_576 {
        return failure(413, "email_too_large");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return failure(415, "expected_json");
    }
    let Some(payload) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_preview");
    };
    let Value::Object(body) = payload else {
        return failure(422, "invalid_preview");
    };
    let fields = [
        "task_id",
        "title",
        "status",
        "result",
        "error",
        "duration_ms",
        "session_id",
        "codebase_id",
        "to_email",
    ];
    if body.keys().any(|k| !fields.contains(&k.as_str())) {
        return failure(422, "unknown_preview_field");
    }
    let text = |key| -> Result<Option<&str>, ()> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            _ => Err(()),
        }
    };
    let build = || -> Result<String, ()> {
        let status = match text("status")?.unwrap_or("completed") {
            "completed" => Status::Completed,
            "failed" => Status::Failed,
            "needs_input" => Status::NeedsInput,
            _ => return Err(()),
        };
        let duration = match body.get("duration_ms") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => Some(n.as_str().parse::<u64>().map_err(|_| ())? / 1000),
            _ => return Err(()),
        };
        config
            .build(&Message {
                to: text("to_email")?.unwrap_or("preview@example.invalid"),
                task: text("task_id")?.ok_or(())?,
                title: text("title")?.ok_or(())?,
                status,
                result: text("result")?,
                error: text("error")?,
                runtime_seconds: duration,
                session: text("session_id")?,
                workspace: text("codebase_id")?,
            })
            .map_err(|_| ())
    };
    let Ok(envelope) = build().and_then(|s| json::parse(&s).map_err(|_| ())) else {
        return failure(422, "invalid_preview");
    };
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("sent".into(), Value::Bool(false)),
            ("envelope".into(), envelope),
        ])),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: "/v1/email/preview".into(),
            headers: vec![Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            trailers: vec![],
            body: body.as_bytes().to_vec(),
        }
    }
    #[test]
    fn preview_is_the_delivery_envelope_and_never_claims_to_send() {
        let config = Config::new(
            "sender@example.test",
            "worker",
            Some("reply.example.test"),
            "task",
        )
        .unwrap();
        for (name, status) in [
            ("completed", Status::Completed),
            ("failed", Status::Failed),
            ("needs_input", Status::NeedsInput),
        ] {
            let req = request(&format!(
                r#"{{"task_id":"task","title":"<script>Title</script>","status":"{name}","result":"<img src=x>","error":"oops<&>","duration_ms":65001,"session_id":"session","codebase_id":"workspace","to_email":"recipient@example.test"}}"#
            ));
            let response = render(&req, &config);
            assert_eq!(response.status, 200);
            let Value::Object(body) =
                json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(body["sent"], Value::Bool(false));
            let expected = config
                .build(&Message {
                    to: "recipient@example.test",
                    task: "task",
                    title: "<script>Title</script>",
                    status,
                    result: Some("<img src=x>"),
                    error: Some("oops<&>"),
                    runtime_seconds: Some(65),
                    session: Some("session"),
                    workspace: Some("workspace"),
                })
                .unwrap();
            assert_eq!(body["envelope"], json::parse(&expected).unwrap());
            let Value::Object(envelope) = &body["envelope"] else {
                panic!()
            };
            let Value::Array(content) = &envelope["content"] else {
                panic!()
            };
            let Value::Object(html) = &content[0] else {
                panic!()
            };
            let Value::String(html) = &html["value"] else {
                panic!()
            };
            assert!(!html.contains("<script>"));
            assert!(html.contains("&lt;script&gt;"));
            assert!(
                response
                    .headers
                    .iter()
                    .any(|(k, v)| k == "Cache-Control" && v == "no-store")
            );
        }
    }
    #[test]
    fn rejects_ambiguous_or_invalid_inputs() {
        let config = Config::new("sender@example.test", "worker", None, "task").unwrap();
        for body in [
            r#"{}"#,
            r#"{"task_id":"x","title":"t","status":"pending"}"#,
            r#"{"task_id":"x","title":"t","duration_ms":-1}"#,
            r#"{"task_id":"x","title":"t","duration_ms":1.5}"#,
            r#"{"task_id":"x","title":"t","to_email":"x\r\nBcc:y"}"#,
            r#"{"task_id":"x","title":"t","result":true}"#,
            r#"{"task_id":"x","title":"t","unknown":0}"#,
            r#"{"task_id":"x","title":"t","title":"duplicate"}"#,
        ] {
            assert_eq!(render(&request(body), &config).status, 422, "{body}");
        }
        let mut req = request(r#"{"task_id":"x","title":"t"}"#);
        assert_eq!(render(&req, &config).status, 200);
        req.target.push_str("?extra=1");
        assert_eq!(render(&req, &config).status, 422);
        req.target = "/v1/email/preview".into();
        req.headers.clear();
        assert_eq!(render(&req, &config).status, 415);
        req.body = vec![b'x'; 1_048_577];
        assert_eq!(render(&req, &config).status, 413);
        req.method = "GET".into();
        assert_eq!(render(&req, &config).status, 405);
    }
}
