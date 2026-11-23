//! Native manual playbook execution through durable admission and step tracking.
use super::{
    execution_claim::Error,
    execution_rest::{failure, no_store},
    funnel_snapshot,
    loop_http::Services,
    playbook_admission::{self, Admission},
    playbook_execution,
    usage::Config,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    ids::Uuid,
    json::{Object, Value},
    marketing::{self, Action, Executor, Failure, Step},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PREFIX: &str = "/v1/proactive/orchestrator/run/";
pub struct LocalExecutor {
    database: Config,
    client: LocalClient,
    actions: marketing::http::Actions,
    run_id: String,
}
impl LocalExecutor {
    pub fn new(
        database: Config,
        client: LocalClient,
        api_key: String,
        budget: u32,
        run_id: String,
    ) -> Result<Self, Error> {
        if run_id.is_empty() || run_id.len() > 64 || run_id.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let actions = marketing::http::Actions::new(client.clone(), api_key, budget)
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            database,
            client,
            actions,
            run_id,
        })
    }
}
impl Executor for LocalExecutor {
    fn execute(&mut self, step: &Step) -> Result<Value, Failure> {
        if step.action != Action::SnapshotFunnel {
            return self.actions.run(step.action);
        }
        let report = funnel_snapshot::fetch(&self.client)
            .map_err(|_| Failure::Rejected("snapshot_fetch_failed".into()))?;
        let id = format!("playbook:{}:{}", self.run_id, step.name);
        let now = Timestamp::now_naive_utc()
            .map_err(|_| Failure::Rejected("clock_unavailable".into()))?;
        funnel_snapshot::persist(&self.database, &id, &report, &now).map_err(|e| {
            if e == Error::OutcomeUnknown {
                Failure::Unknown("snapshot_commit_unknown".into())
            } else {
                Failure::Rejected("snapshot_persistence_failed".into())
            }
        })?;
        Ok(Value::Object(Object::from([
            ("status".into(), Value::String("snapshot_saved".into())),
            ("id".into(), Value::String(id)),
        ])))
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    handle_with(
        request,
        identity,
        Services {
            database: services.database,
            opa: services.opa,
            roles: services.roles,
        },
        now,
        |id| {
            match std::env::var("MARKETING_ORCHESTRATOR_ENABLED").as_deref() {
                Err(std::env::VarError::NotPresent) | Ok("true") => (),
                _ => return Err(Error::Unavailable),
            }
            let address = std::env::var("CODETETHER_MARKETING_GATEWAY_ADDR")
                .map_err(|_| Error::Unavailable)?
                .parse::<std::net::SocketAddr>()
                .map_err(|_| Error::Invalid)?;
            if address.port() == 0 {
                return Err(Error::Invalid);
            }
            let token = std::env::var("CODETETHER_MARKETING_GATEWAY_TOKEN")
                .map_err(|_| Error::Unavailable)?;
            let key =
                std::env::var("GOOGLE_ADS_INTERNAL_API_KEY").map_err(|_| Error::Unavailable)?;
            let budget = std::env::var("MARKETING_DAILY_BUDGET_DOLLARS")
                .unwrap_or_else(|_| "50".into())
                .parse::<u32>()
                .map_err(|_| Error::Invalid)?;
            let client = LocalClient::new(address, std::time::Duration::from_secs(300))
                .map_err(|_| Error::Invalid)?
                .with_bearer(&token)
                .map_err(|_| Error::Invalid)?;
            LocalExecutor::new(services.database.clone(), client, key, budget, id.into())
        },
    )
}
/// Factory is never called for unauthorized or invalid requests.
pub fn handle_with<E: Executor>(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    factory: impl FnOnce(&str) -> Result<E, Error>,
) -> Response {
    if let Err(error) = playbook_execution::authorize(&services, identity) {
        return failure(
            if error == Error::Forbidden { 403 } else { 503 },
            "playbook_access_denied",
        );
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let Some(name) = request
        .path()
        .strip_prefix(PREFIX)
        .filter(|s| marketing::steps(s).is_some())
    else {
        return failure(404, "unknown_playbook");
    };
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_playbook_request");
    }
    let id = match Uuid::generate() {
        Ok(id) => id.hyphenated(),
        Err(_) => return failure(503, "identifier_unavailable"),
    };
    let mut executor = match factory(&id) {
        Ok(e) => e,
        Err(_) => return failure(503, "marketing_executor_unavailable"),
    };
    let trigger = Object::from([("source".into(), Value::String("manual".into()))]);
    let admitted = playbook_admission::admit(
        Services {
            database: services.database,
            opa: services.opa,
            roles: services.roles,
        },
        identity,
        playbook_admission::Request {
            id: &id,
            playbook: name,
            trigger: &trigger,
            now,
        },
    );
    let result = match admitted {
        Ok(Admission::Admitted) => playbook_execution::run(services, identity, &id, &mut executor),
        Ok(Admission::DailyCapReached) => Ok(Value::Object(Object::from([
            ("id".into(), Value::String(id.clone())),
            ("playbook".into(), Value::String(name.into())),
            ("trigger_data".into(), Value::Object(trigger)),
            ("started_at".into(), Value::String(now.isoformat())),
            ("completed_at".into(), Value::String(now.isoformat())),
            ("steps_completed".into(), Value::from(0_u64)),
            ("steps_failed".into(), Value::from(0_u64)),
            ("success".into(), Value::Bool(false)),
            (
                "step_results".into(),
                Value::Array(vec![Value::Object(Object::from([
                    ("step".into(), Value::String("gate".into())),
                    ("status".into(), Value::String("skipped".into())),
                    (
                        "reason".into(),
                        Value::String("Daily cap reached (3/3)".into()),
                    ),
                ]))]),
            ),
        ]))),
        Err(e) => Err(e),
    };
    match result {
        Ok(body) => no_store(Response::json(200, &body)),
        Err(e) => no_store(Response::json(
            if e == Error::Forbidden { 403 } else { 503 },
            &Value::Object(Object::from([
                (
                    "error".into(),
                    Value::String(
                        if e == Error::OutcomeUnknown {
                            "playbook_outcome_unknown"
                        } else {
                            "playbook_unavailable"
                        }
                        .into(),
                    ),
                ),
                ("run_id".into(), Value::String(id)),
            ])),
        )),
    }
}
