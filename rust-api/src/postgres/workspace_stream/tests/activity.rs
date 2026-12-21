use super::*;

fn payload(event: Event) -> (String, Object) {
    let wire = std::str::from_utf8(event.as_bytes()).unwrap();
    let (kind, data) = wire.trim().split_once("\ndata: ").unwrap();
    let Value::Object(data) = json::parse(data).unwrap() else {
        panic!()
    };
    (kind.strip_prefix("event: ").unwrap().to_owned(), data)
}

#[test]
fn task_activity_uses_the_authorized_row_for_every_output_shape() {
    let mut state = State::default();
    let mut task = row("");
    task.insert("id".into(), Value::String("one".into()));
    task.insert("status".into(), Value::String("completed".into()));
    task.insert("output_cursor".into(), Value::from(2_i64));
    task.insert(
        "result".into(),
        Value::String(
            r#"[{"type":"text","task_id":"two","workspace_id":"other","content":"result"}]"#.into(),
        ),
    );
    state.tasks.push_back(task);
    let mut read = |id: &str, cursor: i64| {
        assert_eq!(id, "one");
        let chunk = match cursor {
            0 => {
                r#"{"outputs":[{"cursor":1,"event":{"type":"message.part.updated","task_id":"two","properties":{"part":{"type":"tool","tool":"search","state":{"status":"running"}}}}}]}"#
            }
            1 => {
                r#"{"outputs":[{"cursor":2,"output":"{\"type\":\"tool\",\"task_id\":\"two\",\"workspace_id\":\"other\",\"tool\":\"read\"}"}]}"#
            }
            _ => panic!(),
        };
        let Value::Object(page) = json::parse(chunk).unwrap() else {
            panic!()
        };
        Ok(page)
    };
    let Value::Array(cases) =
        json::parse(include_str!("../../../../../ui/task-activity.json")).unwrap()
    else {
        panic!()
    };
    for index in [1, 6, 5] {
        let (name, data) = payload(state.next(&mut read, "work").unwrap().unwrap());
        if index != 5 {
            let cursor = if index == 1 { 1_i64 } else { 2_i64 };
            assert_eq!(data.get("output_cursor"), Some(&Value::from(cursor)));
            assert_eq!(data.get("action_id"), Some(&Value::String(format!("chunk:{cursor}:0"))));
        }
        assert_eq!(data.get("task_id"), Some(&Value::String("one".into())));
        assert_eq!(
            data.get("workspace_id"),
            Some(&Value::String("work".into()))
        );
        let Value::Object(case) = &cases[index] else {
            panic!()
        };
        assert_eq!(Value::String(name), case["event"]);
        let Value::Object(fields) = &case["data"] else {
            panic!()
        };
        for (key, expected) in fields.iter() {
            assert_eq!(data.get(key), Some(expected));
        }
    }
}
