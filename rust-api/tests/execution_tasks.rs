use codetether_api::{
    execution::{AgentTask, Status},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
fn obj(v: &Value) -> &Object {
    let Value::Object(o) = v else { panic!() };
    o
}
fn arr(v: &Value) -> &[Value] {
    let Value::Array(a) = v else { panic!() };
    a
}
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
#[test]
fn database_codec_matches_python_except_preserving_worker_ownership() {
    let data = json::parse(include_str!("fixtures/execution_tasks.json")).unwrap();
    let data = obj(&data);
    for (index, c) in arr(&data["rows"]).iter().enumerate() {
        let c = obj(c);
        let row = obj(&c["row"]);
        let result = AgentTask::from_row(row, &now());
        if c.contains_key("invalid") {
            assert!(result.is_err(), "row {index}");
            continue;
        }
        let task = result.unwrap();
        let worker = row.get("worker_id").cloned().unwrap_or(Value::Null);
        let mut expected = obj(&c["expected"]).clone();
        expected.insert("worker_id".into(), worker.clone());
        assert_eq!(task.to_value(), Value::Object(expected), "row {index}");
        let mut expected = obj(&c["database"]).clone();
        expected.insert("worker_id".into(), worker);
        assert_eq!(task.database_values(&now()), expected, "database {index}");
    }
    for (index, c) in arr(&data["updates"]).iter().enumerate() {
        let c = obj(c);
        let Value::String(status) = &c["status"] else {
            panic!()
        };
        let mut task = AgentTask::from_row(obj(&c["row"]), &now()).unwrap();
        task.update(
            Status::parse(status).unwrap(),
            &now(),
            Some(""),
            Some("new-error"),
            Some("agent-session"),
            Some("w"),
        );
        assert_eq!(task.to_value(), c["expected"], "update {index}");
    }
}
#[test]
fn cancellation_scope_and_repeated_status_timestamps_are_preserved() {
    for status in [
        "pending",
        "queued",
        "assigned",
        "running",
        "completed",
        "failed",
        "cancelled",
    ] {
        let row = Object::from([
            ("id".into(), Value::String("t".into())),
            ("status".into(), Value::String(status.into())),
        ]);
        let mut task = AgentTask::from_row(&row, &now()).unwrap();
        assert_eq!(
            task.cancel_pending(&now()),
            matches!(status, "pending" | "assigned")
        );
    }
    let mut task = AgentTask::from_row(
        &Object::from([("id".into(), Value::String("t".into()))]),
        &now(),
    )
    .unwrap();
    let later = Timestamp::from_value(&Value::String("2026-11-22T12:30:00".into())).unwrap();
    task.update(Status::Running, &now(), None, None, None, None);
    task.update(Status::Running, &later, None, None, None, None);
    assert_eq!(
        obj(&task.to_value())["started_at"],
        Value::String(now().isoformat())
    );
    task.update(Status::Completed, &now(), None, None, None, None);
    task.update(Status::Completed, &later, None, None, None, None);
    assert_eq!(
        obj(&task.to_value())["completed_at"],
        Value::String(now().isoformat())
    );
}

#[test]
fn scheduled_preparation_builds_execution_record_and_notification_without_persisting() {
    use codetether_api::{
        dispatch::{self, Job},
        execution::Error,
        routing::Config,
    };
    for (workspace, exists, allowed) in [
        ("global", false, true),
        ("__pending__", false, true),
        ("project", true, true),
        ("project", false, false),
    ] {
        let template = Value::Object(Object::from([
            ("codebase_id".into(), Value::String(workspace.into())),
            ("model".into(), Value::String("p/model".into())),
        ]));
        let prepared = dispatch::prepare(
            &Config::default(),
            Job {
                id: "job",
                run_id: "run",
                name: "Test",
                template: &template,
                tenant_id: Some("tenant"),
                user_id: None,
                trigger_mode: "cron",
            },
        )
        .unwrap();
        let result = AgentTask::from_prepared(&prepared, "new-task", &now(), |id| {
            assert_eq!(id, "project");
            exists
        });
        if !allowed {
            assert!(matches!(result, Err(Error::UnknownWorkspace)));
            continue;
        }
        let task = result.unwrap();
        assert_eq!(task.status(), Status::Pending);
        let notification = task.notification_value();
        let notify = obj(&notification);
        assert_eq!(notify["id"], Value::String("new-task".into()));
        assert_eq!(notify["model_ref"], Value::String("p:model".into()));
        assert_eq!(
            notify["required_capabilities"],
            Value::Array(vec![Value::String("persistent".into())])
        );
        let stored = task.database_values(&now());
        assert_eq!(
            stored["workspace_id"],
            if workspace == "global" {
                Value::Null
            } else {
                Value::String(workspace.into())
            }
        );
    }
}

#[test]
fn new_tasks_cannot_inherit_caller_supplied_execution_state() {
    use codetether_api::{
        dispatch::{self, Job},
        routing::Config,
    };
    let template = json::parse(r#"{"prompt":"work"}"#).unwrap();
    let mut prepared = dispatch::prepare(
        &Config::default(),
        Job {
            id: "job",
            run_id: "run",
            name: "Test",
            template: &template,
            tenant_id: Some("tenant"),
            user_id: None,
            trigger_mode: "cron",
        },
    )
    .unwrap();
    for key in [
        "id",
        "status",
        "worker_id",
        "session_id",
        "result",
        "error",
        "created_at",
        "started_at",
        "completed_at",
        "workspace_id",
    ] {
        prepared
            .arguments
            .insert(key.into(), Value::String("injected".into()));
    }
    prepared
        .arguments
        .insert("metadata".into(), Value::Object(Object::new()));
    prepared
        .arguments
        .insert("model".into(), Value::String("p/model".into()));
    prepared
        .arguments
        .insert("model_ref".into(), Value::String("p:model".into()));
    let task = AgentTask::from_prepared(&prepared, "trusted-id", &now(), |_| panic!()).unwrap();
    let value = task.to_value();
    let fields = obj(&value);
    assert_eq!(task.id(), "trusted-id");
    assert_eq!(task.status(), Status::Pending);
    assert_eq!(fields["created_at"], Value::String(now().isoformat()));
    assert_eq!(fields["codebase_id"], Value::Null);
    for key in [
        "worker_id",
        "session_id",
        "result",
        "error",
        "started_at",
        "completed_at",
        "model_used",
    ] {
        assert_eq!(fields[key], Value::Null, "{key}");
    }
    assert_eq!(
        obj(&fields["metadata"])["model"],
        Value::String("p/model".into())
    );
    assert_eq!(
        obj(&fields["metadata"])["model_ref"],
        Value::String("p:model".into())
    );
}

#[test]
fn durable_update_time_survives_hydration_and_local_transitions() {
    let created = "2026-11-20T12:00:00Z";
    let updated = "2026-11-21T12:00:00Z";
    let mut row = Object::from([
        ("id".into(), Value::String("time-test".into())),
        ("status".into(), Value::String("assigned".into())),
        ("created_at".into(), Value::String(created.into())),
        ("updated_at".into(), Value::String(updated.into())),
    ]);
    let mut task = AgentTask::from_row(&row, &now()).unwrap();
    assert_eq!(
        task.updated_at(),
        &Timestamp::from_value(&Value::String(updated.into())).unwrap()
    );
    assert!(!obj(&task.to_value()).contains_key("updated_at"));
    assert!(task.cancel_pending(&now()));
    assert_eq!(task.updated_at(), &now());
    task.update(Status::Running, &now(), None, None, None, None);
    assert_eq!(task.updated_at(), &now());
    row.remove("updated_at");
    assert_eq!(
        AgentTask::from_row(&row, &now()).unwrap().updated_at(),
        &Timestamp::from_value(&Value::String(created.into())).unwrap()
    );
    row.insert("updated_at".into(), Value::Bool(true));
    assert!(AgentTask::from_row(&row, &now()).is_err());
}

#[test]
fn automatic_model_routing_survives_missing_and_null_submission_arguments() {
    use codetether_api::{
        dispatch::{self, Job},
        routing::{Config, Tier},
    };
    let config = Config {
        auto_model: true,
        tier_models: [Tier::Fast, Tier::Balanced, Tier::Heavy]
            .into_iter()
            .map(|tier| (tier, "provider/selected-model".into()))
            .collect(),
        ..Default::default()
    };
    let template = Value::Object(Object::from([(
        "prompt".into(),
        Value::String("Review code".into()),
    )]));
    for explicit_null in [false, true] {
        let mut prepared = dispatch::prepare(
            &config,
            Job {
                id: "job",
                run_id: "run",
                name: "review",
                template: &template,
                tenant_id: Some("tenant"),
                user_id: None,
                trigger_mode: "manual",
            },
        )
        .unwrap();
        for key in ["model", "model_ref"] {
            if explicit_null {
                prepared.arguments.insert(key.into(), Value::Null);
            } else {
                prepared.arguments.remove(key);
            }
        }
        let task = AgentTask::from_prepared(&prepared, "routed-task", &now(), |_| true).unwrap();
        let persisted = AgentTask::from_row(&task.database_values(&now()), &now()).unwrap();
        let notification = task.notification_value();
        for key in ["model", "model_ref"] {
            assert_ne!(obj(&notification)[key], Value::Null);
            assert_eq!(obj(&notification)[key], obj(&persisted.to_value())[key]);
        }
    }
}
