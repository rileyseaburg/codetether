use codetether_api::{
    conversations::{self, Error, MessageIds, Resume},
    execution::{AgentTask, Status},
    json::{self, Object, Value},
    routing::Config,
    timestamp::Timestamp,
};
fn obj(v: &Value) -> &Object {
    let Value::Object(o) = v else { panic!() };
    o
}
fn now() -> Timestamp {
    Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap()
}
#[test]
fn resume_messages_and_submission_fields_match_python_handler() {
    let Value::Array(cases) =
        json::parse(include_str!("fixtures/conversation_resume.json")).unwrap()
    else {
        panic!()
    };
    for case in cases {
        let case = obj(&case);
        let prompt = match &case["prompt"] {
            Value::Null => None,
            Value::String(s) => Some(s.as_str()),
            _ => panic!(),
        };
        let plan = conversations::prepare_resume(
            &Config::default(),
            Resume {
                workspace_id: "workspace",
                session_id: "session",
                prompt,
                agent: "build",
                model: Some("p/model"),
                model_ref: Some("p:model"),
                worker_personality: None,
            },
            Some(MessageIds {
                message: "msg_message",
                part: "prt_part",
            }),
            &now(),
        )
        .unwrap();
        let expected = obj(&case["task"]);
        for key in [
            "codebase_id",
            "title",
            "prompt",
            "agent_type",
            "model",
            "model_ref",
        ] {
            assert_eq!(plan.task.arguments[key], expected[key], "{key}");
        }
        let metadata = obj(&plan.task.arguments["metadata"]);
        assert_eq!(
            metadata["resume_session_id"],
            Value::String("session".into())
        );
        if let Some(expected) = case.get("database") {
            let message = plan.user_message.as_ref().unwrap();
            assert_eq!(&message.database, expected);
            assert_eq!(message.cache, case["cache"]);
            assert_eq!(
                obj(plan.local_payload.as_ref().unwrap())["content"],
                case["prompt"]
            );
        } else {
            assert!(plan.user_message.is_none());
            assert!(plan.local_payload.is_none());
        }
        let task =
            AgentTask::from_prepared(&plan.task, "task", &now(), |id| id == "workspace").unwrap();
        assert_eq!(task.status(), Status::Pending);
        assert_eq!(
            obj(&task.database_values(&now())["metadata"])["resume_session_id"],
            Value::String("session".into())
        );
    }
}
#[test]
fn prompted_resume_requires_message_ids_and_workspace_binding() {
    for workspace in ["workspace", ""] {
        let result = conversations::prepare_resume(
            &Config::default(),
            Resume {
                workspace_id: workspace,
                session_id: "session",
                prompt: Some("hello"),
                agent: "build",
                model: None,
                model_ref: None,
                worker_personality: None,
            },
            None,
            &now(),
        );
        assert!(matches!(result, Err(Error::MissingIdentifier)));
    }
}
