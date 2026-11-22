use codetether_api::{
    json::{self, Object, Value},
    workers::{self, Eligibility, Task, Worker},
};
fn obj(v: &Value) -> &Object {
    let Value::Object(v) = v else { panic!() };
    v
}
fn text(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn array(v: &Value) -> &[Value] {
    let Value::Array(v) = v else { panic!() };
    v
}
fn strings(v: Option<&Value>) -> Vec<String> {
    v.map(array)
        .unwrap_or_default()
        .iter()
        .map(|v| text(Some(v)).unwrap().into())
        .collect()
}
#[test]
fn notification_routing_and_claim_capabilities_match_python() {
    let raw = json::parse(include_str!("fixtures/worker_routing.json")).unwrap();
    let data = obj(&raw);
    for (index, case) in array(&data["cases"]).iter().enumerate() {
        let c = obj(case);
        let w = obj(&c["worker"]);
        let t = obj(&c["task"]);
        let codebases = strings(w.get("codebases"));
        let capabilities = strings(w.get("capabilities"));
        let required = strings(t.get("required_capabilities"));
        let worker = Worker {
            id: text(w.get("worker_id")).unwrap(),
            agent_name: text(w.get("agent_name")).unwrap(),
            busy: w["is_busy"] == Value::Bool(true),
            codebases: &codebases,
            capabilities: &capabilities,
        };
        let task = Task {
            codebase_id: text(t.get("codebase_id")),
            target_agent: text(t.get("target_agent_name")),
            target_worker: text(t.get("target_worker_id")),
            agent_type: text(t.get("task_agent_type")),
            required_capabilities: &required,
        };
        let result =
            workers::notification_eligibility(&worker, &task, Some(c["owns"] == Value::Bool(true)));
        assert_eq!(
            result == Eligibility::Eligible,
            c["expected"] == Value::Bool(true),
            "case {index}"
        );
    }
    for case in array(&data["normalized"]) {
        let c = obj(case);
        assert_eq!(
            workers::normalize_capabilities(&c["input"]),
            strings(c.get("expected"))
        );
    }
}
#[test]
fn unknown_ownership_requires_lookup_and_does_not_grant_access() {
    let worker = Worker {
        id: "w",
        agent_name: "a",
        busy: false,
        codebases: &[],
        capabilities: &[],
    };
    let task = Task {
        codebase_id: Some("project"),
        target_agent: None,
        target_worker: None,
        agent_type: Some("build"),
        required_capabilities: &[],
    };
    assert_eq!(
        workers::notification_eligibility(&worker, &task, None),
        Eligibility::NeedsOwnershipLookup
    );
    assert_eq!(
        workers::notification_eligibility(&worker, &task, Some(false)),
        Eligibility::Ineligible
    );
    assert!(workers::target_agent_mismatch(None, Some("a")));
    assert!(!workers::target_agent_mismatch(Some("a"), Some("")));
}
