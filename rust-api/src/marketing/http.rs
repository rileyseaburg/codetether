//! Explicit loopback gateway adapter for existing web marketing actions.
//! Credentials and budgets come from trusted configuration, never trigger data.
use super::{Action, Failure};
use crate::{
    http::client::{ClientResponse, LocalClient},
    json::{self, Object, Value},
};
pub struct Actions {
    client: LocalClient,
    api_key: String,
    daily_budget: u32,
}
impl Actions {
    pub fn new(client: LocalClient, api_key: String, daily_budget: u32) -> Result<Self, Failure> {
        if daily_budget == 0
            || api_key.is_empty()
            || api_key.len() > 4096
            || !api_key.bytes().all(|b| (33..=126).contains(&b))
        {
            return Err(Failure::Rejected("invalid_marketing_configuration".into()));
        }
        Ok(Self {
            client,
            api_key,
            daily_budget,
        })
    }
    /// Authorization, durable attempt recording and snapshot persistence belong
    /// to the calling executor. Requests are never automatically retried.
    pub fn run(&self, action: Action) -> Result<Value, Failure> {
        let (path, body) = match action {
            Action::FetchReport => ("/api/optimization/report", None),
            Action::AdSync { dry_run } => (
                "/api/google/sync",
                Some(Value::Object(Object::from([
                    (
                        "dailyBudgetDollars".into(),
                        Value::from(u64::from(self.daily_budget)),
                    ),
                    ("dryRun".into(), Value::Bool(dry_run)),
                ]))),
            ),
            Action::GenerateVideo { script_style } => {
                if !matches!(
                    script_style,
                    "problem_focused" | "result_focused" | "comparison"
                ) {
                    return Err(Failure::Rejected("invalid_script_style".into()));
                }
                (
                    "/api/google/video-pipeline",
                    Some(Value::Object(Object::from([
                        ("action".into(), Value::String("generate_and_launch".into())),
                        ("scriptStyle".into(), Value::String(script_style.into())),
                        ("aspectRatio".into(), Value::String("16:9".into())),
                        (
                            "dailyBudgetDollars".into(),
                            Value::from(u64::from(self.daily_budget.min(25))),
                        ),
                    ]))),
                )
            }
            Action::SnapshotFunnel => {
                return Err(Failure::Rejected(
                    "snapshot_requires_database_executor".into(),
                ));
            }
        };
        let response = if let Some(body) = body {
            self.client
                .post_api_key_json(path, json::encode(&body).as_bytes(), &self.api_key)
        } else {
            self.client.get_json(path)
        };
        acknowledge(action, response)
    }
}
fn acknowledge(
    action: Action,
    response: Result<ClientResponse, crate::http::Error>,
) -> Result<Value, Failure> {
    let failure = |message: &str| {
        if action == Action::FetchReport {
            Failure::Rejected(message.into())
        } else {
            Failure::Unknown(message.into())
        }
    };
    let response = response.map_err(|_| failure("marketing_transport_unavailable"))?;
    if matches!(response.status, 401 | 403) {
        return Err(Failure::Rejected("marketing_access_denied".into()));
    }
    let expected = match action {
        Action::GenerateVideo { .. } => matches!(response.status, 200 | 201),
        _ => response.status == 200,
    };
    if !expected {
        return Err(failure("marketing_response_not_successful"));
    }
    if response.body.len() > 400_000 {
        return Err(failure("marketing_response_too_large"));
    }
    let value = json::parse(
        std::str::from_utf8(&response.body).map_err(|_| failure("invalid_marketing_response"))?,
    )
    .map_err(|_| failure("invalid_marketing_response"))?;
    let Value::Object(row) = &value else {
        return Err(failure("invalid_marketing_response"));
    };
    let valid = match action {
        Action::FetchReport => {
            matches!(row.get("funnelBrain"), Some(Value::Object(_)))
                && matches!(row.get("adBrain"), Some(Value::Object(_)))
        }
        Action::AdSync { dry_run } => {
            row.get("mode")
                == Some(&Value::String(
                    if dry_run { "dry_run" } else { "applied" }.into(),
                ))
                && row.get("optimizationRun") == Some(&Value::Bool(true))
                && matches!(row.get("decisions"),Some(Value::Array(items)) if items.iter().all(|item|matches!(item,Value::Object(d) if matches!(d.get("applied"),Some(Value::Bool(_))) && !d.contains_key("error"))))
        }
        Action::GenerateVideo { .. } => {
            row.get("pipeline") == Some(&Value::String("full_pipeline_complete".into()))
                && nested_id(row, "youtube", "videoId")
                && nested_id(row, "googleAds", "campaignId")
        }
        Action::SnapshotFunnel => false,
    };
    if !valid || row.contains_key("error") {
        return Err(failure("marketing_result_unconfirmed"));
    }
    Ok(value)
}
fn nested_id(row: &Object, key: &str, id: &str) -> bool {
    matches!(row.get(key),Some(Value::Object(v)) if matches!(v.get(id),Some(Value::String(s)) if !s.is_empty()))
}

