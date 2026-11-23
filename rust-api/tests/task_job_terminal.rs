use codetether_api::{
    json::{self, Object, Value},
    task_jobs::terminal,
};
fn object(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else {
        panic!()
    };
    o
}
fn task(status: &str, readonly: bool) -> Object {
    object(&format!(
        r#"{{"status":"{status}","metadata":{{"job_readonly":{readonly}}}}}"#
    ))
}
fn job() -> Object {
    object(r#"{"status":{"conditions":[{"type":"Failed","status":"True"}]}}"#)
}
fn pod() -> Object {
    object(
        r#"{"metadata":{"name":"pod"},"status":{"containerStatuses":[{"name":"worker","state":{"terminated":{"exitCode":0,"message":"{\"workspace_clean\":true}"}}}]}}"#,
    )
}
#[test]
fn active_job_is_not_terminal_and_finished_job_cannot_manufacture_success() {
    assert!(
        terminal::observe(&task("running", false), &object("{}"), &[], |_| panic!())
            .unwrap()
            .is_none()
    );
    let result = terminal::observe(&task("running", true), &job(), &[], |_| panic!())
        .unwrap()
        .unwrap();
    assert!(!result.cleanup);
    assert_eq!(result.failure.as_deref(), Some("kubernetes_job_terminated"));
}
#[test]
fn coding_cleanup_requires_completed_task_and_verified_remote_audit() {
    for accepted in [false, true] {
        let mut calls = 0;
        let result = terminal::observe(&task("completed", false), &job(), &[pod()], |audit| {
            calls += 1;
            assert_eq!(audit.get("workspace_clean"), Some(&Value::Bool(true)));
            Ok(accepted)
        })
        .unwrap()
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(result.cleanup, accepted);
        assert!(result.failure.is_none());
        assert_eq!(result.evidence.len(), 1);
    }
    for status in ["failed", "cancelled"] {
        let result = terminal::observe(&task(status, false), &job(), &[pod()], |_| {
            panic!("failed task must not trust a clean audit")
        })
        .unwrap()
        .unwrap();
        assert!(!result.cleanup);
        assert!(result.failure.is_none());
    }
}
#[test]
fn readonly_and_absent_pods_release_only_terminal_tasks_and_keep_prior_evidence() {
    for status in ["completed", "failed", "cancelled"] {
        assert!(
            terminal::observe(&task(status, true), &job(), &[pod()], |_| panic!())
                .unwrap()
                .unwrap()
                .cleanup
        );
    }
    let prior = object(
        r#"{"status":"failed","metadata":{"job_terminal_evidence":"[{\"container\":\"worker\",\"message\":\"prior\"}]"}}"#,
    );
    let result = terminal::observe(&prior, &job(), &[], |_| panic!())
        .unwrap()
        .unwrap();
    assert!(result.cleanup && result.pods_absent);
    assert_eq!(
        result.evidence,
        vec![Value::Object(object(
            r#"{"container":"worker","message":"prior"}"#
        ))]
    );
}
#[test]
fn failed_init_requires_positive_proof_worker_never_started_for_every_pod() {
    let stopped = object(
        r#"{"metadata":{"name":"pod"},"status":{"initContainerStatuses":[{"name":"workspace-prepare","state":{"terminated":{"exitCode":1,"message":"{\"diagnostic\":\"remote_head_advanced\"}"}}}],"containerStatuses":[{"name":"worker","state":{"waiting":{"reason":"PodInitializing"}},"restartCount":0,"lastState":{}}]}}"#,
    );
    assert!(
        terminal::observe(
            &task("failed", false),
            &job(),
            std::slice::from_ref(&stopped),
            |_| panic!()
        )
        .unwrap()
        .unwrap()
        .cleanup
    );
    assert!(
        !terminal::observe(
            &task("failed", false),
            &job(),
            &[stopped.clone(), pod()],
            |_| panic!()
        )
        .unwrap()
        .unwrap()
        .cleanup
    );
    let result = terminal::observe(&task("running", false), &job(), &[stopped], |_| panic!())
        .unwrap()
        .unwrap();
    assert_eq!(
        result.failure.as_deref(),
        Some("kubernetes_job_terminated:remote_head_advanced")
    );
    assert!(!result.cleanup);
}
#[test]
fn malformed_worker_evidence_is_retained_and_messages_are_bounded() {
    let message = "é".repeat(5000);
    let p = object(&format!(
        r#"{{"metadata":{{"name":"pod"}},"status":{{"containerStatuses":[{{"name":"worker","state":{{"terminated":{{"exitCode":1,"message":"{message}"}}}}}}]}}}}"#
    ));
    let result = terminal::observe(&task("completed", false), &job(), &[p], |_| panic!())
        .unwrap()
        .unwrap();
    assert!(!result.cleanup);
    let Value::Object(e) = &result.evidence[0] else {
        panic!()
    };
    let Some(Value::String(message)) = e.get("message") else {
        panic!()
    };
    assert_eq!(message.chars().count(), 4096);
}
