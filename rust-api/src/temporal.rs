//! Temporal's existing WorkflowService HTTP/JSON signal binding. This module
//! sends a single attempt; callers persist a request ID and payload for retries.
use crate::{
    base64,
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    OutcomeUnknown,
}
pub struct TerminalSignal<'a> {
    pub task_id: &'a str,
    pub stage: &'a str,
    pub status: &'a str,
    pub session_id: &'a str,
    pub verdict: &'a str,
    pub head_sha: &'a str,
    pub pull_request_number: u64,
    pub review_owner: bool,
}
impl TerminalSignal<'_> {
    pub(crate) fn payload(&self) -> Result<Value, Error> {
        if self.task_id.is_empty()
            || !matches!(
                self.stage,
                "prepare" | "code" | "fix" | "review" | "remediate"
            )
            || !matches!(self.status, "completed" | "failed" | "cancelled")
            || !matches!(
                self.verdict,
                "" | "APPROVED" | "CHANGES_REQUESTED" | "BLOCKED"
            )
            || (self.stage != "review" && !self.verdict.is_empty())
            || self.pull_request_number > i64::MAX as u64
            || [self.task_id, self.session_id, self.head_sha]
                .iter()
                .any(|s| s.len() > 1024 || s.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        Ok(Value::Object(Object::from([
            ("task_id".into(), Value::String(self.task_id.into())),
            ("stage".into(), Value::String(self.stage.into())),
            ("status".into(), Value::String(self.status.into())),
            ("session_id".into(), Value::String(self.session_id.into())),
            ("verdict".into(), Value::String(self.verdict.into())),
            ("head_sha".into(), Value::String(self.head_sha.into())),
            (
                "pull_request_number".into(),
                self.pull_request_number.into(),
            ),
            ("review_owner".into(), Value::Bool(self.review_owner)),
        ])))
    }
}
/// Existing Forgejo workflow control operations; no arbitrary signal names.
#[derive(Clone, Copy)]
pub enum ControlAction {
    Cancel,
    Retry,
}
pub struct ControlSignal<'a> {
    pub action: ControlAction,
    pub requested_by: &'a str,
}
impl ControlSignal<'_> {
    pub(crate) fn payload(&self, remote_task: u64, request_id: &str) -> Result<Value, Error> {
        if self.requested_by.len() > 1024 || self.requested_by.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        Ok(Value::Object(Object::from([
            (
                "action".into(),
                Value::String(
                    match self.action {
                        ControlAction::Cancel => "cancel",
                        ControlAction::Retry => "retry",
                    }
                    .into(),
                ),
            ),
            ("forgejo_task_id".into(), remote_task.into()),
            (
                "requested_by".into(),
                Value::String(self.requested_by.into()),
            ),
            ("request_id".into(), Value::String(request_id.into())),
        ])))
    }
}
pub struct Client {
    http: LocalClient,
    namespace: String,
}
impl Client {
    /// Use an explicitly configured local Temporal HTTP frontend or TLS gateway.
    /// This is not the gRPC port. No task metadata supplies the destination.
    pub fn new(address: SocketAddr, namespace: &str, token: &str) -> Result<Self, Error> {
        if !identifier(namespace) {
            return Err(Error::Invalid);
        }
        let http = LocalClient::new(address, Duration::from_secs(30))
            .map_err(|_| Error::Invalid)?
            .with_bearer(token)
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            http,
            namespace: namespace.into(),
        })
    }
    /// Success acknowledges server acceptance, not workflow processing. Reuse
    /// the same persisted request ID and payload when retrying an uncertain send.
    pub fn signal_terminal(
        &self,
        remote_task: u64,
        request_id: &str,
        signal: &TerminalSignal<'_>,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.signal_terminal_run(remote_task, "", request_id, signal, authorize)
    }
    /// Pin a durable retry to the same execution, even if a workflow ID is reused.
    pub fn signal_terminal_run(
        &self,
        remote_task: u64,
        run_id: &str,
        request_id: &str,
        signal: &TerminalSignal<'_>,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.send_signal(
            remote_task,
            run_id,
            request_id,
            "task_terminal",
            signal.payload()?,
            authorize,
        )
    }
    /// Signal the existing workflow's control handler. The caller must persist
    /// the request and verify tenant authority and retry execution ownership.
    /// Controls require a pinned execution so a retry cannot affect a later run.
    pub fn signal_control_run(
        &self,
        remote_task: u64,
        run_id: &str,
        request_id: &str,
        signal: &ControlSignal<'_>,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if run_id.is_empty() {
            return Err(Error::Invalid);
        }
        self.send_signal(
            remote_task,
            run_id,
            request_id,
            "control",
            signal.payload(remote_task, request_id)?,
            authorize,
        )
    }
    fn send_signal(
        &self,
        remote_task: u64,
        run_id: &str,
        request_id: &str,
        name: &str,
        payload: Value,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !run_id.is_empty() && !identifier(run_id) {
            return Err(Error::Invalid);
        }
        if remote_task == 0 || remote_task > i64::MAX as u64 || !identifier(request_id) {
            return Err(Error::Invalid);
        }
        let data = json::encode(&payload);
        let workflow = format!("forgejo-agent-task-{remote_task}");
        let payload = Value::Object(Object::from([
            (
                "metadata".into(),
                Value::Object(Object::from([(
                    "encoding".into(),
                    Value::String(base64::encode(b"json/plain")),
                )])),
            ),
            (
                "data".into(),
                Value::String(base64::encode(data.as_bytes())),
            ),
        ]));
        let request = Value::Object(Object::from([
            ("namespace".into(), Value::String(self.namespace.clone())),
            (
                "workflow_execution".into(),
                Value::Object(Object::from([
                    ("workflow_id".into(), Value::String(workflow.clone())),
                    ("run_id".into(), Value::String(run_id.into())),
                ])),
            ),
            ("signal_name".into(), Value::String(name.into())),
            (
                "input".into(),
                Value::Object(Object::from([(
                    "payloads".into(),
                    Value::Array(vec![payload]),
                )])),
            ),
            ("identity".into(), Value::String("codetether-rust".into())),
            ("request_id".into(), Value::String(request_id.into())),
        ]));
        let path = format!(
            "/api/v1/namespaces/{}/workflows/{workflow}/signal/{name}",
            self.namespace
        );
        authorize()?;
        let response = self
            .http
            .post_json(&path, json::encode(&request).as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 200 {
            return Err(Error::OutcomeUnknown);
        }
        let Value::Object(receipt) =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::OutcomeUnknown)?)
                .map_err(|_| Error::OutcomeUnknown)?
        else {
            return Err(Error::OutcomeUnknown);
        };
        if receipt.keys().any(|k| k != "link")
            || receipt
                .get("link")
                .is_some_and(|v| !matches!(v, Value::Object(_) | Value::Null))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub mod projection;
