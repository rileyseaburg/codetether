use codetether_api::{
    json::{self, Object, Value},
    protocol::models::ReleaseRequest,
    retry::Policy,
    workers::{ReleaseError, ReleaseOutcome, ReleaseSnapshot, plan_release},
};
fn obj(v: &Value) -> &Object {
    let Value::Object(o) = v else { panic!() };
    o
}
fn array(v: &Value) -> &[Value] {
    let Value::Array(a) = v else { panic!() };
    a
}
#[test]
fn release_bodies_and_transcript_preservation_match_python() {
    let raw = json::parse(include_str!("fixtures/worker_release.json")).unwrap();
    let fixtures = obj(&raw);
    for (index, c) in array(&fixtures["models"]).iter().enumerate() {
        let c = obj(c);
        let model = ReleaseRequest::from_value(&c["input"]);
        if c.contains_key("invalid") {
            assert!(model.is_err(), "model {index}");
        } else {
            assert_eq!(model.unwrap().to_value(), c["expected"], "model {index}");
        }
    }
    for (index, c) in array(&fixtures["sessions"]).iter().enumerate() {
        let c = obj(c);
        let request = ReleaseRequest::from_value(&Value::Object(Object::from([
            ("task_id".into(), Value::String("t".into())),
            ("session_id".into(), c["incoming"].clone()),
        ])))
        .unwrap();
        let metadata = Object::from([
            ("session_id".into(), c["existing"].clone()),
            ("keep".into(), Value::Bool(true)),
        ]);
        let mut expected = metadata.clone();
        for (k, v) in obj(&c["patch"]).iter() {
            expected.insert(k.clone(), v.clone());
        }
        let plan = plan_release(
            &request,
            "w",
            ReleaseSnapshot {
                task_id: "t",
                worker_id: Some("w"),
                status: "running",
                metadata: &metadata,
            },
            &Policy::default(),
            |_| Ok(c["recorded"] == Value::Bool(true)),
        )
        .unwrap();
        assert_eq!(plan.metadata, expected, "session {index}");
        assert_eq!(plan.expected_metadata, metadata);
        assert_eq!(plan.outcome, ReleaseOutcome::Completed);
    }
}
#[test]
fn ownership_and_transcript_failures_prevent_release_planning() {
    let request =
        ReleaseRequest::from_value(&json::parse(r#"{"task_id":"t","session_id":"new"}"#).unwrap())
            .unwrap();
    let metadata = Object::from([("session_id".into(), Value::String("old".into()))]);
    for (owner, status) in [
        (Some("other"), "running"),
        (None, "running"),
        (Some("w"), "completed"),
    ] {
        assert!(matches!(
            plan_release(
                &request,
                "w",
                ReleaseSnapshot {
                    task_id: "t",
                    worker_id: owner,
                    status,
                    metadata: &metadata
                },
                &Policy::default(),
                |_| panic!("must reject before lookup")
            ),
            Err(ReleaseError::NotOwner)
        ));
    }
    assert!(matches!(
        plan_release(
            &request,
            "w",
            ReleaseSnapshot {
                task_id: "t",
                worker_id: Some("w"),
                status: "working",
                metadata: &metadata
            },
            &Policy::default(),
            |_| Err(())
        ),
        Err(ReleaseError::TranscriptUnavailable)
    ));
    let mut invalid = request;
    invalid.status = "pending".into();
    assert!(matches!(
        plan_release(
            &invalid,
            "w",
            ReleaseSnapshot {
                task_id: "t",
                worker_id: Some("w"),
                status: "running",
                metadata: &metadata
            },
            &Policy::default(),
            |_| panic!()
        ),
        Err(ReleaseError::InvalidStatus)
    ));
}
#[test]
fn retry_uses_new_worker_session_while_preserving_existing_transcript() {
    let request=ReleaseRequest::from_value(&json::parse(r#"{"task_id":"t","status":"failed","error":"service unavailable","session_id":"agent-new","diagnostics":{"source":"worker"}}"#).unwrap()).unwrap();
    let metadata = Object::from([("session_id".into(), Value::String("task-t".into()))]);
    let plan = plan_release(
        &request,
        "w",
        ReleaseSnapshot {
            task_id: "t",
            worker_id: Some("w"),
            status: "running",
            metadata: &metadata,
        },
        &Policy::default(),
        |_| Ok(true),
    )
    .unwrap();
    assert_eq!(plan.outcome, ReleaseOutcome::Retry { delay_seconds: 30 });
    assert_eq!(plan.metadata["session_id"], Value::String("task-t".into()));
    assert_eq!(
        plan.metadata["resume_session_id"],
        Value::String("agent-new".into())
    );
    assert_eq!(
        plan.metadata["worker_session_id"],
        Value::String("agent-new".into())
    );
    assert_eq!(plan.diagnostics, request.diagnostics);
    assert_eq!(plan.expected_metadata, metadata);
}

#[test]
fn snapshot_for_another_task_is_rejected_before_transcript_lookup() {
    let request = ReleaseRequest::from_value(
        &json::parse(r#"{"task_id":"requested","session_id":"new"}"#).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        plan_release(
            &request,
            "w",
            ReleaseSnapshot {
                task_id: "other",
                worker_id: Some("w"),
                status: "running",
                metadata: &Object::new()
            },
            &Policy::default(),
            |_| panic!("must not query another task")
        ),
        Err(ReleaseError::TaskMismatch)
    ));
}