impl super::Executor for Actions {
    fn execute(&mut self, step: &super::Step) -> Result<Value, Failure> {
        self.run(step.action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    #[test]
    fn sends_credentials_and_caps_video_budget() {
        for action in [
            Action::FetchReport,
            Action::AdSync { dry_run: false },
            Action::GenerateVideo {
                script_style: "comparison",
            },
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                .unwrap()
                .with_bearer("gateway-key")
                .unwrap();
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let expected = match action {
                    Action::FetchReport => "GET /api/optimization/report HTTP/1.1\r\n",
                    Action::AdSync { .. } => "POST /api/google/sync HTTP/1.1\r\n",
                    _ => "POST /api/google/video-pipeline HTTP/1.1\r\n",
                };
                assert_eq!(line, expected);
                let mut api_key = false;
                let mut bearer = false;
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if line == "X-API-Key: service-key\r\n" {
                        api_key = true;
                    }
                    if line == "Authorization: Bearer gateway-key\r\n" {
                        bearer = true;
                    }
                    if let Some(v) = line.strip_prefix("Content-Length: ") {
                        length = v.trim().parse::<usize>().unwrap();
                    }
                }
                assert!(bearer);
                assert_eq!(api_key, action != Action::FetchReport);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if action != Action::FetchReport {
                    let Value::Object(body) =
                        json::parse(std::str::from_utf8(&body).unwrap()).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(
                        body["dailyBudgetDollars"],
                        Value::from(if matches!(action, Action::GenerateVideo { .. }) {
                            25_u64
                        } else {
                            50_u64
                        })
                    );
                }
                let body = match action {
                    Action::FetchReport => r#"{"funnelBrain":{},"adBrain":{}}"#,
                    Action::AdSync { .. } => {
                        r#"{"mode":"applied","optimizationRun":true,"decisions":[]}"#
                    }
                    _ => {
                        r#"{"pipeline":"full_pipeline_complete","youtube":{"videoId":"v1"},"googleAds":{"campaignId":"c1"}}"#
                    }
                };
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            assert!(
                Actions::new(client, "service-key".into(), 50)
                    .unwrap()
                    .run(action)
                    .is_ok()
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn partial_and_pending_mutations_are_uncertain() {
        for (status, body) in [
            (
                200,
                r#"{"mode":"applied","optimizationRun":true,"decisions":[{"applied":false,"error":"timeout"}]}"#,
            ),
            (202, "{}"),
            (500, "{}"),
            (302, "{}"),
            (200, "not json"),
        ] {
            assert!(matches!(
                acknowledge(
                    Action::AdSync { dry_run: false },
                    Ok(ClientResponse {
                        status,
                        body: body.as_bytes().to_vec()
                    })
                ),
                Err(Failure::Unknown(_))
            ));
        }
        assert!(matches!(
            acknowledge(
                Action::GenerateVideo {
                    script_style: "comparison"
                },
                Ok(ClientResponse {
                    status: 401,
                    body: vec![]
                })
            ),
            Err(Failure::Rejected(_))
        ));
        assert!(matches!(
            acknowledge(
                Action::FetchReport,
                Ok(ClientResponse {
                    status: 500,
                    body: vec![]
                })
            ),
            Err(Failure::Rejected(_))
        ));
    }
    #[test]
    fn rejects_header_injection_before_connection() {
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_secs(1)).unwrap();
        assert!(Actions::new(client.clone(), "key\r\nInjected: yes".into(), 50).is_err());
        assert!(
            client
                .post_api_key_json("/", b"{}", "key\nInjected")
                .is_err()
        );
        assert!(Actions::new(client, "key".into(), 0).is_err());
    }
}
