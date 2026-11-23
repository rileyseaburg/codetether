use codetether_api::{
    json::{self, Object, Value},
    task_jobs::{
        self, Admission, Error, Limits,
        manifest::{self, Options},
    },
};
use std::collections::BTreeSet;
fn object(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else {
        panic!()
    };
    o
}
fn field<'a>(v: &'a Value, key: &str) -> &'a Value {
    let Value::Object(o) = v else { panic!() };
    o.get(key).unwrap()
}
fn items(v: &Value) -> &[Value] {
    let Value::Array(a) = v else { panic!() };
    a
}
fn task(readonly: bool) -> Object {
    let mut meta = object(
        r#"{"source":"forgejo-webhook","repo":"org/repo","forgejo_work_key":"attempt:1","target_worker_id":"old","required_capabilities":["persistent-workspace"]}"#,
    );
    meta.insert(
        "workflow_stage".into(),
        Value::String(if readonly { "review_chunk" } else { "fix" }.into()),
    );
    meta.insert(
        "agent_type".into(),
        Value::String(if readonly { "plan" } else { "build" }.into()),
    );
    let routed = task_jobs::route(
        &meta,
        "workspace",
        3600,
        &BTreeSet::from(["org/repo".into()]),
    )
    .unwrap();
    Object::from([
        ("id".into(), Value::String("task".into())),
        ("metadata".into(), Value::Object(routed)),
    ])
}
fn template() -> Object {
    object(
        r#"{
  "apiVersion":"batch/v1","kind":"Job","metadata":{},
  "spec":{"template":{"metadata":{},"spec":{
    "restartPolicy":"OnFailure",
    "initContainers":[{"name":"spiffe-helper","restartPolicy":"Always","image":"helper","volumeMounts":[{"name":"svid","mountPath":"/svid"}]}],
    "containers":[{"name":"worker","image":"worker","command":["supervisor"],"env":[{"name":"CODETETHER_SVID_PATH","value":"/svid/token"}],"resources":{"limits":{"memory":"6Gi"}}}],
    "volumes":[{"name":"home","emptyDir":{"sizeLimit":"8Gi"}},{"name":"svid","emptyDir":{"medium":"Memory"}}]
  }}}
}"#,
    )
}
fn bootstrap() -> Vec<Value> {
    [
        ("JOB_WORKSPACE_ID", "workspace"),
        ("JOB_GIT_URL", "https://forgejo.example/org/repo.git"),
        ("JOB_GIT_BRANCH", "repair"),
        ("JOB_TARGET_BRANCH", "repair"),
        (
            "JOB_EXPECTED_HEAD",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ),
        ("JOB_BASE_BRANCH", "main"),
    ]
    .into_iter()
    .map(|(name, value)| {
        Value::Object(Object::from([
            ("name".into(), Value::String(name.into())),
            ("value".into(), Value::String(value.into())),
        ]))
    })
    .collect()
}
#[test]
fn routing_retains_legacy_identity_and_requires_opt_in() {
    let task = task(false);
    let Value::Object(meta) = task.get("metadata").unwrap() else {
        panic!()
    };
    assert_eq!(
        meta.get("job_name"),
        Some(&Value::String(
            "ct-task-b6652cab30c4b20e36544710d89358d1".into()
        ))
    );
    assert!(!meta.contains_key("target_worker_id"));
    assert_eq!(
        meta.get("required_capabilities"),
        Some(&json::parse(r#"["persistent-workspace","task-job"]"#).unwrap())
    );
    let mut original = meta.clone();
    original.insert("preserve_session_workspace".into(), Value::Bool(true));
    assert_eq!(
        task_jobs::route(&original, "workspace", 3600, &BTreeSet::new()).unwrap(),
        original
    );
    assert_eq!(
        task_jobs::route(
            &original,
            "workspace",
            3600,
            &BTreeSet::from(["org/repo".into()])
        ),
        Err(Error::LegacySession)
    );
    original.remove("preserve_session_workspace");
    original.remove("forgejo_work_key");
    assert_eq!(
        task_jobs::route(
            &original,
            "workspace",
            3600,
            &BTreeSet::from(["org/repo".into()])
        ),
        Err(Error::MissingWorkKey)
    );
}
fn existing(name: &str, readonly: bool, terminal: bool, workspace: &str) -> Object {
    object(&format!(
        r#"{{"metadata":{{"name":"{name}","labels":{{"codetether.io/task-job":"true","codetether.io/job-class":"{}"}},"annotations":{{"codetether.io/workspace-id":"{workspace}"}}}},"status":{{"conditions":[{{"type":"Complete","status":"{}"}}]}}}}"#,
        if readonly { "readonly" } else { "coding" },
        if terminal { "True" } else { "False" }
    ))
}
#[test]
fn admission_keeps_review_capacity_independent_and_reserves_writer_workspaces() {
    let limits = Limits {
        coding: 2,
        readonly: 1,
        retained: 2,
    };
    let jobs = vec![
        existing("old", false, true, "other"),
        existing("live", false, false, "other"),
    ];
    assert_eq!(
        task_jobs::admit(&jobs, false, "workspace", &limits),
        Err(Error::Capacity)
    );
    assert_eq!(
        task_jobs::admit(&jobs, true, "workspace", &limits),
        Ok(Admission::Ready)
    );
    let jobs = vec![existing("review", true, false, "workspace")];
    assert_eq!(
        task_jobs::admit(&jobs, true, "workspace", &limits),
        Ok(Admission::Wait)
    );
    assert_eq!(
        task_jobs::admit(&jobs, false, "workspace", &limits),
        Ok(Admission::Wait)
    );
    assert_eq!(
        task_jobs::admit(&jobs, false, "other", &limits),
        Ok(Admission::Ready)
    );
    assert_eq!(
        task_jobs::admit(
            &[jobs[0].clone(), jobs[0].clone()],
            true,
            "workspace",
            &limits
        ),
        Err(Error::Invalid)
    );
}
#[test]
fn coding_plan_preserves_spire_before_bootstrap_and_pins_the_task() {
    let template = template();
    let env = bootstrap();
    let plan = manifest::build(
        &task(false),
        &template,
        &Options {
            allowed_nodes: &["allowed".into()],
            excluded_nodes: &["excluded".into()],
            bootstrap: &env,
        },
    )
    .unwrap();
    let plan = Value::Object(plan);
    let spec = field(&plan, "spec");
    assert_eq!(field(spec, "backoffLimit"), &0_u64.into());
    assert_eq!(field(spec, "activeDeadlineSeconds"), &3900_u64.into());
    let pod = field(field(spec, "template"), "spec");
    assert_eq!(field(pod, "restartPolicy"), &Value::String("Never".into()));
    let init = items(field(pod, "initContainers"));
    assert_eq!(init.len(), 2);
    let original = Value::Object(template);
    assert_eq!(
        &init[0],
        &items(field(
            field(field(field(&original, "spec"), "template"), "spec"),
            "initContainers"
        ))[0]
    );
    assert_eq!(
        field(&init[1], "command"),
        &json::parse(r#"["/usr/local/bin/codetether-job-bootstrap"]"#).unwrap()
    );
    let env = items(field(&init[1], "env"));
    assert!(
        env.iter()
            .any(|v| field(v, "name") == &Value::String("CODETETHER_SVID_PATH".into()))
    );
    assert!(
        env.iter()
            .any(|v| field(v, "name") == &Value::String("JOB_TASK_ID".into())
                && field(v, "value") == &Value::String("task".into()))
    );
    let encoded = json::encode(&plan);
    assert!(encoded.contains("allowed"));
    assert!(!encoded.contains("excluded"));
    assert!(!encoded.contains("persistentVolumeClaim"));
}
#[test]
fn readonly_plan_has_no_clone_and_conflicting_environment_is_rejected() {
    let template = template();
    let options = Options {
        allowed_nodes: &[],
        excluded_nodes: &[],
        bootstrap: &[],
    };
    let plan = Value::Object(manifest::build(&task(true), &template, &options).unwrap());
    let pod = field(field(field(&plan, "spec"), "template"), "spec");
    assert_eq!(items(field(pod, "initContainers")).len(), 1);
    let worker = &items(field(pod, "containers"))[0];
    assert_eq!(
        field(field(field(worker, "resources"), "limits"), "memory"),
        &Value::String("2Gi".into())
    );
    let env = items(field(worker, "env"));
    assert!(env.iter().any(
        |v| field(v, "name") == &Value::String("JOB_MIN_FREE_BYTES".into())
            && field(v, "value") == &Value::String("134217728".into())
    ));
    let duplicate =
        json::encode(&Value::Object(template)).replace("CODETETHER_SVID_PATH", "JOB_TASK_ID");
    assert_eq!(
        manifest::build(&task(true), &object(&duplicate), &options),
        Err(Error::Binding)
    );
    assert_eq!(
        manifest::build(&task(false), &object(&duplicate), &options),
        Err(Error::Binding)
    );
    let mut env = bootstrap();
    let Value::Object(first) = &mut env[0] else {
        panic!()
    };
    first.insert("value".into(), Value::String("foreign".into()));
    assert_eq!(
        manifest::build(
            &task(false),
            &self::template(),
            &Options {
                bootstrap: &env,
                ..options
            }
        ),
        Err(Error::Binding)
    );
}
