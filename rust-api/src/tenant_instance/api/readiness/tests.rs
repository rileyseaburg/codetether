use super::*;
use crate::json;
fn deployment_json() -> String {
    r#"{"metadata":{"generation":2},"spec":{"replicas":3},"status":{"observedGeneration":2,"replicas":3,"updatedReplicas":3,"readyReplicas":3,"availableReplicas":3,"conditions":[{"type":"Available","status":"True"},{"type":"Progressing","status":"True"}]}}"#.into()
}
#[test]
fn rollout_requires_current_generation_and_all_replicas() {
    let value = deployment_json();
    assert_eq!(deployment(&json::parse(&value).unwrap()), Ok(State::Ready));
    for (from, to) in [
        ("\"observedGeneration\":2", "\"observedGeneration\":1"),
        ("\"updatedReplicas\":3", "\"updatedReplicas\":2"),
        ("\"replicas\":3,\"updated", "\"replicas\":4,\"updated"),
        ("\"readyReplicas\":3", "\"readyReplicas\":2"),
        ("\"availableReplicas\":3", "\"availableReplicas\":2"),
        (
            "\"type\":\"Available\",\"status\":\"True\"",
            "\"type\":\"Available\",\"status\":\"False\"",
        ),
    ] {
        assert_eq!(
            deployment(&json::parse(&value.replace(from, to)).unwrap()),
            Ok(State::Pending),
            "{from}"
        );
    }
    let failed = value.replace(
        "\"type\":\"Progressing\",\"status\":\"True\"",
        "\"type\":\"Progressing\",\"status\":\"False\"",
    );
    assert_eq!(
        deployment(&json::parse(&failed).unwrap()),
        Ok(State::Failed)
    );
    assert_eq!(
        deployment(
            &json::parse(&failed.replace("\"observedGeneration\":2", "\"observedGeneration\":1"))
                .unwrap()
        ),
        Ok(State::Pending)
    );
}
fn route_json() -> String {
    r#"{"metadata":{"generation":2},"spec":{"parentRefs":[{"name":"edge","namespace":"network","sectionName":"https","group":"gateway.networking.k8s.io","kind":"Gateway"}]},"status":{"parents":[{"parentRef":{"name":"edge","namespace":"network","sectionName":"https"},"controllerName":"example.test/controller","conditions":[{"type":"Accepted","status":"True","observedGeneration":2},{"type":"ResolvedRefs","status":"True","observedGeneration":2}]}]}}"#.into()
}
#[test]
fn route_requires_both_current_conditions_from_configured_controller_and_parent() {
    let value = route_json();
    let controller = "example.test/controller";
    assert_eq!(
        route(&json::parse(&value).unwrap(), controller),
        Ok(State::Ready)
    );
    assert_eq!(
        route(&json::parse(&value).unwrap(), "foreign/controller"),
        Ok(State::Pending)
    );
    for (from, to) in [
        ("\"observedGeneration\":2", "\"observedGeneration\":1"),
        ("\"status\":\"True\"", "\"status\":\"Unknown\""),
        (
            "\"parentRef\":{\"name\":\"edge\"",
            "\"parentRef\":{\"name\":\"other\"",
        ),
        ("\"type\":\"ResolvedRefs\"", "\"type\":\"Other\""),
    ] {
        assert_eq!(
            route(&json::parse(&value.replace(from, to)).unwrap(), controller),
            Ok(State::Pending),
            "{from}"
        );
    }
    assert_eq!(
        route(
            &json::parse(&value.replace("\"status\":\"True\"", "\"status\":\"False\"")).unwrap(),
            controller
        ),
        Ok(State::Failed)
    );
}

#[test]
fn ambiguous_conditions_and_parents_cannot_report_ready() {
    let v = deployment_json().replace(
        r#"{"type":"Available","status":"True"}"#,
        r#"{"type":"Available","status":"True"},{"type":"Available","status":"False"}"#,
    );
    assert_eq!(deployment(&json::parse(&v).unwrap()), Ok(State::Pending));
    let v = route_json().replace(
        r#"{"type":"Accepted","status":"True","observedGeneration":2}"#,
        r#"{"type":"Accepted","status":"True","observedGeneration":2},{"type":"Accepted","status":"False","observedGeneration":2}"#,
    );
    assert_eq!(
        route(&json::parse(&v).unwrap(), "example.test/controller"),
        Ok(State::Pending)
    );
    let Value::Object(mut root) = json::parse(&route_json()).unwrap() else {
        panic!()
    };
    let mut status = child(&root, "status").unwrap().clone();
    let parent = array(&status, "parents").unwrap()[0].clone();
    status.insert("parents".into(), Value::Array(vec![parent.clone(), parent]));
    root.insert("status".into(), Value::Object(status));
    assert_eq!(
        route(&Value::Object(root), "example.test/controller"),
        Ok(State::Pending)
    );
}
