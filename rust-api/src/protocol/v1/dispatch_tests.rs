use super::{dispatch::*, *};
use crate::{
    http::{Header, Request},
    json,
};
struct Service {
    calls: Vec<String>,
    deny: bool,
    wrong_context: bool,
    working: bool,
    cancellation: Option<CancelTaskRequest>,
    submission: Option<SendMessageRequest>,
}
impl Service {
    fn new() -> Self {
        Self {
            calls: vec![],
            deny: false,
            wrong_context: false,
            working: false,
            cancellation: None,
            submission: None,
        }
    }
    fn task(&self) -> Task {
        Task {
            id: "t".into(),
            context_id: Some(if self.wrong_context { "other" } else { "c" }.into()),
            status: TaskStatus {
                state: if self.working {
                    TaskState::Working
                } else {
                    TaskState::Completed
                },
                message: None,
                timestamp: None,
            },
            artifacts: vec![],
            history: vec![message("old"), message("new")],
            metadata: None,
        }
    }
}
fn message(id: &str) -> Message {
    Message::from_value(&json::parse(&format!(r#"{{"messageId":"{id}","role":"ROLE_USER","contextId":"c","parts":[{{"text":"run"}}]}}"#)).unwrap()).unwrap()
}
impl Services for Service {
    fn list(&mut self, _: &ListTasksRequest) -> Result<ListTasksResponse, Error> {
        panic!("unexpected list")
    }
    fn authorize(&mut self, _: &Request, method: &str, tenant: Option<&str>) -> Result<(), Error> {
        self.calls
            .push(format!("authorize:{method}:{}", tenant.unwrap_or("")));
        if self.deny {
            Err(Error::Forbidden)
        } else {
            Ok(())
        }
    }
    fn send(&mut self, request: &SendMessageRequest) -> Result<Sent, Error> {
        self.calls.push("send".into());
        self.submission = Some(request.clone());
        Ok(Sent::Task(self.task()))
    }
    fn get(&mut self, _: &GetTaskRequest) -> Result<Task, Error> {
        self.calls.push("get".into());
        Ok(self.task())
    }
    fn cancel(&mut self, request: &CancelTaskRequest) -> Result<Task, Error> {
        self.calls.push("cancel".into());
        self.cancellation = Some(request.clone());
        Err(Error::NotCancelable)
    }
}
fn request(method: &str, params: &str) -> Request {
    Request {
        method: "POST".into(),
        target: "/a2a/jsonrpc".into(),
        headers: vec![
            Header {
                name: "Content-Type".into(),
                value: b"application/json".to_vec(),
            },
            Header {
                name: "A2A-Version".into(),
                value: b"1.0".to_vec(),
            },
        ],
        trailers: vec![],
        body: format!(r#"{{"jsonrpc":"2.0","id":"rpc","method":"{method}","params":{params}}}"#)
            .into_bytes(),
    }
}
fn body(response: &crate::http::Response) -> Object {
    let Value::Object(row) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    row
}
#[test]
fn cancellation_metadata_reaches_service_without_changing_authorization_scope() {
    let params = r#"{"id":"t","tenant":"tenant","metadata":{"tenant":"foreign","role":"admin","reason":"user request","context":{"attempt":2},"optional":null}}"#;
    let expected = CancelTaskRequest::from_value(&json::parse(params).unwrap()).unwrap();
    assert_eq!(expected.to_value(), json::parse(params).unwrap());
    let mut service = Service::new();
    let response = handle(&request("CancelTask", params), &mut service);
    let Value::Object(error) = &body(&response)["error"] else {
        panic!()
    };
    assert_eq!(error["code"], Value::from(-32002_i64));
    assert_eq!(service.cancellation, Some(expected));
    assert_eq!(service.calls, ["authorize:CancelTask:tenant", "cancel"]);

    service = Service::new();
    service.deny = true;
    assert_eq!(
        handle(&request("CancelTask", params), &mut service).status,
        403
    );
    assert!(service.cancellation.is_none());

    for metadata in ["true", "1", "[]", "\"reason\""] {
        let mut service = Service::new();
        let params = format!(r#"{{"id":"t","metadata":{metadata}}}"#);
        let response = handle(&request("CancelTask", &params), &mut service);
        let Value::Object(error) = &body(&response)["error"] else {
            panic!()
        };
        assert_eq!(error["code"], Value::from(-32602_i64));
        assert!(service.calls.is_empty());
    }
    for params in [r#"{"id":"t"}"#, r#"{"id":"t","metadata":null}"#] {
        assert!(
            CancelTaskRequest::from_value(&json::parse(params).unwrap())
                .unwrap()
                .metadata
                .is_none()
        );
    }
}
#[test]
fn version_and_parameters_fail_before_authorization_or_execution() {
    let mut service = Service::new();
    let mut req = request("GetTask", r#"{"id":"t"}"#);
    req.headers.pop();
    let row = body(&handle(&req, &mut service));
    let Value::Object(error) = &row["error"] else {
        panic!()
    };
    assert_eq!(error["code"], Value::from(-32009_i64));
    assert!(service.calls.is_empty());
    for req in [
        request("message/send", "{}"),
        request("GetTask", r#"{"id":"t","historyLength":-1}"#),
        request("SendMessage", "{}"),
    ] {
        assert!(body(&handle(&req, &mut service)).contains_key("error"));
        assert!(service.calls.is_empty());
    }
}
#[test]
fn authorization_precedes_all_unary_operations() {
    let mut service = Service::new();
    service.deny = true;
    let send = r#"{"tenant":"tenant","message":{"messageId":"m","role":"ROLE_USER","contextId":"c","parts":[{"text":"run"}]}}"#;
    for req in [
        request("SendMessage", send),
        request("GetTask", r#"{"tenant":"tenant","id":"t"}"#),
        request("CancelTask", r#"{"tenant":"tenant","id":"t"}"#),
    ] {
        assert_eq!(handle(&req, &mut service).status, 403);
    }
    assert_eq!(
        service.calls,
        [
            "authorize:SendMessage:tenant",
            "authorize:GetTask:tenant",
            "authorize:CancelTask:tenant"
        ]
    );
}
#[test]
fn get_returns_task_and_enforces_most_recent_history_limit() {
    let mut service = Service::new();
    let response = handle(
        &request("GetTask", r#"{"id":"t","historyLength":1}"#),
        &mut service,
    );
    let row = body(&response);
    assert_eq!(row["id"], Value::String("rpc".into()));
    let task = Task::from_value(&row["result"]).unwrap();
    assert_eq!(task.history.len(), 1);
    assert_eq!(task.history[0].message_id, "new");
    assert_eq!(service.calls, ["authorize:GetTask:", "get"]);
    assert!(
        body(&handle(
            &request("GetTask", r#"{"id":"other"}"#),
            &mut service
        ))
        .contains_key("error")
    );
}
#[test]
fn send_wraps_task_and_rejects_changed_context_or_early_blocking_result() {
    let input = r#"{"message":{"messageId":"m","role":"ROLE_USER","contextId":"c","parts":[{"text":"run"}]}}"#;
    let mut service = Service::new();
    let row = body(&handle(&request("SendMessage", input), &mut service));
    let Value::Object(result) = &row["result"] else {
        panic!()
    };
    assert_eq!(Task::from_value(&result["task"]).unwrap().id, "t");
    service.wrong_context = true;
    assert_eq!(
        handle(&request("SendMessage", input), &mut service).status,
        502
    );
    service.wrong_context = false;
    service.working = true;
    assert_eq!(
        handle(&request("SendMessage", input), &mut service).status,
        502
    );
    let input = r#"{"message":{"messageId":"m","role":"ROLE_USER","contextId":"c","parts":[{"text":"run"}]},"configuration":{"returnImmediately":true}}"#;
    assert!(body(&handle(&request("SendMessage", input), &mut service)).contains_key("result"));
}
#[test]
fn malformed_json_and_non_request_json_have_distinct_errors() {
    let mut service = Service::new();
    for (payload, code) in [("{", -32700_i64), ("[]", -32600), ("null", -32600)] {
        let mut req = request("GetTask", "{}");
        req.body = payload.as_bytes().to_vec();
        let row = body(&handle(&req, &mut service));
        let Value::Object(error) = &row["error"] else {
            panic!()
        };
        assert_eq!(error["code"], Value::from(code));
    }
    assert!(service.calls.is_empty());
}
#[test]
fn subscription_rejects_invalid_requests_before_opening_streams() {
    let mut service = Service::new();
    service.deny = true;
    for req in [
        request("SubscribeToTask", r#"{"id":"t"}"#),
        request("SubscribeToTask", r#"{"id":42}"#),
    ] {
        let result = http_dispatch::handle(&req, &mut service, |_, _, _| panic!("must not open"));
        let crate::http::Outgoing::Buffered(response) = result else {
            panic!()
        };
        assert!(body(&response).contains_key("error"));
    }
    let mut req = request("SubscribeToTask", r#"{"id":"t"}"#);
    req.headers.pop();
    let result = http_dispatch::handle(&req, &mut service, |_, _, _| panic!("must not open"));
    let crate::http::Outgoing::Buffered(response) = result else {
        panic!()
    };
    assert!(body(&response).contains_key("error"));
}
#[test]
fn current_rpc_preserves_numeric_ids_and_rejects_invalid_envelopes() {
    let mut service = Service::new();
    for id in ["9007199254740993", "1e2", "-0"] {
        let mut req = request("GetTask", r#"{"id":"t"}"#);
        req.body =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"GetTask","params":{{"id":"t"}}}}"#)
                .into_bytes();
        assert_eq!(
            body(&handle(&req, &mut service))["id"],
            json::parse(id).unwrap()
        );
    }
    for payload in [
        r#"{"jsonrpc":"2.0","id":true,"method":"GetTask","params":{"id":"t"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"GetTask","method":"CancelTask","params":{"id":"t"}}"#,
        r#"{"id":1,"method":"GetTask","params":{"id":"t"}}"#,
    ] {
        let before = service.calls.len();
        let mut req = request("GetTask", "{}");
        req.body = payload.as_bytes().to_vec();
        assert!(body(&handle(&req, &mut service)).contains_key("error"));
        assert_eq!(service.calls.len(), before);
    }
    let mut req = request("GetTask", "{}");
    req.body = vec![b' '; 1024 * 1024 + 1];
    assert!(body(&handle(&req, &mut service)).contains_key("error"));
}

#[test]
fn streaming_authorizes_before_submit_and_preserves_context_and_configuration() {
    let params = r#"{"tenant":"tenant","message":{"messageId":"m","role":"ROLE_USER","contextId":"c","parts":[{"text":"run"}]},"configuration":{"returnImmediately":false,"historyLength":0,"acceptedOutputModes":["text/plain"]},"metadata":{"trace":"trace"}}"#;
    let req = request("SendStreamingMessage", params);
    let mut service = Service::new();
    service.deny = true;
    let output = http_dispatch::handle(&req, &mut service, |_, _, _| panic!("denied"));
    let crate::http::Outgoing::Buffered(response) = output else {
        panic!()
    };
    assert_eq!(response.status, 403);
    assert!(service.submission.is_none());

    service = Service::new();
    service.wrong_context = true;
    let output = http_dispatch::handle(&req, &mut service, |_, _, _| panic!("wrong context"));
    let crate::http::Outgoing::Buffered(response) = output else {
        panic!()
    };
    assert_eq!(response.status, 502);

    service = Service::new();
    service.working = true;
    let output = http_dispatch::handle(&req, &mut service, |id, rpc_id, start| {
        assert_eq!(id, "t");
        assert_eq!(rpc_id, Value::String("rpc".into()));
        assert_eq!(
            start,
            subscription::Start::Submitted {
                context_id: "c".into(),
                history_length: Some(0)
            }
        );
        Ok(crate::http::events::EventStream::channel(1).unwrap().1)
    });
    assert!(matches!(output, crate::http::Outgoing::Events(_)));
    assert_eq!(
        service.calls,
        ["authorize:SendStreamingMessage:tenant", "send"]
    );
    let mut expected = SendMessageRequest::from_value(&json::parse(params).unwrap()).unwrap();
    expected.configuration.as_mut().unwrap().return_immediately = true;
    assert_eq!(service.submission, Some(expected));
    for params in [
        "{}",
        r#"{"message":{"messageId":"m","role":"ROLE_AGENT","parts":[]}}"#,
    ] {
        let mut service = Service::new();
        let output = http_dispatch::handle(
            &request("SendStreamingMessage", params),
            &mut service,
            |_, _, _| panic!("invalid request"),
        );
        assert!(matches!(output, crate::http::Outgoing::Buffered(_)));
        assert!(service.calls.is_empty());
    }
}
