//! Controller observations, not an end-to-end network or TLS health check.
use super::{Error, Prepared, Receipt, as_str};
use crate::{
    http::client::LocalClient,
    json::{Object, Value},
};

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Ready,
    Failed,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub receipt: Receipt,
    pub state: State,
}

impl Prepared {
    /// Read the current owned Deployment. Old-generation status never proves a
    /// new rollout ready or failed. A missing resource is returned as None.
    pub fn rollout(
        &self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Observation>, Error> {
        if string(object(&self.body)?, "kind") != Some("Deployment") {
            return Err(Error::Invalid);
        }
        self.read(client, &mut authorize)?
            .map(|value| {
                Ok(Observation {
                    receipt: self.verify(&value)?,
                    state: deployment(&value)?,
                })
            })
            .transpose()
    }
    /// Inspect the configured HTTPRoute parent, attributed to the operator's
    /// expected Gateway controller. Acceptance is not proof of public reachability.
    pub fn route_acceptance(
        &self,
        client: &LocalClient,
        controller: &str,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Observation>, Error> {
        if string(object(&self.body)?, "kind") != Some("HTTPRoute")
            || controller.is_empty()
            || controller.len() > 253
            || controller.chars().any(char::is_whitespace)
        {
            return Err(Error::Invalid);
        }
        self.read(client, &mut authorize)?
            .map(|value| {
                Ok(Observation {
                    receipt: self.verify(&value)?,
                    state: route(&value, controller)?,
                })
            })
            .transpose()
    }
}
fn object(v: &Value) -> Result<&Object, Error> {
    if let Value::Object(o) = v {
        Ok(o)
    } else {
        Err(Error::Unavailable)
    }
}
fn child<'a>(o: &'a Object, key: &str) -> Option<&'a Object> {
    o.get(key).and_then(|v| object(v).ok())
}
fn string<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    o.get(key).and_then(as_str)
}
fn number(o: &Object, key: &str) -> Option<u64> {
    match o.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().ok(),
        _ => None,
    }
}
fn array<'a>(o: &'a Object, key: &str) -> Option<&'a [Value]> {
    match o.get(key) {
        Some(Value::Array(v)) => Some(v),
        _ => None,
    }
}
fn generation(root: &Object) -> Option<u64> {
    child(root, "metadata")
        .and_then(|m| number(m, "generation"))
        .filter(|n| *n > 0)
}
// Duplicate condition types are ambiguous and must not produce a positive result.
fn condition<'a>(status: &'a Object, kind: &str) -> Option<&'a Object> {
    let mut matching = array(status, "conditions")?
        .iter()
        .filter_map(|v| object(v).ok())
        .filter(|o| string(o, "type") == Some(kind));
    let first = matching.next()?;
    if matching.next().is_some() {
        None
    } else {
        Some(first)
    }
}
fn deployment(value: &Value) -> Result<State, Error> {
    let root = object(value)?;
    let Some(generation) = generation(root) else {
        return Ok(State::Pending);
    };
    let Some(status) = child(root, "status") else {
        return Ok(State::Pending);
    };
    if number(status, "observedGeneration") != Some(generation) {
        return Ok(State::Pending);
    }
    if condition(status, "Progressing").is_some_and(|c| string(c, "status") == Some("False"))
        || condition(status, "ReplicaFailure").is_some_and(|c| string(c, "status") == Some("True"))
    {
        return Ok(State::Failed);
    }
    let desired = child(root, "spec")
        .and_then(|s| number(s, "replicas"))
        .filter(|n| *n > 0)
        .ok_or(Error::Unavailable)?;
    if [
        "replicas",
        "updatedReplicas",
        "readyReplicas",
        "availableReplicas",
    ]
    .iter()
    .all(|key| number(status, key) == Some(desired))
        && condition(status, "Available").is_some_and(|c| string(c, "status") == Some("True"))
    {
        Ok(State::Ready)
    } else {
        Ok(State::Pending)
    }
}
fn route(value: &Value, controller: &str) -> Result<State, Error> {
    let root = object(value)?;
    let Some(generation) = generation(root) else {
        return Ok(State::Pending);
    };
    let desired = child(root, "spec")
        .and_then(|s| array(s, "parentRefs"))
        .filter(|p| p.len() == 1)
        .and_then(|p| object(&p[0]).ok())
        .ok_or(Error::Unavailable)?;
    let Some(parents) = child(root, "status").and_then(|s| array(s, "parents")) else {
        return Ok(State::Pending);
    };
    let mut matching = parents.iter().filter_map(|p| object(p).ok()).filter(|p| {
        string(p, "controllerName") == Some(controller)
            && child(p, "parentRef").is_some_and(|r| {
                ["name", "namespace", "sectionName"]
                    .iter()
                    .all(|k| string(r, k) == string(desired, k))
                    && string(r, "group").unwrap_or("gateway.networking.k8s.io")
                        == "gateway.networking.k8s.io"
                    && string(r, "kind").unwrap_or("Gateway") == "Gateway"
            })
    });
    let Some(parent) = matching.next() else {
        return Ok(State::Pending);
    };
    if matching.next().is_some() {
        return Ok(State::Pending);
    }
    let conditions = [
        condition(parent, "Accepted"),
        condition(parent, "ResolvedRefs"),
    ];
    if conditions
        .iter()
        .any(|c| c.is_none_or(|c| number(c, "observedGeneration") != Some(generation)))
    {
        return Ok(State::Pending);
    }
    if conditions
        .iter()
        .flatten()
        .any(|c| string(c, "status") == Some("False"))
    {
        return Ok(State::Failed);
    }
    if conditions
        .iter()
        .flatten()
        .all(|c| string(c, "status") == Some("True"))
    {
        Ok(State::Ready)
    } else {
        Ok(State::Pending)
    }
}
#[cfg(test)]
mod tests;
