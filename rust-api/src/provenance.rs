//! Local Agent Provenance Framework checks. Runtime/output claims are checked
//! for presence, not cryptographic attestation. Trusted session state is separate.
use crate::json::{Object, Value};
use std::collections::{BTreeMap, BTreeSet};
const DIMENSIONS: [&str; 5] = ["origin", "inputs", "delegation", "runtime", "output"];
pub struct Policy {
    pub sensitive: BTreeSet<String>,
    pub taint_blocked: BTreeMap<String, BTreeSet<String>>,
}
impl Default for Policy {
    fn default() -> Self {
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect();
        Self {
            sensitive: set(&[
                "admin:access",
                "admin:manage_users",
                "admin:manage_tenants",
                "admin:manage_policies",
                "tasks:execute",
                "codebases:write",
                "codebases:delete",
                "workers:write",
                "workers:delete",
                "agent:execute",
                "agent:write",
                "mcp:write",
                "email:write",
                "voice:write",
            ]),
            taint_blocked: [
                (
                    "untrusted-external".into(),
                    set(&[
                        "email:write",
                        "mcp:write",
                        "agent:execute",
                        "tasks:execute",
                        "codebases:write",
                        "codebases:delete",
                        "workers:write",
                    ]),
                ),
                (
                    "external-mcp".into(),
                    set(&["email:write", "mcp:write", "agent:execute", "tasks:execute"]),
                ),
            ]
            .into(),
        }
    }
}
#[derive(Debug)]
pub struct Decision {
    pub dimensions: [bool; 5],
    pub failures: Vec<String>,
    pub partial: bool,
}
impl Decision {
    pub fn allowed(&self) -> bool {
        self.failures.is_empty()
    }
    pub fn complete(&self) -> bool {
        !self.partial
    }
    pub fn as_json(&self) -> Value {
        Value::Object(
            [
                ("complete".into(), Value::Bool(self.complete())),
                ("partial".into(), Value::Bool(self.partial)),
                (
                    "dimensions".into(),
                    Value::Object(
                        DIMENSIONS
                            .iter()
                            .zip(self.dimensions)
                            .map(|(k, v)| (k.to_string(), Value::Bool(v)))
                            .collect(),
                    ),
                ),
                (
                    "missing_dimensions".into(),
                    Value::Array(
                        DIMENSIONS
                            .iter()
                            .zip(self.dimensions)
                            .filter(|(_, v)| !*v)
                            .map(|(k, _)| Value::String(k.to_string()))
                            .collect(),
                    ),
                ),
                (
                    "failures".into(),
                    Value::Array(self.failures.iter().cloned().map(Value::String).collect()),
                ),
            ]
            .into(),
        )
    }
}
fn object(v: Option<&Value>) -> Option<&Object> {
    match v {
        Some(Value::Object(o)) => Some(o),
        _ => None,
    }
}
fn string(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn array(v: Option<&Value>) -> Option<&[Value]> {
    match v {
        Some(Value::Array(a)) => Some(a),
        _ => None,
    }
}
fn operations(c: &Object) -> Option<BTreeSet<&str>> {
    match c.get("operations") {
        None | Some(Value::Null) => Some(BTreeSet::new()),
        v => array(v)?.iter().map(|v| string(Some(v))).collect(),
    }
}
fn is_root(c: &Object) -> bool {
    c.get("root") == Some(&Value::Bool(true))
}
fn taint_id(a: &Object, b: &Object) -> bool {
    ["id", "source", "applied_at_turn", "sensitivity"]
        .iter()
        .all(|k| a.get(*k) == b.get(*k))
}
pub fn verify(
    provenance: Option<&Object>,
    action: &str,
    resource: &Object,
    policy: &Policy,
) -> Decision {
    let mut d = Decision {
        dimensions: [false; 5],
        failures: vec![],
        partial: true,
    };
    let Some(p) = provenance.filter(|p| !p.is_empty()) else {
        return d;
    };
    let state = object(resource.get("ap_session_state"));
    if let Some(hash) = object(p.get("ap_origin"))
        .and_then(|o| string(o.get("intent_hash")))
        .filter(|s| !s.is_empty())
    {
        d.dimensions[0] = true;
        let expected = state
            .and_then(|s| string(s.get("origin_intent_hash")))
            .filter(|s| !s.is_empty())
            .or_else(|| string(resource.get("session_origin_intent_hash")));
        if expected.is_some_and(|s| s != hash) {
            d.failures.push("origin intent hash mismatch".into())
        }
    }
    if let Some(inputs) = array(p.get("ap_inputs")) {
        d.dimensions[1] = true;
        let prior = state
            .and_then(|s| array(s.get("taints")))
            .filter(|a| !a.is_empty())
            .or_else(|| array(resource.get("session_taints")))
            .unwrap_or(&[]);
        if prior.iter().filter_map(|v| object(Some(v))).any(|a| {
            !inputs
                .iter()
                .filter_map(|v| object(Some(v)))
                .any(|b| taint_id(a, b))
        }) {
            d.failures.push("taint stripping detected".into())
        }
        if inputs.iter().any(|v| object(Some(v)).is_none()) {
            d.failures.push("malformed input provenance".into())
        }
        'markers: for marker in inputs.iter().filter_map(|v| object(Some(v))) {
            let sensitivity = string(marker.get("sensitivity")).unwrap_or("");
            let external =
                string(marker.get("source")).is_some_and(|s| s.ends_with("external-mcp-server"));
            for key in [sensitivity, if external { "external-mcp" } else { "" }] {
                if policy
                    .taint_blocked
                    .get(key)
                    .is_some_and(|s| s.contains(action))
                {
                    d.failures.push(format!("taint blocks action: {key}"));
                    break 'markers;
                }
            }
        }
    }
    if let Some(chain) = object(p.get("ap_delegation"))
        .and_then(|o| array(o.get("chain")))
        .filter(|c| !c.is_empty())
    {
        d.dimensions[2] = true;
        let caps: Option<Vec<&Object>> = chain
            .iter()
            .map(|v| object(Some(v)).and_then(|o| object(o.get("capability"))))
            .collect();
        if let Some(caps) = caps {
            for cap in &caps {
                if cap
                    .get("root")
                    .is_some_and(|v| !matches!(v, Value::Bool(_)))
                    || operations(cap).is_none()
                    || ["budget", "spawn", "constraints"].iter().any(|k| {
                        cap.get(*k)
                            .is_some_and(|v| !matches!(v, Value::Object(_) | Value::Null))
                    })
                {
                    d.failures.push("malformed delegated capability".into())
                }
            }
            for pair in caps.windows(2) {
                attenuate(pair[0], pair[1], &mut d.failures)
            }
            let cap = caps[caps.len() - 1];
            if !is_root(cap) && !operations(cap).is_some_and(|ops| ops.contains(action)) {
                d.failures
                    .push("action outside delegated capability envelope".into())
            }
        } else {
            d.failures.push("malformed delegated capability".into())
        }
    }
    d.dimensions[3] = object(p.get("ap_runtime")).is_some_and(|o| !o.is_empty());
    d.dimensions[4] = object(p.get("ap_output")).is_some_and(|o| !o.is_empty());
    d.partial = p
        .get("ap_partial")
        .is_some_and(|v| v != &Value::Bool(false) && v != &Value::Null)
        || d.dimensions.contains(&false);
    if d.partial && policy.sensitive.contains(action) {
        d.failures
            .push("partial provenance not permitted for sensitive action".into())
    }
    d
}
fn attenuate(parent: &Object, child: &Object, failures: &mut Vec<String>) {
    if is_root(parent) {
        return;
    }
    if is_root(child) {
        failures.push("delegation cannot escalate to root".into())
    }
    if let (Some(p), Some(c)) = (operations(parent), operations(child)) {
        if !c.is_subset(&p) {
            failures.push("delegation operations not attenuated".into())
        }
        let pc = object(parent.get("constraints"));
        let cc = object(child.get("constraints"));
        for op in c {
            if let Some(expected) = pc.and_then(|p| p.get(op)) {
                match cc.and_then(|c| c.get(op)) {
                    None => failures.push(format!("delegation constraints missing for {op}")),
                    Some(value) if value != expected => {
                        failures.push(format!("delegation constraints not preserved for {op}"))
                    }
                    Some(_) => {}
                }
            }
        }
    }
    if let Some(budget) = object(parent.get("budget")) {
        let cb = object(child.get("budget"));
        for (key, value) in budget.iter() {
            if !less_or_equal(cb.and_then(|b| b.get(key)), Some(value)) {
                failures.push(format!("delegation budget not attenuated: {key}"))
            }
        }
    }
    if let Some(spawn) = object(parent.get("spawn")) {
        let cs = object(child.get("spawn"));
        for key in ["max_depth", "max_fanout"] {
            if let Some(p) = spawn.get(key) {
                let integer = |v: Option<&Value>| match v {
                    Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
                    _ => None,
                };
                let p = integer(Some(p));
                let c = integer(cs.and_then(|s| s.get(key)));
                let valid = match (p, c) {
                    (Some(p), Some(c)) => {
                        if key == "max_depth" {
                            c < p
                        } else {
                            c <= p
                        }
                    }
                    _ => false,
                };
                if !valid {
                    failures.push(format!(
                        "delegation spawn {} not attenuated",
                        if key == "max_depth" {
                            "depth"
                        } else {
                            "fanout"
                        }
                    ))
                }
            }
        }
    }
}
// Exact nonnegative decimal comparison; no float rounding of security limits.
fn decimal(v: Option<&Value>) -> Option<(String, i64)> {
    let Some(Value::Number(n)) = v else {
        return None;
    };
    let s = n.as_str();
    if s.starts_with('-') || s.len() > 1024 {
        return None;
    }
    let (mantissa, exp) = s.split_once(['e', 'E']).map_or(Some((s, 0)), |(m, e)| {
        e.parse::<i32>().ok().map(|e| (m, i64::from(e)))
    })?;
    let fraction = mantissa.split_once('.').map_or(0, |(_, f)| f.len()) as i64;
    let digits = mantissa.replace('.', "");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(("0".into(), 0));
    }
    let trimmed = digits.trim_end_matches('0');
    let scale = exp - fraction + (digits.len() - trimmed.len()) as i64;
    Some((trimmed.into(), scale))
}
fn less_or_equal(child: Option<&Value>, parent: Option<&Value>) -> bool {
    let (Some((c, cs)), Some((p, ps))) = (decimal(child), decimal(parent)) else {
        return false;
    };
    if c == "0" {
        return true;
    }
    if p == "0" {
        return false;
    }
    let order = (c.len() as i64 + cs).cmp(&(p.len() as i64 + ps));
    if !order.is_eq() {
        return order.is_lt();
    }
    c.bytes()
        .chain(std::iter::repeat(b'0'))
        .take(c.len().max(p.len()))
        .cmp(
            p.bytes()
                .chain(std::iter::repeat(b'0'))
                .take(c.len().max(p.len())),
        )
        .is_le()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Object {
        let Value::Object(o) = crate::json::parse(s).unwrap() else {
            panic!()
        };
        o
    }
    fn complete() -> Object {
        parse(
            r#"{"ap_origin":{"intent_hash":"origin"},"ap_inputs":[],"ap_delegation":{"chain":[{"capability":{"root":true}},{"capability":{"operations":["tasks:write","agent:execute"]}}]},"ap_runtime":{"service":"test"},"ap_output":{"action":"test"}}"#,
        )
    }
    #[test]
    fn complete_partial_and_legacy() {
        let policy = Policy::default();
        let p = complete();
        let empty = Object::new();
        let d = verify(Some(&p), "tasks:write", &empty, &policy);
        assert!(d.allowed() && d.complete());
        let d = verify(None, "agent:execute", &empty, &policy);
        assert!(d.allowed() && d.partial);
        let mut p = p;
        p.remove("ap_output");
        let d = verify(Some(&p), "agent:execute", &empty, &policy);
        assert!(!d.allowed() && d.partial);
        assert!(crate::json::encode(&d.as_json()).contains("missing_dimensions"));
    }
    #[test]
    fn trusted_origin_and_taints() {
        let policy = Policy::default();
        let mut p = complete();
        let resource = parse(
            r#"{"ap_session_state":{"origin_intent_hash":"other","taints":[{"id":"t","source":"web","applied_at_turn":1}]}}"#,
        );
        let d = verify(Some(&p), "tasks:write", &resource, &policy);
        assert!(d.failures.contains(&"origin intent hash mismatch".into()));
        assert!(d.failures.contains(&"taint stripping detected".into()));
        p.insert("ap_inputs".into(),crate::json::parse(r#"[{"id":"t","source":"web","applied_at_turn":1,"sensitivity":"untrusted-external"}]"#).unwrap());
        let d = verify(Some(&p), "agent:execute", &Object::new(), &policy);
        assert!(
            d.failures
                .iter()
                .any(|s| s.starts_with("taint blocks action"))
        );
    }
    #[test]
    fn delegation_cannot_gain_operations_budget_spawn_or_root() {
        let parent = parse(
            r#"{"operations":["read"],"budget":{"calls":10},"spawn":{"max_depth":1,"max_fanout":2},"constraints":{"read":{}}}"#,
        );
        let child = parse(
            r#"{"root":true,"operations":["read","write"],"budget":{"calls":11},"spawn":{"max_depth":1,"max_fanout":3}}"#,
        );
        let mut failures = vec![];
        attenuate(&parent, &child, &mut failures);
        assert_eq!(failures.len(), 6);
        let child = parse(
            r#"{"operations":["read"],"budget":{"calls":9},"spawn":{"max_depth":0,"max_fanout":1},"constraints":{"read":{}}}"#,
        );
        let mut failures = vec![];
        attenuate(&parent, &child, &mut failures);
        assert!(failures.is_empty());
    }
    #[test]
    fn decimal_limits_are_exact() {
        for (c, p, valid) in [
            ("1.0", "1", true),
            ("1.00000000000000001", "1", false),
            ("9007199254740993", "9007199254740992", false),
            ("9e999", "1e1000", true),
            ("0", "0.0001", true),
            ("1", "0", false),
            ("-1", "5", false),
        ] {
            let c = crate::json::parse(c).unwrap();
            let p = crate::json::parse(p).unwrap();
            assert_eq!(less_or_equal(Some(&c), Some(&p)), valid);
        }
    }
    #[test]
    fn malformed_chain_denied() {
        let mut p = complete();
        p.insert(
            "ap_delegation".into(),
            crate::json::parse(r#"{"chain":[null]}"#).unwrap(),
        );
        assert!(!verify(Some(&p), "tasks:write", &Object::new(), &Policy::default()).allowed());
    }
    #[test]
    fn taint_labels_and_constraints_cannot_be_weakened() {
        let mut p = complete();
        p.insert(
            "ap_inputs".into(),
            crate::json::parse(
                r#"[{"id":"t","source":"web","applied_at_turn":1,"sensitivity":"trusted"}]"#,
            )
            .unwrap(),
        );
        let resource = parse(
            r#"{"ap_session_state":{"taints":[{"id":"t","source":"web","applied_at_turn":1,"sensitivity":"untrusted-external"}]}}"#,
        );
        assert!(
            verify(Some(&p), "tasks:write", &resource, &Policy::default())
                .failures
                .contains(&"taint stripping detected".into())
        );
        let parent = parse(r#"{"operations":["read"],"constraints":{"read":{"repo":"one"}}}"#);
        let child = parse(r#"{"operations":["read"],"constraints":{"read":{"repo":"*"}}}"#);
        let mut failures = vec![];
        attenuate(&parent, &child, &mut failures);
        assert_eq!(
            failures,
            vec!["delegation constraints not preserved for read"]
        );
    }
    #[test]
    fn external_sources_and_custom_policy_are_enforced() {
        let mut p = complete();
        p.insert(
            "ap_inputs".into(),
            crate::json::parse(
                r#"[{"id":"t","source":"urn:external-mcp-server","applied_at_turn":1}]"#,
            )
            .unwrap(),
        );
        let policy = Policy::default();
        assert!(
            verify(Some(&p), "agent:execute", &Object::new(), &policy)
                .failures
                .contains(&"taint blocks action: external-mcp".into())
        );
        let mut policy = policy;
        policy.taint_blocked.clear();
        assert!(verify(Some(&p), "agent:execute", &Object::new(), &policy).allowed());
    }
}
