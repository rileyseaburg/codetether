//! Bounded one-shot transport. Tenant/account binding and durable mutation
//! admission remain the integrating service's responsibility.
use super::{Error, Gateway, Object, Plan, Value, plan};
use crate::{
    http::client::{ClientResponse, LocalClient},
    json,
};
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Success(Value),
    Rejected {
        status: u16,
        body: Value,
    },
    /// The upstream may have committed a mutation. Do not blindly retry.
    Unknown,
    Forbidden,
}
#[derive(Debug, PartialEq)]
pub struct Execution {
    pub initial: Outcome,
    /// Retains the creation result even when activation fails or is forbidden.
    pub activation: Option<Outcome>,
}
#[derive(Debug)]
pub struct TransportError;
pub trait Transport {
    fn send(&self, request: &Plan) -> Result<ClientResponse, TransportError>;
}
pub struct Gateways {
    pub orpc: LocalClient,
    pub rust: LocalClient,
}
impl Transport for Gateways {
    fn send(&self, request: &Plan) -> Result<ClientResponse, TransportError> {
        let client = match request.gateway {
            Gateway::Orpc => &self.orpc,
            Gateway::Rust => &self.rust,
        };
        let body = json::encode(&Value::Object(request.body.clone()));
        match request.method {
            "POST" => client.post_json(&request.path, body.as_bytes()),
            "GET" if request.body.is_empty() => client.get_json(&request.path),
            "GET" => client.get_body_json(&request.path, body.as_bytes()),
            _ => return Err(TransportError),
        }
        .map_err(|_| TransportError)
    }
}
pub fn send(
    transport: &impl Transport,
    request: &Plan,
    authorize: &mut impl FnMut() -> bool,
) -> Outcome {
    if !authorize() {
        return Outcome::Forbidden;
    }
    let Ok(response) = transport.send(request) else {
        return Outcome::Unknown;
    };
    if response.body.len() > 900_000 {
        return Outcome::Unknown;
    }
    let Ok(text) = std::str::from_utf8(&response.body) else {
        return Outcome::Unknown;
    };
    let body = json::parse(text).unwrap_or_else(|_| {
        Value::Object(Object::from([
            (
                "success".into(),
                Value::Bool(matches!(response.status, 200 | 201)),
            ),
            ("response".into(), Value::String(text.into())),
        ]))
    });
    if matches!(response.status, 200 | 201) {
        Outcome::Success(body)
    } else {
        Outcome::Rejected {
            status: response.status,
            body,
        }
    }
}
pub fn execute(
    transport: &impl Transport,
    name: &str,
    args: &Object,
    mut authorize: impl FnMut() -> bool,
) -> Result<Execution, Error> {
    let request = plan(name, args)?;
    let initial = send(transport, &request, &mut authorize);
    let activation = activation_request(&request, &initial)
        .map(|request| send(transport, &request, &mut authorize));
    Ok(Execution {
        initial,
        activation,
    })
}

/// Activation is derived only from a successful creation response.
pub fn activation_request(request: &Plan, initial: &Outcome) -> Option<Plan> {
    if !request.activate_on_success {
        return None;
    }
    let Outcome::Success(Value::Object(body)) = initial else {
        return None;
    };
    if body.get("success") != Some(&Value::Bool(true)) {
        return None;
    }
    let id = body.get("id").filter(|id| !super::empty(id))?;
    Some(Plan {
        gateway: Gateway::Orpc,
        method: "POST",
        path: "/orpc/automations/updateStatus".into(),
        body: Object::from([
            ("id".into(), id.clone()),
            ("status".into(), Value::String("active".into())),
        ]),
        activate_on_success: false,
    })
}
impl Outcome {
    pub fn to_value(&self) -> Value {
        let (state, body, status) = match self {
            Self::Success(body) => ("success", body.clone(), Value::Null),
            Self::Rejected { status, body } => {
                ("rejected", body.clone(), Value::from(u64::from(*status)))
            }
            Self::Unknown => ("unknown", Value::Null, Value::Null),
            Self::Forbidden => ("forbidden", Value::Null, Value::Null),
        };
        Value::Object(Object::from([
            ("state".into(), Value::String(state.into())),
            ("body".into(), body),
            ("http_status".into(), status),
        ]))
    }
}
