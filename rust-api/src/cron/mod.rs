//! Kubernetes cron resource preparation. No cluster writes or identity decisions.
mod name;
mod reconcile;
pub use reconcile::{Action, Cluster, ClusterError, ReconcileError, Reconciled, delete, reconcile};
mod runtime;
use crate::{
    compat::parse_integer,
    json::{Object, Value},
};
pub use runtime::{Driver, Namespace, Runtime, RuntimeError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingToken,
    InvalidInteger,
}
/// Contains a trigger credential: intentionally does not implement Debug.
pub struct Config {
    token: String,
    base_url: String,
    image: String,
    service_account: String,
    deadline: Value,
    successes: Value,
    failures: Value,
    ttl: Value,
}
impl Config {
    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Result<Self, Error> {
        let mut get = |key, default: &str| {
            lookup(key)
                .map(|s| runtime::strip(&s).to_owned())
                .unwrap_or(default.into())
        };
        let token = get("CRON_INTERNAL_TOKEN", "");
        if token.is_empty() {
            return Err(Error::MissingToken);
        }
        Ok(Self {
            token,
            base_url: get("CRON_TRIGGER_BASE_URL", "http://127.0.0.1:8000"),
            image: get("CRON_JOB_IMAGE", "curlimages/curl:8.11.1"),
            service_account: get("CRON_JOB_SERVICE_ACCOUNT", ""),
            deadline: parse_integer(&get("CRON_STARTING_DEADLINE_SECONDS", "300"))
                .ok_or(Error::InvalidInteger)?,
            successes: parse_integer(&get("CRON_SUCCESS_HISTORY_LIMIT", "1"))
                .ok_or(Error::InvalidInteger)?,
            failures: parse_integer(&get("CRON_FAILURE_HISTORY_LIMIT", "3"))
                .ok_or(Error::InvalidInteger)?,
            ttl: parse_integer(&get("CRON_JOB_TTL_SECONDS", "600")).ok_or(Error::InvalidInteger)?,
        })
    }
    /// Returned JSON includes the configured trigger token; never log it.
    pub fn resource(&self, job: Job<'_>) -> Value {
        let tenant = job.tenant.filter(|s| !s.is_empty()).unwrap_or("global");
        let labels = || {
            object([
                ("codetether.run/cronjob-id", text(job.id)),
                ("codetether.run/tenant", text(tenant)),
            ])
        };
        let container = object([
            ("name", text("trigger")),
            ("image", text(&self.image)),
            ("imagePullPolicy", text("IfNotPresent")),
            (
                "env",
                array([
                    object([
                        ("name", text("CRON_TRIGGER_BASE_URL")),
                        ("value", text(&self.base_url)),
                    ]),
                    object([
                        ("name", text("CRON_INTERNAL_TOKEN")),
                        ("value", text(&self.token)),
                    ]),
                    object([("name", text("CRONJOB_ID")), ("value", text(job.id))]),
                ]),
            ),
            (
                "command",
                array([text("/bin/sh"), text("-c"), text(TRIGGER_COMMAND)]),
            ),
        ]);
        let mut pod = Object::from([
            ("restartPolicy".into(), text("Never")),
            ("containers".into(), array([container])),
        ]);
        if !self.service_account.is_empty() {
            pod.insert("serviceAccountName".into(), text(&self.service_account));
        }
        let mut spec = Object::from([
            ("schedule".into(), text(job.expression)),
            ("suspend".into(), Value::Bool(!job.enabled)),
            ("concurrencyPolicy".into(), text("Forbid")),
            ("startingDeadlineSeconds".into(), self.deadline.clone()),
            ("successfulJobsHistoryLimit".into(), self.successes.clone()),
            ("failedJobsHistoryLimit".into(), self.failures.clone()),
            (
                "jobTemplate".into(),
                object([(
                    "spec",
                    object([
                        ("ttlSecondsAfterFinished", self.ttl.clone()),
                        (
                            "template",
                            object([
                                ("metadata", object([("labels", labels())])),
                                ("spec", Value::Object(pod)),
                            ]),
                        ),
                    ]),
                )]),
            ),
        ]);
        if let Some(zone) = job.timezone.filter(|s| !s.is_empty()) {
            spec.insert("timeZone".into(), text(zone));
        }
        object([
            ("apiVersion", text("batch/v1")),
            ("kind", text("CronJob")),
            (
                "metadata",
                object([
                    ("name", text(&resource_name(job.id))),
                    ("namespace", text(job.namespace)),
                    (
                        "labels",
                        object([
                            ("app.kubernetes.io/managed-by", text("a2a-server")),
                            ("codetether.run/component", text("cron")),
                            ("codetether.run/cronjob-id", text(job.id)),
                            ("codetether.run/tenant", text(tenant)),
                        ]),
                    ),
                ]),
            ),
            ("spec", Value::Object(spec)),
        ])
    }
}
pub struct Job<'a> {
    pub id: &'a str,
    pub expression: &'a str,
    pub timezone: Option<&'a str>,
    pub enabled: bool,
    pub tenant: Option<&'a str>,
    /// Must be resolved from authorized tenant configuration before creation.
    pub namespace: &'a str,
}
/// SHA-1 is retained solely for legacy resource names, never authentication.
pub fn resource_name(id: &str) -> String {
    format!("ct-cron-{}", name::digest_prefix(id.as_bytes()))
}
fn text(s: &str) -> Value {
    Value::String(s.into())
}
fn array<const N: usize>(values: [Value; N]) -> Value {
    Value::Array(values.into())
}
fn object<const N: usize>(values: [(&str, Value); N]) -> Value {
    Value::Object(values.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}
const TRIGGER_COMMAND: &str = "set -euo pipefail; curl -fsS --max-time 30 -X POST \"${CRON_TRIGGER_BASE_URL}/v1/cronjobs/internal/${CRONJOB_ID}/trigger\" -H \"Authorization: Bearer ${CRON_INTERNAL_TOKEN}\" -H \"Content-Type: application/json\"";

pub mod schedule;

pub mod timezone;

mod timezone_posix;

pub mod configuration;

pub mod http;

pub mod cluster_http;
