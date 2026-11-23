//! Trusted event ingress for native marketing orchestration. A publisher's payload
//! is never an identity; callers must provide a verified service/user identity.
use super::{
    execution_claim::Error,
    loop_http::Services,
    playbook_admission::{self, Admission},
    playbook_execution,
};
use crate::{
    json::{self, Object, Value},
    marketing::Executor,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub struct Event<'a> {
    pub source: &'a str,
    pub id: &'a str,
    pub kind: &'a str,
    pub data: &'a Object,
}
#[derive(Debug)]
pub enum Outcome {
    Disabled,
    Ignored,
    Duplicate { run_id: String },
    DailyCap { run_id: String },
    Completed { run_id: String, result: Value },
}
#[derive(Debug)]
pub struct DispatchError {
    pub run_id: Option<String>,
    pub cause: Error,
}
pub fn playbook(kind: &str, data: &Object) -> Option<&'static str> {
    match kind {
        "marketing.roas_low" => Some("roas_recovery"),
        "marketing.creative_stale" => Some("creative_refresh"),
        _ if kind.starts_with("conversion.") => {
            let Some(Value::Number(value)) = data.get("value_dollars") else {
                return None;
            };
            value
                .as_str()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|_| "conversion_spike")
        }
        _ => None,
    }
}
/// `enabled` and event provenance must come from trusted ingress configuration.
/// Use stable source/id pairs from the producer; timestamps alone are not IDs.
pub fn dispatch<E: Executor>(
    services: Services<'_>,
    identity: &impl IdentityVerifier,
    event: Event<'_>,
    now: &Timestamp,
    enabled: bool,
    factory: impl FnOnce(&str) -> Result<E, Error>,
) -> Result<Outcome, DispatchError> {
    playbook_execution::authorize(&services, identity).map_err(|cause| DispatchError {
        run_id: None,
        cause,
    })?;
    if !enabled {
        return Ok(Outcome::Disabled);
    }
    let Some(name) = playbook(event.kind, event.data) else {
        return Ok(Outcome::Ignored);
    };
    if [event.source, event.id, event.kind]
        .iter()
        .any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
    {
        return Err(DispatchError {
            run_id: None,
            cause: Error::Invalid,
        });
    }
    let key = json::encode(&Value::Array(
        ["codetether-marketing-event-v1", event.source, event.id]
            .into_iter()
            .map(|v| Value::String(v.into()))
            .collect(),
    ));
    let id: String = crate::hash::sha256(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let fail = |cause| DispatchError {
        run_id: Some(id.clone()),
        cause,
    };
    let mut trigger = event.data.clone();
    trigger.insert(
        "__event".into(),
        Value::Object(Object::from([
            ("source".into(), Value::String(event.source.into())),
            ("id".into(), Value::String(event.id.into())),
            ("kind".into(), Value::String(event.kind.into())),
        ])),
    );
    if json::encode(&Value::Object(trigger.clone())).len() > 65536 {
        return Err(fail(Error::Invalid));
    }
    let mut executor = factory(&id).map_err(fail)?;
    let admission = playbook_admission::admit(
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
    match admission {
        Err(Error::Conflict) => Ok(Outcome::Duplicate { run_id: id }),
        Ok(Admission::DailyCapReached) => Ok(Outcome::DailyCap { run_id: id }),
        Err(e) => Err(fail(e)),
        Ok(Admission::Admitted) => {
            let result =
                playbook_execution::run(services, identity, &id, &mut executor).map_err(fail)?;
            Ok(Outcome::Completed { run_id: id, result })
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_event_mapping_and_positive_value_gate() {
        let empty = Object::new();
        assert_eq!(
            playbook("marketing.roas_low", &empty),
            Some("roas_recovery")
        );
        assert_eq!(
            playbook("marketing.creative_stale", &empty),
            Some("creative_refresh")
        );
        assert_eq!(playbook("unknown", &empty), None);
        for (value, expected) in [
            ("0", None),
            ("-1", None),
            ("0.01", Some("conversion_spike")),
            ("1e999", None),
            ("\"1\"", None),
            ("null", None),
        ] {
            let data = Object::from([("value_dollars".into(), json::parse(value).unwrap())]);
            assert_eq!(playbook("conversion.subscription", &data), expected);
        }
    }
}
